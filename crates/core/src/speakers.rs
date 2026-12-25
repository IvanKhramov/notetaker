use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, Result, Transcript};

#[derive(Clone, Debug)]
pub struct MergeUndo {
    before: Transcript,
    after: Transcript,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpeakerStats {
    pub id: String,
    pub name: String,
    pub total_ms: u64,
    /// Share of summed speaker time, including overlaps for each speaker.
    pub share_percent: f64,
    pub segment_count: usize,
    pub turns: usize,
    pub longest_monologue_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineSegment {
    pub id: Uuid,
    pub speaker: String,
    pub name: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpeakerTimeline {
    pub duration_ms: u64,
    pub speakers: Vec<SpeakerStats>,
    pub segments: Vec<TimelineSegment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<crate::Bookmark>,
}

impl Transcript {
    pub fn speaker_ids(&self) -> BTreeSet<String> {
        self.segments.iter().map(|s| s.speaker.0.clone()).collect()
    }

    pub fn new_speaker_id(&self) -> String {
        let ids = self.speaker_ids();
        (1..)
            .map(|n| format!("s{n}"))
            .find(|id| {
                !ids.contains(id)
                    && self.speaker_identity(id).is_none()
                    && !self.voice_rejected.contains(id)
                    && !self.speaker_suggestions.contains_key(id)
                    && !self.speaker_voice_ids.contains_key(id)
                    && self.self_speaker.as_ref() != Some(id)
            })
            .expect("finite speaker set")
    }

    /// Only an actual merge returns an undo token. The caller controls its lifetime.
    pub fn rename_or_merge_speaker(&mut self, id: &str, name: &str) -> Result<Option<MergeUndo>> {
        let ids = self.speaker_ids();
        if !ids.contains(id) {
            return Err(Error::SpeakerEdit("Неизвестный спикер встречи".into()));
        }
        let key = name.trim().to_lowercase();
        if !key.is_empty()
            && let Some(target) = ids.iter().find(|other| {
                other.as_str() != id && self.speaker_name(other).trim().to_lowercase() == key
            })
        {
            // An explicit source name would otherwise override a recognized target.
            if self.speaker_names.contains_key(target) {
                return self.merge_speakers(id, target).map(Some);
            }
            let original = self.clone();
            let display = self.speaker_name(target).trim().to_owned();
            self.rename_speaker(target, &display);
            let mut undo = self.merge_speakers(id, target)?;
            undo.before = original;
            return Ok(Some(undo));
        }
        self.rename_speaker(id, name);
        Ok(None)
    }

    pub fn merge_speakers(&mut self, from: &str, into: &str) -> Result<MergeUndo> {
        let ids = self.speaker_ids();
        if from == into || !ids.contains(from) || !ids.contains(into) {
            return Err(Error::SpeakerEdit(
                "Укажите двух разных спикеров встречи".into(),
            ));
        }
        let before = self.clone();
        for segment in &mut self.segments {
            if segment.speaker.0 == from {
                segment.speaker.0 = into.into();
                segment.edited = true;
            }
        }
        let selected = if self.speaker_names.contains_key(into) {
            self.speaker_identity(into)
        } else if self.speaker_names.contains_key(from) {
            self.speaker_identity(from)
        } else {
            self.speaker_identity(into)
                .or_else(|| self.speaker_identity(from))
        }
        .map(|identity| {
            (
                identity.name.to_owned(),
                identity.voice_id.map(str::to_owned),
            )
        });
        if let Some(source) = self.ktalk_sources.remove(from) {
            self.ktalk_sources.entry(into.into()).or_insert(source);
        }
        let confirmed_from = self.speaker_names.remove(from).is_some();
        self.voice_recognitions.remove(from);
        self.voice_recognitions.remove(into);
        if let Some((name, voice)) = selected {
            self.rename_speaker(into, &name);
            self.speaker_voice_ids.remove(into);
            if let Some(voice) = voice {
                self.speaker_voice_ids.insert(into.into(), voice);
            }
        } else if self.voice_rejected.contains(from) || self.voice_rejected.contains(into) {
            self.voice_rejected.insert(into.into());
        }
        self.speaker_suggestions.remove(from);
        if self.speaker_names.contains_key(into) {
            self.speaker_suggestions.remove(into);
        }
        if let Some(id) = self.speaker_voice_ids.remove(from)
            && confirmed_from
        {
            self.speaker_voice_ids.entry(into.into()).or_insert(id);
        }
        if self.self_speaker.as_deref() == Some(from) || from == "me" {
            self.self_speaker = Some(into.into());
        }
        Ok(MergeUndo {
            before,
            after: self.clone(),
        })
    }

    /// Preserve text corrections made after the merge; reject intervening speaker edits.
    pub fn undo_merge(&mut self, undo: &MergeUndo) -> Result<()> {
        if self.voice_recognitions != undo.after.voice_recognitions
            || self.voice_rejected != undo.after.voice_rejected
            || self.speaker_names != undo.after.speaker_names
            || self.speaker_suggestions != undo.after.speaker_suggestions
            || self.speaker_voice_ids != undo.after.speaker_voice_ids
            || self.ktalk_sources != undo.after.ktalk_sources
            || self.self_speaker != undo.after.self_speaker
            || self.segments.len() != undo.after.segments.len()
            || self
                .segments
                .iter()
                .zip(&undo.after.segments)
                .any(|(a, b)| a.id != b.id || a.speaker != b.speaker)
        {
            return Err(Error::SpeakerEdit(
                "После объединения изменились спикеры".into(),
            ));
        }
        for (segment, original) in self.segments.iter_mut().zip(&undo.before.segments) {
            segment.speaker.clone_from(&original.speaker);
            segment.edited = original.edited || segment.text != original.text;
        }
        self.speaker_names.clone_from(&undo.before.speaker_names);
        self.speaker_suggestions
            .clone_from(&undo.before.speaker_suggestions);
        self.speaker_voice_ids
            .clone_from(&undo.before.speaker_voice_ids);
        self.ktalk_sources.clone_from(&undo.before.ktalk_sources);
        self.self_speaker.clone_from(&undo.before.self_speaker);
        self.voice_recognitions
            .clone_from(&undo.before.voice_recognitions);
        self.voice_rejected.clone_from(&undo.before.voice_rejected);
        Ok(())
    }

    /// IDs, rather than positions, keep a selection stable across rendering and saves.
    pub fn reassign_segments(&mut self, ids: &[Uuid], speaker: &str) -> Result<()> {
        if speaker.trim().is_empty()
            || ids.is_empty()
            || ids
                .iter()
                .any(|id| !self.segments.iter().any(|s| s.id == *id))
        {
            return Err(Error::SpeakerEdit(
                "Некорректный выбор реплик или спикер".into(),
            ));
        }
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        for segment in &mut self.segments {
            if selected.contains(&segment.id) && segment.speaker.0 != speaker {
                segment.speaker.0 = speaker.into();
                segment.edited = true;
            }
        }
        Ok(())
    }

    pub fn speaker_timeline(&self) -> SpeakerTimeline {
        let mut segments: Vec<_> = self.segments.iter().collect();
        segments.sort_by_key(|s| (s.start_ms, s.end_ms, s.id));
        let mut stats = BTreeMap::<String, SpeakerStats>::new();
        let mut runs = BTreeMap::<String, (u64, u64)>::new();
        let mut previous: Option<&str> = None;
        for segment in &segments {
            let id = &segment.speaker.0;
            let stat = stats.entry(id.clone()).or_insert_with(|| SpeakerStats {
                id: id.clone(),
                name: self.speaker_name(id).into(),
                total_ms: 0,
                share_percent: 0.0,
                segment_count: 0,
                turns: 0,
                longest_monologue_ms: 0,
            });
            stat.segment_count += 1;
            // Union within a speaker avoids double-counting duplicate/overlapping chunks.
            let run = runs
                .entry(id.clone())
                .or_insert((segment.start_ms, segment.start_ms));
            stat.total_ms = stat
                .total_ms
                .saturating_add(segment.end_ms.saturating_sub(segment.start_ms.max(run.1)));
            let contiguous =
                previous == Some(id.as_str()) && segment.start_ms <= run.1.saturating_add(1000);
            if !contiguous {
                stat.turns += 1;
                run.0 = segment.start_ms;
            }
            run.1 = run.1.max(segment.end_ms);
            stat.longest_monologue_ms = stat.longest_monologue_ms.max(run.1.saturating_sub(run.0));
            previous = Some(id);
        }
        let total: u64 = stats.values().map(|s| s.total_ms).sum();
        for stat in stats.values_mut() {
            if total > 0 {
                stat.share_percent = stat.total_ms as f64 * 100.0 / total as f64;
            }
        }
        SpeakerTimeline {
            bookmarks: self.bookmarks.clone(),
            duration_ms: segments
                .iter()
                .map(|s| s.end_ms)
                .chain(self.bookmarks.iter().map(|b| b.at_ms))
                .max()
                .unwrap_or(0),
            speakers: stats.into_values().collect(),
            segments: segments
                .into_iter()
                .map(|s| TimelineSegment {
                    id: s.id,
                    speaker: s.speaker.0.clone(),
                    name: self.speaker_name(&s.speaker.0).into(),
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    text: s.text.clone(),
                })
                .collect(),
        }
    }
}
