//! Navigation is a projection of the v1 files. No cache or model is required.
use std::collections::{BTreeMap, BTreeSet};

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag};
use serde::{Deserialize, Serialize};

use crate::{Meeting, MeetingMeta, Result, Transcript, analytics::duration_ms};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    /// One-based, in playback order.
    pub index: usize,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub summary: String,
    pub speakers: Vec<String>,
}

pub fn derive_chapters(meeting: &Meeting) -> Result<Vec<Chapter>> {
    Ok(chapters_from_transcript(
        &meeting.read_meta()?,
        &meeting.read_transcript()?,
        &meeting.read_enhanced()?,
    ))
}

fn timestamp(token: &str) -> Option<u64> {
    let token = token.trim_matches(['[', ']', '(', ')']);
    let parts: Vec<_> = token.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut seconds = parts[0].parse::<u64>().ok()?;
    for part in &parts[1..] {
        let value = part.parse::<u64>().ok()?;
        if part.len() != 2 || value >= 60 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
    }
    seconds.checked_mul(1000)
}

fn terms(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(str::to_lowercase)
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut chars = text.trim().chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result.replace(['\r', '\n'], " ")
}

fn heading_starts(
    segments: &[&crate::Segment],
    enhanced: &str,
    duration: u64,
) -> BTreeMap<u64, String> {
    let mut starts = BTreeMap::<u64, String>::new();

    // Markdown parsing keeps examples in fenced code out of the chapter list.
    let headings = Parser::new(enhanced)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            if let Event::Start(Tag::Heading {
                level: HeadingLevel::H2,
                ..
            }) = event
            {
                enhanced[range].trim().strip_prefix("## ").map(str::trim)
            } else {
                None
            }
        });
    let mut by_term = BTreeMap::<String, Vec<&str>>::new();
    for heading in headings {
        let at = heading.split_whitespace().find_map(timestamp);
        if let Some(at) = at.filter(|&at| at < duration) {
            starts.entry(at).or_insert_with(|| excerpt(heading, 100));
        } else if at.is_none() {
            for term in terms(heading).collect::<BTreeSet<_>>() {
                by_term.entry(term).or_default().push(heading);
            }
        }
    }
    // Prefer the earliest segment matching the most distinct words in a title.
    let mut best = BTreeMap::new();
    if !by_term.is_empty() {
        for s in segments {
            let mut scores = BTreeMap::new();
            for term in terms(&s.text).collect::<BTreeSet<_>>() {
                if let Some(titles) = by_term.get(&term) {
                    for &title in titles {
                        *scores.entry(title).or_insert(0usize) += 1;
                    }
                }
            }
            for (title, score) in scores {
                let candidate = (std::cmp::Reverse(score), s.start_ms);
                let winner = best.entry(title).or_insert(candidate);
                *winner = (*winner).min(candidate);
            }
        }
    }
    for (title, (_, at)) in best {
        starts.entry(at).or_insert_with(|| excerpt(title, 100));
    }
    starts
}

