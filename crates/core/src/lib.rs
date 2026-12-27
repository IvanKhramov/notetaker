//! Meeting files are the source of truth; the SQLite search index is disposable.
pub mod analytics;
pub mod cascade;
pub mod chapters;
pub use analytics::{MeetingAnalytics, SpeakerAnalytics, analyze_meeting};
pub use chapters::{Chapter, derive_chapters};
mod attachments;
mod brief;
mod chat_store;
pub mod dictation;
mod export_bundle;
pub mod folders;
mod people;
pub mod sharing;
pub use people::{PeopleEdits, Person, person_from_name, resolve_people};
pub mod relations;
pub mod replay;
pub use relations::{RelatedMeeting, TopicMention, build_topic_timeline, find_related_meetings};
pub use replay::{ReplayStats, replay_library, replay_meeting};
mod relationships;
pub use relationships::{CarryOver, MeetingSummary, PersonPage, Series, decisions};
mod digest;
pub use digest::{Digest, DigestFilter, DigestPeriod};
mod audio_export;
pub mod calendar;
pub mod embedding;
mod excerpt;
mod export;
pub use audio_export::AudioChannel;
pub mod local_llm;
pub mod policy;
pub mod report_export;
pub use excerpt::plain_excerpt;
mod identity;
mod index;
pub use index::SearchFilter;
mod semantic;
pub use identity::configured_user_name;
pub use semantic::{
    Anchor, Chunk, Embedder, SearchMode, SemanticProgress, dot_blob, meeting_chunks,
};
mod model;
mod paths;
pub mod prosody;
pub use paths::{display_path, display_text};
mod speakers;
mod storage;
mod tasks;
pub use tasks::{Task, TaskLine, parse_task_lines, parse_tasks, person_matches, resolve_due};
mod vocabulary;
mod voices;
pub use chat_store::{
    AnalysisRecord, CHAT_SCHEMA_VERSION, ChatCitation, ChatEntry, ChatHistory, ChatHistoryScope,
};
pub use export::{ExportFormat, format_timestamp};
pub use export_bundle::{
    ArtifactContent, BUNDLE_SCHEMA_VERSION, ExportArtifact, ExportSelection, LibraryExportPlan,
    LibraryManifestEntry, MeetingBundleJson, build_library_artifacts, build_meeting_artifacts,
};
pub use model::{SpeakerIdentity, SpeakerNameSource, VoiceRecognition};
pub use speakers::{MergeUndo, SpeakerStats, SpeakerTimeline, TimelineSegment};
pub use vocabulary::{
    GlossaryDoc, Vocabulary, VocabularyPreset, builtin_presets, normalize_russian_itn,
    parse_glossary_doc, serialize_glossary_doc,
};
pub use voices::{
    AUTOMATIC_MARGIN, AUTOMATIC_THRESHOLD, SpeakerEdit, SpeakerEditResult, SpeakerUndo,
};
pub use voices::{MeetingVoices, SELF_THRESHOLD, VOICE_MODEL, Voice, VoiceLibrary, cosine};
pub use voices::{VOICE_NAME_TAKEN, VoiceEvidence, VoiceSample};

pub use attachments::{attachment_image_path, attachment_references, markdown_images};
pub use index::Hit;
pub use model::{
    Bookmark, CaptureIssue, Channel, MeetingMeta, Mode, SCHEMA_VERSION, Segment, Source, SpeakerId,
    SummaryStamp, TitleSource, Transcript, migrate_transcript,
};
pub use storage::{Library, Meeting, Revision, Versioned, read_sidecar};

/// Errors from meeting storage, schema validation, or the rebuildable index.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Транскрипт изменился после сверки, отмена недоступна")]
    TranscriptUndoChanged,
    #[error("Не удалось изменить название: {0}")]
    TitleEdit(String),
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid meeting YAML: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("invalid transcript JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported transcript schema version {0}")]
    UnsupportedVersion(u32),
    #[error("unsupported prosody schema version {0}")]
    UnsupportedProsodyVersion(u32),
    #[error("SQLite index operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Conflict: {path} changed on disk; local version saved to {local}")]
    Conflict {
        path: std::path::PathBuf,
        local: std::path::PathBuf,
    },
    #[error("Поиск по смыслу: {0}")]
    Embedding(String),
    #[error("invalid index data: {0}")]
    InvalidIndex(String),
    #[error("task edit failed: {0}")]
    TaskEdit(String),
    #[error("speaker edit failed: {0}")]
    SpeakerEdit(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod relationships_tests;

pub mod app_config;
