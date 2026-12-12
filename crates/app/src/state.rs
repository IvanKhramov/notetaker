//! Window-independent state and transitions; rendering lives in ui.rs.
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::mpsc::{Receiver, Sender},
    time::{Duration, Instant},
};

use notetaker_asr_proto::CancellationHandle;
use notetaker_capture::{CaptureEvent, Inventory};
use notetaker_core::{Channel, Meeting, Mode, Transcript};
use notetaker_pipeline::{PipelineEvent, StopHandle};
use uuid::Uuid;

use crate::{
    config::{LlmSettings, Settings},
    detection::{CallPrompt, Monitor, proposal},
    worker::{
        self, Command, DocumentData, Event, Fields, ListRequest, MeetingRow, RecordRequest, Save,
    },
};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Notes,
    #[default]
    Enhanced,
    Transcript,
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Starting,
    Recording,
    Finalizing,
}
pub struct RecordingStatus {
    pub text: String,
    pub warning: bool,
    pub progress: Option<(usize, usize)>,
}
#[derive(Default)]
pub struct Recording {
    pub phase: Phase,
    pub assist: crate::live::Assist,
    pub importing: bool,
    pub process_id: Option<u32>,
    pub process_birth: Option<u64>,
    pub call_id: Option<(u32, u64)>,
    pub call_ended: bool,
    pub call_end_suppressed: bool,
    pub path: Option<PathBuf>,
    pub started: Option<Instant>,
    pub stopped: Option<Duration>,
    pub stop: Option<StopHandle>,
    pub stop_requested: bool,
    pub lag: f64,
    pub live_disabled: bool,
    pub fallback: bool,
    pub capture_incomplete: bool,
    pub progress: Option<(usize, usize)>,
    /// First final-pass progress seen and when, to estimate the time left.
    progress_origin: Option<(Instant, usize)>,
    pub messages: VecDeque<String>,
    /// Latest peak of the microphone and of the system audio, 0..1.
    pub levels: [f32; 2],
    recovering: [bool; 2],
    lost: [bool; 2],
    /// Since when each channel has delivered digital silence.
    silent_since: [Option<Instant>; 2],
    audio_warnings: AudioWarnings,
}
impl Recording {
    pub fn busy(&self) -> bool {
        self.phase != Phase::Idle
    }
    pub fn elapsed(&self) -> Duration {
        self.stopped
            .unwrap_or_else(|| self.started.map_or(Duration::ZERO, |start| start.elapsed()))
    }
    /// Loudest channel right now, for the recording indicator.
    pub fn level(&self) -> f32 {
        self.levels[0].max(self.levels[1])
    }
    pub(crate) fn silent_channels(&self) -> [bool; 2] {
        [0, 1].map(|i| {
            self.silent_since[i].is_some_and(|since| {
                since.elapsed() >= Duration::from_secs(if i == 0 { 20 } else { 120 })
            })
        })
    }
    /// What to tell the user when a channel stays silent during a recording.
    pub fn silence_notice(&self) -> Option<&'static str> {
        if self.phase != Phase::Recording {
            return None;
        }
        match self.silent_channels() {
            [true, true] => Some("Микрофон молчит · Нет звука собеседников"),
            [true, false] => Some("Микрофон молчит"),
            [false, true] => Some("Нет звука собеседников"),
            _ => None,
        }
    }
    pub fn status(&self) -> Option<RecordingStatus> {
        let text = match self.phase {
            Phase::Idle => return None,
            Phase::Starting if self.importing => "Открываю аудиофайл".into(),
            Phase::Starting => "Начинаю запись".into(),
            Phase::Recording if self.lost[0] => "Запись · Микрофон не записывается".into(),
            Phase::Recording if self.lost[1] => "Запись · Звук собеседников не записывается".into(),
            Phase::Recording if self.recovering[0] => {
                "Запись · Микрофон потерян, переподключаю".into()
            }
            Phase::Recording if self.recovering[1] => {
                "Запись · Звук собеседников потерян, переподключаю".into()
            }
            Phase::Recording => self.silence_notice().map_or_else(
                || "Идёт запись".into(),
                |notice| format!("Запись · {notice}"),
            ),
            Phase::Finalizing => match self.progress {
                Some((done, total)) => format!("Распознаю запись: {done} из {total}"),
                None if self.importing => "Распознаю аудиофайл".into(),
                None => "Завершаю запись".into(),
            },
        };
        Some(RecordingStatus {
            text,
            warning: self.phase == Phase::Recording
                && (self.lost.iter().any(|v| *v)
                    || self.recovering.iter().any(|v| *v)
                    || self.silence_notice().is_some()),
            progress: (self.phase == Phase::Finalizing)
                .then_some(self.progress)
                .flatten(),
        })
    }
    /// Time left in the final pass, from the pace since the first progress event.
    pub fn remaining(&self) -> Option<Duration> {
        let (done, total) = self.progress?;
        let (since, first) = self.progress_origin?;
        let advanced = done.checked_sub(first).filter(|n| *n > 0)? as u32;
        Some(since.elapsed() / advanced * total.saturating_sub(done) as u32)
    }
    /// Why a new recording cannot start right now, in the user's words.
    pub fn busy_reason(&self) -> Option<String> {
        let text = match self.phase {
            Phase::Idle => return None,
            Phase::Starting | Phase::Recording if self.importing => "Идёт импорт аудиофайла".into(),
            Phase::Starting | Phase::Recording => {
                "Идёт запись. Новая начнётся после её остановки".into()
            }
            Phase::Finalizing => {
                let mut text = format!(
                    "Распознаю предыдущую запись{}",
                    self.progress
                        .map(|(done, total)| format!(": {done} из {total}"))
                        .unwrap_or_default()
                );
                if let Some(left) = self.remaining() {
                    text.push_str(&format!(
                        ", осталось около {}",
                        crate::wording::minutes_left(left)
                    ));
                }
                text
            }
        };
        Some(text)
    }
    pub fn message(&mut self, text: String) {
        if self.messages.len() == 8 {
            self.messages.pop_front();
        }
        self.messages.push_back(text);
    }
    pub fn apply(&mut self, event: &PipelineEvent) {
        match event {
            PipelineEvent::Lag { seconds } => self.lag = *seconds,
            PipelineEvent::Levels { mic, system } => {
                self.levels = [*mic, *system];
                for (level, since) in self.levels.iter().zip(&mut self.silent_since) {
                    // About -66 dBFS: below any real microphone noise floor.
                    if *level > 0.0005 {
                        *since = None;
                    } else {
                        since.get_or_insert_with(Instant::now);
                    }
                }
            }
            PipelineEvent::LiveDisabled => self.live_disabled = true,
            PipelineEvent::Warning(message) => self.message(message.clone()),
            PipelineEvent::CaptureIssue(issue) => {
                self.capture_incomplete = true;
                self.message(format!(
                    "Неполный захват {} с {}: {}",
                    speaker(issue.channel),
                    timestamp(issue.from_ms),
                    issue.reason
                ));
            }
            PipelineEvent::FinalPassProgress { completed, total } => {
                if self.stopped.is_none() {
                    self.stopped = Some(self.elapsed());
                }
                self.phase = Phase::Finalizing;
                self.progress = Some((*completed, *total));
                self.progress_origin
                    .get_or_insert_with(|| (Instant::now(), *completed));
            }
            PipelineEvent::CaptureEvent(CaptureEvent::Fallback { .. }) => {
                self.fallback = true;
                self.message("Переключение на весь системный звук".into());
            }
            PipelineEvent::CaptureEvent(CaptureEvent::Recovery { channel, restored }) => {
                let index = if *channel == notetaker_capture::Channel::Mic {
                    0
                } else {
                    1
                };
                if self.lost[index] {
                    return;
                }
                self.recovering[index] = !restored;
                if *restored {
                    self.silent_since[index] = None;
                }
            }
            PipelineEvent::CaptureEvent(
                CaptureEvent::Error { channel, .. }
                | CaptureEvent::Stopped { channel }
                | CaptureEvent::PermissionDenied { channel },
            ) => {
                if self.phase == Phase::Recording {
                    let index = if *channel == notetaker_capture::Channel::Mic {
                        0
                    } else {
                        1
                    };
                    self.lost[index] = true;
                    self.recovering[index] = false;
                }
            }
            PipelineEvent::Error(_) => {}
            PipelineEvent::CaptureEvent(
                CaptureEvent::Discontinuity { .. } | CaptureEvent::TimestampError { .. },
            ) => self.audio_warnings.pending += 1,
            PipelineEvent::AutoStopped => {
                if self.stopped.is_none() {
                    self.stopped = Some(self.elapsed());
                }
                self.phase = Phase::Finalizing;
                self.message("Запись остановлена: долгая тишина".into());
            }
            // Finished means the pipeline is done; RecordDone follows wait() and
            // the final reload. Keep editing locked until that reload arrives.
            PipelineEvent::Finished { .. }
            | PipelineEvent::LiveSegments(_)
            | PipelineEvent::LiveSpeakers(_) => {}
        }
    }
    pub fn request_stop(&mut self) {
        self.assist.schedule.stop();
        self.stop_requested = true;
        if let Some(stop) = &self.stop {
            stop.stop();
            self.stopped = Some(self.elapsed());
            self.phase = Phase::Finalizing;
        }
    }
}

#[derive(Default)]
struct AudioWarnings {
    last: Option<Instant>,
    pending: u64,
}
impl AudioWarnings {
    fn take(&mut self, now: Instant) -> Option<u64> {
        if self.pending == 0
            || self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(30))
        {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

#[derive(Clone)]
pub struct TitleUndo {
    pub meeting: notetaker_core::Meeting,
    pub previous: String,
    pub generated: String,
}

pub struct SummaryStatus {
    changed_at: Instant,
    template: String,
    input: String,
    stale: bool,
    notice: Option<String>,
}

pub struct Document {
    pub speaker_ui: crate::speakers::SpeakerUi,
    pub series_busy: bool,
    pub attachments_pending: usize,
    pub notes_cursor: Option<std::ops::Range<usize>>,
    pub inserted_cursor: Option<usize>,
    pub data: DocumentData,
    pub dirty: Fields,
    pub saving: bool,
    pub changed_at: Instant,
    pub generation: Option<String>,
    pub template: String,
    pub template_pending: bool,
    pub summary_status: Option<SummaryStatus>,
}
impl Document {
    pub(crate) fn new(data: DocumentData) -> Self {
        let template = data
            .meta
            .template
            .clone()
            .unwrap_or_else(|| "general".into());
        Self {
            speaker_ui: Default::default(),
            series_busy: false,
            attachments_pending: 0,
            notes_cursor: None,
            inserted_cursor: None,
            data,
            dirty: Fields::default(),
            saving: false,
            changed_at: Instant::now(),
            generation: None,
            template,
            template_pending: false,
            summary_status: None,
        }
    }
    pub fn changed(&mut self) {
        self.changed_at = Instant::now();
    }
    fn merge_live(&mut self, live: &Transcript) {
        for segment in &live.segments {
            if let Some(own) = self
                .data
                .transcript
                .segments
                .iter_mut()
                .find(|s| s.id == segment.id)
            {
                // A delayed text delta must not undo an already assigned live voice.
                if own.source == notetaker_core::Source::Live && segment.speaker.0 != "them" {
                    own.speaker = segment.speaker.clone();
                }
            } else {
                self.data.transcript.segments.push(segment.clone());
            }
        }
        for (id, mark) in &live.voice_recognitions {
            if !self.data.transcript.speaker_names.contains_key(id)
                && !self.data.transcript.voice_rejected.contains(id)
            {
                self.data
                    .transcript
                    .voice_recognitions
                    .insert(id.clone(), mark.clone());
            }
        }
        for (id, name) in &live.speaker_suggestions {
            if !self.data.transcript.speaker_names.contains_key(id)
                && !self.data.transcript.voice_rejected.contains(id)
            {
                self.data
                    .transcript
                    .speaker_suggestions
                    .insert(id.clone(), name.clone());
            }
        }
        self.data.transcript.segments.sort_by_key(|s| s.start_ms);
        notetaker_pipeline::suppress_echo(&mut self.data.transcript.segments);
        self.speaker_ui.invalidate_transcript();
        self.summary_status = None;
    }
    pub fn summary_stale(&mut self) -> bool {
        let Some(stamp) = &self.data.meta.summary else {
            return false;
        };
        if let Some(status) = &self.summary_status
            && status.changed_at == self.changed_at
            && status.template == self.template
            && status.input == stamp.input
        {
            return status.stale;
        }
        let stale = stamp.stale(&self.data.notes, &self.data.transcript, &self.template);
        let notice = stale.then(|| {
            match stamp.changed_parts(&self.data.notes, &self.data.transcript, &self.template) {
                Some(parts) if !parts.is_empty() => {
                    format!("Изменения после конспекта: {}", parts.join(", "))
                }
                _ => "Исходные данные конспекта изменились".into(),
            }
        });
        self.summary_status = Some(SummaryStatus {
            changed_at: self.changed_at,
            template: self.template.clone(),
            input: stamp.input.clone(),
            stale,
            notice,
        });
        stale
    }
    pub fn summary_stale_notice(&mut self) -> Option<&str> {
        if !self.summary_stale() {
            return None;
        }
        self.summary_status
            .as_ref()
            .and_then(|status| status.notice.as_deref())
    }
    fn save(&mut self) -> Option<Save> {
        if self.saving || self.speaker_ui.busy || self.attachments_pending > 0 || !self.dirty.any()
        {
            return None;
        }
        let save = Save {
            meeting: self.data.meeting.clone(),
            revisions: self.data.revisions,
            notes: self.dirty.notes.then(|| self.data.notes.clone()),
            enhanced: self.dirty.enhanced.then(|| self.data.enhanced.clone()),
            transcript: self.dirty.transcript.then(|| self.data.transcript.clone()),
        };
        self.dirty = Fields::default();
        self.saving = true;
        Some(save)
    }
}

struct ProsodyJob {
    path: PathBuf,
    id: Uuid,
    cancel: CancellationHandle,
}

// A provider depends only on the applied AI settings and the effective mode.
// Cache failures too, including invalid or non-loopback configurations.
#[derive(Default)]
pub(crate) struct ActiveLlm {
    settings: LlmSettings,
    local: OnceCell<Result<notetaker_llm::ProviderConfig, String>>,
    hybrid: OnceCell<Result<notetaker_llm::ProviderConfig, String>>,
}
impl std::ops::Deref for ActiveLlm {
    type Target = LlmSettings;
    fn deref(&self) -> &Self::Target {
        &self.settings
    }
}
impl std::ops::DerefMut for ActiveLlm {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.local.take();
        self.hybrid.take();
        &mut self.settings
    }
}

#[derive(PartialEq)]
struct RecordingModeKey {
    library: PathBuf,
    request: u64,
    folder: Option<String>,
    mode: Mode,
    edited: bool,
    event: Option<notetaker_core::calendar::CalendarEvent>,
    brief_mode: Option<Mode>,
}
struct RecordingModeCheck {
    key: RecordingModeKey,
    pending: Option<Receiver<Result<Mode, String>>>,
    result: Option<Result<Mode, String>>,
}

pub struct AppState {
    pub ktalk: crate::ktalk::State,
    pub view_revision: u64,
    pub settings: Settings,
    pub settings_draft: Settings,
    pub llm_draft: LlmSettings,
    pub(crate) llm: ActiveLlm,
    recording_mode_check: Option<RecordingModeCheck>,
    pub(crate) llm_configured: bool,
    pub connections: crate::ai::Connections,
    pub chat: crate::chat::Panel,
    pub folder_filter: Option<String>,
    pub tag_filter: Option<String>,
    pub tasks_open: bool,
    pub tasks: Vec<notetaker_core::Task>,
    pub tasks_busy: bool,
    pub task_target: Option<(PathBuf, usize)>,
    pub brief: Option<notetaker_llm::Brief>,
    pub brief_open: bool,
    pub save_brief: bool,
    pub draft_busy: bool,
    pub draft_cancel: notetaker_llm::Cancellation,
    pub followup_open: bool,
    pub followup_text: String,
    pub followup_path: Option<PathBuf>,
    pub followup_kind: notetaker_llm::FollowupKind,
    pub calendar_reminder: Option<(String, chrono::DateTime<chrono::Utc>)>,
    reminded_events: HashSet<(String, chrono::DateTime<chrono::Utc>)>,
    pub calendar_events: Vec<notetaker_core::calendar::CalendarEvent>,
    pub calendar_revision: u64,
    pub calendar_secrets: HashMap<String, String>,
    pub calendar_busy: bool,
    pub calendar_reports: Vec<notetaker_llm::calendar::SubscriptionStatus>,
    pub calendar_error: Option<String>,
    pub calendar_checked: Option<Instant>,
    calendar_generation: u64,
    prefilled_title: Option<String>,
    selected_event: Option<notetaker_core::calendar::CalendarEvent>,
    pub generation_cancel: notetaker_llm::Cancellation,
    pending_summary: Option<PathBuf>,
    pub skipped_summaries: HashMap<PathBuf, String>,
    pub ready: bool,
    pub settings_pending: bool,
    pub settings_autosave: crate::autosave::Autosave,
    settings_secrets_sent: HashMap<String, String>,
    pending_ai: VecDeque<crate::ai::Action>,
    pub rows: Vec<MeetingRow>,
    pub query: String,
    pub semantic_enabled: bool,
    pub semantic_ready: bool,
    pub semantic_running: bool,
    semantic_dirty: bool,
    pub semantic_progress: Option<notetaker_core::SemanticProgress>,
    pub semantic_note: Option<String>,
    pub search_target: Option<(PathBuf, notetaker_core::Anchor)>,
    pub query_changed: Option<Instant>,
    pub listing: bool,
    request: u64,
    pub documents: HashMap<PathBuf, Document>,
    loading: HashMap<PathBuf, Meeting>,
    pub load_error: Option<(Meeting, String)>,
    prosody_running: Option<ProsodyJob>,
    prosody_pending: Option<PathBuf>,
    prosody_errors: HashMap<PathBuf, String>,
    pub selected: Option<PathBuf>,
    pub tab: Tab,
    pub recording: Recording,
    pub call_prompt: Option<CallPrompt>,
    pub permissions: crate::permissions::Access,
    detector: Monitor,
    pub inventory: Inventory,
    pub inventory_pending: bool,
    pub inventory_error: Option<String>,
    pub title: String,
    pub record_model: String,
    pub record_mode: notetaker_core::Mode,
    pub record_mode_edited: bool,
    pub process_id: Option<u32>,
    pub record_microphone_id: Option<String>,
    pub record_source_guard: Option<notetaker_core::app_config::RecordingOptions>,
    pub record_options_pending: Option<(notetaker_core::app_config::RecordingOptions, bool)>,
    pub record_dialog_requested: bool,
    pub record_options_notice: Option<String>,
    pub record_source_missing: bool,
    pub templates: Vec<(String, String)>,
    pub enhancing: Option<PathBuf>,
    pub voices: notetaker_core::VoiceLibrary,
    pub downloading: bool,
    pub quickstart: crate::quickstart::Runtime,
    asr_calibration: Option<(
        notetaker_asr_proto::CancellationHandle,
        std::thread::JoinHandle<()>,
    )>,
    asr_calibration_checked: Option<Instant>,
    pub download_messages: VecDeque<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub notices: Vec<(crate::theme::ToastLevel, String)>,
    pub title_changes: VecDeque<TitleUndo>,
    pub exported: VecDeque<PathBuf>,
    pub status: String,
    pub exit_requested: bool,
    pub shutdown: crate::shutdown::Shutdown,
    tx: Sender<Command>,
    rx: Receiver<Event>,
}
impl AppState {
    #[cfg(test)]
    pub(crate) fn test_channels(tx: Sender<Command>, rx: Receiver<Event>) -> Self {
        let mut state = Self::with_channels(tx, rx);
        state.permissions.query = || [notetaker_capture::Permission::Unknown; 2];
        state
    }
    pub fn new() -> Self {
        let (tx, rx) = worker::spawn();
        let mut state = Self::with_channels(tx, rx);
        state.detector.start();
        state
    }
    fn with_channels(tx: Sender<Command>, rx: Receiver<Event>) -> Self {
        let settings = Settings::default();
        Self {
            view_revision: 0,
            settings: settings.clone(),
            settings_draft: settings.clone(),
            llm_draft: LlmSettings::default(),
            llm: ActiveLlm::default(),
            recording_mode_check: None,
            llm_configured: false,
            connections: crate::ai::Connections::default(),
            chat: Default::default(),
            folder_filter: None,
            tag_filter: None,
            tasks_open: false,
            tasks: Vec::new(),
            tasks_busy: false,
            task_target: None,
            brief: None,
            brief_open: false,
            save_brief: true,
            draft_busy: false,
            draft_cancel: Default::default(),
            followup_open: false,
            followup_text: String::new(),
            followup_path: None,
            followup_kind: notetaker_llm::FollowupKind::Team,
            calendar_reminder: None,
            reminded_events: HashSet::new(),
            calendar_events: Vec::new(),
            calendar_revision: 0,
            calendar_secrets: HashMap::new(),
            calendar_busy: false,
            calendar_reports: Vec::new(),
            calendar_error: None,
            calendar_checked: None,
            calendar_generation: 0,
            prefilled_title: None,
            selected_event: None,
            generation_cancel: notetaker_llm::Cancellation::default(),
            pending_summary: None,
            skipped_summaries: HashMap::new(),
            ready: false,
            settings_pending: false,
            settings_autosave: Default::default(),
            settings_secrets_sent: Default::default(),
            pending_ai: Default::default(),
            rows: Vec::new(),
            query: String::new(),
            semantic_enabled: false,
            semantic_ready: false,
            semantic_running: false,
            semantic_dirty: false,
            semantic_progress: None,
            semantic_note: None,
            search_target: None,
            query_changed: None,
            listing: false,
            request: 0,
            documents: HashMap::new(),
            prosody_running: None,
            prosody_pending: None,
            prosody_errors: HashMap::new(),
            loading: HashMap::new(),
            load_error: None,
            selected: None,
            ktalk: Default::default(),
            tab: Tab::Enhanced,
            recording: Recording::default(),
            call_prompt: None,
            permissions: Default::default(),
            detector: Monitor::default(),
            inventory: Inventory::default(),
            inventory_pending: false,
            inventory_error: None,
            title: String::new(),
            record_model: settings.model,
            record_mode: settings.mode,
            record_mode_edited: false,
            process_id: None,
            record_microphone_id: None,
            record_source_guard: None,
            record_options_pending: None,
            record_dialog_requested: false,
            record_options_notice: None,
            record_source_missing: false,
            templates: vec![("general".into(), "Общий".into())],
            enhancing: None,
            voices: Default::default(),
            downloading: false,
            quickstart: Default::default(),
            asr_calibration: None,
            asr_calibration_checked: None,
            download_messages: VecDeque::new(),
            error: None,
            warnings: Vec::new(),
            notices: Vec::new(),
            title_changes: VecDeque::new(),
            exported: VecDeque::new(),
            status: "Открываем библиотеку…".into(),
            exit_requested: false,
            shutdown: Default::default(),
            tx,
            rx,
        }
    }
    pub fn send(&mut self, command: Command) {
        if let Command::Ai(action) = command {
            if matches!(
                action.operation,
                crate::ai::Operation::Default | crate::ai::Operation::Save
            ) {
                self.pending_ai
                    .retain(|pending| pending.index != action.index);
                self.pending_ai.push_back(action);
                self.poll_settings(Instant::now());
                return;
            }
            return self.send_now(Command::Ai(action));
        }
        self.send_now(command);
    }
    fn send_now(&mut self, command: Command) {
        if matches!(
            &command,
            Command::Record(_)
                | Command::Import { .. }
                | Command::Retranscribe { .. }
                | Command::RecomputeProsody { .. }
                | Command::Ktalk(..)
                | Command::Download(..)
                | Command::Settings { .. }
        ) {
            self.stop_asr_calibration();
        }
        let selecting_ai = matches!(&command, Command::Ai(action) if matches!(action.operation, crate::ai::Operation::Default | crate::ai::Operation::Save));
        if selecting_ai {
            self.settings_pending = true;
        }
        if self.tx.send(command).is_err() {
            if selecting_ai {
                self.settings_pending = false;
            }
            self.error = Some("Фоновый поток завершился; перезапустите приложение".into());
        }
    }

    fn stop_asr_calibration(&mut self) {
        if let Some((cancel, _job)) = self.asr_calibration.take() {
            cancel.cancel();
            self.asr_calibration_checked = None;
        }
    }

