//! Raw hypotheses are recording-relative and immutable during replay.
//! All intervals are half-open. Only the rendered words are corrected.
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};

use anyhow::{Result, ensure};
pub use notetaker_asr_proto::DonorStatus;
use notetaker_asr_proto::english_signal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AsrRawDocument {
    pub version: u32,
    pub engine: String,
    /// Optional Unix epoch for alignment with external recordings.
    pub wav_start_ms: Option<u64>,
    pub tracks: Vec<RawTrackHypotheses>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawTrackHypotheses {
    pub channel: String,
    pub base_engine: String,
    pub donor_engine: Option<String>,
    pub donor_status: DonorStatus,
    pub base_words: Vec<RawWord>,
    pub donor_words: Vec<RawWord>,
    pub english_ranges: Vec<EnglishRange>,
    pub replacements: Vec<TermReplacement>,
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

const FILE: &str = "asr-raw.json";
const MAX_BYTES: u64 = 128 * 1024 * 1024;

fn validate(doc: &AsrRawDocument) -> Result<()> {
    ensure!(doc.version == 1, "unsupported ASR raw version");
    for track in &doc.tracks {
        for words in [&track.base_words, &track.donor_words] {
            ensure!(
                words.is_sorted_by_key(|w| w.t0_ms)
                    && words.iter().all(|w| w.t0_ms < w.t1_ms
                        && !w.w.trim().is_empty()
                        && w.conf.is_none_or(|c| c.is_finite())),
                "invalid raw word timeline"
            );
        }
    }
    Ok(())
}

/// Publish one complete final pass, without exposing a partially written file.
pub fn write_asr_raw(meeting_dir: &Path, doc: &AsrRawDocument) -> Result<()> {
    validate(doc)?;
    let mut tmp = tempfile::NamedTempFile::new_in(meeting_dir)?;
    {
        let mut writer = BufWriter::new(&mut tmp);
        serde_json::to_writer(&mut writer, doc)?;
        writer.flush()?;
    }
    ensure!(
        tmp.as_file().metadata()?.len() <= MAX_BYTES,
        "ASR raw file too large"
    );
    tmp.as_file().sync_all()?;
    tmp.persist(meeting_dir.join(FILE)).map_err(|e| e.error)?;
    Ok(())
}

pub fn read_asr_raw(meeting_dir: &Path) -> Result<Option<AsrRawDocument>> {
    let path = meeting_dir.join(FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    ensure!(
        meta.is_file() && meta.len() <= MAX_BYTES,
        "invalid ASR raw file"
    );
    let mut reader = BufReader::new(File::open(path)?.take(MAX_BYTES + 1));
    let doc = serde_json::from_reader(&mut reader)?;
    ensure!(reader.get_ref().limit() > 0, "ASR raw file too large");
    validate(&doc)?;
    Ok(Some(doc))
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
        let mid = |w: &RawWord| w.t0_ms.midpoint(w.t1_ms);
        let left = b + base[b..].partition_point(|w| mid(w) < start);
        let right = left + base[left..].partition_point(|w| mid(w) < end);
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

fn raw_words(
    words: Vec<notetaker_asr_proto::Word>,
    turns: &[&notetaker_asr_proto::SpeakerTurn],
) -> Vec<RawWord> {
    words
        .into_iter()
        .map(|w| {
            let index = turns.partition_point(|t| t.start_ms <= w.t0_ms);
            let speaker = turns[..index]
                .last()
                .filter(|t| w.t0_ms < t.end_ms)
                .map(|t| t.speaker.clone());
            RawWord {
                w: w.w,
                t0_ms: w.t0_ms,
                t1_ms: w.t1_ms,
                conf: w.conf,
                speaker,
            }
        })
        .collect()
}

/// Diarization is available only after the initial transcript is durable.
/// Revisit just the unedited final segments that still match this pass.
pub(crate) fn finish(
    meeting: &notetaker_core::Meeting,
    config: Option<crate::AsrConfig>,
    tracks: Vec<(
        notetaker_capture::Channel,
        Vec<notetaker_asr_proto::Segment>,
    )>,
    turns: &[notetaker_asr_proto::SpeakerTurn],
) -> Result<()> {
    let engine = config.as_ref().map_or("unknown", |c| &c.model).to_owned();
    let vocabulary = config.map(|c| c.vocabulary).unwrap_or_default();
    let terms = vocabulary.terms();
    let mut doc = AsrRawDocument {
        version: 1,
        engine,
        wav_start_ms: meeting
            .read_meta()?
            .started_at
            .timestamp_millis()
            .try_into()
            .ok(),
        tracks: Vec::new(),
    };
    let mut ordered: Vec<_> = turns.iter().collect();
    ordered.sort_by_key(|t| t.start_ms);
    let mut updates = HashMap::new();
    for (channel, segments) in tracks {
        let system = channel == notetaker_capture::Channel::System;
        let turns = if system { ordered.as_slice() } else { &[] };
        let cascade = segments.iter().any(|s| s.cascade.is_some());
        let mut track = RawTrackHypotheses {
            channel: if system { "system" } else { "mic" }.into(),
            base_engine: if cascade {
                "gigaam-v3".into()
            } else {
                doc.engine.clone()
            },
            donor_engine: cascade.then(|| "parakeet-v3".into()),
            donor_status: DonorStatus::Skipped,
            base_words: vec![],
            donor_words: vec![],
            english_ranges: vec![],
            replacements: vec![],
        };
        for segment in segments {
            let base = raw_words(segment.words, turns);
            let donor = raw_words(segment.donor_words, turns);
            if track.donor_status != DonorStatus::Failed
                && let Some(status) = segment.cascade
            {
                track.donor_status = status;
            }
            if segment.cascade == Some(DonorStatus::Ok) && !base.is_empty() && !donor.is_empty() {
                // Keep the raw clocks intact. Only the rendered timeline may
                // be shortened at the end of a diarized turn.
                let mut bounded = base.clone();
                for w in &mut bounded {
                    let i = turns.partition_point(|t| t.start_ms <= w.t0_ms);
                    if let Some(turn) = turns[..i].last().filter(|t| w.t0_ms < t.end_ms) {
                        w.t1_ms = w.t1_ms.min(turn.end_ms);
                    }
                    if let Some(next) = turns.get(i) {
                        w.t1_ms = w.t1_ms.min(next.start_ms);
                    }
                }
                let merged = merge_cascade(&bounded, &donor, &terms);
                let en = merged.words.iter().all(|w| {
                    merged
                        .english_ranges
                        .iter()
                        .any(|r| r.t0_ms <= w.t0_ms && w.t1_ms <= r.t1_ms)
                });
                let lang = if en { "en" } else { "ru" };
                let text = vocabulary.correct(&joined(&merged.words));
                if text != segment.text || segment.lang.as_deref() != Some(lang) {
                    updates.insert(
                        (system, segment.start_ms, segment.end_ms),
                        (segment.text, text, lang),
                    );
                }
                track.english_ranges.extend(merged.english_ranges);
                track.replacements.extend(merged.replacements);
            }
            track.base_words.extend(base);
            track.donor_words.extend(donor);
        }
        doc.tracks.push(track);
    }
    write_asr_raw(meeting.path(), &doc)?;
    if !updates.is_empty() {
        meeting.update_transcript(|transcript| {
            for s in &mut transcript.segments {
                let key = (
                    s.channel == notetaker_core::Channel::System,
                    s.start_ms,
                    s.end_ms,
                );
                if !s.edited
                    && s.source == notetaker_core::Source::Final
                    && let Some((before, text, lang)) = updates.get(&key)
                    && s.text == *before
                {
                    s.text.clone_from(text);
                    s.lang = Some((*lang).into());
                }
            }
        })?;
    }
    Ok(())
}
