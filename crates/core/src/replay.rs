//! Rebuild the text projection without opening audio or invoking an ASR engine.
use std::{collections::HashMap, fs, io};

use serde::{Deserialize, Serialize};

use crate::{
    Channel, Library, Meeting, Result, Segment, Vocabulary, folders, normalize_russian_itn,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReplayStats {
    pub meetings_scanned: usize,
    pub meetings_updated: usize,
    pub segments_updated: usize,
    pub edited_segments_preserved: usize,
    pub reindexed: bool,
}

// Read only the v1 base hypotheses. Times are recording-relative, just like
// Segment times. wav_start_ms is wall-clock metadata, never a segment offset.
#[derive(Deserialize)]
struct RawDocument {
    version: u32,
    tracks: Vec<RawTrack>,
}

#[derive(Deserialize)]
struct RawTrack {
    channel: Channel,
    base_words: Vec<RawWord>,
}

#[derive(Deserialize)]
struct RawWord {
    w: String,
    t0_ms: u64,
    t1_ms: u64,
}

impl RawWord {
    fn midpoint(&self) -> u64 {
        self.t0_ms.midpoint(self.t1_ms)
    }
}

impl RawDocument {
    fn load(meeting: &Meeting) -> Result<Option<Self>> {
        let bytes = match fs::read(meeting.source_path("asr-raw.json")?) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut doc: Self = serde_json::from_slice(&bytes)?;
        if doc.version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Неподдерживаемая версия asr-raw.json: {}", doc.version),
            )
            .into());
        }
        for track in &mut doc.tracks {
            track.base_words.sort_by_key(RawWord::midpoint);
        }
        Ok(Some(doc))
    }

    fn base_text(&self, segment: &Segment) -> Option<String> {
        // Half-open intervals assign a word crossing a shared boundary once.
        let mut text = String::new();
        for track in self.tracks.iter().filter(|t| t.channel == segment.channel) {
            let start = track
                .base_words
                .partition_point(|w| w.midpoint() < segment.start_ms);
            for word in track.base_words[start..]
                .iter()
                .take_while(|w| w.midpoint() < segment.end_ms)
            {
                let token = word.w.trim();
                if token.is_empty() {
                    continue;
                }
                if !text.is_empty() && !token.starts_with(['.', ',', '!', '?', ':', ';', ')', '»'])
                {
                    text.push(' ');
                }
                text.push_str(token);
            }
        }
        (!text.is_empty()).then_some(text)
    }
}

// Without an immutable source, a chained rule must reach a fixed point before
// we save it. Bound the work and leave non-converging segments unchanged.
fn project_legacy(current: &str, project: impl Fn(&str) -> String) -> Option<String> {
    let mut text = project(current);
    for _ in 0..8 {
        if text == current {
            return None;
        }
        let next = project(&text);
        if next == text {
            return Some(text);
        }
        text = next;
    }
    None
}

/// Replay one meeting with an already resolved vocabulary. The caller owns
/// index synchronization so a batch can commit it once.
pub fn replay_meeting(
    meeting: &Meeting,
    vocab: &Vocabulary,
    apply_itn: bool,
) -> Result<ReplayStats> {
    let mut transcript = meeting.load_transcript()?;
    let raw = RawDocument::load(meeting)?;
    let mut stats = ReplayStats {
        meetings_scanned: 1,
        ..Default::default()
    };
    let project = |text: &str| {
        let corrected = vocab.correct(text);
        if apply_itn {
            normalize_russian_itn(&corrected)
        } else {
            corrected
        }
    };
    for segment in &mut transcript.value.segments {
        if segment.edited {
            stats.edited_segments_preserved += 1;
            continue;
        }
        let text = if let Some(base) = raw.as_ref().and_then(|doc| doc.base_text(segment)) {
            project(&base)
        } else if let Some(text) = project_legacy(&segment.text, project) {
            text
        } else {
            continue;
        };
        if text != segment.text {
            segment.text = text;
            stats.segments_updated += 1;
        }
    }
    if stats.segments_updated != 0 {
        meeting.save_transcript(&transcript.value, transcript.revision)?;
        stats.meetings_updated = 1;
    }
    Ok(stats)
}

/// Replay the selected virtual folder and descendants, resolving each meeting's
/// own vocabulary. Synchronize FTS once, including any saves before a later error.
pub fn replay_library(
    library: &Library,
    folder: Option<&str>,
    base_vocab_text: &str,
    presets: &[String],
    apply_itn: bool,
) -> Result<ReplayStats> {
    let mut stats = ReplayStats::default();
    let mut vocabularies = HashMap::new();
    let result = library
        .list_meetings_with_meta()?
        .into_iter()
        .filter(|(_, meta)| folders::matches_folder(meta, folder))
        .try_for_each(|(meeting, meta)| -> Result<()> {
            let vocab = match vocabularies.entry(meta.folder) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let vocab = Vocabulary::load_for_folder(
                        base_vocab_text,
                        library.root(),
                        entry.key().as_deref(),
                        presets,
                    )?;
                    entry.insert(vocab)
                }
            };
            let one = replay_meeting(&meeting, vocab, apply_itn)?;
            stats.meetings_scanned += one.meetings_scanned;
            stats.meetings_updated += one.meetings_updated;
            stats.segments_updated += one.segments_updated;
            stats.edited_segments_preserved += one.edited_segments_preserved;
            Ok(())
        });
    if stats.meetings_updated != 0 {
        library.reindex_incremental()?;
        stats.reindexed = true;
    }
    result?;
    Ok(stats)
}
