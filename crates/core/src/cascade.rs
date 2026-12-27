//! Recording-relative word alignment shared by the final ASR pass and replay.
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, Read},
    path::Path,
};

use notetaker_asr_proto::english_signal;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const RAW_FILE: &str = "asr-raw.json";
pub const MAX_RAW_BYTES: u64 = 128 * 1024 * 1024;

/// The pipeline reads the complete document. Replay needs only the timed
/// hypotheses. Enforce the same file type and size limits for both views.
pub fn read_raw<T: DeserializeOwned>(meeting_dir: &Path) -> crate::Result<Option<T>> {
    let path = meeting_dir.join(RAW_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !meta.is_file() || meta.len() > MAX_RAW_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid ASR raw file").into());
    }
    let mut reader = BufReader::new(File::open(path)?.take(MAX_RAW_BYTES + 1));
    let doc = serde_json::from_reader(&mut reader)?;
    if reader.get_ref().limit() == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ASR raw file too large").into());
    }
    Ok(Some(doc))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawWord {
    pub w: String,
    pub t0_ms: u64,
    pub t1_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conf: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl RawWord {
    pub fn is_valid(&self) -> bool {
        self.t0_ms < self.t1_ms
            && !self.w.trim().is_empty()
            && self.conf.is_none_or(|c| c.is_finite())
    }

    pub(crate) fn append_to(&self, text: &mut String) {
        let token = self.w.trim();
        if token.is_empty() {
            return;
        }
        if !text.is_empty() && !token.starts_with(['.', ',', '!', '?', ':', ';', ')', '»']) {
            text.push(' ');
        }
        text.push_str(token);
    }

    pub(crate) fn midpoint(&self) -> u64 {
        self.t0_ms.midpoint(self.t1_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnglishRange {
    pub t0_ms: u64,
    pub t1_ms: u64,
    pub strong: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermReplacement {
    pub t0_ms: u64,
    pub t1_ms: u64,
    pub from: String,
    pub to: String,
    pub similarity: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CascadeResult {
    pub words: Vec<RawWord>,
    pub english_ranges: Vec<EnglishRange>,
    pub replacements: Vec<TermReplacement>,
}

impl CascadeResult {
    pub fn text(&self) -> String {
        let mut text = String::new();
        for word in &self.words {
            word.append_to(&mut text);
        }
        text
    }
}

const PAUSE_MS: u64 = 800;
const ANCHOR_MS: u64 = 2000;
const MATCH_MS: u64 = 350;

fn split(a: &RawWord, b: &RawWord) -> bool {
    a.speaker != b.speaker || b.t0_ms.saturating_sub(a.t1_ms) > PAUSE_MS
}

fn same_speaker(a: &RawWord, b: &RawWord) -> bool {
    a.speaker.is_none() || b.speaker.is_none() || a.speaker == b.speaker
}

fn latin(w: &RawWord) -> bool {
    w.w.chars().any(|c| c.is_ascii_alphabetic())
}

/// Estimate a local clock offset from unique shared words, never the term
/// being proposed. A median resists an occasional coincidental match.
fn anchor_offset(base: &[RawWord], donor: &[RawWord]) -> i64 {
    fn anchors(words: &[RawWord]) -> HashMap<String, Option<u64>> {
        let mut times = HashMap::new();
        for w in words {
            let key = w.w.trim_matches(|c: char| !c.is_alphanumeric());
            if key.chars().count() >= 4 {
                times
                    .entry(key.to_lowercase())
                    .and_modify(|v| *v = None)
                    .or_insert(Some(w.t0_ms));
            }
        }
        times
    }
    let times = anchors(base);
    let mut offsets = Vec::new();
    for (key, time) in anchors(donor) {
        if let (Some(Some(a)), Some(b)) = (times.get(&key), time)
            && a.abs_diff(b) <= ANCHOR_MS
        {
            offsets.push((i128::from(*a) - i128::from(b)) as i64);
        }
    }
    let middle = offsets.len() / 2;
    if offsets.is_empty() {
        0
    } else {
        *offsets.select_nth_unstable(middle).1
    }
}

/// Both inputs must be ordered by start time. Advance the donor cursor once
/// across the track, never reusing a token for two speakers or across a pause.
pub fn merge_cascade(base: &[RawWord], donor: &[RawWord], whitelist: &[String]) -> CascadeResult {
    let mut out = CascadeResult::default();
    let mut terms = HashMap::new();
    for spelling in whitelist {
        terms
            .entry(spelling.trim().to_ascii_lowercase())
            .or_insert(spelling.trim());
    }
    let mut cursor = 0;
    let mut blocks = base.chunk_by(|a, b| !split(a, b)).peekable();
    while let Some(block) = blocks.next() {
        let first = &block[0];
        let end = block.last().unwrap().t1_ms;
        let boundary = blocks.peek().map_or(u64::MAX, |next| next[0].t0_ms);
        let limit = if boundary == u64::MAX {
            end.saturating_add(ANCHOR_MS)
        } else {
            end.saturating_add(MATCH_MS).min(boundary)
        };
        let mut aligned = Vec::new();
        while let Some(w) = donor.get(cursor).filter(|w| w.t0_ms < limit) {
            cursor += 1;
            if w.t0_ms.saturating_add(ANCHOR_MS) < first.t0_ms {
                continue;
            }
            let mut w = w.clone();
            if w.speaker.is_none() {
                w.speaker.clone_from(&first.speaker);
            }
            aligned.push(w);
        }
        let shift = anchor_offset(block, &aligned);
        aligned.retain_mut(|w| {
            w.t0_ms = w.t0_ms.saturating_add_signed(shift);
            w.t1_ms = w.t1_ms.saturating_add_signed(shift).min(boundary);
            w.t0_ms < end.saturating_add(MATCH_MS)
                && w.t1_ms.saturating_add(MATCH_MS) > first.t0_ms
                && w.t0_ms < w.t1_ms
        });
        merge_block(block, &aligned, &terms, &mut out);
    }
    out
}

fn merge_block(
    base: &[RawWord],
    donor: &[RawWord],
    terms: &HashMap<String, &str>,
    out: &mut CascadeResult,
) {
    let (mut b, mut d, mut pos) = (0, 0, 0);
    for span in donor.chunk_by(|a, b| !split(a, b) && latin(a) == latin(b)) {
        let begin = pos;
        pos += span.len();
        if !same_speaker(&base[0], &span[0]) {
            continue;
        }
        let Some(count) = english_signal(span.iter().map(|w| w.w.as_str())) else {
            continue;
        };
        let start = span[0].t0_ms;
        let mut end = span.last().unwrap().t1_ms;
        if let Some(next) = donor.get(pos) {
            end = end.min(next.t0_ms);
        }
        // Assign each base word once, by its midpoint. Clip both edges of
        // the replacement to the audio actually covered by those words.
        let left = b + base[b..].partition_point(|w| w.midpoint() < start);
        let right = left + base[left..].partition_point(|w| w.midpoint() < end);
        if left == right {
            continue;
        }
        let lo = start.max(base[left].t0_ms);
        let hi = end.min(base[right - 1].t1_ms);
        let mut selected = Vec::new();
        for w in span {
            let mut word = w.clone();
            word.t0_ms = lo.max(w.t0_ms);
            word.t1_ms = hi.min(w.t1_ms);
            if word.t0_ms < word.t1_ms {
                selected.push(word);
            }
        }
        if selected.len() != span.len() {
            continue;
        }
        replace_terms(&base[b..left], &donor[d..begin], terms, out);
        out.english_ranges.push(EnglishRange {
            t0_ms: lo,
            t1_ms: hi,
            strong: count >= 8,
        });
        out.words.extend(selected);
        b = right;
        d = pos;
    }
    replace_terms(&base[b..], &donor[d..], terms, out);
}

fn joined(words: &[RawWord]) -> String {
    words
        .iter()
        .map(|w| w.w.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn digits(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
}

fn replace_terms(
    base: &[RawWord],
    donor: &[RawWord],
    terms: &HashMap<String, &str>,
    out: &mut CascadeResult,
) {
    if terms.is_empty() || donor.is_empty() {
        out.words.extend_from_slice(base);
        return;
    }
    let (mut b, mut d) = (0, 0);
    while b < base.len() {
        let word = &base[b];
        while d < donor.len() && donor[d].t0_ms.saturating_add(MATCH_MS) < word.t0_ms {
            d += 1;
        }
        let mut best = None;
        let mut best_score = (0.0_f32, std::cmp::Reverse(u64::MAX));
        for j in d..donor.len() {
            let distance = word.t0_ms.abs_diff(donor[j].t0_ms);
            if distance > MATCH_MS {
                break;
            }
            if !same_speaker(word, &donor[j]) {
                continue;
            }
            for n in 1..=2.min(donor.len() - j) {
                let candidate = &donor[j..j + n];
                if n == 2 && split(&candidate[0], &candidate[1]) {
                    continue;
                }
                let text = joined(candidate);
                let key = text
                    .trim_matches(|c: char| {
                        matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | '"' | '«' | '»')
                    })
                    .to_ascii_lowercase();
                let Some(&term) = terms.get(&key) else {
                    continue;
                };
                if !latin(&candidate[0])
                    || key
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|s| matches!(s, "cloud" | "claude"))
                {
                    continue;
                }
                for m in 1..=2.min(base.len() - b) {
                    let source = &base[b..b + m];
                    let end = source[m - 1].t1_ms;
                    if end.abs_diff(candidate[n - 1].t1_ms) > MATCH_MS {
                        continue;
                    }
                    // A following version is part of the evidence even if only
                    // the product name itself is in the vocabulary.
                    if let (Some(a), Some(b)) = (base.get(b + m), donor.get(j + n))
                        && !split(&source[m - 1], a)
                        && !split(&candidate[n - 1], b)
                        && a.w.starts_with(|c: char| c.is_ascii_digit())
                        && b.w.starts_with(|c: char| c.is_ascii_digit())
                        && digits(&a.w).ne(digits(&b.w))
                    {
                        continue;
                    }
                    let from = joined(source);
                    if !from.chars().any(|c| ('\u{0400}'..='\u{04ff}').contains(&c))
                        || digits(&from).ne(digits(term))
                    {
                        continue;
                    }
                    let similarity = phonetic_similarity(&from, term);
                    if similarity < 0.6
                        || (m == 2 && phonetic_similarity(&source[1].w, term) >= similarity)
                    {
                        continue;
                    }
                    let score = (
                        similarity,
                        std::cmp::Reverse(distance + end.abs_diff(candidate[n - 1].t1_ms)),
                    );
                    if score > best_score {
                        best_score = score;
                        best = Some((
                            m,
                            j + n,
                            TermReplacement {
                                t0_ms: word.t0_ms,
                                t1_ms: end,
                                from,
                                to: term.into(),
                                similarity,
                            },
                        ));
                    }
                }
            }
        }
        if let Some((m, next, replacement)) = best {
            out.words.push(RawWord {
                w: replacement.to.clone(),
                t1_ms: replacement.t1_ms,
                conf: None,
                ..word.clone()
            });
            out.replacements.push(replacement);
            d = next;
            b += m;
        } else {
            out.words.push(word.clone());
            b += 1;
        }
    }
}

fn phonetic(text: &str) -> Vec<char> {
    let mut text = text.to_lowercase();
    for (pair, sound) in [
        ("shch", "щ"),
        ("sh", "ш"),
        ("ch", "ч"),
        ("ph", "ф"),
        ("th", "т"),
        ("kh", "х"),
        ("zh", "ж"),
        ("ck", "к"),
        ("ou", "ау"),
        ("oo", "у"),
        ("ee", "и"),
        ("ya", "я"),
        ("yu", "ю"),
        ("yo", "ё"),
    ] {
        text = text.replace(pair, sound);
    }
    let mut sounds = Vec::new();
    for c in text.chars().filter(|c| c.is_alphanumeric()) {
        let c = match c {
            'a' => 'а',
            'b' => 'б',
            'c' | 'k' | 'q' => 'к',
            'd' => 'д',
            'e' | 'э' => 'е',
            'f' => 'ф',
            'g' => 'г',
            'h' => 'х',
            'i' | 'y' => 'и',
            'j' => 'ж',
            'l' => 'л',
            'm' => 'м',
            'n' => 'н',
            'o' => 'о',
            'p' => 'п',
            'r' => 'р',
            's' => 'с',
            't' => 'т',
            'u' => 'у',
            'v' | 'w' => 'в',
            'x' => {
                sounds.push('к');
                'с'
            }
            'z' => 'з',
            'ь' | 'ъ' => continue,
            c => c,
        };
        sounds.push(c);
    }
    sounds
}

fn phonetic_similarity(a: &str, b: &str) -> f32 {
    // Never run a quadratic comparison on unbounded user or ASR strings.
    if a.len() > 256 || b.len() > 256 {
        return 0.;
    }
    let (a, b) = (phonetic(a), phonetic(b));
    let len = a.len().max(b.len());
    if len == 0 {
        return 0.;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let prev = row[j + 1];
            row[j + 1] = (row[j].min(prev) + 1).min(diagonal + usize::from(x != y));
            diagonal = prev;
        }
    }
    1. - row[b.len()] as f32 / len as f32
}