    pub(crate) fn poll_asr_calibration(&mut self, ctx: &eframe::egui::Context) {
        if !cfg!(any(
            windows,
            all(target_os = "macos", target_arch = "aarch64")
        )) {
            return;
        }
        if self
            .asr_calibration
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
        {
            self.stop_asr_calibration();
            self.asr_calibration_checked = Some(Instant::now());
        }
        if self.exit_requested
            || self.recording.busy()
            || self.ktalk.busy
            || self.quickstart.probe_busy
            || self.prosody_running.is_some()
            || self.documents.values().any(|doc| doc.speaker_ui.busy)
            || self.enhancing.is_some()
            || self.semantic_running
            || self.chat.busy
            || self.settings_pending
            || self.downloading
            || self.settings.asr_acceleration != notetaker_asr_proto::Provider::Auto
        {
            self.stop_asr_calibration();
            return;
        }
        if !self.ready || !self.quickstart.models.speech_ready(&self.settings.model) {
            return;
        }
        // The optional Windows worker may arrive while the app is in the tray.
        let interval = Duration::from_secs(30);
        let now = Instant::now();
        let delay = self
            .asr_calibration_checked
            .map_or(Duration::ZERO, |checked| {
                interval.saturating_sub(now.saturating_duration_since(checked))
            });
        ctx.request_repaint_after(if delay.is_zero() { interval } else { delay });
        if self.asr_calibration.is_some() || !delay.is_zero() {
            return;
        }
        self.asr_calibration_checked = Some(now);
        let Ok(mut config) = notetaker_pipeline::AsrConfig::new(&self.settings.model) else {
            return;
        };
        config.num_threads = self.settings.asr_threads;
        let Some(calibration) = config
            .calibration()
            .filter(|calibration| calibration.needs_measurement())
        else {
            return;
        };
        let models = self.settings.models_path();
        let cancel = notetaker_asr_proto::CancellationHandle::default();
        let task_cancel = cancel.clone();
        let job = std::thread::spawn(move || {
            if calibration
                .run(&config, &models, &task_cancel, worker::background_process)
                .is_err()
                && !task_cancel.is_cancelled()
            {
                notetaker_runtime::diagnostics::event("ASR calibration failed");
            }
            worker::wake_ui();
        });
        self.asr_calibration = Some((cancel, job));
    }
    pub fn attach(&mut self, inputs: Vec<crate::attachments::ImageInput>) {
        if inputs.is_empty() || self.settings_pending || self.exit_requested {
            return;
        }
        let Some(document) = self
            .selected
            .as_ref()
            .and_then(|path| self.documents.get_mut(path))
        else {
            return;
        };
        if document.series_busy {
            return;
        }
        let command = Command::Attach {
            meeting: document.data.meeting.clone(),
            inputs,
            anchor: crate::attachments::InsertAt {
                notes: document.data.notes.clone(),
                cursor: document.notes_cursor.clone(),
            },
        };
        document.attachments_pending += 1;
        if self.tx.send(command).is_err() {
            document.attachments_pending -= 1;
            self.error = Some("Фоновый поток завершился; перезапустите приложение".into());
        }
    }
    pub fn start_semantic_index(&mut self) {
        if self.exit_requested {
            return;
        }
        if !self.settings.semantic_search && self.llm.embeddings.provider.is_empty() {
            return;
        }
        if self.semantic_running {
            self.semantic_dirty = true;
            return;
        }
        let config =
            notetaker_llm::Config::parse(&toml::to_string(&self.llm.settings).unwrap_or_default())
                .ok();
        if !self.semantic_running && notetaker_llm::search::configured(config.as_ref()) {
            self.semantic_running = true;
            self.send(Command::SemanticIndex {
                root: self.settings.library.clone(),
                cancel: self.shutdown.cancel.clone(),
            });
        }
    }
    pub fn select_anchor(&mut self, meeting: Meeting, anchor: Option<notetaker_core::Anchor>) {
        if let Some(anchor) = anchor {
            self.tab = match anchor {
                notetaker_core::Anchor::Notes { .. } => Tab::Notes,
                notetaker_core::Anchor::Summary { .. } => Tab::Enhanced,
                notetaker_core::Anchor::Transcript { .. } => Tab::Transcript,
            };
            self.search_target = Some((meeting.path().to_owned(), anchor));
        }
        self.select(meeting);
    }
    pub fn refresh(&mut self) {
        self.start_semantic_index();
        self.refresh_results();
    }
    pub fn refresh_results(&mut self) {
        if self.exit_requested {
            return;
        }
        self.request += 1;
        self.listing = true;
        self.query_changed = None;
        self.send(Command::List(ListRequest {
            cancel: self.shutdown.cancel.clone(),
            root: self.settings.library.clone(),
            query: self.query.clone(),
            semantic: self.semantic_enabled && self.semantic_ready,
            filter: notetaker_core::SearchFilter {
                folder: self.folder_filter.clone(),
                tag: self.tag_filter.clone(),
                ..Default::default()
            },
            request: self.request,
        }));
    }
    pub fn insert_series_context(&mut self, previous: uuid::Uuid) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let Some(doc) = self.documents.get_mut(&path) else {
            return;
        };
        if doc.saving
            || doc.speaker_ui.busy
            || doc.attachments_pending > 0
            || doc.dirty.any()
            || self.enhancing.is_some()
            || self.recording.busy()
        {
            return;
        }
        doc.series_busy = true;
        doc.saving = true;
        doc.speaker_ui.busy = true;
        let command = Command::InsertSeriesContext {
            meeting: doc.data.meeting.clone(),
            previous,
            revision: doc.data.revisions.notes,
        };
        if self.tx.send(command).is_err() {
            self.apply(Event::SeriesContext {
                path,
                result: Err("Фоновый поток завершился; перезапустите приложение".into()),
            });
        }
    }
    pub fn select(&mut self, meeting: Meeting) {
        self.flush();
        let path = meeting.path().to_owned();
        self.tasks_open = false;
        self.load_error = None;
        self.task_target = None;
        self.search_target = self.search_target.take().filter(|(p, _)| p == &path);
        self.selected = Some(path.clone());
        if self.documents.contains_key(&path) {
            self.maybe_recompute_prosody(&path);
        } else {
            self.load_document(meeting);
        }
    }
    pub fn load_document(&mut self, meeting: Meeting) {
        let path = meeting.path().to_owned();
        if self.loading.contains_key(&path) {
            return;
        }
        self.loading.insert(path.clone(), meeting.clone());
        if self.tx.send(Command::Load(meeting)).is_err() {
            self.apply(Event::Loaded {
                path,
                result: Err("Фоновый поток завершился; перезапустите приложение".into()),
            });
        }
    }
    fn maybe_recompute_prosody(&mut self, path: &std::path::Path) {
        if self.prosody_errors.contains_key(path)
            || !self.can_prepare_audio(false)
            || self.enhancing.is_some()
            || self.unsaved()
        {
            return;
        }
        if self.prosody_running.is_some() {
            self.prosody_pending = Some(path.to_owned());
            return;
        }
        let Some(doc) = self.documents.get(path) else {
            return;
        };
        let meeting = &doc.data.meeting;
        if !notetaker_pipeline::has_prosody_audio(meeting, &doc.data.transcript) {
            return;
        }
        match meeting.prosody_needs_recompute() {
            Ok(true) => {
                let id = Uuid::now_v7();
                let cancel = CancellationHandle::default();
                if self
                    .tx
                    .send(Command::RecomputeProsody {
                        meeting: meeting.clone(),
                        id,
                        cancel: cancel.clone(),
                    })
                    .is_ok()
                {
                    self.prosody_running = Some(ProsodyJob {
                        path: path.to_owned(),
                        id,
                        cancel,
                    });
                } else {
                    self.prosody_failed(
                        path.to_owned(),
                        "Фоновый поток завершился; перезапустите приложение".into(),
                    );
                }
            }
            Ok(false) => {}
            Err(error) => self.prosody_failed(path.to_owned(), error.to_string()),
        }
    }
    fn prosody_failed(&mut self, path: PathBuf, error: String) {
        notetaker_runtime::diagnostics::event("prosody recompute failed");
        notetaker_runtime::diagnostics::worker_stderr(&error);
        self.prosody_errors.insert(path, error);
    }
    pub fn prosody_status(&self, path: &std::path::Path) -> Option<Result<(), String>> {
        if self
            .prosody_running
            .as_ref()
            .is_some_and(|job| job.path == path && !job.cancel.is_cancelled())
        {
            Some(Ok(()))
        } else {
            self.prosody_errors.get(path).cloned().map(Err)
        }
    }
    fn cancel_prosody(&self) {
        if let Some(job) = &self.prosody_running {
            job.cancel.cancel();
        }
    }
    pub fn audio_recalculating(&self) -> bool {
        self.documents
            .values()
            .any(|doc| doc.speaker_ui.recalculating)
    }
    pub fn flush(&mut self) {
        let saves: Vec<_> = self
            .documents
            .values_mut()
            .filter_map(Document::save)
            .collect();
        for save in saves {
            self.send(Command::Save(Box::new(save)));
        }
    }
    pub fn rediarize(&mut self, speakers: Option<u32>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if speakers.is_some_and(|n| !(1..=8).contains(&n))
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.enhancing.is_some()
            || self.settings_pending
            || self.documents.values().any(|doc| doc.speaker_ui.busy)
            || self.documents.get(&path).is_none_or(|doc| {
                doc.saving
                    || doc.attachments_pending > 0
                    || !doc.data.meeting.system_audio_path().is_file()
            })
        {
            return;
        }
        // A user action takes priority over the automatic prosody job.
        self.cancel_prosody();
        // Saves are serialized ahead of the command. The worker checks the
        // expected transcript and refuses analysis after a failed/conflicting save.
        self.ktalk_end_undo(&path);
        self.flush();
        self.stop_asr_calibration();
        let document = self.documents.get_mut(&path).expect("selected document");
        document.speaker_ui.busy = true;
        document.speaker_ui.recalculating = true;
        let command = Command::Rediarize {
            meeting: document.data.meeting.clone(),
            expected: document.data.transcript.clone(),
            speakers,
        };
        if self.tx.send(command).is_err() {
            document.speaker_ui.busy = false;
            document.speaker_ui.recalculating = false;
            self.error = Some("Фоновый поток завершился; перезапустите приложение".into());
        }
    }
    pub fn edit_speakers(&mut self, edit: notetaker_core::SpeakerEdit) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.recording.phase == Phase::Recording && self.recording.path.as_ref() == Some(&path) {
            if let Some(document) = self.documents.get_mut(&path) {
                if document.speaker_ui.busy {
                    return;
                }
                let mut updated = document.data.transcript.clone();
                if !notetaker_pipeline::live_speakers::apply_edit(&mut updated, &edit) {
                    return;
                }
                if !self
                    .recording
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.name_live(edit.clone()))
                {
                    self.error =
                        Some("Запись завершается. Назовите говорящего после распознавания.".into());
                    return;
                }
                document.data.transcript = updated;
                document.changed();
                document.speaker_ui.invalidate_transcript();
                document.speaker_ui.busy = true;
                let command = Command::EditSpeakers {
                    live: true,
                    meeting: document.data.meeting.clone(),
                    expected: document.data.transcript.clone(),
                    edit,
                };
                self.send(command);
            }
            return;
        }
        if self.ktalk.editing(&path) {
            return;
        }
        if (self.ktalk.busy || self.ktalk.learning.busy() || self.exit_requested)
            && self.settings.voice_library
            && matches!(&edit,notetaker_core::SpeakerEdit::Rename {speaker,..} if self.documents.get(&path).is_some_and(|document|document.data.transcript.ktalk_sources.contains_key(speaker)))
        {
            self.error = Some("Дождитесь завершения операции Толка".into());
            return;
        }
        if self
            .documents
            .get(&path)
            .is_none_or(|doc| doc.saving || doc.speaker_ui.busy || doc.attachments_pending > 0)
            || self.documents.values().any(|doc| doc.speaker_ui.busy)
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.enhancing.is_some()
            || self.settings_pending
        {
            return;
        }
        self.flush();
        let document = self.documents.get_mut(&path).expect("selected document");
        document.speaker_ui.busy = true;
        if self.settings.voice_library
            && matches!(&edit,notetaker_core::SpeakerEdit::Rename {speaker,..} if document.data.transcript.ktalk_sources.contains_key(speaker))
        {
            let job = crate::ktalk::Job::Name {
                meeting: document.data.meeting.clone(),
                expected: document.data.transcript.clone(),
                edit,
            };
            self.ktalk_job(job);
            return;
        }
        let command = Command::EditSpeakers {
            live: false,
            meeting: document.data.meeting.clone(),
            expected: document.data.transcript.clone(),
            edit,
        };
        if self.tx.send(command).is_err() {
            self.documents
                .get_mut(&path)
                .expect("selected document")
                .speaker_ui
                .busy = false;
            self.error = Some("Фоновый поток завершился; перезапустите приложение".into());
        }
    }
    pub fn unsaved(&self) -> bool {
        self.documents.values().any(|doc| {
            doc.saving || doc.speaker_ui.busy || doc.dirty.any() || doc.attachments_pending > 0
        })
    }
    pub fn prefill_call_title(&mut self) {
        if self.title.trim().is_empty()
            && let Some(title) = self
                .detector
                .current_call(self.process_id)
                .and_then(|call| call.meeting_title.as_ref())
        {
            self.title = title.clone();
            self.prefilled_title = Some(title.clone());
        }
    }
    /// The specific operation that blocks a new recording or import.
    pub fn busy_reason(&self) -> Option<String> {
        if let Some(reason) = self.recording.busy_reason() {
            return Some(reason);
        }
        let reason = if self.settings_pending {
            "Сохраняю настройки"
        } else if self.exit_requested {
            "Приложение закрывается"
        } else if self.quickstart.probe_busy {
            "Идёт проверка звука"
        } else if self.draft_busy {
            "Готовлю черновик"
        } else if self.recording.assist.bookmarks_pending > 0 {
            "Сохраняю закладки"
        } else if self
            .documents
            .values()
            .any(|document| document.speaker_ui.recalculating)
        {
            "Пересчитываю собеседников"
        } else {
            return None;
        };
        Some(reason.into())
    }
    pub fn can_prepare_recording(&self) -> bool {
        self.can_prepare_audio(true)
    }
    pub fn can_prepare_import(&self) -> bool {
        self.can_prepare_audio(false)
    }
    fn can_prepare_audio(&self, microphone: bool) -> bool {
        self.ready
            && (!microphone || self.permissions.blocked().is_none())
            && !self.recording.busy()
            && !self.settings_pending
            && !self.exit_requested
            && !self.quickstart.probe_busy
            && !self.draft_busy
            && self.recording.assist.bookmarks_pending == 0
            && !self.audio_recalculating()
    }
    pub fn open_record_options(&mut self) {
        if self.recording.busy() {
            return;
        }
        self.title.clear();
        self.prefilled_title = None;
        self.record_options_notice = None;
        self.record_source_missing = false;
        self.record_model = self.settings.model.clone();
        self.record_mode = self.settings.mode;
        self.record_mode_edited = false;
        self.record_microphone_id = None;
        self.record_source_guard = None;
        self.process_id = None;
        if let Some(options) = self.settings.last_recording.clone() {
            self.record_model = options.model.clone();
            self.record_mode = options.mode;
            self.record_mode_edited = false;
            self.record_options_pending = Some((options, false));
        }
        self.record_dialog_requested = true;
        self.inventory_pending = true;
        self.send(Command::Inventory);
    }
    pub fn start_quick_recording(&mut self) {
        if !self.can_prepare_recording() || self.record_options_pending.is_some() {
            return;
        }
        let Some(options) = self.settings.last_recording.clone() else {
            self.open_record_options();
            return;
        };
        self.title.clear();
        self.prefilled_title = None;
        self.record_options_notice = None;
        self.record_source_missing = false;
        self.record_model = options.model.clone();
        self.record_mode = options.mode;
        self.record_mode_edited = false;
        self.record_options_pending = Some((options, true));
        self.inventory_pending = true;
        self.send(Command::Inventory);
    }
    pub fn confirm_record_source(&mut self) {
        match crate::recording_options::remember(
            &self.inventory,
            &self.recording_settings(),
            self.process_id,
            self.record_microphone_id.as_deref(),
        ) {
            Ok(options) => {
                self.record_source_guard = Some(options);
                self.record_source_missing = false;
            }
            Err(error) => {
                self.record_source_guard = None;
                self.record_source_missing = true;
                self.record_options_notice = Some(error.to_string());
            }
        }
    }
    fn resolve_record_options(&mut self) {
        if let Some((options, quick)) = self.record_options_pending.take() {
            match crate::recording_options::resolve(&options, &self.inventory) {
                Ok(pid) => {
                    self.record_source_guard = Some(options.clone());
                    self.process_id = pid;
                    self.record_microphone_id = Some(options.microphone_id);
                    self.record_source_missing = false;
                    if quick && self.quickstart.models.speech_ready(&self.record_model) {
                        self.start_recording();
                    } else if quick {
                        self.record_dialog_requested = true;
                        self.record_options_notice =
                            Some("Модель записи не готова. Проверьте параметры.".into());
                    } else {
                        self.prefill_call_title();
                    }
                }
                Err(error) => {
                    self.record_source_guard = None;
                    self.record_source_missing = true;
                    self.record_microphone_id = None;
                    self.record_options_notice = Some(error.to_string());
                    self.record_dialog_requested = true;
                }
            }
        } else if !self.record_source_missing {
            self.confirm_record_source();
        }
    }
    pub fn start_recording(&mut self) {
        self.start_recording_with_app(None);
    }
    pub fn accept_call(&mut self) {
        match self.call_prompt.clone() {
            Some(CallPrompt::Start {
                app,
                pid,
                started_at,
                meeting_title,
            }) => {
                self.process_id = Some(pid);
                self.record_microphone_id = None;
                self.record_source_guard = None;
                self.record_source_missing = false;
                self.record_options_pending = None;
                self.record_model = self.settings.model.clone();
                self.record_mode = self.settings.mode;
                self.record_mode_edited = false;
                self.start_recording_with_app(Some(notetaker_detect::DetectedCall {
                    started_at,
                    app,
                    pid,
                    meeting_title,
                }));
            }
            Some(CallPrompt::Stop { .. }) => {
                self.recording.request_stop();
                if self.selected == self.recording.path {
                    self.tab = Tab::Enhanced;
                }
                self.call_prompt = None;
            }
            None => {}
        }
    }
    pub fn dismiss_call(&mut self) {
        match self.call_prompt.take() {
            Some(CallPrompt::Start { pid, .. }) => self.detector.dismiss(pid),
            Some(CallPrompt::Stop { .. }) => self.recording.call_end_suppressed = true,
            None => {}
        }
    }
    fn call_end_enabled(&self) -> bool {
        self.settings.stop_on_call_end
            && self.settings_draft.stop_on_call_end
            && !self.recording.importing
    }
    pub fn tick_call_end(&mut self, now: Instant) {
        if matches!(self.call_prompt, Some(CallPrompt::Stop { .. })) {
            if !self.call_end_enabled()
                || self.exit_requested
                || !matches!(self.recording.phase, Phase::Starting | Phase::Recording)
                || self.recording.stop_requested
            {
                self.call_prompt = None;
            } else if let Some(CallPrompt::Stop { countdown, .. }) = &mut self.call_prompt
                && countdown.tick(now)
            {
                self.accept_call();
            }
        }
    }
    fn detected(&mut self, event: &notetaker_detect::DetectEvent, now: Instant) {
        if let notetaker_detect::DetectEvent::CallStarted {
            pid, started_at, ..
        } = event
            && matches!(self.recording.phase, Phase::Starting | Phase::Recording)
            && !self.recording.importing
            // Only a call attached at recording start can enable auto-stop.
            && self.recording.call_id.is_some()
            && (self.recording.call_ended
                || self.recording.call_id == Some((*pid, *started_at)))
            && ((self.recording.process_id == Some(*pid)
                && self.recording.process_birth == Some(*started_at))
                || (self.recording.process_id.is_none()
                    && self
                        .detector
                        .current_call(None)
                        .is_some_and(|call| call.pid == *pid && call.started_at == *started_at)))
        {
            self.recording.call_id = Some((*pid, *started_at));
            self.recording.call_ended = false;
            self.recording.call_end_suppressed = false;
            if matches!(self.call_prompt, Some(CallPrompt::Stop { .. })) {
                self.call_prompt = None;
            }
        }
        if let notetaker_detect::DetectEvent::CallEnded {
            pid, started_at, ..
        } = event
            && matches!(&self.call_prompt,Some(CallPrompt::Start {pid:offered,started_at:birth,..}) if offered==pid && birth==started_at)
        {
            self.call_prompt = None;
        }
        if let Some(prompt) = proposal(
            event,
            self.recording.phase,
            self.recording.call_id,
            self.recording.stop_requested,
            self.call_end_enabled() && !self.recording.call_end_suppressed,
            now,
        ) {
            if matches!(prompt, CallPrompt::Stop { .. }) {
                self.recording.call_ended = true;
            } else if !self.settings.detect_calls {
                return;
            }
            self.call_prompt = Some(prompt);
        }
    }
    fn start_recording_with_app(&mut self, call_override: Option<notetaker_detect::DetectedCall>) {
        self.permissions.refresh();
        if let Some(reason) = self.permissions.blocked() {
            self.error = Some(reason.into());
            self.permissions.show_requested = true;
            return;
        }
        if !self.can_prepare_recording() || !self.quickstart.models.speech_ready(&self.record_model)
        {
            return;
        }
        self.record_options_pending = None;
        let attach_call_at_start =
            call_override.is_some() || self.process_id.is_some() || self.selected_event.is_some();
        let call = call_override.or_else(|| self.detector.current_call(self.process_id).cloned());
        let app = call.as_ref().map(|call| call.app.clone()).or_else(|| {
            self.inventory
                .sessions
                .iter()
                .find(|s| Some(s.pid) == self.process_id)
                .map(|s| s.exe.clone().unwrap_or_else(|| s.name.clone()))
        });
        let settings = self.recording_settings();
        if self.settings.diarize && !settings.diarize {
            self.notices.push((
                crate::theme::ToastLevel::Info,
                "Запись без разделения собеседников: модель ещё не готова.".into(),
            ));
        }
        let event = self.recording_event();
        self.selected_event = None;
        let brief = self.recording_brief(event.as_ref());
        let typed = !self.title.trim().is_empty()
            && self.prefilled_title.as_deref() != Some(self.title.as_str());
        let (title, title_source) = if let Some(event) = event.as_ref().filter(|_| !typed) {
            (
                event.link.title.clone(),
                notetaker_core::TitleSource::Calendar,
            )
        } else if self.title.trim().is_empty() {
            if let Some(title) = call.as_ref().and_then(|call| call.meeting_title.clone()) {
                (title, notetaker_core::TitleSource::Call)
            } else {
                let title = chrono::Local::now()
                    .format("Встреча %d.%m.%Y %H:%M")
                    .to_string();
                let source = notetaker_core::TitleSource::Placeholder {
                    value: title.clone(),
                };
                (title, source)
            }
        } else {
            (
                self.title.trim().to_owned(),
                if typed {
                    notetaker_core::TitleSource::User
                } else {
                    notetaker_core::TitleSource::Call
                },
            )
        };
        self.call_prompt = None;
        if let Some(event) = &event {
            self.recording_event_started(event);
        }
        let process_birth = self.process_id.and_then(|pid| {
            call.as_ref()
                .filter(|call| call.pid == pid)
                .map(|call| call.started_at)
                .or_else(|| {
                    self.inventory
                        .processes
                        .iter()
                        .find(|process| process.pid == pid)
                        .map(|process| process.started_at)
                })
        });
        self.cancel_prosody();
        if self.downloading
            && self.quickstart.download_model.as_deref() == Some(notetaker_runtime::gpu_addon::ID)
        {
            self.retry_download();
        }
        self.recording = Recording {
            phase: Phase::Starting,
            process_id: self.process_id,
            process_birth,
            call_id: call
                .as_ref()
                .filter(|_| attach_call_at_start)
                .map(|call| (call.pid, call.started_at)),
            ..Recording::default()
        };
        let source_guard = self.record_source_guard.take();
        self.send(Command::Record(RecordRequest {
            microphone_id: self.record_microphone_id.clone(),
            source_guard,
            process_birth,
            title_source: Some(title_source),
            settings,
            title,
            brief,
            event,
            process_id: self.process_id,
            app,
        }));
    }
    pub fn calendar_reminder(&self) -> Option<&notetaker_core::calendar::CalendarEvent> {
        self.calendar_reminder_at(chrono::Utc::now())
    }
    pub fn calendar_reminder_at(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<&notetaker_core::calendar::CalendarEvent> {
        let (uid, start) = self.calendar_reminder.as_ref()?;
        self.calendar_events
            .iter()
            .find(|event| &event.link.uid == uid && &event.start == start)
            .filter(|event| crate::calendar_ui::eligible(event, now))
    }
    pub fn idle_calendar_reminder(&self) -> Option<&notetaker_core::calendar::CalendarEvent> {
        self.calendar_reminder().filter(|_| !self.recording.busy())
    }
    pub fn next_meeting(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<crate::calendar_ui::NextMeeting> {
        self.calendar_reminder_at(now)
            .filter(|_| self.recording.busy())
            .map(|event| crate::calendar_ui::NextMeeting::new(event, now))
    }
    pub fn dismiss_calendar_reminder(&mut self) {
        if let Some(key) = self.calendar_reminder.take() {
            self.reminded_events.insert(key);
        }
    }
    pub fn update_calendar_reminder(&mut self, now: chrono::DateTime<chrono::Utc>) {
        let previous = self.calendar_reminder.take();
        self.calendar_reminder = self
            .calendar_events
            .iter()
            .filter(|event| crate::calendar_ui::eligible(event, now))
            .filter(|event| {
                let key = (event.link.uid.clone(), event.start);
                previous.as_ref() == Some(&key) || !self.reminded_events.contains(&key)
            })
            .min_by(|a, b| {
                a.start
                    .cmp(&b.start)
                    .then_with(|| a.link.uid.cmp(&b.link.uid))
            })
            .map(|event| (event.link.uid.clone(), event.start));
        if previous != self.calendar_reminder
            && let Some(key) = previous
            && self.calendar_events.iter().any(|event| {
                (event.link.uid.clone(), event.start) == key
                    && crate::calendar_ui::eligible(event, now)
            })
        {
            // A newly discovered earlier event postpones the other, not dismisses it.
            self.reminded_events.remove(&key);
        }
        if let Some(key) = &self.calendar_reminder {
            self.reminded_events.insert(key.clone());
        }
    }
    fn recording_event_started(&mut self, event: &notetaker_core::calendar::CalendarEvent) {
        let key = (event.link.uid.clone(), event.start);
        self.reminded_events.insert(key.clone());
        if self.calendar_reminder.as_ref() == Some(&key) {
            self.calendar_reminder = None;
        }
    }
    pub fn start_event(&mut self, event: notetaker_core::calendar::CalendarEvent) {
        if !self.ready
            || self.audio_recalculating()
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.quickstart.probe_busy
            || self.settings_pending
            || self.exit_requested
        {
            return;
        }
        self.title.clear();
        self.prefilled_title = None;
        self.selected_event = Some(event);
        self.process_id = None;
        self.record_source_missing = false;
        self.record_options_pending = None;
        self.record_source_guard = None;
        self.record_microphone_id = None;
        self.record_model = self.settings.model.clone();
        self.record_mode = self.settings.mode;
        self.record_mode_edited = false;
        self.start_recording();
    }
    /// Joining is separate from recording: most users enter the call themselves.
    pub fn join_event(&mut self, event: &notetaker_core::calendar::CalendarEvent) {
        if let Some(url) = crate::calendar_ui::call_link(event) {
            self.send(Command::OpenCall(url));
        } else if event.link.call_url.is_some() {
            self.notices.push((
                crate::theme::ToastLevel::Warning,
                "Ссылка звонка не разрешена.".into(),
            ));
        }
    }
    pub fn refresh_tasks(&mut self) {
        if self.tasks_busy || !self.ready || self.settings_pending {
            return;
        }
        self.tasks_busy = true;
        self.send(Command::Tasks {
            root: self.settings.library.clone(),
        });
    }
    pub fn can_toggle_tasks(&self) -> bool {
        !self.unsaved() && !self.tasks_busy && self.enhancing.is_none() && !self.recording.busy()
    }
    pub fn toggle_task(&mut self, task: notetaker_core::Task, completed: bool) {
        self.toggle_document_task(task, completed, false);
    }
    pub fn toggle_document_task(
        &mut self,
        task: notetaker_core::Task,
        completed: bool,
        notes: bool,
    ) {
        if !self.can_toggle_tasks() {
            return;
        }
        let meeting = notetaker_core::Library::open(&self.settings.library)
            .and_then(|library| task.meeting(&library));
        let meeting = match meeting {
            Ok(meeting) => meeting,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        self.tasks_busy = true;
        self.send(Command::ToggleTask {
            meeting,
            notes,
            task,
            completed,
        });
    }
    pub fn open_task(&mut self, task: &notetaker_core::Task) {
        self.task_target = None;
        let result = notetaker_core::Library::open(&self.settings.library)
            .and_then(|library| task.meeting(&library));
        match result {
            Ok(meeting) => {
                let path = meeting.path().to_owned();
                self.select(meeting);
                self.tab = Tab::Enhanced;
                if self.load_error.is_none() {
                    self.task_target = Some((path, task.line));
                }
            }
            Err(error) => self.error = Some(format!("Не удалось открыть встречу: {error}")),
        }
    }
    #[allow(dead_code)] // Retained backend; this feature is no longer exposed in the UI.
    pub fn prepare_brief(&mut self, event: notetaker_core::calendar::CalendarEvent) {
        if self.draft_busy || self.settings_pending || !self.ready {
            return;
        }
        self.brief = None;
        self.brief_open = true;
        self.followup_open = false;
        self.draft_busy = true;
        self.draft_cancel = Default::default();
        self.send(Command::Brief {
            root: self.settings.library.clone(),
            event,
            cancel: self.draft_cancel.clone(),
        });
    }
    #[allow(dead_code)] // Retained backend; this feature is no longer exposed in the UI.
    pub fn prepare_followup(&mut self) {
        if self.draft_busy
            || self.unsaved()
            || self.settings_pending
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.enhancing.is_some()
        {
            return;
        }
        let Some(document) = self
            .followup_path
            .as_ref()
            .and_then(|path| self.documents.get(path))
        else {
            return;
        };
        if document.data.enhanced.trim().is_empty() {
            return;
        }
        let meeting = document.data.meeting.clone();
        self.followup_path = Some(meeting.path().to_owned());
        self.followup_text.clear();
        self.draft_busy = true;
        self.draft_cancel = Default::default();
        self.send(Command::Followup {
            meeting,
            kind: self.followup_kind,
            cancel: self.draft_cancel.clone(),
        });
    }
    #[allow(dead_code)] // Retained backend; this feature is no longer exposed in the UI.
    pub fn save_followup(&mut self) {
        let Some(path) = &self.followup_path else {
            return;
        };
        if let Some(document) = self.documents.get_mut(path) {
            document.data.notes.push_str(&format!(
                "\n\n## Черновик сообщения\n\n{}\n",
                self.followup_text
            ));
            document.dirty.notes = true;
            document.changed();
            self.flush();
        }
    }
    fn rebuild_calendar_events(&mut self) {
        let mut events: Vec<_> = self
            .calendar_reports
            .iter()
            .flat_map(|r| r.events.iter().cloned())
            .collect();
        events.sort_by_key(|event| (event.start, event.link.uid.clone()));
        events.dedup_by(|a, b| a.start == b.start && a.link.uid == b.link.uid);
        if events != self.calendar_events {
            self.calendar_events = events;
            self.calendar_revision = self.calendar_revision.wrapping_add(1);
        }
    }
    pub fn refresh_calendar(&mut self) {
        if self.calendar_busy || self.exit_requested {
            return;
        }
        self.calendar_busy = true;
        self.calendar_checked = Some(Instant::now());
        self.calendar_generation += 1;
        self.send(Command::Calendar {
            cancel: self.shutdown.cancel.clone(),
            subscriptions: self.settings.calendars.clone(),
            timezone: self.settings.calendar_timezone.clone(),
            generation: self.calendar_generation,
        });
    }
    pub fn ask(&mut self) {
        let live = self.chat.scope.as_ref().and_then(|meeting| {
            (self.recording.phase == Phase::Recording
                && self.recording.path.as_deref() == Some(meeting.path()))
            .then(|| self.documents.get(meeting.path()))
            .flatten()
            .map(|doc| (doc.data.notes.clone(), doc.data.transcript.clone()))
        });
        if self.chat.busy
            || self.settings_pending
            || (live.is_none() && (self.unsaved() || self.recording.busy()))
        {
            return;
        }
        self.chat.pending = std::mem::take(&mut self.chat.question);
        self.chat.streaming.clear();
        self.chat.error = None;
        self.chat.busy = true;
        self.chat.cancel = Default::default();
        self.send(Command::Chat {
            root: self.settings.library.clone(),
            scope: self.chat.scope.clone(),
            live,
            folder: if self.chat.scope.is_none() {
                self.folder_filter.clone()
            } else {
                None
            },
            question: self.chat.pending.clone(),
            history: self.chat.messages.iter().map(|m| m.turn.clone()).collect(),
            cancel: self.chat.cancel.clone(),
        });
    }
    pub fn import_recording(&mut self, file: PathBuf) {
        if !self.ready
            || self.audio_recalculating()
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.downloading
            || self.quickstart.probe_busy
            || self.settings_pending
            || self.exit_requested
        {
            return;
        }
        self.flush();
        let settings = self.recording_settings();
        self.cancel_prosody();
        self.recording = Recording {
            phase: Phase::Starting,
            importing: true,
            ..Recording::default()
        };
        self.send(Command::Import { settings, file });
    }
    fn meeting_idle(&self, path: &std::path::Path) -> bool {
        self.ready
            && !self.recording.busy()
            && self.enhancing.is_none()
            && !self.settings_pending
            && !self.unsaved()
            && self
                .documents
                .get(path)
                .is_some_and(|doc| !doc.saving && !doc.speaker_ui.recalculating)
    }
    pub fn rename_meeting(&mut self, path: &std::path::Path, title: &str) {
        let title = title.trim();
        if title.is_empty() || !self.meeting_idle(path) {
            return;
        }
        let meeting = self.documents[path].data.meeting.clone();
        self.send(Command::Rename {
            expected: None,
            meeting,
            title: title.to_owned(),
        });
    }
    pub fn undo_title(&mut self, undo: TitleUndo) {
        self.send(Command::Rename {
            meeting: undo.meeting,
            title: undo.previous,
            expected: Some(undo.generated),
        });
    }
    /// Moves the meeting to the library's `.trash` folder; nothing is erased.
    pub fn trash_meeting(&mut self, path: &std::path::Path) {
        if !self.meeting_idle(path) {
            return;
        }
        let meeting = self.documents[path].data.meeting.clone();
        self.send(Command::Trash {
            root: self.settings.library.clone(),
            meeting,
        });
    }
    /// Finishes an interrupted meeting from its saved audio.
    pub fn retranscribe(&mut self, path: &std::path::Path) {
        if !self.ready
            || self.audio_recalculating()
            || self.recording.busy()
            || self.enhancing.is_some()
            || self.downloading
            || self.quickstart.probe_busy
            || self.settings_pending
            || self.exit_requested
            || self.unsaved()
        {
            return;
        }
        let Some(document) = self.documents.get(path) else {
            return;
        };
        let mut settings = self.settings.clone();
        settings.folder = document.data.meta.folder.clone();
        settings.folder_mode_override = None;
        let meeting = document.data.meeting.clone();
        self.cancel_prosody();
        self.recording = Recording {
            phase: Phase::Starting,
            importing: true,
            ..Recording::default()
        };
        self.send(Command::Retranscribe { settings, meeting });
    }
    pub fn toggle_recording(&mut self) {
        self.permissions.refresh();
        if self.recording.busy() {
            self.recording.request_stop();
            if self.selected == self.recording.path {
                self.tab = Tab::Enhanced;
            }
        } else if let Some(reason) = self.permissions.blocked() {
            self.error = Some(reason.into());
            self.permissions.show_requested = true;
        } else {
            self.start_quick_recording();
        }
    }
    fn recording_settings(&self) -> Settings {
        let mut settings = self.settings.clone();
        settings.model = self.record_model.clone();
        if self.quickstart.models.diarization != crate::quickstart::Status::Ready {
            settings.diarize = false;
            settings.voice_library = false;
        }
        settings.mode = self.record_mode;
        settings.folder_mode_override = self.record_mode_edited.then_some(self.record_mode);
        settings.folder = self.folder_filter.clone().filter(|s| !s.is_empty());
        settings
    }
    fn recording_event(&self) -> Option<notetaker_core::calendar::CalendarEvent> {
        self.selected_event.clone().or_else(|| {
            notetaker_core::calendar::overlapping(&self.calendar_events, chrono::Utc::now())
                .cloned()
        })
    }
    fn recording_brief(
        &self,
        event: Option<&notetaker_core::calendar::CalendarEvent>,
    ) -> Option<Box<notetaker_llm::Brief>> {
        self.matching_brief(event).cloned().map(Box::new)
    }
    fn matching_brief(
        &self,
        event: Option<&notetaker_core::calendar::CalendarEvent>,
    ) -> Option<&notetaker_llm::Brief> {
        self.brief.as_ref().filter(|brief| {
            self.save_brief
                && event.is_some_and(|event| {
                    event.link.uid == brief.event.link.uid && event.start == brief.event.start
                })
        })
    }
    pub fn summary_readiness(&mut self, ctx: &eframe::egui::Context) -> Option<Result<(), String>> {
        if !self.settings.auto_summary {
            return Some(Err("Автоконспект выключен в настройках записи".into()));
        }
        // Folder rules use the calendar event, never the typed meeting title.
        // Reuse the lookup while typing. A fresh list invalidates folder/series data.
        let event = self.recording_event();
        let key = RecordingModeKey {
            library: self.settings.library.clone(),
            request: self.request,
            folder: self.folder_filter.clone(),
            mode: self.record_mode,
            edited: self.record_mode_edited,
            brief_mode: self.matching_brief(event.as_ref()).map(|brief| brief.mode),
            event,
        };
        if self
            .recording_mode_check
            .as_ref()
            .is_none_or(|check| check.key != key)
        {
            let event = key.event.clone();
            let brief = self.recording_brief(event.as_ref());
            let settings = self.recording_settings();
            let title = self.title.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            self.recording_mode_check = Some(RecordingModeCheck {
                key,
                pending: Some(rx),
                result: None,
            });
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = (|| -> anyhow::Result<Mode> {
                    let library = notetaker_core::Library::open(&settings.library)?;
                    let (meta, _) = worker::recording_metadata(
                        &library,
                        &settings,
                        &title,
                        event.as_ref(),
                        brief.as_deref(),
                    )?;
                    Ok(meta.mode)
                })()
                .map_err(|e| format!("{e:#}"));
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
        let check = self.recording_mode_check.as_mut()?;
        if check.result.is_none() {
            check.result = worker::poll_result(ctx, &mut check.pending);
        }
        Some(
            check
                .result
                .clone()?
                .and_then(|mode| self.provider_readiness(mode)),
        )
    }
    pub fn provider_readiness(&self, mode: Mode) -> Result<(), String> {
        summary_provider(self.llm_configured, &self.llm, mode).map(|_| ())
    }
    fn schedule_summary(&mut self, path: PathBuf) {
        if !self.settings.auto_summary {
            return;
        }
        let Some(doc) = self.documents.get(&path) else {
            return;
        };
        if !worker::summary_can_overwrite(&doc.data) {
            return;
        }
        match summary_provider(self.llm_configured, &self.llm, doc.data.meta.mode) {
            Err(error) => {
                self.skipped_summaries.insert(path, error);
            }
            Ok(_) if self.pending_summary.is_some() => {
                self.skipped_summaries
                    .insert(path, "Другая встреча ожидает создания конспекта.".into());
            }
            Ok(_) => self.pending_summary = Some(path),
        }
    }
    pub fn skipped_summary_notice(&self, path: &PathBuf) -> Option<(String, bool)> {
        let doc = self.documents.get(path)?;
        if !self.settings.auto_summary
            || !self.skipped_summaries.contains_key(path)
            || !doc.data.enhanced.trim().is_empty()
            || doc.generation.is_some()
        {
            return None;
        }
        Some(
            match summary_provider(self.llm_configured, &self.llm, doc.data.meta.mode) {
                Ok(_) => (
                    "Автоконспект был пропущен. AI готов, можно создать конспект.".into(),
                    true,
                ),
                Err(_) => (
                    format!("Автоконспект пропущен: {}", self.skipped_summaries[path]),
                    false,
                ),
            },
        )
    }
    pub fn enhance(&mut self) {
        if self.enhancing.is_some()
            || self.recording.busy()
            || self.recording.assist.bookmarks_pending > 0
            || self.settings_pending
            || self.unsaved()
        {
            return;
        }
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.start_summary(path, false);
    }
    fn start_summary(&mut self, path: PathBuf, automatic: bool) {
        self.flush();
        let Some(document) = self.documents.get_mut(&path) else {
            return;
        };
        let provider = summary_provider(self.llm_configured, &self.llm, document.data.meta.mode);
        let provider = match provider {
            Ok(provider) => provider.clone(),
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.skipped_summaries.remove(&path);
        self.generation_cancel = notetaker_llm::Cancellation::default();
        document.template_pending = false;
        document.generation = Some(String::new());
        let command = Command::Enhance {
            meeting: document.data.meeting.clone(),
            template: document.template.clone(),
            provider,
            cancel: self.generation_cancel.clone(),
            automatic,
        };
        self.enhancing = Some(path);
        self.send(command);
    }
    pub fn generation_cancellable(&self) -> bool {
        self.enhancing.is_some()
    }
    pub fn retry_download(&mut self) {
        if self.downloading {
            self.quickstart.retry_requested = true;
            self.quickstart.cancel.cancel();
        } else {
            self.quickstart.retry_at = None;
        }
    }
    pub fn download(&mut self, model: String) {
        if self.downloading || self.recording.busy() {
            return;
        }
        self.downloading = true;
        self.quickstart.transfer = Some(crate::quickstart::Transfer::waiting(Instant::now()));
        self.quickstart.download_model = Some(model.clone());
        self.quickstart.download_error = None;
        self.download_messages.clear();
        self.download_messages.push_back(format!(
            "Загрузка {}…",
            match model.as_str() {
                "semantic" => "модели поиска по смыслу",
                notetaker_runtime::gpu_addon::ID => "дополнения NVIDIA CUDA",
                _ => &model,
            }
        ));
        self.quickstart.cancel = Default::default();
        self.send(Command::Download(model, self.quickstart.cancel.clone()));
    }
    pub fn can_save_settings(&self) -> bool {
        if self.ktalk.busy && !self.exit_requested {
            return false;
        }
        self.ready
            && !self.recording.busy()
            && self.recording.assist.bookmarks_pending == 0
            && (self.exit_requested
                || (self.enhancing.is_none() && !self.chat.busy && !self.draft_busy))
            && !self.unsaved()
            && !self.settings_pending
            && (self.exit_requested
                || self.settings.models_path() == self.settings_draft.models_path()
                || (!self.downloading && !self.semantic_running))
    }
    /// Notes, chat and search stay on this computer: every default and scenario
    /// points to the built-in AI, remote embeddings are off and new meetings are Local.
    pub fn use_local_ai(&mut self) {
        let provider = crate::ai::builtin_provider();
        let llm = &mut self.llm_draft;
        llm.providers.retain(|existing| existing.id != provider.id);
        llm.providers.push(provider);
        llm.defaults.local = crate::ai::BUILTIN.into();
        llm.defaults.hybrid = crate::ai::BUILTIN.into();
        llm.scenarios = Default::default();
        llm.embeddings = Default::default();
        self.settings_draft.mode = notetaker_core::Mode::Local;
        self.save_settings();
    }
    pub fn save_settings(&mut self) {
        self.settings_edited(false, true);
    }
    pub fn save_preferences(&mut self) {
        self.settings_edited(false, false);
    }
    pub fn settings_edited(&mut self, delayed: bool, llm: bool) {
        if !self.settings_draft.voice_library && self.ktalk.biometric {
            self.ktalk.cancel.cancel();
        }
        self.settings_autosave.edit(Instant::now(), delayed, llm);
        self.poll_settings(Instant::now());
    }
    pub fn settings_status(&self) -> &str {
        if self.settings_autosave.error.is_some() {
            "Не сохранено: проверьте поля"
        } else if self.connections.has_save_errors() {
            "Не сохранено: проверьте подключение AI"
        } else if self.settings_autosave.pending
            || !self.pending_ai.is_empty()
            || self.connections.has_edits()
        {
            if self.recording.busy() {
                "Сохраню после записи"
            } else if self.enhancing.is_some() || self.chat.busy || self.draft_busy {
                "Сохраню после работы AI"
            } else if self.unsaved() {
                "Сохраню после заметки"
            } else {
                "Сохранение…"
            }
        } else if self.settings_pending {
            "Сохранение…"
        } else {
            "Сохранено"
        }
    }
    fn poll_settings(&mut self, now: Instant) {
        if self.can_save_settings()
            && let Some(action) = self.pending_ai.pop_front()
        {
            self.send_now(Command::Ai(action));
            return;
        }
        if !self.settings_autosave.ready(now, self.can_save_settings()) {
            return;
        }
        let persist_llm = self.settings_autosave.llm;
        let llm = if persist_llm {
            &self.llm_draft
        } else {
            &self.llm
        };
        let validation = self
            .settings_draft
            .validate()
            .and_then(|_| llm.validate().map(|_| ()))
            .and_then(|_| {
                for (id, secret) in &self.calendar_secrets {
                    if !secret.trim().is_empty() {
                        crate::settings::validate_calendar_secret(id, secret)?;
                    }
                }
                for calendar in &self.settings_draft.calendars {
                    anyhow::ensure!(
                        self.settings
                            .calendars
                            .iter()
                            .any(|saved| saved.id == calendar.id)
                            || self
                                .calendar_secrets
                                .get(&calendar.id)
                                .is_some_and(|url| !url.trim().is_empty()),
                        "Укажите приватный HTTPS URL календаря"
                    );
                }
                Ok(())
            });
        if let Err(error) = validation {
            self.settings_autosave.error = Some(format!("{error:#}"));
            return;
        }
        self.settings_secrets_sent = self
            .calendar_secrets
            .iter()
            .filter(|(_, secret)| !secret.trim().is_empty())
            .map(|(id, secret)| (id.clone(), secret.clone()))
            .collect();
        let command = Command::Settings {
            settings: self.settings_draft.clone(),
            llm: llm.clone(),
            persist_llm,
            calendar_secrets: self.settings_secrets_sent.clone().into_iter().collect(),
        };
        self.settings_pending = true;
        self.settings_autosave.sent();
        self.send(command);
    }
    pub fn exit(&mut self) {
        self.exit_at(Instant::now());
    }
    pub fn exit_at(&mut self, now: Instant) {
        self.shutdown.request(now);
        if self.exit_requested {
            self.flush();
            return;
        }
        self.connections.blur();
        if self.settings_autosave.pending && self.settings_autosave.error.is_none() {
            self.settings_autosave
                .edit(Instant::now(), false, self.settings_autosave.llm);
        }
        self.exit_requested = true;
        self.stop_asr_calibration();
        self.shutdown.cancel.cancel();
        self.quickstart.cancel.cancel();
        notetaker_core::embedding::shutdown_workers();
        self.generation_cancel.cancel();
        self.chat.cancel.cancel();
        self.draft_cancel.cancel();
        self.connections.cancel_all();
        self.ktalk.cancel.cancel();
        self.cancel_prosody();
        self.recording.request_stop();
        self.flush();
        for action in self.connections.autosaves() {
            self.send(Command::Ai(action));
        }
        self.poll_settings(Instant::now());
    }
    fn shutdown_work_finished(&self) -> bool {
        self.prosody_running.is_none()
            && self.pending_ai.is_empty()
            && !self.ktalk.busy
            && !self.ktalk.learning.busy()
            && !self.connections.busy()
            && !self.recording.busy()
            && self.recording.assist.bookmarks_pending == 0
            && !self.unsaved()
            && !self.settings_pending
    }
    pub fn can_discard_settings(&self) -> bool {
        self.exit_requested
            && self.settings_autosave.error.is_some()
            && self.shutdown_work_finished()
    }
    pub fn can_exit(&self) -> bool {
        self.exit_requested
            && (self.shutdown.forced()
                || (!self.settings_autosave.pending && self.shutdown_work_finished()))
    }
    pub fn poll(&mut self) {
        // Bound one UI update even if ASR/LLM produced a burst.
        for index in 0..256 {
            let Ok(event) = self.rx.try_recv() else {
                break;
            };
            self.apply(event);
            if index == 255 {
                crate::worker::wake_ui();
            }
        }
        if let Some(count) = self.recording.audio_warnings.take(Instant::now()) {
            self.recording.message(format!(
                "Разрыв звука / ошибка временной метки (событий: {count})"
            ));
        }
        self.poll_live();
        crate::quickstart::auto_download(self);
        self.poll_detection();
        self.poll_ktalk();
        self.update_calendar_reminder(chrono::Utc::now());
        if self.ready
            && !self.settings.calendars.is_empty()
            && !self.exit_requested
            && !self.calendar_busy
            && self
                .calendar_checked
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(600))
        {
            self.refresh_calendar();
        }
        if self
            .query_changed
            .is_some_and(|time| time.elapsed() > Duration::from_millis(300))
        {
            self.refresh();
        }
        let saves: Vec<_> = self
            .documents
            .values_mut()
            .filter(|doc| {
                doc.changed_at.elapsed() > Duration::from_millis(750) || self.exit_requested
            })
            .filter_map(Document::save)
            .collect();
        for save in saves {
            self.send(Command::Save(Box::new(save)));
        }
        if self.pending_summary.is_some()
            && !self.unsaved()
            && !self.recording.busy()
            && self.recording.assist.bookmarks_pending == 0
            && self.enhancing.is_none()
            && !self.settings_pending
        {
            let path = self.pending_summary.take().expect("pending summary");
            if !self.exit_requested
                && let Some(document) = self.documents.get(&path)
                && self.settings.auto_summary
                && worker::summary_can_overwrite(&document.data)
            {
                if self.llm_configured && auto_summary_ready(true, &document.data, &self.llm) {
                    self.start_summary(path, true);
                } else {
                    let reason =
                        summary_provider(self.llm_configured, &self.llm, document.data.meta.mode)
                            .expect_err("summary readiness rejected provider");
                    self.skipped_summaries.insert(path, reason);
                }
            }
        }
        for action in self.connections.autosaves() {
            self.send(Command::Ai(action));
        }
        self.poll_settings(Instant::now());
        // Keep only active/unsaved documents; revisiting a meeting reloads files
        // and opening a large library does not accumulate transcripts in RAM.
        let selected = &self.selected;
        let recording = &self.recording;
        let enhancing = &self.enhancing;
        self.documents.retain(|path, doc| {
            selected.as_ref() == Some(path)
                || (recording.busy() && recording.path.as_ref() == Some(path))
                || enhancing.as_ref() == Some(path)
                || self.pending_summary.as_ref() == Some(path)
                || doc.dirty.any()
                || doc.saving
                || doc.speaker_ui.busy
                || doc.attachments_pending > 0
        });
    }
    fn poll_detection(&mut self) {
        self.detector.configure(
            self.ready && (self.settings.detect_calls || self.settings.stop_on_call_end),
            self.settings.detect_browsers,
            self.settings.detect_any_microphone,
            &self.settings.call_apps,
        );
        if self.exit_requested
            || (!self.settings.detect_calls
                && matches!(self.call_prompt, Some(CallPrompt::Start { .. })))
        {
            self.call_prompt = None;
        }
        for event in self.detector.poll() {
            if (self.settings.detect_calls || self.settings.stop_on_call_end)
                && !self.exit_requested
            {
                self.detected(&event, Instant::now());
            }
        }
        if let Some(CallPrompt::Start {
            app,
            pid,
            started_at,
            meeting_title,
        }) = &mut self.call_prompt
            && let Some(call) = self.detector.current_call(Some(*pid))
        {
            *app = call.app.clone();
            *started_at = call.started_at;
            *meeting_title = call.meeting_title.clone();
        }
        self.tick_call_end(Instant::now());
    }
    pub(crate) fn apply(&mut self, event: Event) {
        if matches!(&event, Event::Listed { request, .. } if *request != self.request) {
            return;
        }
        if matches!(
            &event,
            Event::Listed { .. }
                | Event::Tasks { .. }
                | Event::TaskToggled { .. }
                | Event::Calendar { .. }
                | Event::SettingsSaved(..)
                | Event::Boot { .. }
                | Event::Renamed { .. }
                | Event::Trashed { .. }
        ) {
            self.view_revision = self.view_revision.wrapping_add(1);
        }
        match event {
            Event::Ktalk(message) => self.ktalk_result(message),
            Event::KtalkRecorded(task) => {
                self.ktalk.tasks.insert(task.meeting.path().into(), task);
            }
            Event::SemanticProgress { root, progress } => {
                if root == self.settings.library {
                    self.semantic_progress = Some(progress);
                }
            }
            Event::SemanticDone { root, result } => {
                self.semantic_running = false;
                if root == self.settings.library {
                    match result {
                        Ok(progress) => {
                            let changed = !self.semantic_ready || progress.chunks > 0;
                            self.semantic_ready = true;
                            self.semantic_note = (progress.excluded_local>0).then(||"Local-встречи ищутся только по словам; удалённые embeddings доступны только для Hybrid".into());
                            self.semantic_progress = Some(progress);
                            if changed && !self.query.trim().is_empty() {
                                self.refresh_results();
                            }
                        }
                        Err(error) => {
                            self.semantic_note = Some(error);
                        }
                    }
                }
                if std::mem::take(&mut self.semantic_dirty) || root != self.settings.library {
                    self.start_semantic_index();
                }
            }
            Event::BookmarkSaved { path, result } => {
                self.recording.assist.bookmarks_pending =
                    self.recording.assist.bookmarks_pending.saturating_sub(1);
                match result {
                    Ok(value) => {
                        if let Some(doc) = self.documents.get_mut(&path) {
                            doc.data.transcript.bookmarks = value.value.bookmarks;
                            doc.data.revisions.transcript = value.revision;
                            doc.changed();
                        }
                    }
                    Err(error) => {
                        self.error = Some(error);
                    }
                }
            }
            Event::SeriesContext { path, result } => {
                if let Some(doc) = self.documents.get_mut(&path) {
                    doc.series_busy = false;
                    doc.saving = false;
                    doc.speaker_ui.busy = false;
                    if let Ok(data) = result.as_ref() {
                        // Carry-over writes notes and can promote the meeting to Local.
                        // Preserve concurrent edits in the summary and transcript.
                        doc.data.meta = data.meta.clone();
                        doc.data.notes.clone_from(&data.notes);
                        doc.data.revisions.notes = data.revisions.notes;
                        doc.changed();
                        if self.selected.as_ref() == Some(&path) {
                            self.tab = Tab::Notes;
                        }
                    }
                }
                if let Err(error) = result {
                    self.error = Some(error);
                }
            }
            Event::Tasks { root, result } => {
                self.tasks_busy = false;
                if root == self.settings.library {
                    match result {
                        Ok(tasks) => self.tasks = tasks,
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            Event::TaskToggled { path, result } => {
                self.tasks_busy = false;
                match result {
                    Ok(data) => {
                        if let Some(document) = self.documents.get_mut(&path) {
                            if !document.dirty.notes && !document.saving {
                                document.data.notes = data.notes;
                                document.data.revisions.notes = data.revisions.notes;
                            }
                            if !document.dirty.enhanced && !document.saving {
                                document.data.enhanced = data.enhanced;
                                document.data.revisions.enhanced = data.revisions.enhanced;
                            }
                            document.changed();
                        } else {
                            self.documents.insert(path, Document::new(*data));
                        }
                    }
                    Err(error) => {
                        self.error = Some(error);
                        if let Some(document) = self.documents.get(&path)
                            && !document.saving
                            && !document.dirty.any()
                        {
                            self.load_document(document.data.meeting.clone());
                        }
                    }
                }
                self.refresh_tasks();
            }
            Event::Brief(result) => {
                self.draft_busy = false;
                match result {
                    Ok(brief) => self.brief = Some(brief),
                    Err(error) => self.error = Some(error),
                }
            }
            Event::Followup { path, result } => {
                self.draft_busy = false;
                self.followup_path = Some(path);
                match result {
                    Ok(text) => self.followup_text = text,
                    Err(error) => self.error = Some(error),
                }
            }
            Event::Calendar { generation, result } => {
                if generation == self.calendar_generation {
                    self.calendar_busy = false;
                    match result {
                        Ok(mut reports) => {
                            self.calendar_error = None;
                            for report in &mut reports {
                                if report.error.is_some()
                                    && let Some(old) =
                                        self.calendar_reports.iter().find(|old| old.id == report.id)
                                {
                                    report.events = old.events.clone();
                                    report.updated_at = old.updated_at;
                                    report.skipped = old.skipped.clone();
                                }
                            }
                            self.calendar_reports = reports;
                            self.rebuild_calendar_events();
                            self.update_calendar_reminder(chrono::Utc::now());
                        }
                        Err(error) => {
                            self.calendar_error = Some(error);
                        }
                    }
                }
            }
            Event::ChatChunk(text) => self.chat.streaming.push_str(&text),
            Event::ChatDone(result) => {
                self.chat.busy = false;
                self.chat.streaming.clear();
                match result {
                    Ok(result) => {
                        self.chat.messages.push(result);
                        if self.chat.messages.len() > 20 {
                            self.chat.messages.remove(0);
                        }
                    }
                    Err(error) => {
                        self.chat.error = Some(error);
                        if self.chat.question.is_empty() {
                            self.chat.question = std::mem::take(&mut self.chat.pending);
                        }
                    }
                }
            }
            Event::Ai(response) => {
                if matches!(
                    response.operation,
                    crate::ai::Operation::Default | crate::ai::Operation::Save
                ) {
                    self.settings_pending = false;
                }
                self.connections.apply(&response);
                if matches!(
                    response.operation,
                    crate::ai::Operation::Default | crate::ai::Operation::Save
                ) && response.result.is_ok()
                {
                    let provider = response.provider;
                    let cloud = provider
                        .config()
                        .is_ok_and(|config| config.validate(notetaker_core::Mode::Local).is_err());
                    let make_default = response.operation == crate::ai::Operation::Default;
                    if make_default {
                        self.llm_draft.defaults.hybrid = provider.id.clone();
                    }
                    if make_default && !cloud {
                        self.llm_draft.defaults.local = provider.id.clone();
                    }
                    if let Some(existing) = self
                        .llm_draft
                        .providers
                        .iter_mut()
                        .find(|p| p.id == provider.id)
                    {
                        *existing = provider;
                    } else {
                        self.llm_draft.providers.push(provider);
                    }
                    if make_default
                        && cloud
                        && self.settings_draft.mode == notetaker_core::Mode::Local
                    {
                        self.settings_draft.mode = notetaker_core::Mode::Hybrid;
                        self.notices.push((
                            crate::theme::ToastLevel::Info,
                            "Для новых встреч включён Hybrid: выбран облачный AI".into(),
                        ));
                    }
                    self.save_settings();
                }
            }
            Event::Attached {
                path,
                anchor,
                results,
            } => {
                let mut images = Vec::new();
                for result in results {
                    match result {
                        Ok(image) => images.push(image),
                        Err(error) => self.warnings.push(error),
                    }
                }
                if let Some(document) = self.documents.get_mut(&path) {
                    document.attachments_pending = document.attachments_pending.saturating_sub(1);
                    if !images.is_empty() {
                        let cursor =
                            crate::attachments::insert(&mut document.data.notes, anchor, &images);
                        document.inserted_cursor = Some(cursor);
                        document.notes_cursor = Some(cursor..cursor);
                        document.dirty.notes = true;
                        document.changed();
                    }
                }
            }
            Event::Boot {
                settings,
                llm,
                warnings,
                models,
                llm_configured,
            } => {
                self.llm_configured = llm_configured;
                self.quickstart.models = models;
                self.semantic_enabled =
                    settings.semantic_search || !llm.embeddings.provider.is_empty();
                self.settings = settings.clone();
                self.settings_draft = settings.clone();
                self.connections.load(&llm);
                *self.llm = llm.clone();
                self.llm_draft = llm;
                self.record_model = settings.model;
                self.record_mode = settings.mode;
                self.ready = true;
                if !warnings.is_empty() {
                    self.error = Some(warnings.join("\n"));
                }
                self.refresh();
            }
            Event::Listed {
                result, templates, ..
            } => {
                self.listing = false;
                self.templates = templates;
                match result {
                    Ok((rows, note)) => {
                        self.semantic_note = note;
                        self.rows = rows;
                        self.status = format!("Встреч: {}", self.rows.len());
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Event::Loaded { path, result } => {
                let opening = self
                    .loading
                    .remove(&path)
                    .filter(|_| self.selected.as_ref() == Some(&path));
                match result {
                    Ok(data) => {
                        if let Some(document) = self.documents.get_mut(&path) {
                            if !document.saving && !document.dirty.any() {
                                document.data = data;
                                document.changed();
                            }
                        } else {
                            self.documents.insert(path.clone(), Document::new(data));
                        }
                        if opening.is_some() {
                            self.load_error = None;
                            self.maybe_recompute_prosody(&path);
                        }
                    }
                    Err(error) => {
                        if let Some(meeting) = opening {
                            self.task_target = None;
                            self.search_target = None;
                            if !self.documents.contains_key(&path) {
                                self.load_error = Some((meeting, error));
                                return;
                            }
                        }
                        self.error = Some(error);
                    }
                }
            }
            Event::Saved { path, result } => {
                if let Some(doc) = self.documents.get_mut(&path) {
                    doc.saving = false;
                    doc.data.revisions = result.revisions;
                    let reloaded = result.reloaded.as_deref();
                    if let Some(data) = reloaded {
                        doc.data.system_audio = data.system_audio;
                    }
                    // Keep edits made after enqueueing the save. If they also
                    // conflict, their next save preserves them before reloading.
                    if result.conflicts.notes
                        && !doc.dirty.notes
                        && let Some(data) = reloaded
                    {
                        doc.data.notes = data.notes.clone();
                        doc.data.revisions.notes = data.revisions.notes;
                    } else {
                        doc.dirty.notes |= result.failed.notes;
                    }
                    if result.conflicts.enhanced
                        && !doc.dirty.enhanced
                        && let Some(data) = reloaded
                    {
                        doc.data.enhanced = data.enhanced.clone();
                        doc.data.revisions.enhanced = data.revisions.enhanced;
                    } else {
                        doc.dirty.enhanced |= result.failed.enhanced;
                    }
                    if result.conflicts.transcript
                        && !doc.dirty.transcript
                        && let Some(data) = reloaded
                    {
                        doc.data.transcript = data.transcript.clone();
                        doc.data.revisions.transcript = data.revisions.transcript;
                    } else {
                        doc.dirty.transcript |= result.failed.transcript;
                    }
                    if !result.errors.is_empty() {
                        doc.changed_at = Instant::now();
                        self.error = Some(result.errors.join("\n"));
                    }
                }
                self.start_semantic_index();
            }
            Event::ProsodyRecomputed { id, result } => {
                if self
                    .prosody_running
                    .as_ref()
                    .is_some_and(|job| job.id == id)
                {
                    let job = self.prosody_running.take().expect("matching prosody job");
                    if let Some(pending) = self.prosody_pending.take()
                        && pending != job.path
                        && self.selected.as_ref() == Some(&pending)
                    {
                        self.maybe_recompute_prosody(&pending);
                    }
                    if !job.cancel.is_cancelled()
                        && let Err(error) = result
                    {
                        self.prosody_failed(job.path, error);
                    }
                }
            }
            Event::Rediarized { path, result, data } => {
                if let Some(document) = self.documents.get_mut(&path) {
                    document.speaker_ui.busy = false;
                    document.speaker_ui.recalculating = false;
                    if !document.dirty.transcript
                        && let Some(loaded) = data
                    {
                        // Also reload after an index error following a durable
                        // transcript save. Never hide failed local text saves.
                        if document.data.revisions.transcript != loaded.revision {
                            document.data.transcript = loaded.value;
                            document.data.revisions.transcript = loaded.revision;
                            document.speaker_ui.undo = None;
                            document.speaker_ui.selected.clear();
                            document.speaker_ui.anchor = None;
                            document.changed();
                        }
                    }
                    if let Err(error) = result {
                        self.error = Some(error);
                    }
                }
                self.refresh();
            }
            Event::LiveTranscript { path, transcript } => {
                if self.recording.path.as_ref() == Some(&path)
                    && self.recording.busy()
                    && let Some(doc) = self.documents.get_mut(&path)
                {
                    doc.merge_live(&transcript);
                }
            }
            Event::SpeakersEdited { path, result, data } => {
                if let Some(document) = self.documents.get_mut(&path) {
                    document.speaker_ui.busy = false;
                    if let Some(data) = data {
                        if !document.dirty.transcript {
                            document.data.transcript = data.transcript;
                            document.data.revisions.transcript = data.revisions.transcript;
                        }
                        if !document.dirty.notes {
                            document.data.notes = data.notes;
                            document.data.revisions.notes = data.revisions.notes;
                        }
                        if !document.dirty.enhanced {
                            document.data.enhanced = data.enhanced;
                            document.data.revisions.enhanced = data.revisions.enhanced;
                        }
                        document.data.meta = data.meta;
                        document.changed();
                    }
                    match &result {
                        Ok(result) => {
                            document.speaker_ui.undo = result.undo.clone();
                            document.speaker_ui.voice_status = result.voice_status.clone();
                        }
                        Err(error) => {
                            self.error = Some(error.clone());
                        }
                    }
                }
                if let Ok(result) = result {
                    for other in result.renamed_meetings {
                        if other != path
                            && self
                                .documents
                                .get(&other)
                                .is_some_and(|doc| !doc.saving && !doc.dirty.any())
                        {
                            let document = self.documents.remove(&other).expect("cached meeting");
                            if self.selected.as_ref() == Some(&other) {
                                self.load_document(document.data.meeting);
                            }
                        }
                    }
                }
                self.refresh();
            }
            Event::CallOpened(ok) => {
                if !ok {
                    self.notices.push((
                        crate::theme::ToastLevel::Warning,
                        "Не удалось открыть звонок. Запись продолжается.".into(),
                    ));
                }
            }
            Event::Revealed(result) => {
                if let Err(error) = result {
                    self.error = Some(error);
                }
            }
            Event::Renamed { path, result } => match result {
                Ok(title) => {
                    if let Some(document) = self.documents.get_mut(&path) {
                        document.data.meta.title = title;
                        document.data.meta.title_source = Some(notetaker_core::TitleSource::User);
                    }
                    self.refresh();
                }
                Err(error) => self.error = Some(error),
            },
            Event::Trashed { path, result } => match result {
                Ok(()) => {
                    self.documents.remove(&path);
                    if self.selected.as_ref() == Some(&path) {
                        self.selected = None;
                        self.task_target = None;
                        self.search_target = None;
                        self.load_error = None;
                    }
                    self.notices.push((
                        crate::theme::ToastLevel::Success,
                        "Встреча удалена из списка. Её файлы лежат в папке .trash библиотеки."
                            .into(),
                    ));
                    self.refresh();
                }
                Err(error) => self.error = Some(error),
            },
            Event::Exported(result) => match result {
                Ok(path) => self.exported.push_back(path),
                Err(error) => self.error = Some(error),
            },
            Event::Inventory(result) => {
                self.inventory_pending = false;
                match result {
                    Ok(inventory) => {
                        self.inventory = inventory;
                        self.inventory_error = None;
                        self.resolve_record_options();
                    }
                    Err(error) => {
                        self.inventory_error = Some(error);
                        if self.record_options_pending.take().is_some() {
                            self.record_dialog_requested = true;
                            self.record_source_missing = true;
                            self.record_options_notice =
                                Some("Не удалось проверить источник записи.".into());
                        }
                    }
                }
            }
            Event::Started {
                options,
                document,
                stop,
                importing,
            } => {
                if let Some(options) = options {
                    self.settings.last_recording = Some(options.clone());
                    self.settings_draft.last_recording = Some(options.clone());
                    self.send(Command::RememberRecording(options));
                }
                if !importing {
                    self.title.clear();
                    self.prefilled_title = None;
                }
                let mut document = document;
                document
                    .transcript
                    .default_self_name(&self.settings.user_name);
                let path = document.meeting.path().to_owned();
                self.tasks_open = false;
                self.selected = Some(path.clone());
                self.task_target = None;
                self.search_target = None;
                self.load_error = None;
                self.tab = Tab::Notes;
                self.recording.path = Some(path.clone());
                self.recording.stop = Some(stop);
                self.recording.started = Some(Instant::now());
                self.recording.importing = importing;
                self.recording.phase = if importing {
                    Phase::Finalizing
                } else {
                    Phase::Recording
                };
                if self.recording.stop_requested {
                    self.recording.request_stop();
                    self.tab = Tab::Enhanced;
                }
                self.documents.insert(path, Document::new(*document));
                self.refresh();
            }
            Event::Pipeline(event) => {
                if cfg!(any(target_os = "macos", windows)) {
                    match &event {
                        PipelineEvent::CaptureEvent(CaptureEvent::PermissionDenied { channel }) => {
                            let index = if *channel == notetaker_capture::Channel::Mic {
                                0
                            } else {
                                1
                            };
                            self.permissions.channels[index] =
                                notetaker_capture::Permission::Denied;
                            self.permissions.failed[index] = true;
                            if index == 0 {
                                self.permissions.show_requested = true;
                                self.error = Some(crate::permissions::MICROPHONE_DENIED.into());
                            }
                        }
                        PipelineEvent::CaptureEvent(CaptureEvent::Error { channel, .. }) => {
                            self.permissions.capture_failed(usize::from(
                                *channel != notetaker_capture::Channel::Mic,
                            ));
                        }
                        PipelineEvent::Levels { mic, system } => {
                            if *mic > 0.0005 {
                                self.permissions.audio_received(0);
                            }
                            if *system > 0.0005 {
                                self.permissions.audio_received(1);
                            }
                        }
                        _ => {}
                    }
                }
                if matches!(&event,PipelineEvent::Levels {system,..} if *system > 0.0005)
                    && matches!(self.call_prompt, Some(CallPrompt::Stop { .. }))
                {
                    self.call_prompt = None;
                    self.recording.call_end_suppressed = true;
                }
                if cfg!(any(target_os = "macos", windows))
                    && !self.recording.importing
                    && self.permissions.blocked().is_some()
                    && matches!(
                        &event,
                        PipelineEvent::CaptureEvent(
                            CaptureEvent::Error {
                                channel: notetaker_capture::Channel::Mic,
                                ..
                            } | CaptureEvent::PermissionDenied {
                                channel: notetaker_capture::Channel::Mic
                            }
                        )
                    )
                {
                    self.recording.request_stop();
                }
                let previous = self.recording.phase;
                self.recording.apply(&event);
                if self.recording.phase != Phase::Recording {
                    self.recording.assist.schedule.stop();
                }
                if let PipelineEvent::Warning(message) = &event {
                    self.notices
                        .push((crate::theme::ToastLevel::Info, message.clone()));
                }
                if let PipelineEvent::Error(message)
                | PipelineEvent::CaptureEvent(CaptureEvent::Error { message, .. }) = &event
                {
                    let permission_reason = if matches!(
                        &event,
                        PipelineEvent::CaptureEvent(CaptureEvent::Error {
                            channel: notetaker_capture::Channel::Mic,
                            ..
                        })
                    ) {
                        self.permissions.blocked()
                    } else {
                        None
                    };
                    if permission_reason.is_some() {
                        self.permissions.show_requested = true;
                    }
                    self.error =
                        Some(permission_reason.map_or_else(|| message.clone(), str::to_owned));
                }
                if previous != Phase::Finalizing
                    && self.recording.phase == Phase::Finalizing
                    && self.selected == self.recording.path
                {
                    self.tab = Tab::Enhanced;
                }
                if let PipelineEvent::CaptureIssue(issue) = &event
                    && let Some(doc) = self
                        .recording
                        .path
                        .as_ref()
                        .and_then(|p| self.documents.get_mut(p))
                {
                    doc.data.meta.capture_issues.push(issue.clone());
                }
                if let PipelineEvent::LiveSpeakers(ref live) = event
                    && let Some(doc) = self
                        .recording
                        .path
                        .as_ref()
                        .and_then(|path| self.documents.get_mut(path))
                {
                    doc.merge_live(live);
                }
                if let PipelineEvent::LiveSegments(segments) = event
                    && let Some(doc) = self
                        .recording
                        .path
                        .as_ref()
                        .and_then(|path| self.documents.get_mut(path))
                {
                    doc.merge_live(&Transcript {
                        segments,
                        ..Default::default()
                    });
                }
            }
            Event::RecordDone {
                source_issue,
                path,
                document,
                error,
            } => {
                if let (Some(path), Some(data)) = (path, document) {
                    if let Some(doc) = self.documents.get_mut(&path) {
                        doc.data.meta = data.meta;
                        doc.data.system_audio = data.system_audio;
                        let bookmarks = doc.data.transcript.bookmarks.clone();
                        doc.data.transcript = data.transcript;
                        for bookmark in bookmarks {
                            if !doc
                                .data
                                .transcript
                                .bookmarks
                                .iter()
                                .any(|b| b.id == bookmark.id)
                            {
                                doc.data.transcript.bookmarks.push(bookmark);
                            }
                        }
                        doc.data.revisions.transcript = data.revisions.transcript;
                        doc.changed();
                    } else {
                        self.documents.insert(path.clone(), Document::new(*data));
                    }
                    if error.is_none() {
                        self.schedule_summary(path);
                    }
                }
                self.detector.recording_stopped();
                self.recording.phase = Phase::Idle;
                self.recording.stop = None;
                if let Some(error) = error {
                    self.error = Some(error);
                }
                if let Some(reason) = source_issue {
                    self.record_options_pending = None;
                    self.record_source_guard = None;
                    self.record_microphone_id = None;
                    self.record_dialog_requested = true;
                    self.record_source_missing = true;
                    self.record_options_notice = Some(reason);
                    self.inventory_pending = true;
                    self.send(Command::Inventory);
                }
                self.refresh();
            }
            Event::ReloadEnhanced { path, value } => {
                if let Some(doc) = self.documents.get_mut(&path) {
                    doc.data.enhanced = value.value;
                    doc.data.revisions.enhanced = value.revision;
                }
            }
            Event::EnhancedChunk { path, text } => {
                if let Some(text_buffer) = self
                    .documents
                    .get_mut(&path)
                    .and_then(|doc| doc.generation.as_mut())
                {
                    text_buffer.push_str(&text);
                }
            }
            Event::Enhanced { path, result } => {
                self.enhancing = None;
                if let Some(doc) = self.documents.get_mut(&path) {
                    doc.generation = None;
                    match result {
                        Ok(text) => {
                            if let Some(change) = text.title_change {
                                doc.data.meta.title = change.generated.clone();
                                doc.data.meta.title_source =
                                    Some(notetaker_core::TitleSource::Generated);
                                self.title_changes.push_back(TitleUndo {
                                    meeting: doc.data.meeting.clone(),
                                    previous: change.previous,
                                    generated: change.generated,
                                });
                            }
                            doc.data.enhanced = text.text;
                            self.warnings = text.warnings;
                            doc.data.revisions.enhanced = text.revision;
                            doc.data.meta.template = Some(doc.template.clone());
                            doc.data.meta.summary = Some(text.stamp);
                        }
                        Err(error) => {
                            self.error = Some(error);
                        }
                    }
                }
                self.refresh();
            }
            Event::RecordingRemembered(result) => {
                if let Err(error) = result {
                    self.error = Some(error);
                }
            }
            Event::Voices(result) => match result {
                Ok(voices) => self.voices = voices,
                Err(error) => self.error = Some(error),
            },
            Event::ModelStatus(model, status) => {
                self.quickstart.models.set(&model, status);
            }
            Event::Models(models) => {
                self.quickstart.models = models;
            }
            Event::DownloadProgress(message) => {
                if let Some(transfer) = &mut self.quickstart.transfer {
                    transfer.update(&message, Instant::now());
                }
                if self.download_messages.len() == 8 {
                    self.download_messages.pop_front();
                }
                self.download_messages.push_back(message);
            }
            Event::Downloaded(result, models) => {
                let optional = self
                    .quickstart
                    .download_model
                    .as_deref()
                    .is_some_and(crate::quickstart::optional);
                if optional
                    && !self.quickstart.retry_requested
                    && let Some(error) = result.as_ref().err()
                    && let Some(model) = &self.quickstart.download_model
                {
                    self.quickstart
                        .optional_errors
                        .insert(model.clone(), error.clone());
                }
                self.quickstart.download_error = if optional {
                    None
                } else {
                    result.as_ref().err().cloned()
                };
                self.quickstart.retry_at = result
                    .as_ref()
                    .err()
                    .map(|_| Instant::now() + Duration::from_secs(60));
                self.downloading = false;
                if self.quickstart.retry_requested {
                    self.quickstart.retry_requested = false;
                    self.quickstart.retry_at = None;
                    self.quickstart.download_error = None;
                }
                // Cancelled workers do not carry a fresh readiness snapshot.
                if !self.quickstart.cancel.is_cancelled() {
                    self.quickstart.models = models;
                }
                match result {
                    Ok(()) => {
                        self.start_semantic_index();
                        let message = if self.quickstart.download_model.as_deref()
                            == Some(notetaker_runtime::gpu_addon::ID)
                        {
                            "Дополнение NVIDIA CUDA установлено"
                        } else {
                            "Модель готова"
                        };
                        self.download_messages.push_back(message.into());
                    }
                    Err(_) => { /* The quiet status line owns errors and retry. */ }
                }
            }
            Event::SettingsSaved(result, persist_llm) => {
                self.settings_pending = false;
                match result {
                    Ok((settings, llm)) => {
                        self.llm_configured |= persist_llm;
                        let changed_library = self.settings.library != settings.library;
                        if self.settings.models_path() != settings.models_path() {
                            self.quickstart.download_error = None;
                            self.quickstart.retry_at = None;
                            self.semantic_ready = false;
                        }
                        let timezone_changed =
                            self.settings.calendar_timezone != settings.calendar_timezone;
                        let changed_secrets: std::collections::BTreeSet<_> =
                            self.settings_secrets_sent.keys().cloned().collect();
                        let calendar_changed = self.settings.calendars != settings.calendars
                            || timezone_changed
                            || !changed_secrets.is_empty();
                        self.calendar_secrets
                            .retain(|id, value| self.settings_secrets_sent.get(id) != Some(value));
                        self.settings_secrets_sent.clear();
                        if calendar_changed {
                            self.calendar_reports.retain(|report| {
                                !timezone_changed
                                    && !changed_secrets.contains(&report.id)
                                    && settings.calendars.iter().any(|s| s.id == report.id)
                                    && self.settings.calendars.iter().any(|s| s.id == report.id)
                            });
                            self.rebuild_calendar_events();
                            self.calendar_error = None;
                            let present = |key: &(String, chrono::DateTime<chrono::Utc>)| {
                                self.calendar_events
                                    .iter()
                                    .any(|e| e.link.uid == key.0 && e.start == key.1)
                            };
                            if self
                                .calendar_reminder
                                .as_ref()
                                .is_some_and(|key| !present(key))
                            {
                                self.calendar_reminder = None;
                            }
                            self.reminded_events.retain(present);
                            self.calendar_busy = false;
                            self.calendar_generation += 1;
                            self.calendar_checked = None;
                        }
                        if matches!(self.call_prompt, Some(CallPrompt::Start { .. }))
                            && (self.settings.detect_calls != settings.detect_calls
                                || self.settings.detect_browsers != settings.detect_browsers
                                || self.settings.detect_any_microphone
                                    != settings.detect_any_microphone
                                || self.settings.call_apps != settings.call_apps)
                        {
                            self.call_prompt = None;
                        }
                        self.settings_draft.last_recording = settings.last_recording.clone();
                        self.record_model = settings.model.clone();
                        self.record_mode = settings.mode;
                        self.semantic_enabled =
                            settings.semantic_search || !llm.embeddings.provider.is_empty();
                        self.settings = settings;
                        self.connections.load(&llm);
                        *self.llm = llm;
                        if changed_library {
                            self.chat = Default::default();
                            self.folder_filter = None;
                            self.tag_filter = None;
                            self.tasks.clear();
                            self.brief = None;
                            self.followup_text.clear();
                            self.followup_path = None;
                            self.selected = None;
                            self.documents.clear();
                            self.rows.clear();
                            self.templates.clear();
                            self.recording_mode_check = None;
                            self.semantic_ready = false;
                            self.semantic_progress = None;
                            self.semantic_note = None;
                            self.search_target = None;
                            self.loading.clear();
                            self.load_error = None;
                            self.task_target = None;
                            self.search_target = None;
                        }
                        self.status = "Настройки сохранены".into();
                        if changed_library {
                            self.ktalk = Default::default();
                            self.ktalk.load_root = Some(self.settings.library.clone());
                        }
                        self.refresh();
                    }
                    Err(error) => {
                        self.settings_autosave.pending = true;
                        self.settings_autosave.llm |= persist_llm;
                        self.settings_autosave.error = Some(error);
                    }
                }
            }
        }
    }
}

fn summary_provider(
    configured: bool,
    llm: &ActiveLlm,
    mode: Mode,
) -> Result<&notetaker_llm::ProviderConfig, String> {
    if !configured {
        return Err("AI не подключён (Настройки → AI)".into());
    }
    let cache = match mode {
        Mode::Local => &llm.local,
        Mode::Hybrid => &llm.hybrid,
    };
    cache
        .get_or_init(|| {
            let config = llm
                .validate()
                .and_then(|text| notetaker_llm::Config::parse(&text))
                .map_err(|error| format!("{error:#}"))?;
            config
                .select_scenario(mode, notetaker_llm::Scenario::Summary, None)
                .map_err(|error| {
                    if mode == Mode::Local {
                        "Для конспекта Local нужен loopback-провайдер.".into()
                    } else {
                        format!("{error:#}")
                    }
                })
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn auto_summary_ready(enabled: bool, data: &DocumentData, llm: &ActiveLlm) -> bool {
    enabled
        && worker::summary_can_overwrite(data)
        && summary_provider(true, llm, data.meta.mode).is_ok()
}

pub fn timestamp(ms: u64) -> String {
    format!("{:02}:{:02}", ms / 60_000, ms / 1000 % 60)
}
pub fn speaker(channel: Channel) -> &'static str {
    match channel {
        Channel::Mic => "Я",
        Channel::System => "Собеседники",
    }
}
pub fn edit_segment(transcript: &mut Transcript, id: Uuid, text: String) -> bool {
    if let Some(segment) = transcript
        .segments
        .iter_mut()
        .find(|segment| segment.id == id)
        && segment.text != text
    {
        segment.text = text;
        segment.edited = true;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_settings_require_explicit_discard_and_cannot_bypass_meeting_edits() {
        let (mut state, _commands, _root, path) = fixture();
        state.exit_requested = true;
        state.settings_autosave.pending = true;
        state.settings_autosave.error = Some("invalid".into());
        assert!(!state.can_exit());
        assert!(state.can_discard_settings());
        state.documents.get_mut(&path).unwrap().dirty.notes = true;
        assert!(!state.can_discard_settings());
        state.documents.get_mut(&path).unwrap().dirty.notes = false;
        state.settings_autosave = Default::default();
        assert!(state.can_exit());
    }
    #[test]
    fn exit_guards_cover_only_durable_work_and_force_overrides_them() {
        type Block = fn(&mut AppState, &PathBuf);
        let cases: &[(&str, Block)] = &[
            ("starting", |s, _| s.recording.phase = Phase::Starting),
            ("recording", |s, _| s.recording.phase = Phase::Recording),
            ("final pass", |s, _| s.recording.phase = Phase::Finalizing),
            ("bookmark", |s, _| s.recording.assist.bookmarks_pending = 1),
            ("Tolk commit", |s, _| s.ktalk.busy = true),
            ("settings write", |s, _| s.settings_pending = true),
            ("settings pending", |s, _| {
                s.settings_autosave.pending = true
            }),
            ("settings error", |s, _| {
                s.settings_autosave.pending = true;
                s.settings_autosave.error = Some("invalid".into());
            }),
            ("notes", |s, p| {
                s.documents.get_mut(p).unwrap().dirty.notes = true
            }),
            ("transcript", |s, p| {
                s.documents.get_mut(p).unwrap().dirty.transcript = true
            }),
            ("summary", |s, p| {
                s.documents.get_mut(p).unwrap().dirty.enhanced = true
            }),
            ("saving", |s, p| {
                s.documents.get_mut(p).unwrap().saving = true
            }),
            ("speaker edit", |s, p| {
                s.documents.get_mut(p).unwrap().speaker_ui.busy = true
            }),
            ("attachment", |s, p| {
                s.documents.get_mut(p).unwrap().attachments_pending = 1
            }),
            ("AI save queue", |s, _| {
                s.pending_ai.push_back(crate::ai::Action {
                    index: 3,
                    operation: crate::ai::Operation::Save,
                    provider: Default::default(),
                    key: String::new(),
                    cancel: Default::default(),
                    verified: false,
                })
            }),
        ];
        for (name, block) in cases {
            let (mut state, _commands, _root, path) = fixture();
            assert!(!state.can_exit());
            state.exit_requested = true;
            assert!(state.can_exit(), "baseline {name}");
            block(&mut state, &path);
            assert!(!state.can_exit(), "{name}");
            let at = Instant::now();
            state.shutdown.request(at);
            assert!(state.shutdown.force(at + Duration::from_secs(10)));
            assert!(state.can_exit(), "forced {name}");
        }
    }
    #[test]
    fn abandoned_reads_and_downloads_do_not_gate_exit() {
        let (mut state, _commands, _root, path) = fixture();
        state.exit_requested = true;
        state.downloading = true;
        state.quickstart.probe_busy = true;
        state.semantic_running = true;
        state.calendar_busy = true;
        state.chat.busy = true;
        state.draft_busy = true;
        state.enhancing = Some(path);
        assert!(state.can_exit());
    }
    #[test]
    fn exit_cancels_calendar_and_search_requests_with_their_shared_token() {
        let (mut state, commands, _events) = crate::test_ui::state();
        state.refresh_results();
        state.refresh_calendar();
        state.exit();
        let mut seen = 0;
        for command in commands.try_iter() {
            if let Command::List(ListRequest { cancel, .. }) | Command::Calendar { cancel, .. } =
                command
            {
                assert!(cancel.is_cancelled());
                seen += 1;
            }
        }
        assert_eq!(seen, 2);
        assert!(state.can_exit());
    }
    #[cfg(unix)]
    #[test]
    fn quit_kills_download_without_waiting_for_its_completion_event_and_keeps_partial() {
        let (mut state, _commands, _events) = crate::test_ui::state();
        let root = tempfile::tempdir().unwrap();
        let part = root.path().join("model.part");
        std::fs::write(&part, b"partial model").unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 60 & wait"]);
        let (mut child, _lease) = state.quickstart.cancel.spawn(&mut command).unwrap();
        state.downloading = true;
        state.exit();
        assert!(state.quickstart.cancel.is_cancelled());
        assert!(state.downloading, "no Downloaded event was needed");
        assert!(state.can_exit());
        let until = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read(part).unwrap(), b"partial model");
    }
    use notetaker_core::{Segment, Source, SpeakerId};
    #[test]
    fn quick_button_and_hotkey_use_saved_options_after_fresh_inventory() {
        for hotkey in [false, true] {
            let (mut state, commands, _root, _path) = fixture();
            state.ready = true;
            state.settings.auto_stop_minutes = 7;
            let inventory = crate::test_ui::recording_inventory();
            let mut settings = state.settings.clone();
            settings.model = "parakeet-v3".into();
            settings.mode = notetaker_core::Mode::Hybrid;
            let options =
                crate::recording_options::remember(&inventory, &settings, Some(42), None).unwrap();
            state.settings.last_recording = Some(options);
            state.title = "Название прошлой встречи".into();
            if hotkey {
                state.toggle_recording();
            } else {
                state.start_quick_recording();
            }
            assert!(matches!(commands.try_recv().unwrap(), Command::Inventory));
            assert!(commands.try_recv().is_err());
            state.apply(Event::Inventory(Ok(inventory)));
            let Command::Record(request) = commands.try_recv().unwrap() else {
                panic!("recording command");
            };
            assert_eq!(request.settings.model, "parakeet-v3");
            assert_eq!(request.settings.mode, notetaker_core::Mode::Hybrid);
            assert_eq!(request.process_id, Some(42));
            assert_eq!(request.process_birth, Some(100));
            assert_eq!(request.microphone_id.as_deref(), Some("mic"));
            assert_eq!(request.settings.auto_stop_minutes, 7);
            assert!(
                matches!(request.title_source,Some(notetaker_core::TitleSource::Placeholder {ref value}) if value==&request.title)
            );
            assert!(!state.record_dialog_requested);
        }
    }
    #[test]
    fn quick_start_reapplies_the_current_folder_privacy_rule() {
        let (mut state, commands, root, _path) = fixture();
        state.ready = true;
        state.settings.library = root.path().into();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let mut folders = library.load_folders().unwrap();
        folders.value.insert(
            "Личная".into(),
            notetaker_core::folders::FolderSettings {
                mode: Some(notetaker_core::Mode::Local),
                ..Default::default()
            },
        );
        library
            .save_folders(&folders.value, folders.revision)
            .unwrap();
        state.folder_filter = Some("Личная".into());
        let mut settings = state.settings.clone();
        settings.mode = notetaker_core::Mode::Hybrid;
        settings.folder_mode_override = Some(notetaker_core::Mode::Hybrid);
        state.settings.last_recording = Some(
            crate::recording_options::remember(
                &crate::test_ui::recording_inventory(),
                &settings,
                None,
                None,
            )
            .unwrap(),
        );
        state.start_quick_recording();
        commands.try_recv().unwrap();
        state.apply(Event::Inventory(Ok(crate::test_ui::recording_inventory())));
        let Command::Record(request) = commands.try_recv().unwrap() else {
            panic!("record");
        };
        assert_eq!(request.settings.folder_mode_override, None);
        let (meta, _) = worker::recording_metadata(
            &library,
            &request.settings,
            &request.title,
            request.event.as_ref(),
            request.brief.as_deref(),
        )
        .unwrap();
        assert_eq!(meta.mode, notetaker_core::Mode::Local);
    }
    #[test]
    fn source_error_retry_preserves_current_drafts_and_requires_explicit_source_choice() {
        let (mut state, commands, _root, _path) = fixture();
        state.ready = true;
        state.title = "Моё название".into();
        state.record_model = "parakeet-v3".into();
        state.record_mode = notetaker_core::Mode::Hybrid;
        state.record_mode_edited = true;
        state.start_recording();
        commands.try_iter().for_each(drop);
        state.apply(Event::RecordDone {
            source_issue: Some("Источник исчез".into()),
            path: None,
            document: None,
            error: None,
        });
        state.apply(Event::Inventory(Ok(crate::test_ui::recording_inventory())));
        assert!(state.record_source_missing && state.record_dialog_requested);
        assert_eq!(state.title, "Моё название");
        assert_eq!(state.record_model, "parakeet-v3");
        assert_eq!(state.record_mode, notetaker_core::Mode::Hybrid);
        assert!(state.record_mode_edited);
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, Command::Record(_)))
        );
        state.process_id = None;
        state.confirm_record_source();
        assert!(!state.record_source_missing);
        state.start_recording();
        let Command::Record(request) = commands
            .try_iter()
            .find(|command| matches!(command, Command::Record(_)))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(request.title, "Моё название");
        assert!(request.source_guard.is_some());
    }
    #[test]
    fn quick_start_first_run_or_missing_saved_source_opens_options_without_guessing() {
        let (mut first, commands, _root, _path) = fixture();
        first.ready = true;
        first.toggle_recording();
        assert!(first.record_dialog_requested);
        assert!(matches!(commands.try_recv().unwrap(), Command::Inventory));
        assert!(commands.try_recv().is_err());
        for gone in ["process", "microphone", "output", "reused-pid"] {
            let (mut state, commands, _root, _path) = fixture();
            state.ready = true;
            state.settings.last_recording = Some(
                crate::recording_options::remember(
                    &crate::test_ui::recording_inventory(),
                    &state.settings,
                    Some(42),
                    None,
                )
                .unwrap(),
            );
            state.start_quick_recording();
            assert!(matches!(commands.try_recv().unwrap(), Command::Inventory));
            let mut inventory = crate::test_ui::recording_inventory();
            match gone {
                "process" => inventory.processes.clear(),
                "microphone" => inventory
                    .devices
                    .retain(|device| device.channel != notetaker_capture::Channel::Mic),
                "output" => inventory.devices[1].id = "changed-output".into(),
                _ => inventory.processes[0].started_at = 200,
            }
            state.apply(Event::Inventory(Ok(inventory)));
            assert!(
                state.record_dialog_requested && state.record_source_missing,
                "{gone}"
            );
            assert!(state.record_options_notice.is_some());
            assert!(commands.try_recv().is_err());
        }
    }
    fn call_end(
        pid: u32,
        birth: u64,
        reason: notetaker_detect::CallEndReason,
    ) -> notetaker_detect::DetectEvent {
        notetaker_detect::DetectEvent::CallEnded {
            pid,
            started_at: birth,
            reason,
            app: "Zoom".into(),
        }
    }
    fn attached_recording(state: &mut AppState) {
        state.recording.phase = Phase::Recording;
        state.recording.call_id = Some((42, 100));
        state.recording.path = state.selected.clone();
    }
    #[test]
    fn recording_without_an_initial_call_never_adopts_a_later_microphone_user() {
        for source in ["unattached", "metadata_only", "process", "hint"] {
            let attached = matches!(source, "process" | "hint");
            let (mut state, commands, _root, _path) = fixture();
            state.ready = true;
            state.title.clear();
            let calls = vec![notetaker_detect::DetectedCall {
                pid: 42,
                started_at: 100,
                app: "Zoom".into(),
                meeting_title: Some("Проверка звука".into()),
            }];
            if source != "unattached" {
                state.detector = Monitor::with_calls(calls.clone());
            }
            if source == "process" {
                state.process_id = Some(42);
            }
            if source == "hint" {
                state.call_prompt = Some(CallPrompt::Start {
                    pid: 42,
                    started_at: 100,
                    app: "Zoom".into(),
                    meeting_title: Some("Проверка звука".into()),
                });
                state.accept_call();
            } else {
                state.start_recording();
            }
            let Command::Record(request) = commands.try_recv().unwrap() else {
                panic!("expected recording");
            };
            assert_eq!(request.process_id, attached.then_some(42));
            if source == "metadata_only" {
                assert_eq!(request.title, "Проверка звука");
            }
            assert_eq!(state.recording.call_id, attached.then_some((42, 100)));
            let now = Instant::now();
            state.detector = Monitor::with_calls(calls);
            state.detected(
                &notetaker_detect::DetectEvent::CallStarted {
                    pid: 42,
                    started_at: 100,
                    app: "Zoom".into(),
                    meeting_title: Some("Проверка звука".into()),
                    source: notetaker_detect::DetectSource::Microphone,
                },
                now,
            );
            assert_eq!(state.recording.call_id, attached.then_some((42, 100)));
            state.detected(
                &call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited),
                now,
            );
            assert_eq!(state.call_prompt.is_some(), attached);
            for second in 1..=30 {
                state.tick_call_end(now + Duration::from_secs(second));
            }
            assert_eq!(state.recording.stop_requested, attached);
        }
    }
    #[test]
    fn file_processing_never_attaches_to_a_live_call_or_starts_a_countdown() {
        let (mut state, _commands, _root, _path) = fixture();
        state.recording.phase = Phase::Starting;
        state.recording.importing = true;
        state.detector = Monitor::with_calls(vec![notetaker_detect::DetectedCall {
            pid: 42,
            started_at: 100,
            app: "Zoom".into(),
            meeting_title: None,
        }]);
        let now = Instant::now();
        state.detected(
            &notetaker_detect::DetectEvent::CallStarted {
                pid: 42,
                started_at: 100,
                app: "Zoom".into(),
                meeting_title: None,
                source: notetaker_detect::DetectSource::Microphone,
            },
            now,
        );
        assert!(state.recording.call_id.is_none());
        state.recording.call_id = Some((42, 100));
        state.detected(
            &call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited),
            now,
        );
        state.tick_call_end(now + Duration::from_secs(60));
        assert!(state.call_prompt.is_none() && !state.recording.stop_requested);
    }
    #[test]
    fn call_end_countdown_requires_exact_process_exit_and_stops_at_zero() {
        let (mut state, _commands, _root, _path) = fixture();
        attached_recording(&mut state);
        let now = Instant::now();
        for event in [
            call_end(42, 100, notetaker_detect::CallEndReason::MicrophoneReleased),
            call_end(7, 100, notetaker_detect::CallEndReason::ProcessExited),
            call_end(42, 200, notetaker_detect::CallEndReason::ProcessExited),
        ] {
            state.detected(&event, now);
            assert!(state.call_prompt.is_none());
        }
        state.detected(
            &call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited),
            now,
        );
        assert!(
            matches!(state.call_prompt,Some(CallPrompt::Stop {countdown,..}) if countdown.remaining==Duration::from_secs(30))
        );
        for second in 1..30 {
            state.tick_call_end(now + Duration::from_secs(second));
        }
        assert!(!state.recording.stop_requested);
        state.tick_call_end(now + Duration::from_secs(30));
        assert!(state.recording.stop_requested);
        assert!(state.call_prompt.is_none());
    }
    #[test]
    fn call_end_countdown_caps_ticks_and_restarts_after_a_suspend_gap() {
        let (mut state, _commands, _root, _path) = fixture();
        attached_recording(&mut state);
        let now = Instant::now();
        state.detected(
            &call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited),
            now,
        );
        state.tick_call_end(now + Duration::from_secs(2));
        assert!(
            matches!(state.call_prompt, Some(CallPrompt::Stop { countdown, .. })
            if countdown.remaining == Duration::from_secs(29))
        );
        state.tick_call_end(now + Duration::from_secs(42));
        assert!(!state.recording.stop_requested);
        assert!(
            matches!(state.call_prompt, Some(CallPrompt::Stop { countdown, .. })
            if countdown.remaining == Duration::from_secs(30))
        );
        for second in 1..30 {
            state.tick_call_end(now + Duration::from_secs(42 + second));
        }
        assert!(!state.recording.stop_requested);
        state.tick_call_end(now + Duration::from_secs(72));
        assert!(state.recording.stop_requested && state.call_prompt.is_none());
    }
    #[test]
    fn call_end_continue_suppresses_until_a_new_attached_call() {
        let (mut state, _commands, _root, _path) = fixture();
        attached_recording(&mut state);
        let now = Instant::now();
        let event = call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited);
        state.detected(&event, now);
        state.dismiss_call();
        state.detected(&event, now);
        state.tick_call_end(now + Duration::from_secs(60));
        assert!(!state.recording.stop_requested && state.call_prompt.is_none());
        state.detector = Monitor::with_calls(vec![notetaker_detect::DetectedCall {
            pid: 43,
            started_at: 200,
            app: "Zoom".into(),
            meeting_title: None,
        }]);
        state.detected(
            &notetaker_detect::DetectEvent::CallStarted {
                pid: 43,
                started_at: 200,
                app: "Zoom".into(),
                meeting_title: None,
                source: notetaker_detect::DetectSource::Microphone,
            },
            now,
        );
        state.detected(
            &call_end(43, 200, notetaker_detect::CallEndReason::ProcessExited),
            now,
        );
        assert!(matches!(
            state.call_prompt,
            Some(CallPrompt::Stop { pid: 43, .. })
        ));
    }
    #[test]
    fn call_end_setting_off_and_resumed_system_sound_cancel_countdown() {
        let now = Instant::now();
        let event = call_end(42, 100, notetaker_detect::CallEndReason::ProcessExited);
        let (mut state, _commands, _root, _path) = fixture();
        attached_recording(&mut state);
        state.settings.stop_on_call_end = false;
        state.detected(&event, now);
        assert!(state.call_prompt.is_none());
        state.settings.stop_on_call_end = true;
        state.detected(&event, now);
        state.apply(Event::Pipeline(PipelineEvent::Levels {
            mic: 0.1,
            system: 0.0,
        }));
        assert!(state.call_prompt.is_some());
        state.apply(Event::Pipeline(PipelineEvent::Levels {
            mic: 0.0,
            system: 0.01,
        }));
        state.tick_call_end(now + Duration::from_secs(60));
        assert!(state.call_prompt.is_none() && !state.recording.stop_requested);
        state.recording.call_end_suppressed = false;
        state.detected(&event, now);
        state.settings.stop_on_call_end = false;
        state.tick_call_end(now + Duration::from_secs(60));
        assert!(state.call_prompt.is_none() && !state.recording.stop_requested);
        state.settings.stop_on_call_end = true;
        state.settings_draft.stop_on_call_end = false;
        state.recording.call_end_suppressed = false;
        state.detected(&event, now);
        assert!(state.call_prompt.is_none() && !state.recording.stop_requested);
    }
    #[test]
    fn live_stop_cancels_and_bookmark_button_uses_atomic_worker_commands() {
        let (mut state, commands, _root, path) = fixture();
        state.recording.path = Some(path.clone());
        state.recording.phase = Phase::Recording;
        state.recording.stopped = Some(Duration::from_secs(42));
        let cancel = state
            .recording
            .assist
            .schedule
            .begin(0, 3, true, true, true)
            .unwrap();
        state.add_bookmark();
        let Command::Bookmark { meeting, bookmark } = commands.recv().unwrap() else {
            panic!("bookmark");
        };
        assert_eq!(meeting.path(), path);
        assert_eq!(bookmark.at_ms, 42_000);
        state.recording.assist.label.as_mut().unwrap().2 = "Решение".into();
        state.save_bookmark_label();
        let Command::BookmarkLabel { id, label, .. } = commands.recv().unwrap() else {
            panic!("label");
        };
        assert_eq!(id, bookmark.id);
        assert_eq!(label, "Решение");
        state.recording.request_stop();
        assert!(cancel.is_cancelled());
        state.add_bookmark();
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn live_edit_ack_keeps_newer_segments_and_delayed_deltas_keep_the_voice() {
        let (mut state, _commands, _root, path) = fixture();
        state.recording.path = Some(path.clone());
        state.recording.phase = Phase::Recording;
        let first = Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("live-1".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 3000,
            text: "Синтетическая реплика".into(),
            source: Source::Live,
            edited: false,
            lang: None,
        };
        let meeting = state.documents[&path].data.meeting.clone();
        meeting
            .update_transcript(|t| t.segments.push(first.clone()))
            .unwrap();
        state.apply(Event::Pipeline(PipelineEvent::LiveSegments(vec![
            first.clone(),
        ])));
        let edit = notetaker_core::SpeakerEdit::Rename {
            speaker: "live-1".into(),
            name: "Участник А".into(),
            is_me: false,
            everywhere: false,
        };
        // Optimistic UI naming precedes the worker, just as edit_speakers does.
        notetaker_pipeline::live_speakers::apply_edit(
            &mut state.documents.get_mut(&path).unwrap().data.transcript,
            &edit,
        );
        let mut replies = Vec::new();
        worker::edit_live_speakers(&meeting, edit, |event| replies.push(event));
        let second = Segment {
            id: Uuid::now_v7(),
            start_ms: 4000,
            end_ms: 7000,
            ..first.clone()
        };
        meeting
            .update_transcript(|t| t.segments.push(second.clone()))
            .unwrap();
        state.apply(Event::Pipeline(PipelineEvent::LiveSegments(vec![
            second.clone(),
        ])));
        for reply in replies {
            state.apply(reply);
        }
        let transcript = &state.documents[&path].data.transcript;
        assert_eq!(transcript.segments.len(), 2);
        assert_eq!(transcript.speaker_name("live-1"), "Участник А");
        // A full speaker snapshot can arrive before its text delta.
        let third = Segment {
            id: Uuid::now_v7(),
            start_ms: 8000,
            end_ms: 11000,
            ..second
        };
        state.apply(Event::Pipeline(PipelineEvent::LiveSpeakers(Transcript {
            segments: vec![third.clone()],
            ..Default::default()
        })));
        let neutral = Segment {
            speaker: SpeakerId("them".into()),
            ..third.clone()
        };
        state.apply(Event::Pipeline(PipelineEvent::LiveSegments(vec![neutral])));
        let transcript = &state.documents[&path].data.transcript;
        assert_eq!(transcript.segments.len(), 3);
        assert_eq!(transcript.segments[2].speaker, third.speaker);
        // A delayed acknowledgement from a previous meeting cannot enter a new one.
        state.apply(Event::LiveTranscript {
            path: path.with_file_name("other"),
            transcript: Transcript {
                segments: vec![Segment {
                    id: Uuid::now_v7(),
                    ..third
                }],
                ..Default::default()
            },
        });
        assert_eq!(state.documents[&path].data.transcript.segments.len(), 3);
    }

    #[test]
    fn live_transcript_retains_deltas_without_buffering_disabled_assistance() {
        let (mut state, _commands, _root, path) = fixture();
        state.recording.path = Some(path);
        state.recording.phase = Phase::Recording;
        let segment = Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("me".into()),
            channel: Channel::Mic,
            start_ms: 0,
            end_ms: 1000,
            text: "Новая строка".into(),
            source: Source::Live,
            edited: false,
            lang: None,
        };
        state.apply(Event::Pipeline(PipelineEvent::LiveSegments(vec![
            segment.clone(),
        ])));
        state.apply(Event::Pipeline(PipelineEvent::LiveSegments(vec![segment])));
        state.chat.open(
            Some(
                state.documents[&state.recording.path.clone().unwrap()]
                    .data
                    .meeting
                    .clone(),
            ),
            "Запись".into(),
        );
        state
            .documents
            .get_mut(state.recording.path.as_ref().unwrap())
            .unwrap()
            .data
            .notes = "Личная заметка".into();
        state.chat.question = "Что решили?".into();
        state.ask();
        let Command::Chat {
            live: Some((notes, transcript)),
            ..
        } = _commands.try_recv().unwrap()
        else {
            panic!("live chat snapshot");
        };
        assert_eq!(notes, "Личная заметка");
        assert_eq!(transcript.named_text().matches("Новая строка").count(), 1);
        state.chat.busy = false;
        assert!(state.recording.assist.pending.is_empty());
        state.request_live(false, true);
        assert!(!state.recording.assist.schedule.busy());
    }

    #[test]
    fn autosave_waits_for_recording_summary_note_and_pending_save() {
        for block in 0..4 {
            let (mut state, commands, root, path) = fixture();
            state.ready = true;
            state.settings_draft.library = root.path().into();
            match block {
                0 => state.recording.phase = Phase::Recording,
                1 => state.enhancing = Some(path.clone()),
                2 => state.documents.get_mut(&path).unwrap().dirty.notes = true,
                _ => state.settings_pending = true,
            }
            state.settings_draft.user_name = "Иван".into();
            state.save_preferences();
            assert!(commands.try_recv().is_err());
            assert!(state.settings_autosave.pending);
            state.recording.phase = Phase::Idle;
            state.enhancing = None;
            state.documents.get_mut(&path).unwrap().dirty = Fields::default();
            state.settings_pending = false;
            state.poll_settings(Instant::now());
            let Command::Settings {
                settings,
                persist_llm,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("settings expected")
            };
            assert_eq!(settings.user_name, "Иван");
            assert!(!persist_llm);
            assert!(!state.settings_autosave.pending);
        }
    }
    #[test]
    fn autosave_debounces_and_does_not_overwrite_newer_drafts_or_secrets() {
        let (mut state, commands, root, _) = fixture();
        state.ready = true;
        state.settings_draft.library = root.path().into();
        state.settings_draft.user_name = "First".into();
        let start = Instant::now();
        state.settings_edited(true, false);
        assert!(commands.try_recv().is_err());
        state.poll_settings(start + Duration::from_millis(800));
        let Command::Settings {
            settings,
            llm,
            persist_llm,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("settings expected")
        };
        state.settings_draft.user_name = "Second".into();
        state.llm_draft.providers[0].model = "new-model".into();
        state.settings_edited(false, true);
        state
            .calendar_secrets
            .insert("calendar-new".into(), "https://example.org/new.ics".into());
        state.apply(Event::SettingsSaved(Ok((settings, llm)), persist_llm));
        assert_eq!(state.settings.user_name, "First");
        assert_eq!(state.settings_draft.user_name, "Second");
        assert!(state.calendar_secrets.contains_key("calendar-new"));
        state.calendar_secrets.clear();
        state.poll_settings(Instant::now());
        let Command::Settings { settings, .. } = commands
            .try_iter()
            .find(|cmd| matches!(cmd, Command::Settings { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(settings.user_name, "Second");
        assert_eq!(state.llm_draft.providers[0].model, "new-model");
    }
    #[test]
    fn autosave_rejects_invalid_preferences_and_partial_provider_edits() {
        let (mut state, commands, root, _) = fixture();
        state.ready = true;
        state.settings_draft.library = "relative".into();
        state.save_preferences();
        assert!(commands.try_recv().is_err());
        assert!(state.settings_autosave.error.is_some());
        state.settings_draft.library = root.path().into();
        state.llm_draft.providers[0].id = "unfinished".into();
        state.save_settings();
        assert!(commands.try_recv().is_err());
        assert!(state.settings_autosave.error.is_some());
        state.llm_draft.defaults.local = "unfinished".into();
        state.llm_draft.defaults.hybrid = "unfinished".into();
        state.save_settings();
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Settings {
                persist_llm: true,
                ..
            }
        ));
    }
    #[test]
    fn connection_changes_use_the_blocked_autosave_queue() {
        let (mut state, commands, root, _) = fixture();
        state.ready = true;
        state.settings_draft.library = root.path().into();
        state.recording.phase = Phase::Recording;
        let provider = crate::config::ProviderSettings {
            id: "custom-gateway".into(),
            ..Default::default()
        };
        state.send(Command::Ai(crate::ai::Action {
            index: 3,
            operation: crate::ai::Operation::Save,
            provider: provider.clone(),
            key: String::new(),
            cancel: Default::default(),
            verified: false,
        }));
        assert!(commands.try_recv().is_err());
        state.recording.phase = Phase::Idle;
        state.poll_settings(Instant::now());
        assert!(matches!(commands.try_recv().unwrap(), Command::Ai(_)));
        state.apply(Event::Ai(crate::ai::Response {
            index: 3,
            operation: crate::ai::Operation::Save,
            provider,
            result: Ok(Vec::new()),
            latency: Duration::ZERO,
        }));
        let Command::Settings {
            llm, persist_llm, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("settings expected")
        };
        assert!(persist_llm);
        assert_eq!(llm.defaults.hybrid, "ollama");
        assert!(
            llm.providers
                .iter()
                .any(|provider| provider.id == "custom-gateway")
        );
    }
    #[test]
    fn autosave_rejects_invalid_calendar_secret_without_echoing_it() {
        let (mut state, commands, root, _) = fixture();
        state.ready = true;
        state.settings_draft.library = root.path().into();
        state
            .calendar_secrets
            .insert("calendar-new".into(), "http://example.org/PRIVATE".into());
        state.save_preferences();
        assert!(commands.try_recv().is_err());
        assert!(
            !state
                .settings_autosave
                .error
                .as_ref()
                .unwrap()
                .contains("PRIVATE")
        );
    }
    #[test]
    fn quickstart_preferences_do_not_create_a_configured_ai_provider() {
        let (mut state, commands, _root, _) = fixture();
        state.ready = true;
        state.settings_draft.user_name = "Иван".into();
        state.settings_draft.onboarding_complete = Some(true);
        state.save_preferences();
        let Command::Settings {
            settings,
            llm,
            persist_llm,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("settings expected")
        };
        assert!(!persist_llm);
        state.apply(Event::SettingsSaved(Ok((settings, llm)), persist_llm));
        assert!(!state.llm_configured);
        assert_eq!(state.settings.user_name, "Иван");
        assert_eq!(state.settings.onboarding_complete, Some(true));
    }
    #[test]
    fn automatic_models_use_priority_retry_and_never_overlap_recording() {
        let (mut state, commands, _root, _) = fixture();
        state.ready = true;
        state.quickstart.models = Default::default();
        let model = state.settings.model.clone();
        crate::quickstart::auto_download(&mut state);
        assert!(matches!(commands.try_recv().unwrap(), Command::Download(id, _) if id == model));
        crate::quickstart::auto_download(&mut state);
        assert!(commands.try_recv().is_err());
        state.apply(Event::Downloaded(
            Err("network".into()),
            state.quickstart.models.clone(),
        ));
        crate::quickstart::auto_download(&mut state);
        assert!(commands.try_recv().is_err());
        state.quickstart.retry_at = Some(Instant::now());
        crate::quickstart::auto_download(&mut state);
        assert!(matches!(commands.try_recv().unwrap(), Command::Download(id, _) if id == model));
        state.downloading = false;
        state.quickstart.models.gigaam = crate::quickstart::Status::Ready;
        state.quickstart.models.parakeet = crate::quickstart::Status::Ready;
        state.recording.phase = Phase::Recording;
        crate::quickstart::auto_download(&mut state);
        assert!(commands.try_recv().is_err());
        state.recording.phase = Phase::Idle;
        crate::quickstart::auto_download(&mut state);
        assert!(
            matches!(commands.try_recv().unwrap(), Command::Download(id, _) if id == "diarization")
        );
        state.downloading = false;
        state.quickstart.models.diarization = crate::quickstart::Status::Ready;
        crate::quickstart::auto_download(&mut state);
        assert!(commands.try_recv().is_err());
        state.settings.semantic_search = true;
        crate::quickstart::auto_download(&mut state);
        assert!(
            matches!(commands.try_recv().unwrap(), Command::Download(id, _) if id == "semantic")
        );
    }
    #[test]
    fn model_folder_change_waits_for_downloads_and_indexing() {
        let (mut state, commands, root, _) = fixture();
        state.ready = true;
        let folder = root.path().join("models");
        state.settings_draft.models_folder = Some(folder.clone());
        state.downloading = true;
        state.save_preferences();
        assert!(commands.try_recv().is_err());
        state.downloading = false;
        state.semantic_running = true;
        state.poll_settings(Instant::now());
        assert!(commands.try_recv().is_err());
        state.semantic_running = false;
        state.poll_settings(Instant::now());
        let Command::Settings { settings, .. } = commands.try_recv().unwrap() else {
            panic!("settings expected")
        };
        assert_eq!(settings.models_path(), folder);
    }
    #[test]
    fn first_run_is_once_and_legacy_users_can_reopen() {
        let (mut state, _commands, _root, _) = fixture();
        let mut panel = crate::quickstart::Panel::default();
        panel.tick(&mut state);
        assert!(!panel.open);
        state.ready = true;
        state.settings.onboarding_complete = Some(false);
        panel.tick(&mut state);
        assert!(panel.open);
        panel.open = false;
        panel.tick(&mut state);
        assert!(!panel.open);
        let mut next_session = crate::quickstart::Panel::default();
        state.settings.onboarding_complete = None;
        next_session.tick(&mut state);
        assert!(!next_session.open);
        next_session.open = true;
        next_session.tick(&mut state);
        assert!(next_session.open);
    }
    #[test]
    fn capture_probe_blocks_recording_until_finished() {
        let (mut state, commands, _root, _) = fixture();
        state.ready = true;
        state.quickstart.models = Default::default();
        state.quickstart.probe_busy = true;
        state.start_recording();
        assert!(commands.try_recv().is_err());
        state.quickstart.probe_busy = false;
        state.start_recording();
        assert!(commands.try_recv().is_err());
        state.quickstart.models.gigaam = crate::quickstart::Status::Ready;
        state.quickstart.models.parakeet = crate::quickstart::Status::Ready;
        state.start_recording();
        assert!(matches!(commands.try_recv().unwrap(), Command::Record(_)));
    }
    #[test]
    fn task_result_preserves_concurrent_notes_edit() {
        let (mut state, _, _root, path) = fixture();
        let document = state.documents.get_mut(&path).unwrap();
        document.data.notes = "Новая заметка".into();
        document.dirty.notes = true;
        let mut data = DocumentData::read(document.data.meeting.clone()).unwrap();
        data.enhanced = "- [x] Сделать".into();
        state.apply(Event::TaskToggled {
            path: path.clone(),
            result: Ok(Box::new(data)),
        });
        assert_eq!(state.documents[&path].data.notes, "Новая заметка");
        assert!(state.documents[&path].dirty.notes);
        assert_eq!(state.documents[&path].data.enhanced, "- [x] Сделать");
    }
    #[test]
    fn import_locks_recording_and_reuses_final_summary_flow() {
        let (mut state, commands, _root, path) = fixture();
        state.llm_configured = true;
        state.ready = true;
        state.import_recording("recording.mp4".into());
        assert!(state.recording.busy());
        assert!(state.recording.importing);
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Import { .. }
        ));
        state.import_recording("other.wav".into());
        assert!(commands.try_recv().is_err());
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(path.clone()),
            document: Some(Box::new(
                DocumentData::read(state.documents[&path].data.meeting.clone()).unwrap(),
            )),
            error: None,
        });
        assert!(!state.recording.busy());
        assert_eq!(state.pending_summary.as_ref(), Some(&path));
    }

    #[test]
    fn audio_warnings_are_counted_and_flushed_at_most_every_thirty_seconds() {
        let start = Instant::now();
        let mut warnings = AudioWarnings::default();
        assert_eq!(warnings.take(start), None);
        warnings.pending += 2;
        assert_eq!(warnings.take(start), Some(2));
        warnings.pending += 8;
        assert_eq!(warnings.take(start + Duration::from_secs(29)), None);
        assert_eq!(warnings.take(start + Duration::from_secs(30)), Some(8));
        assert_eq!(warnings.take(start + Duration::from_secs(60)), None);
    }
    #[test]
    fn time_and_speakers() {
        assert_eq!(timestamp(0), "00:00");
        assert_eq!(timestamp(65_999), "01:05");
        assert_eq!(timestamp(3_600_000), "60:00");
        assert_eq!(speaker(Channel::Mic), "Я");
        assert_eq!(speaker(Channel::System), "Собеседники");
    }
    #[test]
    fn edit_marks_only_changed_segment_and_persists() {
        let id = Uuid::now_v7();
        let mut transcript = Transcript {
            segments: vec![Segment {
                id,
                speaker: SpeakerId("me".into()),
                channel: Channel::Mic,
                start_ms: 10,
                end_ms: 20,
                text: "ошпбка".into(),
                source: Source::Final,
                edited: false,
                lang: None,
            }],
            ..Transcript::default()
        };
        assert!(!edit_segment(&mut transcript, id, "ошпбка".into()));
        assert!(!edit_segment(&mut transcript, Uuid::now_v7(), "нет".into()));
        assert!(edit_segment(&mut transcript, id, "ошибка".into()));
        let root = tempfile::tempdir().unwrap();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new("Edit", chrono::Utc::now()))
            .unwrap();
        meeting.write_transcript(&transcript).unwrap();
        let saved = meeting.read_transcript().unwrap();
        assert!(saved.segments[0].edited);
        assert_eq!(saved.segments[0].start_ms, 10);
        assert_eq!(saved.segments[0].text, "ошибка");
    }
    #[test]
    fn pipeline_status_survives_errors_until_join() {
        let mut recording = Recording {
            phase: Phase::Recording,
            ..Recording::default()
        };
        recording.apply(&PipelineEvent::Lag { seconds: 12.5 });
        assert_eq!(recording.lag, 12.5);
        recording.apply(&PipelineEvent::LiveDisabled);
        assert!(recording.live_disabled);
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Fallback {
            at: Duration::ZERO,
            reason: notetaker_capture::FallbackReason::ProcessSilent,
        }));
        assert!(recording.fallback);
        recording.apply(&PipelineEvent::CaptureIssue(notetaker_core::CaptureIssue {
            channel: Channel::Mic,
            from_ms: 1000,
            reason: "device removed".into(),
        }));
        assert!(recording.capture_incomplete);
        recording.apply(&PipelineEvent::Error("worker failed".into()));
        assert!(recording.busy());
        recording.apply(&PipelineEvent::FinalPassProgress {
            completed: 1,
            total: 2,
        });
        assert_eq!(recording.phase, Phase::Finalizing);
        assert_eq!(recording.progress, Some((1, 2)));
    }
    #[test]
    fn edits_during_save_remain_dirty() {
        let root = tempfile::tempdir().unwrap();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new("Save", chrono::Utc::now()))
            .unwrap();
        let mut doc = Document::new(DocumentData::read(meeting).unwrap());
        doc.data.notes = "first".into();
        doc.dirty.notes = true;
        let save = doc.save().unwrap();
        assert_eq!(save.notes.as_deref(), Some("first"));
        doc.data.notes = "second".into();
        doc.dirty.notes = true;
        assert!(doc.save().is_none());
        doc.saving = false;
        assert_eq!(doc.save().unwrap().notes.as_deref(), Some("second"));
    }
    fn fixture() -> (
        AppState,
        std::sync::mpsc::Receiver<Command>,
        tempfile::TempDir,
        PathBuf,
    ) {
        let (tx, commands) = std::sync::mpsc::channel();
        let (_events, rx) = std::sync::mpsc::channel();
        let mut state = AppState::with_channels(tx, rx);
        state.quickstart.models.gigaam = crate::quickstart::Status::Ready;
        state.quickstart.models.parakeet = crate::quickstart::Status::Ready;
        state.quickstart.models.diarization = crate::quickstart::Status::Ready;
        state.quickstart.models.semantic = crate::quickstart::Status::Ready;
        let root = tempfile::tempdir().unwrap();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new(
                "State",
                chrono::Utc::now(),
            ))
            .unwrap();
        let path = meeting.path().to_owned();
        state.documents.insert(
            path.clone(),
            Document::new(DocumentData::read(meeting).unwrap()),
        );
        state.selected = Some(path.clone());
        (state, commands, root, path)
    }

    fn add_prosody_audio(document: &mut Document) {
        document
            .data
            .transcript
            .segments
            .push(notetaker_core::Segment {
                id: Uuid::now_v7(),
                speaker: notetaker_core::SpeakerId("me".into()),
                channel: Channel::Mic,
                start_ms: 0,
                end_ms: 3000,
                text: "Реплика".into(),
                source: notetaker_core::Source::Final,
                edited: false,
                lang: None,
            });
        let meeting = &document.data.meeting;
        meeting.write_transcript(&document.data.transcript).unwrap();
        std::fs::write(meeting.mic_audio_path(), []).unwrap();
    }

    fn prosody_fixture() -> (AppState, Receiver<Command>, tempfile::TempDir, PathBuf) {
        let (mut state, commands, root, path) = fixture();
        state.ready = true;
        state.tasks_busy = true;
        (state, commands, root, path)
    }

    #[test]
    fn opening_a_stale_meeting_starts_prosody_once_and_success_clears_status() {
        let (mut state, commands, _root, path) = prosody_fixture();
        let mut document = state.documents.remove(&path).unwrap();
        add_prosody_audio(&mut document);
        let meeting = document.data.meeting.clone();
        std::fs::write(path.join("prosody.json"), r#"{"version":1,"segments":{}}"#).unwrap();
        state.select(meeting.clone());
        assert!(matches!(commands.try_recv().unwrap(), Command::Load(_)));
        state.apply(Event::Loaded {
            path: path.clone(),
            result: Ok(document.data),
        });
        let Command::RecomputeProsody {
            meeting: queued,
            id,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected prosody recompute");
        };
        assert_eq!(queued.path(), path);
        assert_eq!(state.prosody_status(&path), Some(Ok(())));
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());

        meeting
            .write_prosody(&notetaker_core::prosody::Prosody::default())
            .unwrap();
        state.apply(Event::ProsodyRecomputed { id, result: Ok(()) });
        assert_eq!(state.prosody_status(&path), None);
        state.select(meeting);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn prosody_skips_busy_or_ineligible_meetings_and_failed_attempts() {
        let (mut state, commands, _root, path) = prosody_fixture();
        let meeting = state.documents[&path].data.meeting.clone();
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        assert_eq!(state.prosody_status(&path), None);

        let doc = state.documents.get_mut(&path).unwrap();
        add_prosody_audio(doc);
        let mut system = doc.data.transcript.segments[0].clone();
        system.channel = Channel::System;
        system.id = Uuid::now_v7();
        doc.data.transcript.segments.push(system);
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        assert_eq!(state.prosody_status(&path), None);

        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.transcript.segments.pop();
        doc.saving = true;
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        state.documents.get_mut(&path).unwrap().saving = false;
        state.recording.phase = Phase::Recording;
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        state.recording.phase = Phase::Idle;
        state.quickstart.probe_busy = true;
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        state.quickstart.probe_busy = false;
        state.draft_busy = true;
        state.select(meeting.clone());
        assert!(commands.try_recv().is_err());
        state.draft_busy = false;
        state.select(meeting.clone());
        let Command::RecomputeProsody { id, .. } = commands.try_recv().unwrap() else {
            panic!("expected prosody recompute");
        };
        state.apply(Event::ProsodyRecomputed {
            id,
            result: Err("Нет модели".into()),
        });
        assert_eq!(state.prosody_status(&path), Some(Err("Нет модели".into())));
        state.select(meeting);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn starting_audio_work_cancels_prosody_without_blocking_or_recording_an_error() {
        for operation in ["record", "import", "retranscribe", "rediarize"] {
            let (mut state, commands, _root, path) = prosody_fixture();
            let doc = state.documents.get_mut(&path).unwrap();
            add_prosody_audio(doc);
            let meeting = doc.data.meeting.clone();
            state.select(meeting.clone());
            let Command::RecomputeProsody { id, cancel, .. } = commands.try_recv().unwrap() else {
                panic!("expected prosody recompute");
            };
            assert!(state.can_prepare_recording());
            assert_eq!(state.busy_reason(), None);
            match operation {
                "record" => {
                    state.start_recording();
                    assert!(matches!(commands.try_recv().unwrap(), Command::Record(_)));
                }
                "import" => {
                    state.import_recording("recording.wav".into());
                    assert!(matches!(
                        commands.try_recv().unwrap(),
                        Command::Import { .. }
                    ));
                }
                "retranscribe" => {
                    state.retranscribe(&path);
                    assert!(matches!(
                        commands.try_recv().unwrap(),
                        Command::Retranscribe { .. }
                    ));
                }
                _ => {
                    std::fs::write(meeting.system_audio_path(), []).unwrap();
                    state.rediarize(None);
                    let command = loop {
                        match commands.try_recv().unwrap() {
                            Command::Save(_) => continue,
                            command => break command,
                        }
                    };
                    assert!(matches!(command, Command::Rediarize { .. }));
                    let doc = state.documents.get_mut(&path).unwrap();
                    doc.speaker_ui.busy = false;
                    doc.speaker_ui.recalculating = false;
                }
            }
            assert!(cancel.is_cancelled());
            assert_eq!(state.prosody_status(&path), None);
            state.recording.phase = Phase::Idle;
            state.select(meeting.clone());
            assert!(commands.try_recv().is_err());
            state.apply(Event::ProsodyRecomputed {
                id,
                result: Err("Отменено".into()),
            });
            assert!(commands.try_recv().is_err());
            state.select(meeting);
            let Command::RecomputeProsody { id: next_id, .. } = commands.try_recv().unwrap() else {
                panic!("expected a fresh attempt");
            };
            assert_ne!(id, next_id);
            assert_eq!(state.prosody_status(&path), Some(Ok(())));
            assert!(!state.prosody_errors.contains_key(&path));
        }
    }

    #[test]
    fn completed_prosody_does_not_restart_the_same_stale_selection() {
        let (mut state, commands, _root, path) = prosody_fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        add_prosody_audio(doc);
        let meeting = doc.data.meeting.clone();
        state.select(meeting.clone());
        let Command::RecomputeProsody { id, .. } = commands.try_recv().unwrap() else {
            panic!("expected prosody recompute");
        };
        state.select(meeting);
        assert!(commands.try_recv().is_err());
        state.apply(Event::ProsodyRecomputed { id, result: Ok(()) });
        assert!(commands.try_recv().is_err());
        assert_eq!(state.prosody_status(&path), None);
    }

    #[test]
    fn prosody_completion_rechecks_the_selected_meeting() {
        for result in [Ok(()), Err("Нет модели".into())] {
            let (mut state, commands, root, path) = prosody_fixture();
            let doc = state.documents.get_mut(&path).unwrap();
            add_prosody_audio(doc);
            let first = doc.data.meeting.clone();
            let second = notetaker_core::Library::open(root.path())
                .unwrap()
                .create_meeting(notetaker_core::MeetingMeta::new(
                    "Second",
                    chrono::Utc::now(),
                ))
                .unwrap();
            let mut doc = Document::new(DocumentData::read(second.clone()).unwrap());
            add_prosody_audio(&mut doc);
            state.documents.insert(second.path().to_owned(), doc);

            state.select(first);
            let Command::RecomputeProsody { id, .. } = commands.try_recv().unwrap() else {
                panic!("expected prosody for the first meeting");
            };
            state.select(second.clone());
            assert!(commands.try_recv().is_err());
            state.apply(Event::ProsodyRecomputed { id, result });
            let Command::RecomputeProsody { meeting, id, .. } = commands.try_recv().unwrap() else {
                panic!("expected prosody for the second meeting");
            };
            assert_eq!(meeting.path(), second.path());
            state.apply(Event::ProsodyRecomputed { id, result: Ok(()) });
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn exit_cancels_prosody_and_waits_for_cleanup() {
        let (mut state, commands, _root, path) = prosody_fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        add_prosody_audio(doc);
        let meeting = doc.data.meeting.clone();
        state.select(meeting);
        let Command::RecomputeProsody { id, cancel, .. } = commands.try_recv().unwrap() else {
            panic!("expected prosody recompute");
        };
        state.exit();
        assert!(cancel.is_cancelled());
        assert!(!state.can_exit());
        assert_eq!(state.prosody_status(&path), None);
        state.apply(Event::ProsodyRecomputed {
            id,
            result: Err("Отменено".into()),
        });
        assert!(state.can_exit());
        assert!(state.prosody_errors.is_empty());
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn semantic_hit_selects_anchor_and_ready_results_refresh_without_reindex_loop() {
        let (mut state, commands, _root, path) = fixture();
        state.settings.semantic_search = true;
        state.semantic_enabled = true;
        state.settings.library = path.parent().unwrap().to_owned();
        let meeting = state.documents[&path].data.meeting.clone();
        state.select_anchor(meeting, Some(notetaker_core::Anchor::Notes { line: 3 }));
        assert!(state.tab == Tab::Notes);
        assert!(matches!(
            state.search_target,
            Some((_, notetaker_core::Anchor::Notes { line: 3 }))
        ));
        state.query = "бюджет".into();
        state.semantic_running = true;
        state.apply(Event::SemanticDone {
            root: state.settings.library.clone(),
            result: Ok(notetaker_core::SemanticProgress {
                completed: 1,
                total: 1,
                chunks: 2,
                excluded_local: 0,
            }),
        });
        assert!(state.semantic_ready && !state.semantic_running);
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::List(ListRequest { semantic: true, .. })
        ));
        assert!(commands.try_recv().is_err());
    }
    #[test]
    fn rediarization_saves_first_blocks_duplicates_and_reloads_only_transcript() {
        let (mut state, commands, _root, path) = fixture();
        let document = state.documents.get_mut(&path).unwrap();
        std::fs::write(document.data.meeting.system_audio_path(), []).unwrap();
        document.data.transcript.rename_speaker("s1", "Анна");
        document.dirty.transcript = true;
        state.rediarize(Some(2));
        let Command::Save(save) = commands.try_recv().unwrap() else {
            panic!("save first");
        };
        let revision = save
            .meeting
            .save_transcript(save.transcript.as_ref().unwrap(), save.revisions.transcript)
            .unwrap();
        state
            .documents
            .get_mut(&path)
            .unwrap()
            .data
            .revisions
            .transcript = revision;
        state.documents.get_mut(&path).unwrap().saving = false;
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Rediarize {
                speakers: Some(2),
                ..
            }
        ));
        assert!(state.documents[&path].speaker_ui.recalculating);
        state.rediarize(None);
        assert!(commands.try_recv().is_err());
        let document = state.documents.get_mut(&path).unwrap();
        document.data.notes = "Правки во время пересчёта".into();
        document.dirty.notes = true;
        assert!(document.save().is_none());
        let mut next = document.data.transcript.clone();
        next.speaker_names.clear();
        document.data.meeting.write_transcript(&next).unwrap();
        let data = document.data.meeting.load_transcript().unwrap();
        state.apply(Event::Rediarized {
            path: path.clone(),
            result: Ok(()),
            data: Some(data),
        });
        let document = &state.documents[&path];
        assert!(!document.speaker_ui.busy && !document.speaker_ui.recalculating);
        assert_eq!(document.data.transcript, next);
        assert_eq!(document.data.notes, "Правки во время пересчёта");
        assert!(document.dirty.notes);
    }

    #[test]
    fn rediarization_guards_and_errors_keep_unsaved_transcript() {
        let (mut state, commands, _root, path) = fixture();
        state.rediarize(None); // no system audio
        assert!(commands.try_recv().is_err());
        std::fs::write(state.documents[&path].data.meeting.system_audio_path(), []).unwrap();
        for n in [0, 9] {
            state.rediarize(Some(n));
            assert!(commands.try_recv().is_err());
        }
        state.recording.phase = Phase::Recording;
        state.rediarize(None);
        assert!(commands.try_recv().is_err());
        state.recording.phase = Phase::Idle;
        state.rediarize(None);
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Rediarize { speakers: None, .. }
        ));
        let document = state.documents.get_mut(&path).unwrap();
        document.dirty.transcript = true; // queued save failed
        document.data.transcript.rename_speaker("s1", "Unsaved");
        let original = document.data.transcript.clone();
        let data = document.data.meeting.load_transcript().unwrap();
        state.apply(Event::Rediarized {
            path: path.clone(),
            result: Err("model missing".into()),
            data: Some(data),
        });
        assert_eq!(state.documents[&path].data.transcript, original);
        assert!(state.documents[&path].dirty.transcript);
        assert!(!state.documents[&path].speaker_ui.recalculating);
        assert_eq!(state.error.as_deref(), Some("model missing"));
    }

    #[test]
    fn speaker_actions_flush_text_before_edit_and_keep_failed_unsaved_notes() {
        let (mut state, commands, _root, path) = fixture();
        let document = state.documents.get_mut(&path).unwrap();
        document.data.notes = "Новые заметки".into();
        document.dirty.notes = true;
        let edit = notetaker_core::SpeakerEdit::Rename {
            speaker: "s1".into(),
            name: "Анна".into(),
            is_me: false,
            everywhere: false,
        };
        state.edit_speakers(edit.clone());
        assert!(matches!(commands.try_recv().unwrap(), Command::Save(_)));
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::EditSpeakers { .. }
        ));
        assert!(state.documents[&path].speaker_ui.busy);
        assert!(state.unsaved());
        state.edit_speakers(edit);
        assert!(commands.try_recv().is_err());
        // A failed notes save must not prevent reloading the changed transcript.
        let document = state.documents.get_mut(&path).unwrap();
        document.saving = false;
        document.dirty.notes = true;
        let mut data = DocumentData::read(document.data.meeting.clone()).unwrap();
        data.transcript.rename_speaker("s1", "Анна");
        state.apply(Event::SpeakersEdited {
            path: path.clone(),
            data: Some(Box::new(data)),
            result: Ok(notetaker_core::SpeakerEditResult {
                undo: None,
                renamed_meetings: Vec::new(),
                voice_status: String::new(),
            }),
        });
        let document = &state.documents[&path];
        assert!(!document.speaker_ui.busy);
        assert_eq!(document.data.notes, "Новые заметки");
        assert!(document.dirty.notes);
        assert_eq!(document.data.transcript.speaker_name("s1"), "Анна");
    }

    #[test]
    fn propagation_reloads_a_meeting_opened_while_the_action_was_running() {
        let (mut state, commands, root, path) = fixture();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let other = library
            .create_meeting(notetaker_core::MeetingMeta::new(
                "Other",
                chrono::Utc::now(),
            ))
            .unwrap();
        let other_path = other.path().to_owned();
        state.documents.insert(
            other_path.clone(),
            Document::new(DocumentData::read(other).unwrap()),
        );
        state.selected = Some(other_path.clone());
        state.documents.get_mut(&path).unwrap().speaker_ui.busy = true;
        state.poll();
        assert!(state.documents.contains_key(&path));
        state.apply(Event::SpeakersEdited {
            path,
            data: None,
            result: Ok(notetaker_core::SpeakerEditResult {
                undo: None,
                renamed_meetings: vec![other_path.clone()],
                voice_status: String::new(),
            }),
        });
        assert!(!state.documents.contains_key(&other_path));
        assert!(
            matches!(commands.try_recv().unwrap(),Command::Load(meeting) if meeting.path() == other_path)
        );
    }

    #[test]
    fn attachment_import_blocks_autosave_exit_and_eviction_until_reference_is_inserted() {
        let (mut state, commands, _root, path) = fixture();
        let document = state.documents.get_mut(&path).unwrap();
        document.data.notes = "До".into();
        document.notes_cursor = Some(2..2);
        document.dirty.notes = true;
        state.attach(vec![crate::attachments::ImageInput::File(
            path.join("source.png"),
        )]);
        let Command::Attach { anchor, .. } = commands.try_recv().unwrap() else {
            panic!("expected attachment import")
        };
        state.flush();
        assert!(commands.try_recv().is_err());
        assert!(state.unsaved());
        assert!(state.documents[&path].attachments_pending > 0);
        state.selected = None;
        state.poll();
        assert!(state.documents.contains_key(&path));
        state.apply(Event::Attached {
            path: path.clone(),
            anchor,
            results: vec![Ok("attachments/a.png".into())],
        });
        let document = &state.documents[&path];
        assert_eq!(document.attachments_pending, 0);
        assert_eq!(document.data.notes, "До\n![](attachments/a.png)\n");
        assert!(document.dirty.notes);
        state.flush();
        let Command::Save(save) = commands.try_recv().unwrap() else {
            panic!("expected save")
        };
        assert!(save.notes.unwrap().contains("attachments/a.png"));
    }

    #[test]
    fn failed_attachment_import_unblocks_document_and_produces_toast() {
        let (mut state, commands, _root, path) = fixture();
        state.attach(vec![crate::attachments::ImageInput::File(
            path.join("source.png"),
        )]);
        let Command::Attach { anchor, .. } = commands.try_recv().unwrap() else {
            panic!("expected attachment import")
        };
        state.apply(Event::Attached {
            path: path.clone(),
            anchor,
            results: vec![Err("Изображение больше 20 МБ".into())],
        });
        assert_eq!(state.documents[&path].attachments_pending, 0);
        assert!(!state.unsaved());
        assert_eq!(state.warnings, ["Изображение больше 20 МБ"]);
    }

    #[test]
    fn busy_reason_names_the_final_pass_and_time_left() {
        let mut recording = Recording::default();
        assert_eq!(recording.busy_reason(), None);
        recording.phase = Phase::Recording;
        assert!(recording.busy_reason().unwrap().starts_with("Идёт запись"));
        recording.apply(&PipelineEvent::FinalPassProgress {
            completed: 1,
            total: 5,
        });
        assert_eq!(
            recording.busy_reason().as_deref(),
            Some("Распознаю предыдущую запись: 1 из 5")
        );
        recording.progress_origin = Some((Instant::now() - Duration::from_secs(120), 1));
        recording.apply(&PipelineEvent::FinalPassProgress {
            completed: 3,
            total: 5,
        });
        assert_eq!(
            recording.busy_reason().as_deref(),
            Some("Распознаю предыдущую запись: 3 из 5, осталось около 2 минут")
        );
        let (mut state, _commands, _dir, _path) = fixture();
        state.settings_pending = true;
        assert_eq!(state.busy_reason().as_deref(), Some("Сохраняю настройки"));
    }
    #[test]
    fn final_progress_does_not_override_navigation_after_initial_transition() {
        let (mut state, _commands, _root, path) = fixture();
        state.recording.path = Some(path);
        state.recording.phase = Phase::Recording;
        state.tab = Tab::Notes;
        state.apply(Event::Pipeline(PipelineEvent::FinalPassProgress {
            completed: 0,
            total: 2,
        }));
        assert!(state.tab == Tab::Enhanced);
        state.tab = Tab::Transcript;
        state.apply(Event::Pipeline(PipelineEvent::FinalPassProgress {
            completed: 1,
            total: 2,
        }));
        assert!(state.tab == Tab::Transcript);
    }
    #[test]
    fn call_acceptance_uses_pid_and_defaults_without_audio_inventory() {
        let (mut state, commands, _root, _path) = fixture();
        state.ready = true;
        state.settings.model = "gigaam-v3".into();
        state.record_model = "parakeet-v3".into();
        state.record_mode = notetaker_core::Mode::Hybrid;
        state.title = "old title".into();
        state.call_prompt = Some(CallPrompt::Start {
            started_at: 100,
            app: "Teams".into(),
            pid: 42,
            meeting_title: Some("Planning".into()),
        });
        state.accept_call();
        let Command::Record(request) = commands.try_recv().unwrap() else {
            panic!("expected recording");
        };
        assert_eq!(request.process_id, Some(42));
        assert_eq!(request.app.as_deref(), Some("Teams"));
        assert_eq!(request.settings.model, "gigaam-v3");
        assert_eq!(request.settings.mode, state.settings.mode);
        assert_eq!(request.title, "old title");
        assert_eq!(state.recording.process_id, Some(42));
        assert!(state.call_prompt.is_none());
        state.call_prompt = Some(CallPrompt::Stop {
            pid: 42,
            started_at: 100,
            countdown: crate::detection::Countdown::new(Instant::now()),
        });
        state.dismiss_call();
        assert!(!state.recording.stop_requested);
        assert!(state.call_prompt.is_none());
    }
    #[test]
    fn manual_start_uses_detected_title_even_without_a_prompt() {
        for typed in ["", "My title"] {
            let (mut state, commands, _root, _path) = fixture();
            state.ready = true;
            state.title = typed.into();
            state.detector = Monitor::with_calls(vec![notetaker_detect::DetectedCall {
                started_at: 100,
                app: "Контур.Толк (Chrome)".into(),
                pid: 42,
                meeting_title: Some("AI planning".into()),
            }]);
            state.start_recording();
            let Command::Record(request) = commands.try_recv().unwrap() else {
                panic!("expected recording");
            };
            assert_eq!(
                request.title,
                if typed.is_empty() {
                    "AI planning"
                } else {
                    typed
                }
            );
            assert_eq!(request.app.as_deref(), Some("Контур.Толк (Chrome)"));
        }
    }

    #[test]
    fn accepting_call_prefills_title_without_inventory() {
        let (mut state, commands, _root, _path) = fixture();
        state.ready = true;
        state.call_prompt = Some(CallPrompt::Start {
            started_at: 100,
            app: "Телемост".into(),
            pid: 42,
            meeting_title: Some("Planning".into()),
        });
        state.accept_call();
        let Command::Record(request) = commands.try_recv().unwrap() else {
            panic!("expected recording");
        };
        assert_eq!(request.title, "Planning");
        assert_eq!(request.process_id, Some(42));
    }

    #[test]
    fn dialog_prefill_preserves_typed_titles_and_respects_selected_pid() {
        let (mut state, _commands, _root, _path) = fixture();
        state.detector = Monitor::with_calls(vec![notetaker_detect::DetectedCall {
            started_at: 100,
            app: "Телемост".into(),
            pid: 42,
            meeting_title: Some("Planning".into()),
        }]);
        state.process_id = Some(7);
        state.prefill_call_title();
        assert!(state.title.is_empty());
        state.process_id = None;
        state.prefill_call_title();
        assert_eq!(state.title, "Planning");
        state.title = "Typed".into();
        state.prefill_call_title();
        assert_eq!(state.title, "Typed");
    }

    #[test]
    fn save_failure_prevents_exit_and_keeps_latest_notes() {
        let (mut state, commands, _root, path) = fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.notes = "latest notes".into();
        doc.dirty.notes = true;
        state.exit();
        assert!(!state.can_exit());
        assert!(matches!(commands.try_recv().unwrap(), Command::Save(_)));
        state.apply(Event::Saved {
            path: path.clone(),
            result: worker::SaveResult {
                failed: Fields {
                    notes: true,
                    ..Fields::default()
                },
                errors: vec!["disk full".into()],
                ..worker::SaveResult::default()
            },
        });
        assert!(state.exit_requested);
        assert!(state.documents[&path].dirty.notes);
        assert_eq!(state.documents[&path].data.notes, "latest notes");
        state.exit();
        state.apply(Event::Saved {
            path,
            result: worker::SaveResult::default(),
        });
        assert!(state.can_exit());
    }
    #[test]
    fn final_reload_preserves_notes_and_failed_summary_preserves_previous_text() {
        let (mut state, _commands, _root, path) = fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.notes = "unsaved during recording".into();
        doc.dirty.notes = true;
        doc.data.enhanced = "previous summary".into();
        doc.generation = Some("partial".into());
        let mut reload = DocumentData::read(doc.data.meeting.clone()).unwrap();
        reload.transcript.segments.push(Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("them".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 1000,
            text: "final".into(),
            source: Source::Final,
            edited: false,
            lang: None,
        });
        state.recording.phase = Phase::Finalizing;
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(path.clone()),
            document: Some(Box::new(reload)),
            error: None,
        });
        assert_eq!(
            state.documents[&path].data.notes,
            "unsaved during recording"
        );
        assert!(state.documents[&path].dirty.notes);
        assert_eq!(
            state.documents[&path].data.transcript.segments[0].text,
            "final"
        );
        state.apply(Event::Enhanced {
            path: path.clone(),
            result: Err("offline".into()),
        });
        assert_eq!(state.documents[&path].data.enhanced, "previous summary");
        assert!(state.documents[&path].generation.is_none());
    }
    #[test]
    fn committed_enhancement_replaces_old_text_even_with_warnings() {
        let (mut state, _commands, _root, path) = fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.enhanced = "old".into();
        let revision = doc
            .data
            .meeting
            .save_enhanced("committed", doc.data.revisions.enhanced)
            .unwrap();
        state.apply(Event::Enhanced {
            path: path.clone(),
            result: Ok(notetaker_llm::EnhanceResult {
                title_change: None,
                text: "committed".into(),
                revision,
                warnings: vec!["Index unavailable".into()],
                stamp: notetaker_core::SummaryStamp::new(
                    "",
                    &Transcript::default(),
                    "general",
                    "committed",
                ),
            }),
        });
        assert_eq!(state.documents[&path].data.enhanced, "committed");
        assert_eq!(state.documents[&path].data.revisions.enhanced, revision);
        assert_eq!(state.warnings, ["Index unavailable"]);
        assert!(state.error.is_none());
    }
    #[test]
    fn conflicting_enhancement_reloads_external_summary_before_reporting_error() {
        let (mut state, _commands, _root, path) = fixture();
        let meeting = state.documents[&path].data.meeting.clone();
        meeting.write_enhanced("external summary").unwrap();
        state.apply(Event::ReloadEnhanced {
            path: path.clone(),
            value: meeting.load_enhanced().unwrap(),
        });
        state.apply(Event::Enhanced {
            path: path.clone(),
            result: Err("Conflict".into()),
        });
        assert_eq!(state.documents[&path].data.enhanced, "external summary");
        assert!(state.error.as_ref().unwrap().contains("Conflict"));
    }
    #[test]
    fn stopping_calibration_signals_cancellation_without_waiting_for_cleanup() {
        let (mut state, _commands, _root, _) = fixture();
        let cancel = CancellationHandle::default();
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, result) = std::sync::mpsc::channel();
        let job = std::thread::spawn(move || {
            let released = wait.recv_timeout(Duration::from_secs(5)).is_ok();
            finished.send(released).unwrap();
        });
        state.asr_calibration = Some((cancel.clone(), job));
        state.stop_asr_calibration();
        assert!(cancel.is_cancelled());
        assert!(state.asr_calibration.is_none());
        let _ = release.send(());
        assert!(result.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    #[test]
    fn selecting_a_meeting_loads_only_its_document() {
        let (mut state, commands, _root, path) = fixture();
        state.ready = true;
        let meeting = state.documents.remove(&path).unwrap().data.meeting;
        state.select(meeting);
        assert!(matches!(commands.try_recv(), Ok(Command::Load(m)) if m.path() == path));
        assert!(commands.try_recv().is_err());
        assert!(!state.tasks_busy);
    }
    #[test]
    fn stale_list_cannot_replace_the_latest_templates_note_or_revision() {
        let (mut state, _commands, root, _) = fixture();
        state.refresh_results();
        state.refresh_results();
        let listed = |request, label: &str| Event::Listed {
            request,
            result: Ok((vec![], Some(label.into()))),
            templates: vec![("general".into(), label.into())],
        };
        state.apply(listed(1, "stale"));
        assert!(state.listing);
        state.apply(listed(2, "current"));
        assert!(!state.listing);
        let revision = state.view_revision;
        state.apply(listed(1, "stale"));
        assert_eq!(state.view_revision, revision);
        assert_eq!(state.templates[0].1, "current");
        assert_eq!(state.semantic_note.as_deref(), Some("current"));

        let mut settings = state.settings.clone();
        settings.library = root.path().into();
        state.apply(Event::SettingsSaved(
            Ok((settings, state.llm.clone())),
            false,
        ));
        state.apply(listed(2, "old library"));
        assert!(state.templates.is_empty());
    }
    #[test]
    fn unsaved_notes_block_llm_and_stale_search_is_ignored() {
        let (mut state, commands, _root, path) = fixture();
        state.documents.get_mut(&path).unwrap().dirty.notes = true;
        state.enhance();
        assert!(commands.try_recv().is_err());
        state.request = 2;
        state.apply(Event::Listed {
            request: 1,
            result: Err("stale failure".into()),
            templates: vec![],
        });
        assert!(state.error.is_none());
    }
    #[test]
    fn failed_chat_restores_the_question_without_overwriting_a_new_draft() {
        let (mut state, commands, _root, path) = fixture();
        state.folder_filter = Some("other".into());
        state.chat.open(
            Some(state.documents[&path].data.meeting.clone()),
            "Meeting".into(),
        );
        state.chat.question = "/question".into();
        state.ask();
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Chat { folder: None, .. }
        ));
        state.apply(Event::ChatDone(Err("failed".into())));
        assert_eq!(state.chat.question, "/question");
        state.ask();
        state.chat.question = "next".into();
        state.apply(Event::ChatDone(Err("failed".into())));
        assert_eq!(state.chat.question, "next");
    }
    #[test]
    fn carry_over_locks_notes_and_preserves_other_edits() {
        let (mut state, commands, _root, path) = fixture();
        state.insert_series_context(Uuid::now_v7());
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::InsertSeriesContext { .. }
        ));
        assert!(state.documents[&path].series_busy);
        state.attach(vec![crate::attachments::ImageInput::File(
            "image.png".into(),
        )]);
        assert!(commands.try_recv().is_err());
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.enhanced = "draft".into();
        doc.dirty.enhanced = true;
        let mut data = DocumentData::read(doc.data.meeting.clone()).unwrap();
        data.notes = "context".into();
        state.apply(Event::SeriesContext {
            path: path.clone(),
            result: Ok(Box::new(data)),
        });
        let doc = &state.documents[&path];
        assert!(!doc.series_busy && !doc.saving && !doc.speaker_ui.busy);
        assert_eq!(doc.data.notes, "context");
        assert!(doc.dirty.enhanced);
        assert_eq!(doc.data.enhanced, "draft");
    }
    #[test]
    fn search_and_chat_commands_carry_selected_filters() {
        let (mut state, commands, _root, _path) = fixture();
        state.folder_filter = Some("client".into());
        state.tag_filter = Some("важное".into());
        state.query = "бюджет".into();
        state.refresh_results();
        let Command::List(ListRequest { filter, .. }) = commands.try_recv().unwrap() else {
            panic!("expected search");
        };
        assert_eq!(filter.folder.as_deref(), Some("client"));
        assert_eq!(filter.tag.as_deref(), Some("важное"));
        state.chat.question = "бюджет".into();
        state.ask();
        let Command::Chat { folder, .. } = commands.try_recv().unwrap() else {
            panic!("expected chat");
        };
        assert_eq!(folder.as_deref(), Some("client"));
    }
    #[test]
    fn auto_summary_respects_mode_setting_and_user_edits() {
        let (state, _commands, _root, path) = fixture();
        let mut data = DocumentData::read(state.documents[&path].data.meeting.clone()).unwrap();
        let mut llm = ActiveLlm::default();
        assert!(auto_summary_ready(true, &data, &llm));
        assert!(!auto_summary_ready(false, &data, &llm));
        llm.providers[0].kind = "claude-cli".into();
        assert!(!auto_summary_ready(true, &data, &llm));
        data.meta.mode = notetaker_core::Mode::Hybrid;
        assert!(auto_summary_ready(true, &data, &llm));
        data.enhanced = "old summary without stamp".into();
        assert!(!auto_summary_ready(true, &data, &llm));
        data.meta.summary = Some(notetaker_core::SummaryStamp::new(
            "",
            &data.transcript,
            "general",
            &data.enhanced,
        ));
        assert!(auto_summary_ready(true, &data, &llm));
        data.enhanced.push_str("edited");
        assert!(!auto_summary_ready(true, &data, &llm));
        data.enhanced.clear();
        assert!(!auto_summary_ready(true, &data, &llm));
        llm.defaults.hybrid = "missing".into();
        assert!(!auto_summary_ready(true, &data, &llm));
    }
    #[test]
    fn recording_status_covers_phases_silence_recovery_and_import() {
        let mut recording = Recording::default();
        assert!(recording.status().is_none());
        for (phase, importing, progress, expected) in [
            (Phase::Starting, false, None, "Начинаю запись"),
            (Phase::Starting, true, None, "Открываю аудиофайл"),
            (Phase::Recording, false, None, "Идёт запись"),
            (
                Phase::Finalizing,
                false,
                Some((2, 7)),
                "Распознаю запись: 2 из 7",
            ),
            (Phase::Finalizing, false, None, "Завершаю запись"),
            (Phase::Finalizing, true, None, "Распознаю аудиофайл"),
            (
                Phase::Finalizing,
                true,
                Some((1, 4)),
                "Распознаю запись: 1 из 4",
            ),
        ] {
            recording.phase = phase;
            recording.importing = importing;
            recording.progress = progress;
            let status = recording.status().unwrap();
            assert_eq!(status.text, expected);
            assert!(!status.warning);
            assert_eq!(status.progress, progress);
            let ctx = eframe::egui::Context::default();
            crate::theme::install(&ctx);
            let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
                crate::theme::recording_status(ui, &status.text, status.warning, status.progress);
            });
            crate::test_ui::text_rect(&output.shapes, expected);
            output.drop_without_applying_deltas();
        }
        recording.phase = Phase::Recording;
        for (index, expected) in [(0, "Микрофон молчит"), (1, "Нет звука собеседников")]
        {
            recording.silent_since = [None, None];
            recording.silent_since[index] = Some(Instant::now() - Duration::from_secs(121));
            let status = recording.status().unwrap();
            assert!(status.warning);
            assert!(status.text.contains(expected));
        }
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: notetaker_capture::Channel::Mic,
            restored: false,
        }));
        assert!(recording.status().unwrap().warning);
        assert!(
            recording
                .status()
                .unwrap()
                .text
                .contains("Микрофон потерян, переподключаю")
        );
        recording.silent_since = [None, None];
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: notetaker_capture::Channel::Mic,
            restored: true,
        }));
        assert!(!recording.status().unwrap().warning);
    }
    #[test]
    fn skipped_summary_uses_manual_check_and_updates_after_ai_setup() {
        let (mut state, commands, _root, path) = fixture();
        state.ready = true;
        state.settings.auto_summary = true;
        state.llm_configured = false;
        state.pending_summary = Some(path.clone());
        state.poll();
        assert!(state.skipped_summaries.contains_key(&path));
        let notice = state.skipped_summary_notice(&path).unwrap();
        assert!(notice.0.contains("AI не подключён"));
        assert!(!notice.1);
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
            crate::ui::summary_skip_callout(ui, &notice, true);
        });
        crate::test_ui::text_rect(&output.shapes, &notice.0);
        crate::test_ui::text_rect(&output.shapes, "Открыть настройки AI");
        output.drop_without_applying_deltas();
        state.selected = Some(path.clone());
        state.enhance();
        assert!(state.error.as_ref().unwrap().contains("AI не подключён"));
        state.llm_configured = true;
        state.llm.providers[0].base_url = "https://example.invalid/v1".into();
        state.schedule_summary(path.clone());
        let notice = state.skipped_summary_notice(&path).unwrap();
        assert!(notice.0.contains("loopback"));
        assert!(!notice.0.contains("Hybrid"));
        assert!(!notice.1);
        state.enhance();
        assert!(state.error.as_ref().unwrap().contains("loopback"));
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
            crate::ui::summary_skip_callout(ui, &notice, true);
        });
        crate::test_ui::text_rect(&output.shapes, "Открыть настройки AI");
        output.drop_without_applying_deltas();
        state.llm.providers[0].base_url = "http://localhost:11434/v1".into();
        let ready_notice = state.skipped_summary_notice(&path).unwrap();
        assert!(ready_notice.1);
        let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
            crate::ui::summary_skip_callout(ui, &ready_notice, true);
        });
        crate::test_ui::text_rect(&output.shapes, "Создать конспект");
        output.drop_without_applying_deltas();
        state.documents.get_mut(&path).unwrap().data.enhanced = "Готовый конспект".into();
        assert!(state.skipped_summary_notice(&path).is_none());
        state
            .documents
            .get_mut(&path)
            .unwrap()
            .data
            .enhanced
            .clear();
        state.settings.auto_summary = false;
        assert!(state.skipped_summary_notice(&path).is_none());
        drop(commands);
    }
    #[test]
    fn readiness_uses_calendar_folder_mode_and_explicit_override() {
        fn readiness(state: &mut AppState) -> Result<(), String> {
            let ctx = eframe::egui::Context::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(result) = state.summary_readiness(&ctx) {
                    return result;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        use notetaker_core::{
            Mode,
            calendar::{CalendarEvent, EventLink},
            folders::{CalendarRule, FolderSettings},
        };
        let (mut state, _commands, root, _) = fixture();
        state.settings.library = root.path().into();
        state.settings.mode = Mode::Hybrid;
        state.record_mode = Mode::Hybrid;
        state.llm_configured = true;
        state.llm.providers[0].base_url = "https://example.invalid/v1".into();
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let mut folders = library.load_folders().unwrap();
        folders.value.insert(
            "Private".into(),
            FolderSettings {
                mode: Some(Mode::Local),
                rules: vec![CalendarRule {
                    title_contains: "Review".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        library
            .save_folders(&folders.value, folders.revision)
            .unwrap();
        let now = chrono::Utc::now();
        state.calendar_events.push(CalendarEvent {
            link: EventLink {
                uid: "review".into(),
                title: "Review".into(),
                attendees: vec![],
                call_url: None,
            },
            start: now - chrono::Duration::minutes(1),
            end: now + chrono::Duration::minutes(20),
            all_day: false,
            organizer: None,
        });
        assert!(readiness(&mut state).unwrap_err().contains("loopback"));
        let event = state.recording_event();
        let (meta, _) = worker::recording_metadata(
            &library,
            &state.recording_settings(),
            "Review",
            event.as_ref(),
            None,
        )
        .unwrap();
        assert_eq!(meta.mode, Mode::Local);
        assert_eq!(meta.folder.as_deref(), Some("Private"));
        state.record_mode_edited = true;
        assert!(readiness(&mut state).is_ok());
        let (meta, _) = worker::recording_metadata(
            &library,
            &state.recording_settings(),
            "Review",
            event.as_ref(),
            None,
        )
        .unwrap();
        assert_eq!(meta.mode, Mode::Hybrid);
        state.record_mode_edited = false;
        state.calendar_events.clear();
        state.folder_filter = Some("Private".into());
        assert!(readiness(&mut state).unwrap_err().contains("loopback"));
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        state
            .title
            .push_str("Typing does not change the folder rules");
        let reason = state
            .summary_readiness(&ctx)
            .expect("cached mode")
            .unwrap_err();
        state.llm.providers[0].base_url = "http://localhost:11434/v1".into();
        assert_eq!(state.summary_readiness(&ctx), Some(Ok(())));
        let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
            ui.label(&reason);
        });
        crate::test_ui::text_rect(&output.shapes, &reason);
        output.drop_without_applying_deltas();
    }
    #[test]
    fn consecutive_recordings_keep_each_skip_reason_while_notes_are_saving() {
        let (mut state, commands, root, first) = fixture();
        state.settings.library = root.path().into();
        state.ready = true;
        state.documents.get_mut(&first).unwrap().saving = true;
        let meeting = state.documents[&first].data.meeting.clone();
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(first.clone()),
            document: Some(Box::new(DocumentData::read(meeting).unwrap())),
            error: None,
        });
        assert!(state.skipped_summaries[&first].contains("AI не подключён"));
        state.start_recording();
        assert!(
            commands
                .try_iter()
                .any(|cmd| matches!(cmd, Command::Record(_)))
        );
        assert!(state.recording.busy());
        let library = notetaker_core::Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new("B", chrono::Utc::now()))
            .unwrap();
        let second = meeting.path().to_owned();
        state.selected = Some(second.clone());
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(second.clone()),
            document: Some(Box::new(DocumentData::read(meeting).unwrap())),
            error: None,
        });
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        for path in [&first, &second] {
            assert!(state.skipped_summaries[path].contains("AI не подключён"));
            let notice = state.skipped_summary_notice(path).unwrap();
            let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
                crate::ui::summary_skip_callout(ui, &notice, false);
            });
            crate::test_ui::text_rect(&output.shapes, &notice.0);
            output.drop_without_applying_deltas();
        }
        assert!(state.pending_summary.is_none());
        assert!(state.enhancing.is_none());
        state.llm_configured = true;
        state.schedule_summary(first.clone());
        state.schedule_summary(second.clone());
        assert_eq!(state.pending_summary, Some(first));
        assert!(state.skipped_summaries[&second].contains("Другая встреча"));
    }
    #[test]
    fn stopped_channel_stays_lost_but_recovery_success_clears_warning() {
        use notetaker_capture::Channel as CaptureChannel;
        let mut recording = Recording {
            phase: Phase::Recording,
            ..Default::default()
        };
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: CaptureChannel::System,
            restored: false,
        }));
        assert!(recording.status().unwrap().text.contains("переподключаю"));
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Error {
            channel: CaptureChannel::System,
            message: "device lost".into(),
        }));
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Stopped {
            channel: CaptureChannel::System,
        }));
        recording.apply(&PipelineEvent::Levels {
            mic: 0.2,
            system: 0.0,
        });
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: CaptureChannel::System,
            restored: true,
        }));
        let status = recording.status().unwrap();
        assert!(status.warning);
        assert!(status.text.contains("Звук собеседников не записывается"));
        assert!(!status.text.contains("переподключаю"));
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        let output = crate::test_ui::frame(&ctx, vec![], &mut |ui| {
            crate::theme::recording_status(ui, &status.text, status.warning, None);
        });
        crate::test_ui::text_rect(&output.shapes, &status.text);
        output.drop_without_applying_deltas();
        recording.phase = Phase::Finalizing;
        assert!(recording.lost[1]);
        recording = Recording {
            phase: Phase::Recording,
            ..Default::default()
        };
        assert!(!recording.status().unwrap().warning);
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: CaptureChannel::Mic,
            restored: false,
        }));
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Recovery {
            channel: CaptureChannel::Mic,
            restored: true,
        }));
        assert!(!recording.status().unwrap().warning);
        recording.apply(&PipelineEvent::CaptureEvent(CaptureEvent::Stopped {
            channel: CaptureChannel::Mic,
        }));
        assert!(
            recording
                .status()
                .unwrap()
                .text
                .contains("Микрофон не записывается")
        );
    }
    #[test]
    fn final_pass_queues_auto_summary_but_failure_does_not() {
        let (mut state, _commands, _root, path) = fixture();
        state.llm_configured = true;
        let meeting = state.documents[&path].data.meeting.clone();
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(path.clone()),
            document: Some(Box::new(DocumentData::read(meeting.clone()).unwrap())),
            error: None,
        });
        assert_eq!(state.pending_summary, Some(path.clone()));
        state.pending_summary = None;
        state.apply(Event::RecordDone {
            source_issue: None,
            path: Some(path),
            document: Some(Box::new(DocumentData::read(meeting).unwrap())),
            error: Some("final pass failed".into()),
        });
        assert!(state.pending_summary.is_none());
    }
    #[test]
    fn choosing_cloud_ai_switches_only_the_new_meeting_default() {
        let (mut state, commands, _root, path) = fixture();
        state.ready = true;
        state.settings_draft.library = path.parent().unwrap().to_owned();
        let provider = crate::config::ProviderSettings {
            id: "claude-subscription".into(),
            kind: "claude-cli".into(),
            model: "sonnet".into(),
            ..crate::config::ProviderSettings::default()
        };
        state.apply(Event::Ai(crate::ai::Response {
            index: 0,
            operation: crate::ai::Operation::Default,
            provider,
            result: Ok(Vec::new()),
            latency: Duration::ZERO,
        }));
        assert_eq!(state.settings_draft.mode, notetaker_core::Mode::Hybrid);
        assert_eq!(
            state.documents[&path].data.meta.mode,
            notetaker_core::Mode::Local
        );
        assert_eq!(state.llm_draft.defaults.hybrid, "claude-subscription");
        assert!(
            state
                .notices
                .iter()
                .any(|(level, _)| matches!(level, crate::theme::ToastLevel::Info))
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Settings { .. }
        ));
    }
    #[test]
    fn stale_notice_names_each_changed_part_and_legacy_data_stays_generic() {
        let (mut state, _commands, _root, path) = fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        let stamp = notetaker_core::SummaryStamp::new(
            &doc.data.notes,
            &doc.data.transcript,
            &doc.template,
            "summary",
        );
        doc.data.meta.summary = Some(stamp.clone());
        assert_eq!(doc.summary_stale_notice(), None);
        doc.data.notes.push_str("edited");
        doc.changed();
        assert_eq!(
            doc.summary_stale_notice(),
            Some("Изменения после конспекта: заметки")
        );
        doc.data.notes.clear();
        doc.changed();
        doc.data
            .transcript
            .speaker_names
            .insert("speaker_1".into(), "Анна".into());
        doc.changed();
        assert_eq!(
            doc.summary_stale_notice(),
            Some("Изменения после конспекта: транскрипт")
        );
        doc.template = "standup".into();
        assert_eq!(
            doc.summary_stale_notice(),
            Some("Изменения после конспекта: транскрипт, шаблон")
        );
        doc.data.notes.push_str("edited");
        doc.changed();
        assert_eq!(
            doc.summary_stale_notice(),
            Some("Изменения после конспекта: заметки, транскрипт, шаблон")
        );
        let old = serde_json::json!({"input":stamp.input,"enhanced":stamp.enhanced});
        doc.data.meta.summary = Some(serde_json::from_value(old).unwrap());
        doc.changed();
        assert_eq!(
            doc.summary_stale_notice(),
            Some("Исходные данные конспекта изменились")
        );
    }
    #[test]
    fn stale_chip_tracks_notes_and_template_changes_with_cached_status() {
        let (mut state, _commands, _root, path) = fixture();
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.meta.summary = Some(notetaker_core::SummaryStamp::new(
            &doc.data.notes,
            &doc.data.transcript,
            "general",
            "summary",
        ));
        assert!(!doc.summary_stale());
        doc.data.notes.push_str("edited");
        doc.changed();
        assert!(doc.summary_stale());
        doc.data.notes.clear();
        doc.changed();
        assert!(!doc.summary_stale());
        doc.template = "standup".into();
        assert!(doc.summary_stale());
        doc.template = "general".into();
        assert!(!doc.summary_stale());
    }
    #[test]
    fn silent_channels_are_reported_only_while_recording() {
        let mut recording = Recording {
            phase: Phase::Recording,
            ..Recording::default()
        };
        recording.apply(&PipelineEvent::Levels {
            mic: 0.0,
            system: 0.2,
        });
        assert_eq!(recording.level(), 0.2);
        assert!(recording.silence_notice().is_none());
        // The microphone has been flat for longer than room noise would allow.
        recording.silent_since[0] = Instant::now().checked_sub(Duration::from_secs(21));
        assert!(recording.silence_notice().unwrap().contains("Микрофон"));
        recording.apply(&PipelineEvent::Levels {
            mic: 0.01,
            system: 0.0,
        });
        assert!(recording.silence_notice().is_none());
        recording.silent_since[1] = Instant::now().checked_sub(Duration::from_secs(121));
        assert!(recording.silence_notice().unwrap().contains("собеседников"));
        recording.phase = Phase::Finalizing;
        assert!(recording.silence_notice().is_none());
    }
    #[test]
    fn interrupted_meeting_is_flagged_and_sent_for_recognition() {
        let (mut state, commands, _root, path) = fixture();
        state.ready = true;
        let meeting = state.documents[&path].data.meeting.clone();
        // A fresh meeting has no ended_at; without audio there is nothing to recover.
        assert!(!state.documents[&path].data.unfinished);
        std::fs::create_dir_all(meeting.path().join("audio")).unwrap();
        std::fs::write(meeting.system_audio_path(), b"OggS").unwrap();
        let data = DocumentData::read(meeting.clone()).unwrap();
        assert!(data.unfinished);
        state.retranscribe(&path);
        let Command::Retranscribe { meeting: sent, .. } = commands.try_recv().unwrap() else {
            panic!("expected recognition");
        };
        assert_eq!(sent.path(), meeting.path());
        assert!(state.recording.busy());
        // A second click while it runs is ignored.
        state.retranscribe(&path);
        assert!(commands.try_recv().is_err());
    }
    #[test]
    fn manual_summary_without_ai_explains_setup_instead_of_sending() {
        let (mut state, commands, _root, _path) = fixture();
        state.enhance();
        assert!(state.error.as_deref().unwrap().contains("Настройки → AI"));
        assert!(commands.try_recv().is_err());
    }
    #[test]
    fn generation_cancel_uses_the_resolved_summary_provider_snapshot() {
        let (mut state, commands, _root, path) = fixture();
        state.llm_configured = true;
        state.documents.get_mut(&path).unwrap().data.meta.mode = notetaker_core::Mode::Hybrid;
        state.llm.providers.push(crate::config::ProviderSettings {
            id: "cli".into(),
            kind: "claude-cli".into(),
            ..Default::default()
        });
        // HTTP default with a CLI scenario, then CLI default with HTTP scenario.
        for (default, scenario) in [("ollama", "cli"), ("cli", "ollama")] {
            state.llm.defaults.hybrid = default.into();
            state.llm.scenarios.summary.provider = scenario.into();
            state.enhance();
            assert!(state.generation_cancellable());
            let Command::Enhance { provider, .. } = commands.try_recv().unwrap() else {
                panic!("expected generation");
            };
            assert_eq!(provider.id, scenario);
            state.llm.scenarios.summary.provider = default.into();
            assert!(state.generation_cancellable());
            state.apply(Event::Enhanced {
                path: path.clone(),
                result: Err("cancelled".into()),
            });
            assert!(!state.generation_cancellable());
            // The completion event also schedules a library refresh.
            while commands.try_recv().is_ok() {}
        }
        // A cloud summary scenario falls back to the HTTP local default.
        state.documents.get_mut(&path).unwrap().data.meta.mode = notetaker_core::Mode::Local;
        state.llm.scenarios.summary.provider = "cli".into();
        state.enhance();
        assert!(state.generation_cancellable());
        let Command::Enhance { provider, .. } = commands.try_recv().unwrap() else {
            panic!("expected generation");
        };
        assert_eq!(provider.id, "ollama");
    }

    #[test]
    fn auto_summary_waits_for_latest_notes_to_be_saved() {
        let (mut state, commands, _root, path) = fixture();
        state.llm_configured = true;
        state.pending_summary = Some(path.clone());
        let doc = state.documents.get_mut(&path).unwrap();
        doc.data.notes = "latest notes".into();
        doc.dirty.notes = true;
        doc.changed();
        state.poll();
        assert!(state.enhancing.is_none());
        assert_eq!(state.pending_summary, Some(path.clone()));
        state.flush();
        let Command::Save(save) = commands.try_recv().unwrap() else {
            panic!("expected notes save");
        };
        save.meeting
            .write_notes(save.notes.as_deref().unwrap())
            .unwrap();
        let mut revisions = save.revisions;
        revisions.notes = save.meeting.load_notes().unwrap().revision;
        let result = worker::SaveResult {
            revisions,
            ..Default::default()
        };
        state.apply(Event::Saved {
            path: path.clone(),
            result,
        });
        state.poll();
        assert_eq!(state.enhancing, Some(path));
        let Command::Enhance {
            automatic,
            template,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected automatic generation");
        };
        assert!(automatic);
        assert_eq!(template, "general");
    }
}

