use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    AnalysisRecord, ChatHistory, ExportFormat, Library, Meeting, MeetingMeta, Mode, Result, Task,
    decisions, format_timestamp, parse_tasks,
};

pub const BUNDLE_SCHEMA_VERSION: u32 = 1;

/// Granular checkboxes for selective cloud export / AI bundle generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportSelection {
    /// Master toggle: when true, every category is included.
    pub all: bool,
    pub summary: bool,
    pub transcript: bool,
    pub notes: bool,
    pub chat: bool,
    pub tasks: bool,
    pub bookmarks: bool,
    pub analyses: bool,
    pub attachments: bool,
    pub audio: bool,
    /// Generates self-contained `bundle.md` + `bundle.json` for external AI tools.
    pub ai_bundle: bool,
}

impl Default for ExportSelection {
    fn default() -> Self {
        Self {
            all: false,
            summary: true,
            transcript: true,
            notes: true,
            chat: true,
            tasks: true,
            bookmarks: true,
            analyses: true,
            attachments: true,
            audio: false,
            ai_bundle: true,
        }
    }
}

impl ExportSelection {
    pub fn everything() -> Self {
        Self {
            all: true,
            summary: true,
            transcript: true,
            notes: true,
            chat: true,
            tasks: true,
            bookmarks: true,
            analyses: true,
            attachments: true,
            audio: true,
            ai_bundle: true,
        }
    }

    pub fn include_summary(&self) -> bool {
        self.all || self.summary
    }
    pub fn include_transcript(&self) -> bool {
        self.all || self.transcript
    }
    pub fn include_notes(&self) -> bool {
        self.all || self.notes
    }
    pub fn include_chat(&self) -> bool {
        self.all || self.chat
    }
    pub fn include_tasks(&self) -> bool {
        self.all || self.tasks
    }
    pub fn include_bookmarks(&self) -> bool {
        self.all || self.bookmarks
    }
    pub fn include_analyses(&self) -> bool {
        self.all || self.analyses
    }
    pub fn include_attachments(&self) -> bool {
        self.all || self.attachments
    }
    pub fn include_audio(&self) -> bool {
        self.all || self.audio
    }
    pub fn include_ai_bundle(&self) -> bool {
        self.all || self.ai_bundle
    }

    pub fn is_empty(&self) -> bool {
        !self.all
            && !self.summary
            && !self.transcript
            && !self.notes
            && !self.chat
            && !self.tasks
            && !self.bookmarks
            && !self.analyses
            && !self.attachments
            && !self.audio
            && !self.ai_bundle
    }

