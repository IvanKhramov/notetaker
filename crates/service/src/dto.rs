use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, Utc};
use notetaker_core::{Channel, MeetingMeta, Mode, Segment, app_config::RecordingSource};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use notetaker_core::{RelatedMeeting as RelatedMeetingDto, TopicMention as TopicMentionDto};
pub use notetaker_llm::TemplateDetail as TemplateDetailDto;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingStatus {
    Ready,
    Recording,
    Processing,
    Unfinished,
    Conflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Notes,
    Summary,
    Transcript,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingListItem {
    pub id: Uuid,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub duration_secs: u64,
    pub folder: Option<String>,
    pub mode: Mode,
    pub status: MeetingStatus,
    pub snippet: String,
    pub anchor_kind: Option<AnchorKind>,
    pub anchor_time_ms: Option<u64>,
    pub participants_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingDetail {
    pub meta: MeetingMeta,
    pub duration_secs: u64,
    pub participants: Vec<String>,
    pub notes: String,
    pub enhanced: String,
    pub merged_blocks: Vec<MergedBlock>,
    pub grouped_transcript: Vec<TranscriptGroup>,
    #[serde(default)]
    pub bookmarks: Vec<BookmarkDto>,
    pub unresolved_speakers: Vec<UnresolvedSpeaker>,
    pub attachments: Vec<String>,
    pub audio_status: AudioStatus,
    pub audio_paths: AudioPaths,
    pub sync_conflicts: Vec<SyncConflictDto>,
    pub open_tasks_count: usize,
    pub template_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BookmarkDto {
    pub id: Uuid,
    pub timestamp_ms: u64,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingEntry {
    pub status: MeetingStatus,
    #[serde(flatten)]
    pub detail: MeetingDetail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockOrigin {
    Personal,
    Ai,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergedBlock {
    pub origin: BlockOrigin,
    pub text: String,
    pub evidence: Option<EvidenceAnchor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvidenceAnchor {
    pub segment_id: Uuid,
    pub start_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptGroup {
    pub speaker_id: String,
    pub speaker_name: String,
    pub color_index: usize,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnresolvedSpeaker {
    pub speaker_id: String,
    pub segment_count: usize,
    pub first_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioStatus {
    Available,
    Expired,
    Missing,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AudioPaths {
    pub mic: Option<PathBuf>,
    pub system: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrashReceipt {
    pub meeting_id: Uuid,
    pub trash_path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InheritanceReason {
    Default,
    CalendarRule,
    SeriesHistory,
    FolderSetting,
    Manual,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordingPreflight {
    pub source: RecordingSource,
    pub microphone_id: Option<String>,
    pub folder: Option<String>,
    pub template: Option<String>,
    pub effective_mode: Mode,
    pub inheritance_reason: InheritanceReason,
    pub warnings: Vec<String>,
    pub detected_service: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingPhase {
    #[default]
    Idle,
    Starting,
    Recording,
    Paused,
    Finalizing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Milestone {
    AudioSaved,
    Transcribing,
    Diarizing,
    Summarizing,
    Ready,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecordingStateDto {
    pub phase: RecordingPhase,
    pub meeting_id: Option<Uuid>,
    pub meeting_title: Option<String>,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub mic_muted: bool,
    pub mic_level: f32,
    pub system_level: f32,
    pub channel_warnings: Vec<String>,
    /// Stages actually observed, in order. No synthetic AI progress.
    pub milestones: Vec<Milestone>,
    pub eta_secs: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioDeviceDto {
    pub id: String,
    pub name: String,
    pub channel: Channel,
    pub is_default: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyScope {
    #[default]
    Summary,
    MergedDocument,
    DecisionsAndTasks,
    Transcript,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyFormat {
    #[default]
    Markdown,
    Plain,
    Messenger,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SummaryCandidate {
    pub template_id: String,
    pub current_text: String,
    pub candidate_text: String,
    pub diff_hunks: Vec<DiffHunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncConflictDto {
    pub source: String,
    pub copy: String,
    pub mine: String,
    pub theirs: String,
    pub diff_hunks: Vec<DiffHunk>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// One-based positions, including displayed context.
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "snake_case")]
pub enum DiffLine {
    Unchanged(String),
    Added(String),
    Removed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskDto {
    pub meeting_id: Uuid,
    pub meeting_title: String,
    pub line: usize,
    pub text: String,
    pub owner: String,
    pub requester: String,
    pub due: Option<NaiveDate>,
    pub due_text: String,
    pub completed: bool,
    pub issue_url: Option<String>,
}

impl From<notetaker_core::Task> for TaskDto {
    fn from(task: notetaker_core::Task) -> Self {
        Self {
            meeting_id: task.meeting_id,
            meeting_title: task.meeting_title,
            line: task.line,
            text: task.text,
            owner: task.owner,
            requester: task.requester,
            due: task.due,
            due_text: task.due_text,
            completed: task.completed,
            issue_url: task.issue_url,
        }
    }
}

pub type PersonDto = notetaker_core::Person;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeriesDto {
    pub id: String,
    pub title: String,
    pub meetings: Vec<MeetingRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingRef {
    pub id: Uuid,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub mode: Mode,
}

impl From<&MeetingMeta> for MeetingRef {
    fn from(meta: &MeetingMeta) -> Self {
        Self {
            id: meta.id,
            title: meta.title.clone(),
            started_at: meta.started_at,
            mode: meta.mode,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MeetingBriefDto {
    pub open_commitments: Vec<TaskDto>,
    pub previous_decisions: Vec<String>,
    pub attendees: Vec<String>,
    pub source_meetings: Vec<MeetingRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DigestDto {
    pub start_inclusive: NaiveDate,
    pub end_inclusive: NaiveDate,
    pub folder: Option<String>,
    pub meeting_count: usize,
    pub markdown: String,
    pub filter_stamp: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrivacySummaryDto {
    pub audio_storage: String,
    pub transcription: String,
    pub ai_processing: String,
    pub library_sync: String,
    pub ktalk_access: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadinessItem {
    pub label: String,
    pub ready: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DemoMeeting {
    pub meeting: MeetingDetail,
    pub tasks: Vec<TaskDto>,
}