#[cfg(test)]
mod calendar_tests {
    use super::*;
    use notetaker_core::calendar::{CalendarEvent, EventLink};
    fn fixture() -> (AppState, Receiver<Command>) {
        let (tx, commands) = std::sync::mpsc::channel();
        let (_events, rx) = std::sync::mpsc::channel();
        let mut state = AppState::with_channels(tx, rx);
        state.quickstart.models.gigaam = crate::quickstart::Status::Ready;
        state.quickstart.models.parakeet = crate::quickstart::Status::Ready;
        state.quickstart.models.diarization = crate::quickstart::Status::Ready;
        state.quickstart.models.semantic = crate::quickstart::Status::Ready;
        state.ready = true;
        let now = chrono::Utc::now();
        state.calendar_events.push(CalendarEvent {
            link: EventLink {
                uid: "event".into(),
                title: "Календарный план".into(),
                attendees: Vec::new(),
                call_url: None,
            },
            start: now - chrono::Duration::minutes(5),
            end: now + chrono::Duration::minutes(55),
            all_day: false,
            organizer: None,
        });
        (state, commands)
    }
    #[test]
    fn calendar_start_attaches_an_already_detected_call_for_auto_stop() {
        let (mut state, commands) = fixture();
        state.detector = Monitor::with_calls(vec![notetaker_detect::DetectedCall {
            pid: 42,
            started_at: 100,
            app: "Zoom".into(),
            meeting_title: Some("Имя звонка".into()),
        }]);
        let event = state.calendar_events[0].clone();
        state.process_id = Some(5);
        state.settings.detect_calls = false;
        state.start_event(event.clone());
        let Command::Record(request) = commands.try_recv().unwrap() else {
            panic!("expected recording");
        };
        assert!(request.process_id.is_none());
        assert_eq!(request.event.unwrap().link.uid, event.link.uid);
        assert_eq!(request.title, event.link.title);
        assert_eq!(state.recording.call_id, Some((42, 100)));
        let now = Instant::now();
        state.detected(
            &notetaker_detect::DetectEvent::CallEnded {
                pid: 42,
                started_at: 100,
                app: "Zoom".into(),
                reason: notetaker_detect::CallEndReason::ProcessExited,
            },
            now,
        );
        assert!(matches!(state.call_prompt, Some(CallPrompt::Stop { .. })));
    }
    #[test]
    fn brief_save_requires_opt_in_and_matching_occurrence() {
        for (save, shift, expected) in [(true, 0, true), (false, 0, false), (true, 1, false)] {
            let (mut state, commands) = fixture();
            let mut event = state.calendar_events[0].clone();
            event.start += chrono::Duration::days(shift);
            state.brief = Some(notetaker_llm::Brief {
                event,
                text: "Local context".into(),
                mode: notetaker_core::Mode::Local,
                warning: None,
            });
            state.save_brief = save;
            state.start_recording();
            let Command::Record(request) = commands.try_recv().unwrap() else {
                panic!("record expected")
            };
            assert_eq!(request.brief.is_some(), expected);
        }
    }
    #[test]
    fn calendar_reminds_once_per_occurrence() {
        let (mut state, _) = fixture();
        state.calendar_events[0].link.call_url = Some("https://meet.google.com/example".into());
        state.calendar_events[0].start = chrono::Utc::now() + chrono::Duration::minutes(4);
        state.poll();
        assert!(state.calendar_reminder.is_some());
        state.calendar_reminder = None;
        state.poll();
        assert!(state.calendar_reminder.is_none());
        state.calendar_events[0].start += chrono::Duration::seconds(1);
        state.poll();
        assert!(state.calendar_reminder.is_some());
    }
    #[test]
    fn reminder_window_dismissal_end_and_immediate_entry_are_consistent() {
        let (mut state, commands) = fixture();
        let now = chrono::Utc::now();
        state.calendar_events[0].start = now + chrono::Duration::minutes(6);
        state.calendar_events[0].link.call_url = Some("https://meet.google.com/example".into());
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_none());
        state.calendar_events[0].start = now + chrono::Duration::minutes(3);
        state.calendar_events[0].all_day = true;
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_none());
        state.calendar_events[0].all_day = false;
        let link = state.calendar_events[0].link.call_url.take();
        state.calendar_events[0]
            .link
            .attendees
            .push(notetaker_core::calendar::Attendee {
                name: "Один участник".into(),
                email: String::new(),
            });
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_none());
        state.calendar_events[0].link.call_url = link;
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_some());
        state.dismiss_calendar_reminder();
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_none());
        state.calendar_events[0].start += chrono::Duration::seconds(1);
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_some());
        let event = state.calendar_reminder().cloned().unwrap();
        let mut commands_replay = Vec::new();
        let ctx = eframe::egui::Context::default();
        crate::theme::install(&ctx);
        crate::test_ui::click(
            &ctx,
            &mut |ui| {
                if crate::calendar_ui::reminder(ui, &event, None)
                    == crate::calendar_ui::Action::Start
                {
                    state.start_event(event.clone());
                }
            },
            crate::calendar_ui::RECORD,
        );
        assert!(state.calendar_reminder.is_none());
        // Recording never opens the call by itself; joining is a separate button.
        let recorded: Vec<_> = commands.try_iter().collect();
        assert!(
            recorded
                .iter()
                .all(|cmd| !matches!(cmd, Command::OpenCall(_)))
        );
        for command in recorded {
            commands_replay.push(command);
        }
        crate::test_ui::click(
            &ctx,
            &mut |ui| {
                if crate::calendar_ui::reminder(ui, &event, None)
                    == crate::calendar_ui::Action::Join
                {
                    state.join_event(&event);
                }
            },
            crate::calendar_ui::JOIN,
        );
        assert!(state.recording.busy());
        let mut started = false;
        let mut opened = false;
        for command in commands_replay.into_iter().chain(commands.try_iter()) {
            match command {
                Command::Record(request) => {
                    assert_eq!(request.event.unwrap().start, event.start);
                    started = true;
                }
                Command::OpenCall(url) => {
                    assert_eq!(url, "https://meet.google.com/example");
                    opened = true;
                }
                _ => {}
            }
        }
        assert!(started && opened);
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_none());
        state.recording.phase = Phase::Idle;
        let mut event = event.clone();
        event.start += chrono::Duration::minutes(1);
        event.link.call_url = Some("https://evil.invalid/call".into());
        state.start_event(event.clone());
        state.join_event(&event);
        assert!(
            commands
                .try_iter()
                .all(|cmd| !matches!(cmd, Command::OpenCall(_)))
        );
        assert!(
            state
                .notices
                .iter()
                .any(|(_, text)| text.contains("Ссылка звонка не разрешена"))
        );
        state.apply(Event::CallOpened(false));
        assert!(
            state
                .notices
                .iter()
                .any(|(_, text)| text.contains("Не удалось открыть звонок"))
        );
        assert!(state.recording.busy());
        event.link.call_url = None;
        event.link.uid = "no-link".into();
        event.link.attendees = vec![
            notetaker_core::calendar::Attendee {
                name: "А".into(),
                email: "".into(),
            },
            notetaker_core::calendar::Attendee {
                name: "Б".into(),
                email: "".into(),
            },
        ];
        state.calendar_events = vec![event.clone()];
        state.calendar_reminder = None;
        state.update_calendar_reminder(now);
        assert!(state.calendar_reminder.is_some());
        state.update_calendar_reminder(event.end);
        assert!(state.calendar_reminder.is_none());
    }
    #[test]
    fn manual_call_prefill_and_explicit_event_preserve_title_rules() {
        for (title, prefilled, expected) in [
            ("", None, "Календарный план"),
            ("Из браузера", Some("Из браузера"), "Календарный план"),
            ("Моё название", None, "Моё название"),
        ] {
            let (mut state, commands) = fixture();
            state.title = title.into();
            state.prefilled_title = prefilled.map(str::to_owned);
            state.start_recording();
            let Command::Record(request) = commands.try_recv().unwrap() else {
                panic!("record expected")
            };
            assert_eq!(request.title, expected);
            assert_eq!(request.event.unwrap().link.uid, "event");
        }
        let (mut state, commands) = fixture();
        let mut event = state.calendar_events[0].clone();
        event.start += chrono::Duration::hours(5);
        event.end += chrono::Duration::hours(5);
        state.start_event(event);
        let Command::Record(request) = commands.try_recv().unwrap() else {
            panic!("record expected")
        };
        assert_eq!(request.title, "Календарный план");
        assert!(request.event.is_some());
    }
    #[test]
    fn reminder_tracks_shortened_cancelled_and_updated_calendar_snapshots() {
        for change in ["shortened", "cancelled", "link"] {
            let (mut state, _commands) = fixture();
            let now = chrono::Utc::now();
            state.calendar_events[0].link.call_url = Some("https://zoom.us/old".into());
            state.update_calendar_reminder(now);
            assert!(state.calendar_reminder().is_some());
            let key = state.calendar_reminder.clone();
            let mut event = state.calendar_events[0].clone();
            if change == "shortened" {
                event.end = now - chrono::Duration::minutes(1);
            }
            if change == "link" {
                event.link.call_url = Some("https://zoom.us/new".into());
            }
            state.apply(Event::Calendar {
                generation: state.calendar_generation,
                result: Ok(vec![notetaker_llm::calendar::SubscriptionStatus {
                    id: "calendar-test".into(),
                    events: if change == "cancelled" {
                        vec![]
                    } else {
                        vec![event]
                    },
                    ..Default::default()
                }]),
            });
            if change == "link" {
                assert_eq!(state.calendar_reminder, key);
                assert_eq!(
                    state.calendar_reminder().unwrap().link.call_url.as_deref(),
                    Some("https://zoom.us/new")
                );
                state.apply(Event::Calendar {
                    generation: state.calendar_generation,
                    result: Err("Обновление недоступно".into()),
                });
                assert_eq!(
                    state.calendar_reminder().unwrap().link.call_url.as_deref(),
                    Some("https://zoom.us/new")
                );
            } else {
                assert!(state.calendar_reminder.is_none());
                assert!(state.calendar_reminder().is_none());
            }
        }
    }
    #[test]
    fn calendar_refresh_discards_stale_settings_results_and_runs_every_ten_minutes() {
        let (mut state, commands) = fixture();
        state
            .settings
            .calendars
            .push(notetaker_llm::calendar::Subscription {
                id: "calendar-test".into(),
                name: "Test".into(),
            });
        state.poll();
        let Command::Calendar { generation, .. } = commands.try_recv().unwrap() else {
            panic!("calendar expected")
        };
        state.apply(Event::Calendar {
            generation: generation - 1,
            result: Ok(Vec::new()),
        });
        assert_eq!(state.calendar_events.len(), 1);
        state.apply(Event::Calendar {
            generation,
            result: Ok(Vec::new()),
        });
        assert!(state.calendar_events.is_empty());
        state.poll();
        assert!(commands.try_recv().is_err());
        state.calendar_checked = Some(Instant::now() - Duration::from_secs(601));
        state.poll();
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::Calendar { .. }
        ));
    }
}

