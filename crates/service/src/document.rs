use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use chrono::{Local, Utc};
use notetaker_core::{
    Meeting, MeetingMeta, Transcript, attachment_references, decisions, parse_tasks,
};
use notetaker_llm::strip_internal;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::{diff::edit_script, diff_text, dto::*};

pub(crate) fn duration(meta: &MeetingMeta, transcript: &Transcript) -> u64 {
    meta.ended_at.map_or_else(
        || {
            transcript
                .segments
                .iter()
                .map(|s| s.end_ms)
                .max()
                .unwrap_or_default()
                / 1000
        },
        |end| (end - meta.started_at).num_seconds().max(0) as u64,
    )
}

pub(crate) fn participants(meta: &MeetingMeta, transcript: &Transcript) -> Vec<String> {
    let mut names = BTreeSet::new();
    if let Some(event) = &meta.calendar_event {
        names.extend(event.attendees.iter().map(|a| a.label().trim().to_owned()));
    }
    for speaker in transcript.speaker_ids() {
        names.insert(transcript.speaker_name(&speaker).to_owned());
    }
    names.remove("");
    names.into_iter().collect()
}

/// Core's FTS snippets have no source column. Rank the actual lines by matching
/// query terms, keeping the segment offset rather than the start of an ASR chunk.
pub(crate) fn snippet(
    query: &str,
    notes: &str,
    enhanced: &str,
    transcript: &Transcript,
) -> (String, Option<AnchorKind>, Option<u64>) {
    let query = query.to_lowercase();
    let terms: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let candidates = enhanced
        .lines()
        .map(|s| (s, AnchorKind::Summary, None))
        .chain(notes.lines().map(|s| (s, AnchorKind::Notes, None)))
        .chain(
            transcript
                .segments
                .iter()
                .map(|s| (s.text.as_str(), AnchorKind::Transcript, Some(s.start_ms))),
        );
    let mut best = None;
    let mut score = 0;
    for (line, kind, at) in candidates {
        if line.trim().is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        let hits = terms
            .iter()
            .filter(|term| {
                lower
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.starts_with(**term))
            })
            .count();
        if terms.is_empty() || hits > score {
            best = Some((line, kind, at));
            score = hits;
            if score == terms.len() {
                break;
            }
        }
    }
    match best {
        Some((line, kind, at)) => (
            notetaker_core::plain_excerpt(line)
                .chars()
                .take(200)
                .collect(),
            Some(kind),
            at,
        ),
        None => (String::new(), None, None),
    }
}

pub(crate) fn conflicts(meeting: &Meeting) -> Result<Vec<SyncConflictDto>> {
    Ok(meeting
        .sync_conflicts()?
        .into_iter()
        .map(|c| SyncConflictDto {
            diff_hunks: diff_text(&c.mine.value, &c.theirs.value),
            source: c.source,
            copy: c.copy,
            mine: c.mine.value,
            theirs: c.theirs.value,
        })
        .collect())
}

fn merged(notes: &str, enhanced: &str, transcript: &Transcript) -> Vec<MergedBlock> {
    // Only anchor a verbatim quote. A lexical similarity is not evidence.
    let mut quotes = HashMap::new();
    for segment in &transcript.segments {
        quotes.entry(segment.text.trim()).or_insert(segment);
    }
    edit_script(notes, enhanced)
        .into_iter()
        .map(|line| {
            let (origin, text) = match line {
                DiffLine::Unchanged(s) | DiffLine::Removed(s) => (BlockOrigin::Personal, s),
                DiffLine::Added(s) => (BlockOrigin::Ai, s),
            };
            let quote = text
                .trim()
                .trim_start_matches("- ")
                .trim_matches(['«', '»', '"']);
            let evidence =
                quotes
                    .get(quote)
                    .filter(|_| !quote.is_empty())
                    .map(|s| EvidenceAnchor {
                        segment_id: s.id,
                        start_ms: s.start_ms,
                    });
            MergedBlock {
                origin,
                text,
                evidence,
            }
        })
        .collect()
}