/// Use an already loaded transcript so MCP can resolve self names once and
/// compute both metrics and chapter boundaries from the very same segments.
pub fn chapters_from_transcript(
    meta: &MeetingMeta,
    transcript: &Transcript,
    enhanced: &str,
) -> Vec<Chapter> {
    let mut segments: Vec<_> = transcript.segments.iter().collect();
    segments.sort_by_key(|s| (s.start_ms, s.end_ms, s.id));
    let timeline_ms = segments
        .iter()
        .map(|s| s.end_ms.max(s.start_ms))
        .chain(transcript.bookmarks.iter().map(|b| b.at_ms))
        .max()
        .unwrap_or_default();
    let duration = duration_ms(meta, timeline_ms);
    let mut starts = heading_starts(&segments, enhanced, duration);
    for bookmark in &transcript.bookmarks {
        let label = bookmark.label.as_deref().unwrap_or_default().trim();
        if label.is_empty() {
            starts
                .entry(bookmark.at_ms)
                .or_insert_with(|| "Закладка".into());
        } else {
            starts.insert(bookmark.at_ms, excerpt(label, 100));
        }
    }
    if duration == 0 && segments.is_empty() && starts.is_empty() {
        return Vec::new();
    }
    starts.entry(0).or_default();
    // Split long unmarked stretches. Bound expansion for corrupt timestamps.
    let window = 600_000.max(duration.div_ceil(1000));
    let mut last = 0;
    for end in starts.keys().copied().chain([duration]).collect::<Vec<_>>() {
        while end - last > window {
            last += window;
            starts.insert(last, String::new());
        }
        last = end;
    }

    let mut chapters = Vec::with_capacity(starts.len());
    let mut iter = starts.into_iter().peekable();
    let mut remaining = segments.as_slice();
    while let Some((start_ms, title)) = iter.next() {
        let end_ms = iter.peek().map_or(duration, |(at, _)| *at);
        let mut speakers = BTreeSet::new();
        let mut summary = String::new();
        while remaining
            .first()
            .is_some_and(|s| s.end_ms <= start_ms && s.start_ms < start_ms)
        {
            remaining = &remaining[1..];
        }
        for s in remaining {
            if s.start_ms >= end_ms && iter.peek().is_some() {
                break;
            }
            if s.end_ms <= start_ms && s.start_ms < start_ms {
                continue;
            }
            speakers.insert(transcript.speaker_name(&s.speaker.0).to_owned());
            if summary.chars().count() < 240 && !s.text.trim().is_empty() {
                if !summary.is_empty() {
                    summary.push(' ');
                }
                summary.push_str(&excerpt(&s.text, 240));
            }
        }
        let title = if !title.is_empty() {
            title
        } else if !summary.is_empty() {
            excerpt(&summary, 64)
        } else {
            excerpt(&meta.title, 64)
        };
        chapters.push(Chapter {
            index: chapters.len() + 1,
            title,
            start_ms,
            end_ms,
            summary: excerpt(&summary, 240),
            speakers: speakers.into_iter().collect(),
        });
    }
    chapters
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bookmark, Library, analytics::tests::segment};
    use chrono::{Duration, Utc};
    use uuid::Uuid;

    #[test]
    fn headings_bookmarks_and_spanning_speakers_are_read_only() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meta = MeetingMeta::new("Встреча", Utc::now());
        let meeting = library.create_meeting(meta.clone()).unwrap();
        let mut t = Transcript::default();
        t.rename_speaker("a", "Аня");
        t.segments = vec![
            segment("b", 50_000, 70_000, "Обсудим бюджет проекта."),
            segment("a", 0, 55_000, "Привет!"),
            segment("a", 70_000, 90_000, "Планы"),
        ];
        t.bookmarks.push(Bookmark {
            id: Uuid::now_v7(),
            at_ms: 70_000,
            label: Some("Релиз".into()),
        });
        meeting.write_transcript(&t).unwrap();
        meeting
            .write_enhanced(
                "## Бюджет проекта\n## [01:00] Сроки\n## Планы\n```\n## 00:10 Пример\n```",
            )
            .unwrap();
        let chapters = derive_chapters(&meeting).unwrap();
        assert_eq!(chapters.len(), 4);
        assert_eq!(chapters[1].title, "Бюджет проекта");
        assert_eq!(chapters[1].speakers, ["b", "Аня"]);
        assert_eq!(chapters[1].end_ms, 60_000);
        assert_eq!(chapters[2].speakers, ["b"]);
        assert_eq!(chapters[3].title, "Релиз");
        assert_eq!(chapters[3].end_ms, 90_000);
        assert_eq!(meeting.read_meta().unwrap(), meta);
        assert_eq!(meeting.read_transcript().unwrap(), t);
    }

    #[test]
    fn cyrillic_summary_uses_the_full_character_limit_across_segments() {
        let meta = MeetingMeta::new("Встреча", Utc::now());
        let transcript = Transcript {
            segments: vec![
                segment("a", 0, 1000, &"я".repeat(120)),
                segment("b", 1000, 2000, &"ю".repeat(120)),
            ],
            ..Default::default()
        };
        let chapters = chapters_from_transcript(&meta, &transcript, "");
        assert_eq!(
            chapters[0].summary,
            format!("{} {}…", "я".repeat(120), "ю".repeat(119))
        );
    }

    #[test]
    fn windows_cover_long_recordings_even_without_a_summary() {
        let mut meta = MeetingMeta::new("План", Utc::now());
        let t = Transcript::default();
        assert!(chapters_from_transcript(&meta, &t, "").is_empty());
        meta.ended_at = Some(meta.started_at + Duration::minutes(23));
        let chapters = chapters_from_transcript(&meta, &t, "");
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[2].start_ms, 1_200_000);
        assert_eq!(chapters[2].end_ms, 1_380_000);
        assert_eq!(chapters[2].title, "План");
    }
}