#[cfg(test)]
mod calendar_feed_status_tests {
    use super::*;
    #[test]
    fn failed_feed_keeps_its_snapshot_other_feeds_update_and_refresh_stays_enabled() {
        let (mut state, _, _) = crate::test_ui::state();
        let now = chrono::Utc::now();
        let make = |id: &str| notetaker_core::calendar::CalendarEvent {
            link: notetaker_core::calendar::EventLink {
                uid: id.into(),
                title: "Рабочая встреча".into(),
                attendees: vec![],
                call_url: None,
            },
            start: now,
            end: now + chrono::Duration::hours(1),
            all_day: false,
            organizer: None,
        };
        state.apply(Event::Calendar {
            generation: state.calendar_generation,
            result: Ok(vec![notetaker_llm::calendar::SubscriptionStatus {
                id: "calendar-a".into(),
                events: vec![make("a")],
                updated_at: Some(now),
                ..Default::default()
            }]),
        });
        state.calendar_busy = true;
        state.apply(Event::Calendar {
            generation: state.calendar_generation,
            result: Ok(vec![
                notetaker_llm::calendar::SubscriptionStatus {
                    id: "calendar-a".into(),
                    error: Some("Ошибка загрузки календаря".into()),
                    ..Default::default()
                },
                notetaker_llm::calendar::SubscriptionStatus {
                    id: "calendar-b".into(),
                    events: vec![make("b")],
                    updated_at: Some(now),
                    ..Default::default()
                },
            ]),
        });
        assert_eq!(state.calendar_events.len(), 2);
        assert!(state.calendar_reports[0].error.is_some());
        assert_eq!(state.calendar_reports[0].updated_at, Some(now));
        assert!(crate::calendar_ui::refresh_enabled(
            true,
            state.calendar_busy
        ));
        state.calendar_busy = true;
        state.apply(Event::Calendar {
            generation: state.calendar_generation,
            result: Err("Ошибка подключения".into()),
        });
        assert!(state.calendar_error.is_some());
        assert_eq!(state.calendar_events.len(), 2);
        assert!(crate::calendar_ui::refresh_enabled(
            true,
            state.calendar_busy
        ));
    }
}