pub(crate) fn detail(
    meta: MeetingMeta,
    notes: String,
    enhanced: String,
    transcript: Transcript,
    audio_paths: AudioPaths,
    sync_conflicts: Vec<SyncConflictDto>,
) -> MeetingDetail {
    let participants = participants(&meta, &transcript);
    let duration_secs = duration(&meta, &transcript);
    let merged_blocks = merged(&notes, &enhanced, &transcript);
    let mut attachments = attachment_references(&notes);
    attachments.extend(attachment_references(&enhanced));
    let open_tasks_count = parse_tasks(
        &enhanced,
        meta.started_at.with_timezone(&Local).date_naive(),
    )
    .iter()
    .filter(|task| !task.completed)
    .count();
    let audio_status = if audio_paths.mic.is_some() || audio_paths.system.is_some() {
        AudioStatus::Available
    } else if meta.audio_expires_at.is_some_and(|end| end <= Utc::now()) {
        AudioStatus::Expired
    } else {
        AudioStatus::Missing
    };
    let mut grouped_transcript: Vec<TranscriptGroup> = Vec::new();
    let mut unresolved = BTreeMap::new();
    let mut colors = HashMap::new();
    let mut transcript = transcript;
    for segment in std::mem::take(&mut transcript.segments) {
        let id = &segment.speaker.0;
        if transcript.speaker_identity(id).is_none() {
            unresolved
                .entry(id.clone())
                .or_insert_with(|| UnresolvedSpeaker {
                    speaker_id: id.clone(),
                    segment_count: 0,
                    first_ms: segment.start_ms,
                })
                .segment_count += 1;
        }
        if grouped_transcript
            .last()
            .is_none_or(|last| &last.speaker_id != id)
        {
            let index = colors.len();
            grouped_transcript.push(TranscriptGroup {
                speaker_id: id.clone(),
                speaker_name: transcript.speaker_name(id).into(),
                color_index: *colors.entry(id.clone()).or_insert(index),
                segments: Vec::new(),
            });
        }
        grouped_transcript
            .last_mut()
            .unwrap()
            .segments
            .push(segment);
    }
    MeetingDetail {
        duration_secs,
        participants,
        notes,
        enhanced,
        merged_blocks,
        grouped_transcript,
        bookmarks: transcript
            .bookmarks
            .into_iter()
            .map(|mark| BookmarkDto {
                id: mark.id,
                timestamp_ms: mark.at_ms,
                label: mark.label,
            })
            .collect(),
        unresolved_speakers: unresolved.into_values().collect(),
        attachments: attachments.into_iter().collect(),
        audio_status,
        audio_paths,
        sync_conflicts,
        open_tasks_count,
        template_id: meta.template.clone(),
        meta,
    }
}

pub(crate) fn copy(
    meeting: &Meeting,
    scope: CopyScope,
    format: CopyFormat,
    user: &str,
) -> Result<String> {
    if scope == CopyScope::Transcript {
        let mut transcript = meeting.read_transcript()?;
        transcript.default_self_name(user);
        return Ok(match format {
            CopyFormat::Markdown => transcript.export(notetaker_core::ExportFormat::Md)?,
            CopyFormat::Plain | CopyFormat::Messenger => transcript.named_text(),
        });
    }
    let summary = strip_internal(&meeting.read_enhanced()?);
    let text = match scope {
        CopyScope::Summary => summary,
        CopyScope::MergedDocument => {
            let notes = strip_internal(&meeting.read_notes()?);
            edit_script(&notes, &summary)
                .into_iter()
                .map(|line| match line {
                    DiffLine::Unchanged(s) | DiffLine::Added(s) | DiffLine::Removed(s) => s,
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        CopyScope::DecisionsAndTasks => {
            let mut result = decisions(&summary);
            let date = meeting
                .read_meta()?
                .started_at
                .with_timezone(&Local)
                .date_naive();
            let tasks = parse_tasks(&summary, date)
                .into_iter()
                .filter(|task| !result.lines().any(|line| line == task.source))
                .map(|task| task.source)
                .collect::<Vec<_>>();
            if !tasks.is_empty() {
                if !result.is_empty() {
                    result.push_str("\n\n");
                }
                result.push_str("## Задачи\n");
                result.push_str(&tasks.join("\n"));
            }
            result
        }
        CopyScope::Transcript => unreachable!(),
    };
    Ok(match format {
        CopyFormat::Markdown => text,
        CopyFormat::Plain | CopyFormat::Messenger => {
            render_text(&text, format == CopyFormat::Messenger)
        }
    })
}

fn render_text(text: &str, messenger: bool) -> String {
    let mut output = String::new();
    for event in Parser::new_ext(text, Options::ENABLE_TASKLISTS) {
        match event {
            Event::Text(s) | Event::Code(s) => output.push_str(&s),
            Event::Start(Tag::Item) if messenger => output.push_str("• "),
            Event::TaskListMarker(done) => {
                if messenger && output.ends_with("• ") {
                    output.truncate(output.len() - "• ".len());
                }
                output.push_str(if done { "☑ " } else { "☐ " });
            }
            Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::CodeBlock,
            )
            | Event::SoftBreak
            | Event::HardBreak
                if !output.ends_with('\n') =>
            {
                output.push('\n')
            }
            Event::End(TagEnd::List(_)) if messenger => output.push('\n'),
            _ => {}
        }
    }
    output.trim().to_owned()
}
