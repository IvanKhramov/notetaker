//! Offline, read-only relations. Filter the corpus before reading content or
//! computing document frequencies, since even a score can reveal hidden data.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Library, Meeting, MeetingMeta, Result, people::normalized};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelatedMeeting {
    pub id: Uuid,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub folder: Option<String>,
    pub score: f32,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicMention {
    pub meeting_id: Uuid,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub folder: Option<String>,
    pub excerpt: String,
    pub match_count: usize,
}

fn selected(
    library: &Library,
    allowed_ids: Option<&HashSet<Uuid>>,
) -> Result<Vec<(Meeting, MeetingMeta)>> {
    let mut meetings = library.list_meetings_with_meta()?;
    meetings.retain(|(_, meta)| allowed_ids.is_none_or(|ids| ids.contains(&meta.id)));
    Ok(meetings)
}

pub fn find_related_meetings(
    library: &Library,
    target_id: Uuid,
    limit: usize,
    allowed_ids: Option<&HashSet<Uuid>>,
) -> Result<Vec<RelatedMeeting>> {
    find_related_meetings_in(selected(library, allowed_ids)?, target_id, limit)
}

// Sorted keys keep both floating-point sums and explanation ties reproducible.
struct Document {
    meta: MeetingMeta,
    speakers: BTreeMap<String, String>,
    terms: BTreeMap<String, f32>,
}

fn generic_name(name: &str) -> bool {
    let label = name.trim_end_matches(|c: char| !c.is_alphabetic());
    matches!(
        label,
        "" | "я"
            | "me"
            | "self"
            | "unknown"
            | "speaker"
            | "spk"
            | "s"
            | "guest"
            | "participant"
            | "спикер"
            | "участник"
            | "собеседник"
            | "говорящий"
            | "неизвестный"
            | "гость"
    )
}

fn keyword(word: &str) -> bool {
    word.chars().nth(2).is_some()
        && word.chars().any(char::is_alphabetic)
        && !matches!(
            word,
            "для"
                | "как"
                | "что"
                | "или"
                | "это"
                | "все"
                | "при"
                | "про"
                | "уже"
                | "его"
                | "она"
                | "они"
                | "был"
                | "была"
                | "были"
                | "будет"
                | "есть"
                | "чтобы"
                | "так"
                | "еще"
                | "этот"
                | "эта"
                | "встреча"
                | "итоги"
                | "the"
                | "and"
                | "for"
                | "with"
                | "that"
                | "this"
                | "are"
                | "was"
                | "from"
                | "has"
                | "not"
                | "will"
                | "meeting"
        )
}

impl Document {
    fn read(meeting: Meeting, meta: MeetingMeta) -> Result<Self> {
        let speakers = meeting
            .read_transcript()?
            .speaker_identities()
            .filter_map(|(_, identity)| {
                let key = normalized(identity.name);
                (!generic_name(&key)).then(|| (key, identity.name.trim().to_owned()))
            })
            .collect();
        let mut terms = BTreeMap::new();
        for text in [
            &meta.title,
            &meeting.read_enhanced()?,
            &meeting.read_notes()?,
        ] {
            for word in text
                .to_lowercase()
                .replace('ё', "е")
                .split(|c: char| !c.is_alphanumeric())
            {
                if keyword(word) {
                    *terms.entry(word.to_owned()).or_default() += 1.0;
                }
            }
        }
        Ok(Self {
            meta,
            speakers,
            terms,
        })
    }

    fn same_series(&self, other: &Self) -> bool {
        // Match the calendar UID, or the title and named speakers for
        // meetings without calendar links (as in Library::meeting_summaries).
        match (&self.meta.calendar_event, &other.meta.calendar_event) {
            (Some(a), Some(b)) => !a.uid.trim().is_empty() && a.uid == b.uid,
            (None, None) => {
                !self.speakers.is_empty()
                    && !self.meta.title.trim().is_empty()
                    && normalized(&self.meta.title) == normalized(&other.meta.title)
                    && self.speakers.keys().eq(other.speakers.keys())
            }
            _ => false,
        }
    }

    fn related(&self, other: Self) -> Option<RelatedMeeting> {
        let mut reasons = Vec::new();
        let mut score = 0.0;
        if self.same_series(&other) {
            score += 0.4;
            reasons.push("Та же серия".into());
        }
        let shared: Vec<_> = self
            .speakers
            .iter()
            .filter(|(key, _)| other.speakers.contains_key(*key))
            .map(|(_, name)| name.as_str())
            .collect();
        if !shared.is_empty() {
            let union = self.speakers.len() + other.speakers.len() - shared.len();
            score += 0.25 * shared.len() as f32 / union as f32;
            reasons.push(format!(
                "Общие участники: {}",
                shared[..shared.len().min(3)].join(", ")
            ));
        }
        if self
            .meta
            .folder
            .as_ref()
            .is_some_and(|f| !f.trim().is_empty())
            && self.meta.folder == other.meta.folder
        {
            score += 0.1;
            reasons.push("Та же папка".into());
        }
        let mut topics: Vec<_> = other
            .terms
            .iter()
            .filter_map(|(term, weight)| {
                self.terms
                    .get(term)
                    .map(|target| (term.as_str(), weight * target))
            })
            .collect();
        if !topics.is_empty() {
            score += 0.25 * topics.iter().map(|(_, product)| product).sum::<f32>();
            topics.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
            let words = topics
                .iter()
                .take(3)
                .map(|(word, _)| *word)
                .collect::<Vec<_>>();
            reasons.push(format!("Общие темы: {}", words.join(", ")));
        }
        (!reasons.is_empty()).then_some(RelatedMeeting {
            id: other.meta.id,
            title: other.meta.title,
            started_at: other.meta.started_at,
            folder: other.meta.folder,
            score: score.min(1.0),
            reasons,
        })
    }
}

