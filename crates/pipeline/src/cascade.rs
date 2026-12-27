//! Raw hypotheses are recording-relative and immutable during replay.
//! All intervals are half-open. Only the rendered words are corrected.
use std::{
    collections::HashMap,
    io::{BufWriter, Write},
    path::Path,
};

use anyhow::{Result, ensure};
pub use notetaker_asr_proto::DonorStatus;
pub use notetaker_core::cascade::{
    CascadeResult, EnglishRange, RawWord, TermReplacement, merge_cascade,
};
use notetaker_core::cascade::{MAX_RAW_BYTES, RAW_FILE, read_raw};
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

fn validate(doc: &AsrRawDocument) -> Result<()> {
    ensure!(doc.version == 1, "unsupported ASR raw version");
    for track in &doc.tracks {
        for words in [&track.base_words, &track.donor_words] {
            ensure!(
                words.is_sorted_by_key(|w| w.t0_ms) && words.iter().all(RawWord::is_valid),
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
        tmp.as_file().metadata()?.len() <= MAX_RAW_BYTES,
        "ASR raw file too large"
    );
    tmp.as_file().sync_all()?;
    tmp.persist(meeting_dir.join(RAW_FILE))
        .map_err(|e| e.error)?;
    Ok(())
}

pub fn read_asr_raw(meeting_dir: &Path) -> Result<Option<AsrRawDocument>> {
    let doc = read_raw(meeting_dir)?;
    if let Some(doc) = &doc {
        validate(doc)?;
    }
    Ok(doc)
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
    let terms: Vec<_> = vocabulary.bare_latin_whitelist().into_iter().collect();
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
    // Recovery may have audio for only one channel. Keep the other channel's
    // hypotheses, but never retain obsolete words for a replaced channel.
    let previous = read_asr_raw(meeting.path())?;
    let had_raw = previous.is_some();
    if let Some(previous) = previous {
        doc.tracks = previous.tracks;
    }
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
                let text = vocabulary.correct(&merged.text());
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
        doc.tracks.retain(|old| old.channel != track.channel);
        if !track.base_words.is_empty() || !track.donor_words.is_empty() {
            doc.tracks.push(track);
        }
    }
    if doc.tracks.is_empty() {
        if had_raw {
            std::fs::remove_file(meeting.path().join(RAW_FILE))?;
        }
    } else {
        write_asr_raw(meeting.path(), &doc)?;
    }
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