    pub fn active_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.include_summary() {
            names.push("summary".into());
        }
        if self.include_transcript() {
            names.push("transcript".into());
        }
        if self.include_notes() {
            names.push("notes".into());
        }
        if self.include_chat() {
            names.push("chat".into());
        }
        if self.include_tasks() {
            names.push("tasks".into());
        }
        if self.include_bookmarks() {
            names.push("bookmarks".into());
        }
        if self.include_analyses() {
            names.push("analyses".into());
        }
        if self.include_attachments() {
            names.push("attachments".into());
        }
        if self.include_audio() {
            names.push("audio".into());
        }
        if self.include_ai_bundle() {
            names.push("ai_bundle".into());
        }
        names
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactContent {
    Bytes(Vec<u8>),
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportArtifact {
    /// Forward-slash relative path under the target root.
    pub relative_path: String,
    pub mime_type: String,
    pub sha256: String,
    pub size: u64,
    pub content: ArtifactContent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingBundleJson {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub id: Uuid,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub mode: Mode,
    pub participants: Vec<String>,
    pub included_sections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<Task>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decisions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmarks: Option<Vec<crate::Bookmark>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<Vec<crate::ChatEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analyses: Option<Vec<AnalysisRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<crate::SpeakerTimeline>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryManifestEntry {
    pub id: Uuid,
    pub folder_name: String,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub mode: Mode,
    pub artifacts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LibraryExportPlan {
    pub artifacts: Vec<ExportArtifact>,
    pub exported_meetings: usize,
    pub skipped_local: usize,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let hex = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((hex, total))
}

fn bytes_artifact(relative_path: String, mime_type: &str, bytes: Vec<u8>) -> ExportArtifact {
    let size = bytes.len() as u64;
    let sha256 = sha256_hex(&bytes);
    ExportArtifact {
        relative_path,
        mime_type: mime_type.into(),
        sha256,
        size,
        content: ArtifactContent::Bytes(bytes),
    }
}

fn file_artifact(relative_path: String, mime_type: &str, path: PathBuf) -> Result<ExportArtifact> {
    let (sha256, size) = sha256_file(&path)?;
    Ok(ExportArtifact {
        relative_path,
        mime_type: mime_type.into(),
        sha256,
        size,
        content: ArtifactContent::File(path),
    })
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("md") => "text/markdown; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("opus") => "audio/opus",
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        _ => "application/octet-stream",
    }
}

fn render_task_line(t: &Task) -> String {
    let mark = if t.completed { "x" } else { " " };
    let mut parts = vec![t.text.clone()];
    if !t.owner.trim().is_empty() {
        parts.push(t.owner.clone());
    }
    if let Some(due) = t.due {
        parts.push(due.to_string());
    } else if !t.due_text.trim().is_empty() {
        parts.push(t.due_text.clone());
    }
    format!("- [{mark}] {}", parts.join(" | "))
}

fn render_tasks_markdown(title: &str, tasks: &[Task], decisions_text: &str) -> String {
    let mut out = format!("# Задачи и решения · {title}\n\n");
    if !decisions_text.trim().is_empty() {
        out.push_str("## Решения\n\n");
        out.push_str(decisions_text.trim());
        out.push_str("\n\n");
    }
    if !tasks.is_empty() {
        out.push_str("## Задачи\n\n");
        for t in tasks {
            out.push_str(&render_task_line(t));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn render_bookmarks_markdown(bookmarks: &[crate::Bookmark]) -> String {
    let mut out = String::from("# Важные моменты\n\n");
    for bm in bookmarks {
        out.push_str(&format!(
            "- [{}] {}\n",
            format_timestamp(bm.at_ms, '.'),
            bm.label.as_deref().unwrap_or("Важный момент")
        ));
    }
    out
}

fn meeting_participants(meta: &MeetingMeta, transcript: &crate::Transcript) -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    if let Some(event) = &meta.calendar_event {
        for attendee in &event.attendees {
            let label = attendee.label();
            if !label.trim().is_empty() {
                set.insert(label.to_owned());
            }
        }
    }
    for segment in &transcript.segments {
        let name = transcript.speaker_name(&segment.speaker.0);
        if !name.trim().is_empty() {
            set.insert(name.to_owned());
        }
    }
    set.into_iter().collect()
}

#[allow(clippy::too_many_arguments)]
fn render_bundle_markdown(
    meta: &MeetingMeta,
    participants: &[String],
    selection: &ExportSelection,
    summary: &str,
    notes: &str,
    tasks: &[Task],
    decisions_text: &str,
    bookmarks: &[crate::Bookmark],
    chat: &ChatHistory,
    analyses: &[AnalysisRecord],
    transcript_md: &str,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("id: {}\n", meta.id));
    out.push_str(&format!("title: {:?}\n", meta.title));
    out.push_str(&format!("started_at: {}\n", meta.started_at.to_rfc3339()));
    if let Some(ended) = meta.ended_at {
        out.push_str(&format!("ended_at: {}\n", ended.to_rfc3339()));
    }
    if let Some(folder) = &meta.folder {
        out.push_str(&format!("folder: {:?}\n", folder));
    }
    if !meta.tags.is_empty() {
        out.push_str(&format!("tags: {:?}\n", meta.tags));
    }
    if !participants.is_empty() {
        out.push_str(&format!("participants: {:?}\n", participants));
    }
    out.push_str(&format!(
        "mode: {}\n",
        match meta.mode {
            Mode::Local => "local",
            Mode::Hybrid => "hybrid",
        }
    ));
    out.push_str("---\n\n");
    out.push_str(&format!("# {}\n\n", meta.title));

    if selection.include_summary() && !summary.trim().is_empty() {
        out.push_str("## Конспект\n\n");
        out.push_str(summary.trim());
        out.push_str("\n\n");
    }
    if selection.include_notes() && !notes.trim().is_empty() {
        out.push_str("## Заметки\n\n");
        out.push_str(notes.trim());
        out.push_str("\n\n");
    }
    if selection.include_tasks() && (!tasks.is_empty() || !decisions_text.trim().is_empty()) {
        out.push_str("## Задачи и решения\n\n");
        if !decisions_text.trim().is_empty() {
            out.push_str(decisions_text.trim());
            out.push_str("\n\n");
        }
        for t in tasks {
            out.push_str(&render_task_line(t));
            out.push('\n');
        }
        out.push('\n');
    }
    if selection.include_bookmarks() && !bookmarks.is_empty() {
        out.push_str("## Важные моменты\n\n");
        for bm in bookmarks {
            out.push_str(&format!(
                "- [{}] {}\n",
                format_timestamp(bm.at_ms, '.'),
                bm.label.as_deref().unwrap_or("Важный момент")
            ));
        }
        out.push('\n');
    }
    if selection.include_chat() && !chat.entries.is_empty() {
        out.push_str("## Вопросы и ответы\n\n");
        for entry in &chat.entries {
            out.push_str(&format!(
                "### {}\n\n{}\n\n",
                entry.question.replace(['\r', '\n'], " "),
                entry.answer.trim()
            ));
        }
    }
    if selection.include_analyses() && !analyses.is_empty() {
        out.push_str("## Анализы другой нейронкой\n\n");
        for record in analyses {
            out.push_str(&format!(
                "### {} ({})\n\n{}\n\n",
                record.title,
                record.provider,
                record.content.trim()
            ));
        }
    }
    if selection.include_transcript() && !transcript_md.trim().is_empty() {
        out.push_str("## Транскрипт\n\n");
        out.push_str(transcript_md.trim());
        out.push('\n');
    }
    out
}

pub fn build_meeting_artifacts(
    meeting: &Meeting,
    selection: &ExportSelection,
    user_name: &str,
) -> Result<Vec<ExportArtifact>> {
    if selection.is_empty() {
        return Ok(Vec::new());
    }
    let meta = meeting.read_meta()?;
    let folder_name = meeting
        .path()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let prefix = format!("meetings/{folder_name}");

    let summary = meeting.read_enhanced()?;
    let notes = meeting.read_notes()?;
    let mut transcript = meeting.read_transcript()?;
    transcript.default_self_name(user_name);
    let chat = meeting.read_chat()?;
    let analyses = meeting.list_analyses()?;
    let tasks = parse_tasks(&summary, meta.started_at.date_naive());
    let decisions_text = decisions(&summary);
    let participants = meeting_participants(&meta, &transcript);
    let transcript_md = if transcript.segments.is_empty() && transcript.bookmarks.is_empty() {
        String::new()
    } else {
        transcript.export(ExportFormat::Md)?
    };

    let mut artifacts = Vec::new();

    if selection.include_summary() && !summary.trim().is_empty() {
        artifacts.push(bytes_artifact(
            format!("{prefix}/summary.md"),
            "text/markdown; charset=utf-8",
            summary.as_bytes().to_vec(),
        ));
    }
    if selection.include_notes() && !notes.trim().is_empty() {
        artifacts.push(bytes_artifact(
            format!("{prefix}/notes.md"),
            "text/markdown; charset=utf-8",
            notes.as_bytes().to_vec(),
        ));
    }
    if selection.include_transcript() && !transcript.segments.is_empty() {
        artifacts.push(bytes_artifact(
            format!("{prefix}/transcript.md"),
            "text/markdown; charset=utf-8",
            transcript_md.as_bytes().to_vec(),
        ));
        let transcript_json = transcript.export(ExportFormat::Json)?;
        artifacts.push(bytes_artifact(
            format!("{prefix}/transcript.json"),
            "application/json; charset=utf-8",
            transcript_json.into_bytes(),
        ));
    }
    if selection.include_chat() && !chat.entries.is_empty() {
        artifacts.push(bytes_artifact(
            format!("{prefix}/chat.md"),
            "text/markdown; charset=utf-8",
            chat.to_markdown().into_bytes(),
        ));
        artifacts.push(bytes_artifact(
            format!("{prefix}/chat.json"),
            "application/json; charset=utf-8",
            serde_json::to_vec_pretty(&chat)?,
        ));
    }
    if selection.include_tasks() && (!tasks.is_empty() || !decisions_text.trim().is_empty()) {
        artifacts.push(bytes_artifact(
            format!("{prefix}/tasks.md"),
            "text/markdown; charset=utf-8",
            render_tasks_markdown(&meta.title, &tasks, &decisions_text).into_bytes(),
        ));
        let payload = serde_json::json!({
            "meeting_id": meta.id,
            "title": meta.title,
            "decisions": decisions_text,
            "tasks": tasks,
        });
        artifacts.push(bytes_artifact(
            format!("{prefix}/tasks.json"),
            "application/json; charset=utf-8",
            serde_json::to_vec_pretty(&payload)?,
        ));
    }
    if selection.include_bookmarks() && !transcript.bookmarks.is_empty() {
        artifacts.push(bytes_artifact(
            format!("{prefix}/bookmarks.md"),
            "text/markdown; charset=utf-8",
            render_bookmarks_markdown(&transcript.bookmarks).into_bytes(),
        ));
    }
    if selection.include_analyses() && !analyses.is_empty() {
        for record in &analyses {
            let name = if record.file_name.is_empty() {
                format!("{}.md", record.build_file_stem())
            } else {
                record.file_name.clone()
            };
            artifacts.push(bytes_artifact(
                format!("{prefix}/analyses/{name}"),
                "text/markdown; charset=utf-8",
                record.to_markdown().into_bytes(),
            ));
            let json_name = name.strip_suffix(".md").unwrap_or(&name).to_owned() + ".json";
            artifacts.push(bytes_artifact(
                format!("{prefix}/analyses/{json_name}"),
                "application/json; charset=utf-8",
                serde_json::to_vec_pretty(record)?,
            ));
        }
    }
    if selection.include_attachments() {
        let dir = meeting.path().join("attachments");
        if dir.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&dir)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            files.sort();
            for path in files {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                artifacts.push(file_artifact(
                    format!("{prefix}/attachments/{name}"),
                    guess_mime(&path),
                    path,
                )?);
            }
        }
    }
    if selection.include_audio() {
        for audio_path in [meeting.mic_audio_path(), meeting.system_audio_path()] {
            if audio_path.is_file() {
                let name = audio_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                artifacts.push(file_artifact(
                    format!("{prefix}/audio/{name}"),
                    guess_mime(&audio_path),
                    audio_path,
                )?);
            }
        }
    }
    if selection.include_ai_bundle() {
        let bundle_md = render_bundle_markdown(
            &meta,
            &participants,
            selection,
            &summary,
            &notes,
            &tasks,
            &decisions_text,
            &transcript.bookmarks,
            &chat,
            &analyses,
            &transcript_md,
        );
        artifacts.push(bytes_artifact(
            format!("{prefix}/bundle.md"),
            "text/markdown; charset=utf-8",
            bundle_md.into_bytes(),
        ));
        let bundle_json = MeetingBundleJson {
            version: BUNDLE_SCHEMA_VERSION,
            exported_at: meta.ended_at.unwrap_or(meta.started_at),
            id: meta.id,
            title: meta.title.clone(),
            started_at: meta.started_at,
            ended_at: meta.ended_at,
            folder: meta.folder.clone(),
            tags: meta.tags.clone(),
            mode: meta.mode,
            participants,
            included_sections: selection.active_names(),
            summary: selection
                .include_summary()
                .then(|| summary.clone())
                .filter(|s| !s.trim().is_empty()),
            notes: selection
                .include_notes()
                .then(|| notes.clone())
                .filter(|s| !s.trim().is_empty()),
            tasks: selection.include_tasks().then_some(tasks),
            decisions: selection
                .include_tasks()
                .then_some(decisions_text)
                .filter(|d| !d.trim().is_empty()),
            bookmarks: selection
                .include_bookmarks()
                .then(|| transcript.bookmarks.clone())
                .filter(|b| !b.is_empty()),
            chat: selection
                .include_chat()
                .then(|| chat.entries.clone())
                .filter(|c| !c.is_empty()),
            analyses: selection
                .include_analyses()
                .then_some(analyses)
                .filter(|a| !a.is_empty()),
            transcript: selection
                .include_transcript()
                .then(|| transcript.speaker_timeline())
                .filter(|t| !t.segments.is_empty()),
        };
        artifacts.push(bytes_artifact(
            format!("{prefix}/bundle.json"),
            "application/json; charset=utf-8",
            serde_json::to_vec_pretty(&bundle_json)?,
        ));
    }

    Ok(artifacts)
}

pub fn build_library_artifacts(
    library: &Library,
    selection: &ExportSelection,
    include_local: bool,
    folder_filter: &[String],
    user_name: &str,
) -> Result<LibraryExportPlan> {
    if selection.is_empty() {
        return Ok(LibraryExportPlan {
            artifacts: Vec::new(),
            exported_meetings: 0,
            skipped_local: 0,
        });
    }
    let mut meetings = library.list_meetings_with_meta()?;
    meetings.sort_by_key(|(_, m)| (std::cmp::Reverse(m.started_at), m.id));

    let mut artifacts = Vec::new();
    let mut manifest_entries = Vec::new();
    let mut all_tasks_md = String::from("# Все задачи по встречам\n\n");
    let mut has_any_tasks = false;
    let mut skipped_local = 0usize;

    for (meeting, meta) in meetings {
        if meta.mode == Mode::Local && !include_local {
            skipped_local += 1;
            continue;
        }
        if !folder_filter.is_empty()
            && !meta
                .folder
                .as_deref()
                .is_some_and(|f| folder_filter.iter().any(|wanted| wanted == f))
        {
            continue;
        }
        let meeting_artifacts = build_meeting_artifacts(&meeting, selection, user_name)?;
        if selection.include_tasks() {
            let summary = meeting.read_enhanced()?;
            let tasks = parse_tasks(&summary, meta.started_at.date_naive());
            if !tasks.is_empty() {
                has_any_tasks = true;
                all_tasks_md.push_str(&format!(
                    "## {} ({})\n\n",
                    meta.title,
                    meta.started_at.format("%Y-%m-%d")
                ));
                for t in tasks {
                    all_tasks_md.push_str(&render_task_line(&t));
                    all_tasks_md.push('\n');
                }
                all_tasks_md.push('\n');
            }
        }
        let folder_name = meeting
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        manifest_entries.push(LibraryManifestEntry {
            id: meta.id,
            folder_name,
            title: meta.title,
            started_at: meta.started_at,
            folder: meta.folder,
            tags: meta.tags,
            mode: meta.mode,
            artifacts: meeting_artifacts
                .iter()
                .map(|a| a.relative_path.clone())
                .collect(),
        });
        artifacts.extend(meeting_artifacts);
    }

    if selection.include_chat() {
        let mut global_chat = library.read_all_global_chat()?;
        if !include_local {
            global_chat.entries.retain(|e| e.mode != Mode::Local);
        }
        if !global_chat.entries.is_empty() {
            artifacts.push(bytes_artifact(
                "_global/chats.md".into(),
                "text/markdown; charset=utf-8",
                global_chat.to_markdown().into_bytes(),
            ));
            artifacts.push(bytes_artifact(
                "_global/chats.json".into(),
                "application/json; charset=utf-8",
                serde_json::to_vec_pretty(&global_chat)?,
            ));
        }
    }

    if selection.include_tasks() && has_any_tasks {
        artifacts.push(bytes_artifact(
            "_global/tasks.md".into(),
            "text/markdown; charset=utf-8",
            all_tasks_md.into_bytes(),
        ));
    }

    if selection.include_analyses() {
        for record in library.list_global_analyses()? {
            if record.mode == Mode::Local && !include_local {
                continue;
            }
            let name = if record.file_name.is_empty() {
                format!("{}.md", record.build_file_stem())
            } else {
                record.file_name.clone()
            };
            artifacts.push(bytes_artifact(
                format!("_global/analyses/{name}"),
                "text/markdown; charset=utf-8",
                record.to_markdown().into_bytes(),
            ));
        }
    }

    if !manifest_entries.is_empty() || !artifacts.is_empty() {
        let mut index_md = String::from("# Библиотека notetaker\n\n");
        for item in &manifest_entries {
            let date = item.started_at.format("%Y-%m-%d %H:%M");
            let folder = item
                .folder
                .as_deref()
                .map(|f| format!(" · {f}"))
                .unwrap_or_default();
            index_md.push_str(&format!(
                "- **{date}** — [{}](meetings/{}/bundle.md){folder}\n",
                item.title, item.folder_name
            ));
        }
        artifacts.push(bytes_artifact(
            "INDEX.md".into(),
            "text/markdown; charset=utf-8",
            index_md.into_bytes(),
        ));
        let manifest_json = serde_json::json!({
            "version": BUNDLE_SCHEMA_VERSION,
            "selection": selection,
            "meetings": manifest_entries,
        });
        artifacts.push(bytes_artifact(
            "manifest.json".into(),
            "application/json; charset=utf-8",
            serde_json::to_vec_pretty(&manifest_json)?,
        ));
    }

    Ok(LibraryExportPlan {
        exported_meetings: manifest_entries.len(),
        artifacts,
        skipped_local,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Channel, ChatEntry, ChatHistoryScope, Segment, Source, SpeakerId, Transcript};

    #[test]
    fn selective_checkboxes_control_exported_artifacts_and_respect_local() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path()).unwrap();

        let mut hybrid_meta = MeetingMeta::new("Продуктовый синк", Utc::now());
        hybrid_meta.mode = Mode::Hybrid;
        hybrid_meta.folder = Some("team".into());
        let hybrid = lib.create_meeting(hybrid_meta).unwrap();
        let notes = hybrid.load_notes().unwrap();
        hybrid
            .save_notes("Заметка по релизу", notes.revision)
            .unwrap();
        let summary = hybrid.load_enhanced().unwrap();
        hybrid
            .save_enhanced(
                "Решили запускать в пятницу.\n- [ ] Проверить OAuth | Иван | 2026-12-18",
                summary.revision,
            )
            .unwrap();
        let tr_ver = hybrid.load_transcript().unwrap();
        let mut tr = Transcript::default();
        tr.segments.push(Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("speaker_0".into()),
            channel: Channel::Mic,
            start_ms: 0,
            end_ms: 2000,
            text: "Обсуждаем выгрузку на диск".into(),
            source: Source::Final,
            edited: false,
            lang: Some("ru".into()),
        });
        hybrid.save_transcript(&tr, tr_ver.revision).unwrap();
        hybrid
            .append_chat_entry(ChatEntry {
                id: Uuid::now_v7(),
                asked_at: Utc::now(),
                question: "Кто проверяет OAuth?".into(),
                answer: "Иван [1].".into(),
                mode: Mode::Hybrid,
                provider: Some("openai".into()),
                model: None,
                scope: ChatHistoryScope::Meeting {
                    id: hybrid.read_meta().unwrap().id,
                },
                citations: vec![],
            })
            .unwrap();

        // Add a Local meeting that must be skipped when include_local = false.
        let local_meta = MeetingMeta::new("Личная беседа", Utc::now());
        lib.create_meeting(local_meta).unwrap();

        // Only summary + chat checked, no transcript / notes / audio / ai_bundle.
        let only_chat_and_summary = ExportSelection {
            all: false,
            summary: true,
            transcript: false,
            notes: false,
            chat: true,
            tasks: false,
            bookmarks: false,
            analyses: false,
            attachments: false,
            audio: false,
            ai_bundle: false,
        };
        let plan =
            build_library_artifacts(&lib, &only_chat_and_summary, false, &[], "Иван").unwrap();
        assert_eq!(plan.exported_meetings, 1);
        assert_eq!(plan.skipped_local, 1);
        let paths: Vec<_> = plan
            .artifacts
            .iter()
            .map(|a| a.relative_path.as_str())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("/summary.md")));
        assert!(paths.iter().any(|p| p.ends_with("/chat.md")));
        assert!(paths.iter().any(|p| p.ends_with("/chat.json")));
        assert!(!paths.iter().any(|p| p.ends_with("/transcript.md")));
        assert!(!paths.iter().any(|p| p.ends_with("/notes.md")));
        assert!(!paths.iter().any(|p| p.ends_with("/bundle.md")));

        // Master toggle `all = true` exports everything including ai_bundle.
        let plan_all =
            build_library_artifacts(&lib, &ExportSelection::everything(), true, &[], "Иван")
                .unwrap();
        assert_eq!(plan_all.exported_meetings, 2);
        assert_eq!(plan_all.skipped_local, 0);
        let all_paths: Vec<_> = plan_all
            .artifacts
            .iter()
            .map(|a| a.relative_path.as_str())
            .collect();
        assert!(all_paths.iter().any(|p| p.ends_with("/bundle.md")));
        assert!(all_paths.iter().any(|p| p.ends_with("/bundle.json")));
        assert!(all_paths.iter().any(|p| p.ends_with("/transcript.md")));
        assert!(all_paths.iter().any(|p| p.ends_with("/tasks.md")));
        assert!(all_paths.contains(&"_global/tasks.md"));
        assert!(all_paths.contains(&"INDEX.md"));
    }
}