/// Use the exact visible paths and metadata from a scoped listing. Reopening
/// the library by UUID alone could include an excluded copy of a meeting.
pub fn find_related_meetings_in(
    meetings: Vec<(Meeting, MeetingMeta)>,
    target_id: Uuid,
    limit: usize,
) -> Result<Vec<RelatedMeeting>> {
    let index = meetings.iter().position(|(_, meta)| meta.id == target_id);
    related_at(meetings, index, limit)
}

/// Select the exact copy from the scoped listing, even when UUIDs repeat.
pub fn find_related_meetings_by_path_in(
    meetings: Vec<(Meeting, MeetingMeta)>,
    target_path: &Path,
    limit: usize,
) -> Result<Vec<RelatedMeeting>> {
    let index = meetings
        .iter()
        .position(|(meeting, _)| meeting.path() == target_path);
    related_at(meetings, index, limit)
}

fn related_at(
    meetings: Vec<(Meeting, MeetingMeta)>,
    index: Option<usize>,
    limit: usize,
) -> Result<Vec<RelatedMeeting>> {
    let Some(index) = index else {
        return Ok(Vec::new());
    };
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut docs = Vec::with_capacity(meetings.len());
    let mut frequencies = HashMap::<String, usize>::new();
    for (meeting, meta) in meetings {
        let doc = Document::read(meeting, meta)?;
        for word in doc.terms.keys() {
            *frequencies.entry(word.clone()).or_default() += 1;
        }
        docs.push(doc);
    }

    // Smoothed IDF keeps terms shared by two meetings meaningful even in
    // a two-document library. A dot product of unit vectors is the cosine.
    let n = docs.len() as f32;
    for doc in &mut docs {
        let mut squared = 0.0;
        for (word, tf) in &mut doc.terms {
            let df = frequencies[word] as f32;
            *tf *= 1.0 + ((1.0 + n) / (1.0 + df)).ln();
            squared += *tf * *tf;
        }
        let norm = squared.sqrt();
        for weight in doc.terms.values_mut() {
            *weight /= norm;
        }
    }
    let target = docs.swap_remove(index);
    let mut rows: Vec<_> = docs
        .into_iter()
        .filter(|doc| doc.meta.id != target.meta.id)
        .filter_map(|doc| target.related(doc))
        .collect();
    rows.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(b.started_at.cmp(&a.started_at))
            .then(a.id.cmp(&b.id))
    });
    rows.truncate(limit);
    Ok(rows)
}

pub fn build_topic_timeline(
    library: &Library,
    query: &str,
    limit: usize,
    allowed_ids: Option<&HashSet<Uuid>>,
) -> Result<Vec<TopicMention>> {
    build_topic_timeline_in(selected(library, allowed_ids)?, query, limit)
}

/// Search each field and utterance separately, preferring context from the
/// summary over a title-only excerpt. Return the earliest matching meetings.
pub fn build_topic_timeline_in(
    mut meetings: Vec<(Meeting, MeetingMeta)>,
    query: &str,
    limit: usize,
) -> Result<Vec<TopicMention>> {
    let query = query.trim().to_lowercase();
    let mut rows = Vec::new();
    if query.is_empty() || limit == 0 {
        return Ok(rows);
    }
    meetings.sort_by_key(|(_, meta)| (meta.started_at, meta.id));
    for (meeting, meta) in meetings {
        let enhanced = meeting.read_enhanced()?;
        let notes = meeting.read_notes()?;
        let transcript = meeting.read_transcript()?;
        let mut match_count = 0;
        let mut excerpt = None;
        for text in [enhanced.as_str(), notes.as_str()]
            .into_iter()
            .chain(transcript.segments.iter().map(|s| s.text.as_str()))
            .chain([meta.title.as_str()])
        {
            let lower = text.to_lowercase();
            let mut matches = lower.match_indices(&query);
            if let Some((first, _)) = matches.next() {
                match_count += 1 + matches.count();
                excerpt.get_or_insert_with(|| excerpt_at(text, lower[..first].chars().count()));
            }
        }
        if let Some(excerpt) = excerpt {
            rows.push(TopicMention {
                meeting_id: meta.id,
                title: meta.title,
                started_at: meta.started_at,
                folder: meta.folder,
                excerpt,
                match_count,
            });
            if rows.len() == limit {
                break;
            }
        }
    }
    Ok(rows)
}

fn excerpt_at(text: &str, lowercase_offset: usize) -> String {
    // Case conversion can change both byte length and character count (İ).
    let at = text
        .char_indices()
        .flat_map(|(i, c)| c.to_lowercase().map(move |_| i))
        .nth(lowercase_offset)
        .unwrap_or(0);
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(63)
        .map_or(0, |(i, _)| i);
    let end = text[start..]
        .char_indices()
        .nth(192)
        .map_or(text.len(), |(i, _)| start + i);
    let mut excerpt = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if start > 0 {
        excerpt.insert(0, '…');
    }
    if end < text.len() {
        excerpt.push('…');
    }
    excerpt
}