#[cfg(test)]
mod calendar_settings_retention_tests {
    use super::*;
    use notetaker_llm::calendar::{Subscription, SubscriptionStatus};
    #[test]
    fn deleting_a_offline_keeps_b_snapshot_and_name_edits_keep_its_source() {
        let (mut state, _, _) = crate::test_ui::state();
        let now = chrono::Utc::now();
        state.settings.calendars = ["a", "b"]
            .map(|id| Subscription {
                id: format!("calendar-{id}"),
                name: id.into(),
            })
            .into();
        let statuses: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|id| SubscriptionStatus {
                id: format!("calendar-{id}"),
                updated_at: Some(now),
                events: vec![notetaker_core::calendar::CalendarEvent {
                    link: notetaker_core::calendar::EventLink {
                        uid: id.into(),
                        title: "Рабочая встреча".into(),
                        attendees: vec![],
                        call_url: None,
                    },
                    start: now,
                    end: now + chrono::Duration::hours(1),
                    all_day: false,
                    organizer: None,
                }],
                ..Default::default()
            })
            .collect();
        state.apply(Event::Calendar {
            generation: state.calendar_generation,
            result: Ok(statuses),
        });
        let b = state
            .calendar_events
            .iter()
            .find(|e| e.link.uid == "b")
            .unwrap()
            .clone();
        let mut settings = state.settings.clone();
        settings.calendars.remove(0);
        settings.calendars[0].name = "Новое название".into();
        let llm = state.llm.clone();
        state.apply(Event::SettingsSaved(Ok((settings, llm)), false));
        assert_eq!(state.calendar_events, vec![b.clone()]);
        assert_eq!(state.calendar_reports.len(), 1);
        assert_eq!(state.calendar_reports[0].updated_at, Some(now));
        state.apply(Event::Calendar {
            generation: state.calendar_generation,
            result: Ok(vec![SubscriptionStatus {
                id: "calendar-b".into(),
                error: Some("Нет сети".into()),
                ..Default::default()
            }]),
        });
        assert_eq!(state.calendar_events, vec![b]);
        assert_eq!(state.calendar_reports[0].updated_at, Some(now));
        assert!(state.calendar_reports[0].error.is_some());
        // Replacing the saved URL under the same credential id changes the source.
        state.settings_secrets_sent.insert(
            "calendar-b".into(),
            "https://calendar.example.invalid/private.ics".into(),
        );
        let settings = state.settings.clone();
        let llm = state.llm.clone();
        state.apply(Event::SettingsSaved(Ok((settings, llm)), false));
        assert!(state.calendar_reports.is_empty());
        assert!(state.calendar_events.is_empty());
    }
}

