//! Conversation metrics derived from the same turns as the speaker timeline.
use std::collections::BTreeMap;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Meeting, MeetingMeta, Result, Transcript, format_timestamp};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MeetingAnalytics {
    pub meeting_id: Uuid,
    pub total_duration_ms: u64,
    /// Union of speech intervals, including simultaneous speech only once.
    pub speech_duration_ms: u64,
    pub silence_ratio: f32,
    pub total_words: usize,
    pub total_turns: usize,
    pub question_count: usize,
    /// Starts of distinct speaker intervals while another speaker is active.
    pub overlap_count: usize,
    pub speakers: Vec<SpeakerAnalytics>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SpeakerAnalytics {
    pub speaker_id: String,
    pub display_name: String,
    pub talk_time_ms: u64,
    /// Share of summed per-speaker talk time, as in SpeakerTimeline.
    pub talk_share_pct: f32,
    pub turns: usize,
    pub word_count: usize,
    pub words_per_minute: f32,
    pub avg_turn_ms: u64,
    pub longest_monologue_ms: u64,
    pub question_count: usize,
}

pub fn analyze_meeting(meeting: &Meeting) -> Result<MeetingAnalytics> {
    Ok(MeetingAnalytics::from_transcript(
        &meeting.read_meta()?,
        &meeting.read_transcript()?,
    ))
}

pub(crate) fn duration_ms(meta: &MeetingMeta, timeline_ms: u64) -> u64 {
    meta.ended_at
        .and_then(|end| u64::try_from((end - meta.started_at).num_milliseconds()).ok())
        .unwrap_or_default()
        .max(timeline_ms)
}

impl MeetingAnalytics {
    pub fn from_transcript(meta: &MeetingMeta, transcript: &Transcript) -> Self {
        let timeline = transcript.speaker_timeline();
        let total_duration_ms = duration_ms(meta, timeline.duration_ms);
        let mut speech_duration_ms = 0;
        let mut covered_until = 0;
        let mut overlap_count = 0;
        let mut active = BTreeMap::new();
        let mut counts = BTreeMap::<&str, (usize, usize)>::new();
        for segment in &timeline.segments {
            let id = segment.speaker.as_str();
            let (words, questions) = counts.entry(id).or_default();
            *words += segment
                .text
                .split_whitespace()
                .filter(|word| word.chars().any(char::is_alphanumeric))
                .count();
            *questions += segment.text.matches('?').count();
            let (start, end) = (segment.start_ms, segment.end_ms);
            if end <= start {
                continue;
            }
            speech_duration_ms += end.saturating_sub(covered_until.max(start));
            covered_until = covered_until.max(end);
            active.retain(|_, until| *until > start);
            if !active.is_empty() && !active.contains_key(id) {
                overlap_count += 1;
            }
            let until = active.entry(id).or_insert(end);
            *until = (*until).max(end);
        }

        let mut speakers = Vec::with_capacity(timeline.speakers.len());
        for stat in timeline.speakers {
            let (word_count, question_count) = counts[stat.id.as_str()];
            speakers.push(SpeakerAnalytics {
                speaker_id: stat.id,
                display_name: stat.name,
                talk_time_ms: stat.total_ms,
                talk_share_pct: stat.share_percent as f32,
                turns: stat.turns,
                word_count,
                words_per_minute: if stat.total_ms == 0 {
                    0.0
                } else {
                    word_count as f32 * 60_000.0 / stat.total_ms as f32
                },
                avg_turn_ms: stat.total_ms / stat.turns as u64,
                longest_monologue_ms: stat.longest_monologue_ms,
                question_count,
            });
        }
        // Stable sort keeps the timeline's speaker ID order on ties.
        speakers.sort_by_key(|s| std::cmp::Reverse(s.talk_time_ms));
        Self {
            meeting_id: meta.id,
            total_duration_ms,
            speech_duration_ms,
            silence_ratio: (total_duration_ms - speech_duration_ms) as f32
                / total_duration_ms.max(1) as f32,
            total_words: speakers.iter().map(|s| s.word_count).sum(),
            total_turns: speakers.iter().map(|s| s.turns).sum(),
            question_count: speakers.iter().map(|s| s.question_count).sum(),
            overlap_count,
            speakers,
        }
    }

    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_markdown(&self) -> String {
        let time = |ms| format_timestamp(ms, '.');
        let mut out = format!(
            "## Статистика встречи\n\nДлительность {} · Речь {} · Тишина {:.1}%\n\nСлов {} · Реплик {} · Вопросов {} · Наложений {}\n\n\
             | Спикер | Время речи | Доля | Реплики | Слова | Слов/мин | Средняя реплика | Макс. монолог | Вопросы |\n\
             |---|---:|---:|---:|---:|---:|---:|---:|---:|\n",
            time(self.total_duration_ms),
            time(self.speech_duration_ms),
            self.silence_ratio * 100.0,
            self.total_words,
            self.total_turns,
            self.question_count,
            self.overlap_count,
        );
        for s in &self.speakers {
            let name = s
                .display_name
                .replace(['\r', '\n'], " ")
                .replace('|', "\\|");
            writeln!(
                out,
                "| {name} | {} | {:.1}% | {} | {} | {:.1} | {} | {} | {} |",
                time(s.talk_time_ms),
                s.talk_share_pct,
                s.turns,
                s.word_count,
                s.words_per_minute,
                time(s.avg_turn_ms),
                time(s.longest_monologue_ms),
                s.question_count
            )
            .unwrap();
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Channel, Segment, Source, SpeakerId};
    use chrono::{Duration, Utc};

    pub(crate) fn segment(id: &str, start_ms: u64, end_ms: u64, text: &str) -> Segment {
        Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId(id.into()),
            channel: Channel::System,
            start_ms,
            end_ms,
            text: text.into(),
            source: Source::Final,
            edited: false,
            lang: None,
        }
    }

    #[test]
    fn overlapping_chunks_gaps_and_trailing_silence() {
        let mut meta = MeetingMeta::new("Test", Utc::now());
        meta.ended_at = Some(meta.started_at + Duration::seconds(10));
        let mut t = Transcript::default();
        t.rename_speaker("a", "Аня | QA");
        t.segments = vec![
            segment("a", 7000, 8000, "Да."),
            segment("b", 3000, 4000, "И тесты?"),
            segment("a", 2000, 5000, "проект?"),
            segment("a", 1000, 3500, "Готов ли"),
        ];
        let a = MeetingAnalytics::from_transcript(&meta, &t);
        assert_eq!(
            (a.speech_duration_ms, a.silence_ratio, a.overlap_count),
            (5000, 0.5, 1)
        );
        assert_eq!((a.total_turns, a.total_words, a.question_count), (3, 6, 2));
        let s = &a.speakers[0];
        assert_eq!(
            (s.talk_time_ms, s.avg_turn_ms, s.longest_monologue_ms),
            (5000, 2500, 4000)
        );
        assert_eq!((s.words_per_minute, s.question_count), (48.0, 1));
        assert!((a.speakers.iter().map(|s| s.talk_share_pct).sum::<f32>() - 100.).abs() < 0.001);
        assert!(a.to_markdown().contains("Аня \\| QA"));
        assert_eq!(
            serde_json::from_str::<MeetingAnalytics>(&a.to_json().unwrap()).unwrap(),
            a
        );
    }

    #[test]
    fn empty_and_untimed_transcripts_are_finite() {
        let meta = MeetingMeta::new("Test", Utc::now());
        let mut t = Transcript::default();
        let empty = MeetingAnalytics::from_transcript(&meta, &t);
        assert!(empty.speakers.is_empty());
        assert_eq!(empty.silence_ratio, 0.);
        t.segments.push(segment("a", 0, 0, "Что?"));
        let a = MeetingAnalytics::from_transcript(&meta, &t);
        assert_eq!(a.speakers[0].words_per_minute, 0.);
        assert_eq!(a.speakers[0].talk_share_pct, 0.);
        assert_eq!(a.total_words, 1);
        t.segments.push(segment("a", 0, 1000, "Да"));
        let a = MeetingAnalytics::from_transcript(&meta, &t);
        assert_eq!(a.speakers[0].talk_share_pct, 100.);
        assert_eq!(a.silence_ratio, 0.);
    }
}
