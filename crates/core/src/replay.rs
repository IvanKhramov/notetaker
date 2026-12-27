//! Rebuild the text projection without opening audio or invoking an ASR engine.
use std::{borrow::Cow, collections::HashMap, io};

use serde::{Deserialize, Serialize};

use crate::cascade::{RawWord, merge_cascade, read_raw};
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

// Ignore previous replacements. Word and segment times are recording-relative,
// so wav_start_ms (wall-clock metadata) is never a segment offset.
#[derive(Deserialize)]
struct RawDocument {
    version: u32,
    tracks: Vec<RawTrack>,
}

#[derive(Deserialize)]
struct RawTrack {
    channel: Channel,
    base_words: Vec<RawWord>,
    #[serde(default)]
    donor_words: Vec<RawWord>,
}

impl RawDocument {
    fn load(meeting: &Meeting) -> Result<Option<Self>> {
        let Some(mut doc) = read_raw::<Self>(meeting.path())? else {
            return Ok(None);
        };
        if doc.version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Неподдерживаемая версия asr-raw.json: {}", doc.version),
            )
            .into());
        }
        for track in &mut doc.tracks {
            for words in [&mut track.base_words, &mut track.donor_words] {
                if !words.iter().all(RawWord::is_valid) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid raw word timeline",
                    )
                    .into());
                }
                words.sort_by_key(RawWord::midpoint);
            }
        }
        Ok(Some(doc))
    }

    fn segment_text(&self, segment: &Segment, terms: &[String]) -> Option<String> {
        // Keep both hypotheses inside the same half-open interval. A donor
        // from an adjacent (possibly edited) segment must never be reused.
        fn window<'a>(words: &'a [RawWord], segment: &Segment) -> Cow<'a, [RawWord]> {
            let start = words.partition_point(|w| w.midpoint() < segment.start_ms);
            let end = words.partition_point(|w| w.midpoint() < segment.end_ms);
            let mut slice = Cow::Borrowed(&words[start..end.max(start)]);
            if !slice.is_sorted_by_key(|w| w.t0_ms) {
                slice.to_mut().sort_by_key(|w| w.t0_ms);
            }
            slice
        }

        let mut text = String::new();
        for track in self.tracks.iter().filter(|t| t.channel == segment.channel) {
            let mut words = window(&track.base_words, segment);
            let donor = window(&track.donor_words, segment);
            if !donor.is_empty() {
                words = Cow::Owned(merge_cascade(&words, &donor, terms).words);
            }
            for word in words.iter() {
                word.append_to(&mut text);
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
    meeting.validate_source_paths()?;
    let raw = RawDocument::load(meeting)?;
    let terms: Vec<_> = vocab.bare_latin_whitelist().into_iter().collect();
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
    // Storage may retry after a revision conflict. Only report the final attempt.
    meeting.update_transcript(|transcript| {
        stats.edited_segments_preserved = 0;
        stats.segments_updated = 0;
        for segment in &mut transcript.segments {
            if segment.edited {
                stats.edited_segments_preserved += 1;
                continue;
            }
            let text = if let Some(base) = raw
                .as_ref()
                .and_then(|doc| doc.segment_text(segment, &terms))
            {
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
    })?;
    stats.meetings_updated = usize::from(stats.segments_updated != 0);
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