#[cfg(test)]
mod next_meeting_tests {
    use super::*;
    use chrono::{Duration as Delta, Utc};
    fn event(
        now: chrono::DateTime<Utc>,
        id: &str,
        minutes: i64,
    ) -> notetaker_core::calendar::CalendarEvent {
        notetaker_core::calendar::CalendarEvent {
            link: notetaker_core::calendar::EventLink {
                uid: id.into(),
                title: format!("Синтетическая встреча {id}"),
                attendees: Vec::new(),
                call_url: Some("https://space.ktalk.ru/neutral".into()),
            },
            start: now + Delta::minutes(minutes),
            end: now + Delta::minutes(minutes + 30),
            all_day: false,
            organizer: None,
        }
    }
    #[test]
    fn next_line_uses_the_reminder_window_and_dismissal_for_every_busy_phase() {
        let now = Utc::now();
        for phase in [Phase::Starting, Phase::Recording, Phase::Finalizing] {
            let (mut state, _commands, _events) = crate::test_ui::state();
            state.recording.phase = phase;
            state.calendar_events = vec![event(now, "next", 6)];
            state.update_calendar_reminder(now);
            assert!(state.next_meeting(now).is_none());
            state.update_calendar_reminder(now + Delta::minutes(1));
            let next = state.next_meeting(now + Delta::minutes(1)).unwrap();
            assert!(next.text().ends_with("через 5 мин"));
            assert!(state.idle_calendar_reminder().is_none());
            let after_start = now + Delta::minutes(8);
            assert!(
                state
                    .next_meeting(after_start)
                    .unwrap()
                    .text()
                    .ends_with("началась 2 мин назад")
            );
            state.dismiss_calendar_reminder();
            state.update_calendar_reminder(after_start);
            assert!(state.next_meeting(after_start).is_none());
            state.calendar_events[0].start += Delta::seconds(1);
            state.update_calendar_reminder(after_start);
            assert!(state.next_meeting(after_start).is_some());
            let end = state.calendar_events[0].end;
            state.update_calendar_reminder(end);
            assert!(state.next_meeting(end).is_none());
        }
    }
    #[test]
    fn earlier_event_wins_even_after_a_refresh_and_other_event_is_postponed() {
        let now = Utc::now();
        let (mut state, _commands, _events) = crate::test_ui::state();
        state.recording.phase = Phase::Recording;
        let later = event(now, "later", 4);
        let mut earlier = event(now, "earlier", 2);
        earlier.end = now + Delta::minutes(3);
        state.calendar_events = vec![later.clone()];
        state.update_calendar_reminder(now);
        assert_eq!(state.calendar_reminder_at(now).unwrap().link.uid, "later");
        state.calendar_events.push(earlier.clone());
        state.update_calendar_reminder(now);
        assert_eq!(state.calendar_reminder_at(now).unwrap().link.uid, "earlier");
        state.update_calendar_reminder(earlier.end);
        assert_eq!(
            state.calendar_reminder_at(earlier.end).unwrap().link.uid,
            "later"
        );
        state.dismiss_calendar_reminder();
        state.update_calendar_reminder(earlier.end);
        assert!(state.calendar_reminder_at(earlier.end).is_none());
    }
    #[test]
    fn next_recording_waits_for_the_normal_stop_and_final_pass_then_uses_event_entry() {
        let now = Utc::now();
        let (mut state, commands, _events) = crate::test_ui::state();
        state.ready = true;
        state.quickstart.models.set(
            &state.settings.model.clone(),
            crate::quickstart::Status::Ready,
        );
        let next = event(now, "next", 0);
        state.calendar_events = vec![next.clone()];
        state.recording.phase = Phase::Recording;
        state.update_calendar_reminder(now);
        assert!(
            state
                .next_meeting(now)
                .unwrap()
                .tooltip
                .contains("финального распознавания")
        );
        state.toggle_recording();
        assert!(state.recording.stop_requested);
        state.recording.apply(&PipelineEvent::FinalPassProgress {
            completed: 0,
            total: 5,
        });
        state.start_event(next.clone());
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, Command::Record(_)))
        );
        state.apply(Event::RecordDone {
            source_issue: None,
            path: None,
            document: None,
            error: None,
        });
        assert!(state.idle_calendar_reminder().is_some());
        state.start_event(next.clone());
        let sent: Vec<_> = commands.try_iter().collect();
        assert!(sent.iter().any(|command| matches!(command, Command::Record(request) if request.event.as_ref().is_some_and(|event| event.link.uid == next.link.uid))));
        assert!(
            !sent
                .iter()
                .any(|command| matches!(command, Command::OpenCall(_)))
        );
        state.join_event(&next);
        assert!(commands.try_iter().any(|command| matches!(command, Command::OpenCall(url) if url == "https://space.ktalk.ru/neutral")));
        assert!(state.calendar_reminder.is_none());
    }
}
