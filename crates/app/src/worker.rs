//! Storage mutations are serialized here. Search and model probes run separately
//! so a slow read never queues up recording or document commands.
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use notetaker_capture::{AudioSource, Inventory, LiveOptions, inventory, live_sources};
use notetaker_core::{Library, Meeting, MeetingMeta, Revision, Transcript};
use notetaker_llm::{
    Cancellation, Config, CredentialStore, OsCredentialStore, Template, create_summary_provider,
    enhance_meeting,
};
use notetaker_pipeline::{
    Asr, AsrConfig, PipelineEvent, RecordingConfig, RecordingSession, StopHandle,
};

use crate::{
    attachments::{self, ImageInput, InsertAt},
    config::{LlmSettings, Settings, atomic_write},
};

pub struct MeetingRow {
    pub meeting: Meeting,
    pub meta: MeetingMeta,
    pub snippet: String,
    pub anchor: Option<notetaker_core::Anchor>,
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Revisions {
    pub notes: Revision,
    pub enhanced: Revision,
    pub transcript: Revision,
}
pub struct DocumentData {
    pub meeting: Meeting,
    pub meta: MeetingMeta,
    pub notes: String,
    pub enhanced: String,
    pub transcript: Transcript,
    pub revisions: Revisions,
    /// The recording or its final pass did not finish and the audio is still on disk.
    pub unfinished: bool,
    pub system_audio: bool,
}
impl DocumentData {
    pub fn read(meeting: Meeting) -> Result<Self> {
        let notes = meeting.load_notes()?;
        let enhanced = meeting.load_enhanced()?;
        let transcript = meeting.load_transcript()?;
        let meta = meeting.read_meta()?;
        // The work folder is removed only by a completed final pass.
        let unfinished = (meta.ended_at.is_none() || meeting.path().join("audio/.work").is_dir())
            && (meeting.mic_audio_path().is_file() || meeting.system_audio_path().is_file());
        Ok(Self {
            system_audio: meeting.system_audio_path().is_file(),
            meta,
            unfinished,
            notes: notes.value,
            enhanced: enhanced.value,
            transcript: transcript.value,
            revisions: Revisions {
                notes: notes.revision,
                enhanced: enhanced.revision,
                transcript: transcript.revision,
            },
            meeting,
        })
    }
}
#[derive(Clone, Copy, Default)]
pub struct Fields {
    pub notes: bool,
    pub enhanced: bool,
    pub transcript: bool,
}
impl Fields {
    pub fn any(self) -> bool {
        self.notes || self.enhanced || self.transcript
    }
}
pub struct Save {
    pub meeting: Meeting,
    pub notes: Option<String>,
    pub enhanced: Option<String>,
    pub transcript: Option<Transcript>,
    pub revisions: Revisions,
}
#[derive(Default)]
pub struct SaveResult {
    pub revisions: Revisions,
    pub failed: Fields,
    pub conflicts: Fields,
    pub errors: Vec<String>,
    pub reloaded: Option<Box<DocumentData>>,
}
impl Save {
    fn write(&self) -> SaveResult {
        let mut saved = SaveResult {
            revisions: self.revisions,
            ..SaveResult::default()
        };
        // Attempt every dirty field, preserving each conflicting local version.
        let results = [
            self.notes
                .as_ref()
                .map(|text| self.meeting.save_notes(text, self.revisions.notes)),
            self.enhanced
                .as_ref()
                .map(|text| self.meeting.save_enhanced(text, self.revisions.enhanced)),
            self.transcript.as_ref().map(|text| {
                self.meeting
                    .save_transcript(text, self.revisions.transcript)
            }),
        ];
        for (result, (revision, failed, conflict)) in results.into_iter().zip([
            (
                &mut saved.revisions.notes,
                &mut saved.failed.notes,
                &mut saved.conflicts.notes,
            ),
            (
                &mut saved.revisions.enhanced,
                &mut saved.failed.enhanced,
                &mut saved.conflicts.enhanced,
            ),
            (
                &mut saved.revisions.transcript,
                &mut saved.failed.transcript,
                &mut saved.conflicts.transcript,
            ),
        ]) {
            match result {
                Some(Ok(value)) => *revision = value,
                Some(Err(error)) => {
                    *failed = true;
                    *conflict = matches!(error, notetaker_core::Error::Conflict { .. });
                    saved.errors.push(error.to_string());
                }
                None => {}
            }
        }
        if saved.conflicts.any() {
            match DocumentData::read(self.meeting.clone()) {
                Ok(data) => saved.reloaded = Some(Box::new(data)),
                Err(error) => saved
                    .errors
                    .push(format!("Reload after conflict: {error:#}")),
            }
        }
        saved
    }
}
#[derive(Clone)]
pub struct RecordRequest {
    pub microphone_id: Option<String>,
    pub source_guard: Option<notetaker_core::app_config::RecordingOptions>,
    pub process_birth: Option<u64>,
    pub title_source: Option<notetaker_core::TitleSource>,
    pub settings: Settings,
    pub title: String,
    pub brief: Option<Box<notetaker_llm::Brief>>,
    pub event: Option<notetaker_core::calendar::CalendarEvent>,
    pub process_id: Option<u32>,
    pub app: Option<String>,
}

pub struct VoiceDelete {
    pub id: Option<String>,
    pub name: String,
}
pub struct ListRequest {
    pub cancel: Cancellation,
    pub root: PathBuf,
    pub query: String,
    pub semantic: bool,
    pub filter: notetaker_core::SearchFilter,
    pub request: u64,
}

pub enum Command {
    Ktalk(Box<crate::ktalk::Job>, crate::ktalk::Control),
    RememberRecording(notetaker_core::app_config::RecordingOptions),
    SemanticIndex {
        root: PathBuf,
        cancel: notetaker_llm::Cancellation,
    },
    BookmarkLabel {
        meeting: Meeting,
        id: uuid::Uuid,
        label: String,
    },
    Bookmark {
        meeting: Meeting,
        bookmark: notetaker_core::Bookmark,
    },
    InsertSeriesContext {
        meeting: Meeting,
        previous: uuid::Uuid,
        revision: Revision,
    },
    Tasks {
        root: PathBuf,
    },
    ToggleTask {
        meeting: Meeting,
        notes: bool,
        task: notetaker_core::Task,
        completed: bool,
    },
    Brief {
        root: PathBuf,
        event: notetaker_core::calendar::CalendarEvent,
        cancel: Cancellation,
    },
    Followup {
        meeting: Meeting,
        kind: notetaker_llm::FollowupKind,
        cancel: Cancellation,
    },
    Calendar {
        subscriptions: Vec<notetaker_llm::calendar::Subscription>,
        timezone: String,
        generation: u64,
        cancel: notetaker_llm::Cancellation,
    },
    Chat {
        root: PathBuf,
        scope: Option<Meeting>,
        live: Option<(String, notetaker_core::Transcript)>,
        folder: Option<String>,
        question: String,
        history: Vec<notetaker_llm::ChatTurn>,
        cancel: Cancellation,
    },
    Ai(crate::ai::Action),
    Attach {
        meeting: Meeting,
        inputs: Vec<ImageInput>,
        anchor: InsertAt,
    },
    Reveal(PathBuf),
    OpenCall(String),
    Export {
        meeting: Meeting,
        text: String,
    },
    List(ListRequest),
    Load(Meeting),
    Save(Box<Save>),
    RecomputeProsody {
        meeting: Meeting,
        id: uuid::Uuid,
        cancel: notetaker_asr_proto::CancellationHandle,
    },
    Rediarize {
        meeting: Meeting,
        expected: Transcript,
        speakers: Option<u32>,
    },
    EditSpeakers {
        live: bool,
        meeting: Meeting,
        expected: Transcript,
        edit: notetaker_core::SpeakerEdit,
    },
    ExportTranscript {
        meeting: Meeting,
        transcript: Transcript,
        format: notetaker_core::ExportFormat,
    },
    Inventory,
    Record(RecordRequest),
    Import {
        settings: Settings,
        file: PathBuf,
    },
    Rename {
        meeting: Meeting,
        title: String,
        expected: Option<String>,
    },
    /// Move a meeting into the library's `.trash` folder.
    Trash {
        root: PathBuf,
        meeting: Meeting,
    },
    /// Recognize an existing meeting again from its saved audio.
    Retranscribe {
        settings: Settings,
        meeting: Meeting,
    },
    Enhance {
        meeting: Meeting,
        template: String,
        provider: notetaker_llm::ProviderConfig,
        cancel: Cancellation,
        automatic: bool,
    },
    CheckModels,
    Download(String, notetaker_llm::Cancellation),
    Voices {
        root: PathBuf,
        delete: Option<VoiceDelete>,
    },
    Settings {
        settings: Settings,
        llm: LlmSettings,
        calendar_secrets: Vec<(String, String)>,
        persist_llm: bool,
    },
}
// Rare worker-to-UI messages; boxing variants buys nothing measurable.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Ktalk(crate::ktalk::Message),
    KtalkRecorded(crate::ktalk::Task),
    RecordingRemembered(Result<(), String>),
    SemanticProgress {
        root: PathBuf,
        progress: notetaker_core::SemanticProgress,
    },
    SemanticDone {
        root: PathBuf,
        result: Result<notetaker_core::SemanticProgress, String>,
    },
    BookmarkSaved {
        path: PathBuf,
        result: Result<notetaker_core::Versioned<Transcript>, String>,
    },
    SeriesContext {
        path: PathBuf,
        result: Result<Box<DocumentData>, String>,
    },
    Tasks {
        root: PathBuf,
        result: Result<Vec<notetaker_core::Task>, String>,
    },
    TaskToggled {
        path: PathBuf,
        result: Result<Box<DocumentData>, String>,
    },
    Brief(Result<notetaker_llm::Brief, String>),
    Followup {
        path: PathBuf,
        result: Result<String, String>,
    },
    Calendar {
        generation: u64,
        result: Result<Vec<notetaker_llm::calendar::SubscriptionStatus>, String>,
    },
    ChatChunk(String),
    ChatDone(Result<notetaker_llm::ChatResult, String>),
    Ai(crate::ai::Response),
    Attached {
        path: PathBuf,
        anchor: InsertAt,
        results: Vec<Result<String, String>>,
    },
    Exported(Result<PathBuf, String>),
    Revealed(Result<(), String>),
    CallOpened(bool),
    Renamed {
        path: PathBuf,
        result: Result<String, String>,
    },
    Trashed {
        path: PathBuf,
        result: Result<(), String>,
    },
    Boot {
        settings: Settings,
        llm: LlmSettings,
        warnings: Vec<String>,
        models: crate::quickstart::Models,
        llm_configured: bool,
    },
    Listed {
        request: u64,
        result: Result<(Vec<MeetingRow>, Option<String>), String>,
        templates: Vec<(String, String)>,
    },
    Loaded {
        path: PathBuf,
        result: Result<DocumentData, String>,
    },
    Saved {
        path: PathBuf,
        result: SaveResult,
    },
    Rediarized {
        path: PathBuf,
        result: Result<(), String>,
        data: Option<notetaker_core::Versioned<Transcript>>,
    },
    ProsodyRecomputed {
        id: uuid::Uuid,
        result: Result<(), String>,
    },
    SpeakersEdited {
        path: PathBuf,
        result: Result<notetaker_core::SpeakerEditResult, String>,
        data: Option<Box<DocumentData>>,
    },
    LiveTranscript {
        path: PathBuf,
        transcript: Transcript,
    },
    Inventory(Result<Inventory, String>),
    Started {
        options: Option<notetaker_core::app_config::RecordingOptions>,
        importing: bool,
        document: Box<DocumentData>,
        stop: StopHandle,
    },
    Pipeline(PipelineEvent),
    RecordDone {
        source_issue: Option<String>,
        path: Option<PathBuf>,
        document: Option<Box<DocumentData>>,
        error: Option<String>,
    },
    ReloadEnhanced {
        path: PathBuf,
        value: notetaker_core::Versioned<String>,
    },
    EnhancedChunk {
        path: PathBuf,
        text: String,
    },
    Enhanced {
        path: PathBuf,
        result: Result<notetaker_llm::EnhanceResult, String>,
    },
    Voices(Result<notetaker_core::VoiceLibrary, String>),
    Models(crate::quickstart::Models),
    ModelStatus(String, crate::quickstart::Status),
    DownloadProgress(String),
    Downloaded(Result<(), String>, crate::quickstart::Models),
    SettingsSaved(Result<(Settings, LlmSettings), String>, bool),
}

/// A dropped sender must release the panel just like an explicit job error.
pub fn poll_result<T>(
    ctx: &eframe::egui::Context,
    receiver: &mut Option<Receiver<Result<T, String>>>,
) -> Option<Result<T, String>> {
    let result = match receiver.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => {
            // A panicking worker cannot wake the UI on its way out.
            ctx.request_repaint_after(Duration::from_secs(1));
            return None;
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            Err("Фоновая операция прервалась. Повторите попытку.".into())
        }
    };
    *receiver = None;
    Some(result)
}

static WAKER: std::sync::OnceLock<eframe::egui::Context> = std::sync::OnceLock::new();
/// Lets worker results repaint the window at once instead of on the next poll tick.
pub fn set_waker(ctx: &eframe::egui::Context) {
    let _ = WAKER.set(ctx.clone());
}
pub fn wake_ui() {
    if let Some(ctx) = WAKER.get() {
        ctx.request_repaint();
    }
}
/// The worker's event channel; every event wakes the UI.
#[derive(Clone)]
struct Events(Sender<Event>);
impl Events {
    /// Fails only when the UI side of the channel is gone.
    fn send(&self, event: Event) -> Result<(), ()> {
        let result = self.0.send(event).map_err(|_| ());
        if let Some(ctx) = WAKER.get() {
            ctx.request_repaint();
        }
        result
    }
}

// Keep at most one search in flight, including its incremental index update.
// Skip stale requests both before doing any I/O and after a slow retrieval.
struct Searches {
    tx: Sender<ListRequest>,
    latest: Arc<AtomicU64>,
}
impl Searches {
    fn start(events: Events, search: impl Fn(ListRequest) -> Event + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<ListRequest>();
        let latest = Arc::new(AtomicU64::new(0));
        let generation = latest.clone();
        thread::spawn(move || {
            for job in rx {
                let request = job.request;
                if generation.load(Ordering::Acquire) != request || job.cancel.is_cancelled() {
                    continue;
                }
                let event = search(job);
                if generation.load(Ordering::Acquire) == request && events.send(event).is_err() {
                    break;
                }
            }
        });
        Self { tx, latest }
    }

    fn submit(&self, job: ListRequest) {
        self.latest.store(job.request, Ordering::Release);
        let _ = self.tx.send(job);
    }
}

fn search(job: ListRequest) -> Event {
    let templates = templates(&job.root);
    let result = job
        .cancel
        .wait(move || list_mode(&job.root, &job.query, job.semantic, &job.filter))
        .map_err(error_text);
    Event::Listed {
        request: job.request,
        result,
        templates,
    }
}

// A download or a model directory change supersedes a periodic probe.
#[derive(Default)]
struct ModelChecks(Arc<Mutex<bool>>);
impl ModelChecks {
    fn start(
        &self,
        events: Events,
        check: impl FnOnce() -> crate::quickstart::Models + Send + 'static,
    ) {
        let mut running = self.0.lock().unwrap();
        if *running {
            return;
        }
        *running = true;
        let active = self.0.clone();
        thread::spawn(move || {
            let models = check();
            let mut running = active.lock().unwrap();
            if std::mem::take(&mut *running) {
                let _ = events.send(Event::Models(models));
            }
        });
    }

    fn invalidate(&mut self) {
        *self.0.lock().unwrap() = false;
        *self = Self::default();
    }
}

pub fn spawn() -> (Sender<Command>, Receiver<Event>) {
    let (commands, rx) = mpsc::channel();
    let (events, messages) = mpsc::channel();
    let events = Events(events);
    thread::spawn(move || {
        let mut warnings = Vec::new();
        let mut rejected = |error: anyhow::Error, path: anyhow::Result<std::path::PathBuf>| {
            let kept = path
                .ok()
                .and_then(|path| crate::config::keep_broken(&path))
                .map_or_else(String::new, |copy| {
                    format!(
                        " Настройки сброшены, прежний файл сохранён: {}",
                        notetaker_core::display_path(&copy)
                    )
                });
            warnings.push(format!("{error:#}.{kept}"));
        };
        let settings = Settings::load().unwrap_or_else(|error| {
            rejected(error, Settings::path());
            Settings::default()
        });
        let llm = LlmSettings::load().unwrap_or_else(|error| {
            rejected(error, notetaker_llm::Config::path());
            LlmSettings::default()
        });
        if let Err(error) =
            Library::open(&settings.library).and_then(|library| library.sweep_audio(Utc::now()))
        {
            warnings.push(format!("Не удалось очистить старые файлы: {error:#}"));
        }
        notetaker_core::embedding::set_models_dir(settings.models_path());
        let models = crate::quickstart::check_models();
        let mut voice_library_enabled = settings.voice_library;
        let _ = events.send(Event::Voices(
            Library::open(&settings.library)
                .and_then(|l| l.read_voices())
                .map_err(|e| e.to_string()),
        ));
        let llm_configured = Config::load().is_ok();
        let ktalk = crate::ktalk::dispatch(crate::ktalk::Job::Load(settings.library.clone()));
        let _ = events.send(Event::Ktalk(ktalk));
        let _ = events.send(Event::Boot {
            settings,
            llm,
            warnings,
            models,
            llm_configured,
        });
        let mut ktalk_thread: Option<std::thread::JoinHandle<()>> = None;
        let mut ktalk_control: Option<crate::ktalk::Control> = None;
        let searches = Searches::start(events.clone(), search);
        let mut model_checks = ModelChecks::default();
        for command in rx {
            match command {
                Command::Ktalk(job, control) => {
                    if let Some(thread) = ktalk_thread.take() {
                        let _ = thread.join();
                    }
                    ktalk_control = Some(control.clone());
                    let events = events.clone();
                    ktalk_thread = Some(thread::spawn(move || {
                        let message =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                crate::ktalk::run_control(*job, &OsCredentialStore, &control)
                            }))
                            .unwrap_or_else(|_| {
                                crate::ktalk::Message::Error(
                                    "Фоновая операция Толка завершилась с ошибкой".into(),
                                )
                            });
                        let _ = events.send(Event::Ktalk(message));
                    }));
                }
                Command::SemanticIndex { root, cancel } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let result = (|| -> Result<_> {
                            let library = Library::open(&root)?;
                            let config = Config::load().ok();
                            notetaker_llm::search::reindex(
                                &library,
                                false,
                                config.as_ref(),
                                &cancel,
                                &mut |progress| {
                                    let _ = events.send(Event::SemanticProgress {
                                        root: root.clone(),
                                        progress,
                                    });
                                },
                            )
                        })()
                        .map_err(error_text);
                        let _ = events.send(Event::SemanticDone { root, result });
                    });
                }
                Command::BookmarkLabel { meeting, id, label } => {
                    let path = meeting.path().to_owned();
                    let result = (|| -> Result<_> {
                        meeting.update_transcript(|t| {
                            if let Some(bookmark) = t.bookmarks.iter_mut().find(|b| b.id == id) {
                                bookmark.label = Some(label.clone());
                            }
                        })?;
                        Ok(meeting.load_transcript()?)
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::BookmarkSaved { path, result });
                }
                Command::Bookmark { meeting, bookmark } => {
                    let path = meeting.path().to_owned();
                    let result = (|| -> Result<_> {
                        meeting.update_transcript(|t| {
                            t.bookmarks.push(bookmark.clone());
                        })?;
                        Ok(meeting.load_transcript()?)
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::BookmarkSaved { path, result });
                }
                Command::InsertSeriesContext {
                    meeting,
                    previous,
                    revision,
                } => {
                    let path = meeting.path().to_owned();
                    let result = (|| -> Result<_> {
                        let library =
                            Library::open(meeting.path().parent().context("Нет библиотеки")?)?;
                        library.insert_carry_over(&meeting, previous, revision)?;
                        Ok(Box::new(DocumentData::read(meeting)?))
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::SeriesContext { path, result });
                }
                Command::Tasks { root } => {
                    let result = (|| -> Result<_> {
                        let library = Library::open(&root)?;
                        library.reindex_incremental()?;
                        Ok(library.list_tasks(None, None, false)?)
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::Tasks { root, result });
                }
                Command::ToggleTask {
                    meeting,
                    notes,
                    task,
                    completed,
                } => {
                    let path = meeting.path().to_owned();
                    let result = (|| -> Result<_> {
                        meeting.toggle_task_source(&task, completed, notes)?;
                        Ok(Box::new(DocumentData::read(meeting)?))
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::TaskToggled { path, result });
                }
                Command::Brief {
                    root,
                    event,
                    cancel,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let result = (|| -> Result<_> {
                            let library = Library::open(root)?;
                            let config = Config::load().ok();
                            notetaker_llm::brief(&library, &event, config.as_ref(), cancel)
                        })()
                        .map_err(error_text);
                        let _ = events.send(Event::Brief(result));
                    });
                }
                Command::Followup {
                    meeting,
                    kind,
                    cancel,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let path = meeting.path().to_owned();
                        let result = Config::load()
                            .and_then(|config| {
                                notetaker_llm::followup(&meeting, kind, &config, cancel)
                            })
                            .map_err(error_text);
                        let _ = events.send(Event::Followup { path, result });
                    });
                }

                Command::Calendar {
                    subscriptions,
                    timezone,
                    generation,
                    cancel,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let result = notetaker_llm::calendar::refresh(
                            &subscriptions,
                            &timezone,
                            Utc::now(),
                            &OsCredentialStore,
                            &cancel,
                        )
                        .map_err(error_text);
                        let _ = events.send(Event::Calendar { generation, result });
                    });
                }
                Command::Chat {
                    root,
                    scope,
                    live,
                    folder,
                    question,
                    history,
                    cancel,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let result = (|| -> Result<_> {
                            let library = Library::open(root)?;
                            let config = Config::load()?;
                            notetaker_llm::ask(
                                &library,
                                if let Some(meeting) = scope.as_ref() {
                                    if let Some((notes, transcript)) = &live {
                                        notetaker_llm::ChatScope::Live {
                                            meeting,
                                            notes,
                                            transcript,
                                        }
                                    } else {
                                        notetaker_llm::ChatScope::Meeting(meeting)
                                    }
                                } else if let Some(folder) = folder.as_deref() {
                                    notetaker_llm::ChatScope::Folder(folder)
                                } else {
                                    notetaker_llm::ChatScope::All
                                },
                                &question,
                                &history,
                                &config,
                                cancel,
                                &mut |text| {
                                    let _ = events.send(Event::ChatChunk(text.into()));
                                },
                            )
                        })()
                        .map_err(error_text);
                        let _ = events.send(Event::ChatDone(result));
                    });
                }
                Command::Ai(action) => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let index = action.index;
                        let operation = action.operation;
                        let provider = action.provider.clone();
                        let response =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                crate::ai::execute(action)
                            }))
                            .unwrap_or_else(|_| {
                                crate::ai::Response {
                                    index,
                                    operation,
                                    provider,
                                    result: Err(
                                        "Операция AI завершилась с внутренней ошибкой".into()
                                    ),
                                    latency: Duration::ZERO,
                                }
                            });
                        let _ = events.send(Event::Ai(response));
                    });
                }
                Command::Attach {
                    meeting,
                    inputs,
                    anchor,
                } => {
                    let results = inputs
                        .into_iter()
                        .map(|input| attachments::import(&meeting, input).map_err(error_text))
                        .collect();
                    let _ = events.send(Event::Attached {
                        path: meeting.path().to_owned(),
                        anchor,
                        results,
                    });
                }
                Command::OpenCall(url) => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let allowed = notetaker_core::calendar::is_allowed_call_link(&url);
                        let ok = allowed && open_call(&url);
                        let _ = events.send(Event::CallOpened(ok));
                    });
                }
                Command::RememberRecording(options) => {
                    let result = (|| -> Result<()> {
                        let mut settings = Settings::load()?;
                        settings.last_recording = Some(options);
                        atomic_write(&Settings::path()?, &toml::to_string_pretty(&settings)?)
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::RecordingRemembered(result));
                }
                Command::Reveal(path) => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let _ =
                            events.send(Event::Revealed(reveal_file(&path).map_err(error_text)));
                    });
                }
                Command::Rename {
                    meeting,
                    title,
                    expected,
                } => {
                    let result = meeting
                        .rename_title(&title, expected.as_deref())
                        .map(|()| title)
                        .map_err(|error| error_text(error.into()));
                    let _ = events.send(Event::Renamed {
                        path: meeting.path().to_owned(),
                        result,
                    });
                }
                Command::Trash { root, meeting } => {
                    let result = Library::open(&root)
                        .and_then(|library| library.trash_meeting(&meeting))
                        .map(|_| ())
                        .map_err(|error| error_text(error.into()));
                    let _ = events.send(Event::Trashed {
                        path: meeting.path().to_owned(),
                        result,
                    });
                }
                Command::Export { meeting, text } => {
                    let _ = events.send(Event::Exported(
                        meeting.export_summary(&text).map_err(|e| e.to_string()),
                    ));
                }
                Command::List(job) => searches.submit(job),
                Command::Load(meeting) => {
                    let path = meeting.path().to_owned();
                    let _ = events.send(Event::Loaded {
                        path,
                        result: (|| -> Result<_> {
                            let settings = Settings::load()?;
                            if settings.voice_library {
                                Library::open(meeting.path().parent().context("Нет библиотеки")?)?
                                    .recognize_meeting(&meeting, settings.automatic_voice_names)?;
                            }
                            default_self_name(&meeting, &settings.user_name)?;
                            DocumentData::read(meeting)
                        })()
                        .map_err(error_text),
                    });
                }
                Command::Voices { root, delete } => {
                    let result = (|| -> Result<_> {
                        let library = Library::open(root)?;
                        if let Some(voice) = delete {
                            if let Some(id) = voice.id {
                                library.delete_voice_id(&id)?;
                            } else {
                                library.delete_voice(&voice.name)?;
                            }
                        }
                        Ok(library.read_voices()?)
                    })()
                    .map_err(error_text);
                    let _ = events.send(Event::Voices(result));
                }
                Command::Save(save) => {
                    let mut result = save.write();
                    if save.transcript.is_some()
                        && !result.failed.transcript
                        && let Err(error) =
                            Library::open(save.meeting.path().parent().expect("meeting parent"))
                                .and_then(|library| library.reindex_incremental())
                    {
                        result.errors.push(format!(
                            "Имена сохранены; не обновлён индекс поиска: {error:#}"
                        ));
                    }
                    let _ = events.send(Event::Saved {
                        path: save.meeting.path().to_owned(),
                        result,
                    });
                }
                Command::RecomputeProsody {
                    meeting,
                    id,
                    cancel,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        // The event must always arrive, even after a panic: the
                        // state keeps the job and exit waits for it.
                        let job = std::panic::AssertUnwindSafe(|| -> Result<()> {
                            let transcript = meeting.read_transcript()?;
                            if notetaker_pipeline::has_prosody_audio(&meeting, &transcript)
                                && meeting.prosody_needs_recompute()?
                            {
                                notetaker_pipeline::recompute_prosody_cancellable(
                                    &meeting,
                                    &cancel,
                                    |wav, duration| {
                                        let mut client =
                                            notetaker_asr_proto::AsrClient::spawn_command_cancellable(
                                                background_process(&asr_binary()?),
                                                Duration::from_secs(300),
                                                cancel.clone(),
                                            )?;
                                        client.set_timeout(
                                            Duration::from_secs(300)
                                                .saturating_add(duration.saturating_mul(4)),
                                        );
                                        let turns =
                                            client.diarize(wav, "system", None, false)?.turns;
                                        client.shutdown()?;
                                        Ok(turns)
                                    },
                                )?;
                            }
                            Ok(())
                        });
                        let result = match std::panic::catch_unwind(job) {
                            Ok(result) => result.map_err(error_text),
                            Err(_) => {
                                Err("Пересчёт речевых показателей завершился аварийно".into())
                            }
                        };
                        let _ = events.send(Event::ProsodyRecomputed { id, result });
                    });
                }
                Command::Rediarize {
                    meeting,
                    expected,
                    speakers,
                } => {
                    let events = events.clone();
                    // Long model work must not block saves and navigation.
                    thread::spawn(move || {
                        let path = meeting.path().to_owned();
                        let result = (|| -> Result<_> {
                            ensure!(
                                meeting.read_transcript()? == expected,
                                "Текст изменился. Дождитесь сохранения и повторите пересчёт."
                            );
                            let mut client = notetaker_asr_proto::AsrClient::spawn_command(
                                background_process(&asr_binary()?),
                                Duration::from_secs(300),
                            )?;
                            let outcome =
                                notetaker_pipeline::rediarize(&meeting, &mut client, speakers);
                            let shutdown = client.shutdown();
                            outcome?;
                            // The transcript is already saved; a shutdown error
                            // must not leave the UI showing obsolete speaker IDs.
                            if let Err(error) = shutdown {
                                notetaker_runtime::diagnostics::worker_stderr(&format!(
                                    "diarization worker shutdown: {error}"
                                ));
                            }
                            Ok(())
                        })()
                        .map_err(error_text);
                        let data = meeting.load_transcript().ok();
                        let _ = events.send(Event::Rediarized { path, result, data });
                    });
                }
                Command::EditSpeakers {
                    live,
                    meeting,
                    expected,
                    edit,
                } => {
                    if live {
                        edit_live_speakers(&meeting, edit, |event| {
                            let _ = events.send(event);
                        });
                        continue;
                    }
                    let library = Library::open(meeting.path().parent().expect("meeting parent"));
                    let result = library
                        .as_ref()
                        .map_err(|e| e.to_string())
                        .and_then(|library| {
                            let own_allowed = crate::ktalk::recorded_here(&meeting)
                                .map_err(|error| error.to_string())?;
                            library
                                .edit_speakers_owned(
                                    &meeting,
                                    &expected,
                                    edit,
                                    voice_library_enabled,
                                    own_allowed,
                                    None,
                                )
                                .map_err(|e| e.to_string())
                        });
                    let data = DocumentData::read(meeting.clone()).ok().map(Box::new);
                    if voice_library_enabled && let Ok(library) = library {
                        let _ = events.send(Event::Voices(
                            library.read_voices().map_err(|e| e.to_string()),
                        ));
                    }
                    let _ = events.send(Event::SpeakersEdited {
                        path: meeting.path().to_owned(),
                        result,
                        data,
                    });
                }
                Command::ExportTranscript {
                    meeting,
                    transcript,
                    format,
                } => {
                    let result = meeting
                        .export_transcript(&transcript, format)
                        .map_err(|e| e.to_string());
                    let _ = events.send(Event::Exported(result));
                }
                Command::Inventory => {
                    let _ = events.send(Event::Inventory(inventory().map_err(error_text)));
                }
                Command::Record(request) => {
                    let events = events.clone();
                    thread::spawn(move || record(request, None, None, &events));
                }
                Command::Import { settings, file } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        record(
                            RecordRequest {
                                microphone_id: None,
                                source_guard: None,
                                process_birth: None,
                                title_source: None,
                                settings,
                                title: String::new(),
                                brief: None,
                                event: None,
                                process_id: None,
                                app: None,
                            },
                            Some(file),
                            None,
                            &events,
                        )
                    });
                }
                Command::Retranscribe { settings, meeting } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        record(
                            RecordRequest {
                                microphone_id: None,
                                source_guard: None,
                                process_birth: None,
                                title_source: None,
                                settings,
                                title: String::new(),
                                brief: None,
                                event: None,
                                process_id: None,
                                app: None,
                            },
                            None,
                            Some(meeting),
                            &events,
                        )
                    });
                }
                Command::Enhance {
                    meeting,
                    template,
                    provider,
                    cancel,
                    automatic,
                } => {
                    let events = events.clone();
                    thread::spawn(move || {
                        let path = meeting.path().to_owned();
                        let result: Result<_> = (|| {
                            default_self_name(&meeting, &Settings::load()?.user_name)?;
                            let meta = meeting.read_meta()?;
                            let root = path.parent().context("Нет библиотеки")?;
                            let template_data = Template::load(root, &template)?;
                            let provider =
                                create_summary_provider(provider, meta.mode, cancel, None)?;
                            let enhance = if automatic {
                                notetaker_llm::enhance_meeting_if_unedited
                            } else {
                                enhance_meeting
                            };
                            let result = enhance(
                                &meeting,
                                &template,
                                &template_data,
                                provider.as_ref(),
                                &mut |text| {
                                    let _ = events.send(Event::EnhancedChunk {
                                        path: path.clone(),
                                        text: text.into(),
                                    });
                                },
                            )?;
                            Ok(result)
                        })();
                        if result.as_ref().err().is_some_and(|error| {
                            matches!(
                                error.downcast_ref::<notetaker_core::Error>(),
                                Some(notetaker_core::Error::Conflict { .. })
                            )
                        }) && let Ok(value) = meeting.load_enhanced()
                        {
                            let _ = events.send(Event::ReloadEnhanced {
                                path: path.clone(),
                                value,
                            });
                        }
                        let _ = events.send(Event::Enhanced {
                            path,
                            result: result.map_err(error_text),
                        });
                    });
                }
                Command::CheckModels => {
                    model_checks.start(events.clone(), crate::quickstart::check_models)
                }
                Command::Download(model, cancel) => {
                    model_checks.invalidate();
                    let events = events.clone();
                    thread::spawn(move || {
                        let result = download(&model, &events, &cancel).map_err(error_text);
                        let models = if cancel.is_cancelled() {
                            Default::default()
                        } else {
                            crate::quickstart::check_models()
                        };
                        let _ = events.send(Event::Downloaded(result, models));
                    });
                }
                Command::Settings {
                    mut settings,
                    llm,
                    calendar_secrets,
                    persist_llm,
                } => {
                    let mut models_changed = false;
                    let result = (|| {
                        settings.validate()?;
                        let llm_text = llm.validate()?;
                        let previous = Settings::load().unwrap_or_default();
                        crate::recording_options::apply_default_changes(&previous, &mut settings);
                        Library::open(&settings.library)?;
                        fs::create_dir_all(settings.models_path())?;
                        save_calendar_urls(
                            &previous,
                            &settings,
                            &calendar_secrets,
                            &OsCredentialStore,
                        )?;
                        if persist_llm {
                            notetaker_llm::config_write::save(
                                &notetaker_llm::Config::path()?,
                                notetaker_llm::config_write::Section::Ai,
                                toml::from_str(&llm_text)?,
                            )?;
                        }
                        atomic_write(&Settings::path()?, &toml::to_string_pretty(&settings)?)?;
                        let removed: Vec<_> = previous
                            .calendars
                            .iter()
                            .filter(|s| !settings.calendars.iter().any(|new| new.id == s.id))
                            .map(|s| s.id.as_str())
                            .collect();
                        let _ = OsCredentialStore.delete_many(&removed);
                        if previous.models_path() != settings.models_path() {
                            model_checks.invalidate();
                            notetaker_core::embedding::set_models_dir(settings.models_path());
                            models_changed = true;
                        }
                        voice_library_enabled = settings.voice_library;
                        let _ = events.send(Event::Voices(
                            Library::open(&settings.library)
                                .and_then(|l| l.read_voices())
                                .map_err(|e| e.to_string()),
                        ));
                        Ok((settings, llm))
                    })()
                    .map_err(error_text);
                    let saved = Event::SettingsSaved(result, persist_llm);
                    if models_changed {
                        // Keep auto-download paused until the new directory has been probed.
                        let events = events.clone();
                        thread::spawn(move || {
                            let _ = events.send(Event::Models(crate::quickstart::check_models()));
                            let _ = events.send(saved);
                        });
                    } else {
                        let _ = events.send(saved);
                    }
                }
            }
        }
        if let Some(control) = ktalk_control {
            control.cancel();
        }
        if let Some(thread) = ktalk_thread {
            let _ = thread.join();
        }
    });
    (commands, messages)
}

fn save_calendar_urls(
    previous: &Settings,
    settings: &Settings,
    secrets: &[(String, String)],
    store: &dyn CredentialStore,
) -> Result<()> {
    let mut entries = Vec::with_capacity(secrets.len());
    for (id, url) in secrets {
        let subscription = settings
            .calendars
            .iter()
            .find(|s| &s.id == id)
            .context("Нет календаря для URL")?;
        subscription.validate_url(url)?;
        entries.push((id.as_str(), url.as_str()));
    }
    for subscription in &settings.calendars {
        anyhow::ensure!(
            previous.calendars.iter().any(|s| s.id == subscription.id)
                || entries.iter().any(|&(id, _)| id == subscription.id),
            "Укажите приватный URL календаря"
        );
    }
    if !entries.is_empty() {
        store.write_many(&entries)?;
    }
    Ok(())
}

pub(crate) fn edit_live_speakers(
    meeting: &Meeting,
    edit: notetaker_core::SpeakerEdit,
    mut send: impl FnMut(Event),
) {
    let result = notetaker_pipeline::live_speakers::edit(meeting, edit)
        .map(|updated| {
            send(Event::LiveTranscript {
                path: meeting.path().into(),
                transcript: updated.value,
            });
            notetaker_core::SpeakerEditResult {
                undo: None,
                renamed_meetings: Vec::new(),
                voice_status: String::new(),
            }
        })
        .map_err(|e| e.to_string());
    send(Event::SpeakersEdited {
        path: meeting.path().into(),
        result,
        data: None,
    });
}

pub fn summary_can_overwrite(data: &DocumentData) -> bool {
    data.meta
        .summary
        .as_ref()
        .map_or(data.enhanced.is_empty(), |stamp| {
            !stamp.edited(&data.enhanced)
        })
}

fn error_text(error: anyhow::Error) -> String {
    notetaker_core::display_text(&format!("{error:#}"))
}
#[cfg(test)]
fn list(root: &Path, query: &str) -> Result<Vec<MeetingRow>> {
    Ok(list_mode(root, query, false, &notetaker_core::SearchFilter::default())?.0)
}
fn list_mode(
    root: &Path,
    query: &str,
    semantic: bool,
    filter: &notetaker_core::SearchFilter,
) -> Result<(Vec<MeetingRow>, Option<String>)> {
    let library = Library::open(root)?;
    let mut rows = Vec::new();
    let mut note = None;
    let hits = if query.trim().is_empty() {
        None
    } else {
        library.reindex_incremental()?;
        let config = Config::load().ok();
        let result = notetaker_llm::search::search(
            &library,
            query,
            100,
            if semantic {
                notetaker_core::SearchMode::Hybrid
            } else {
                notetaker_core::SearchMode::Keyword
            },
            filter,
            config.as_ref(),
            true,
        )?;
        note = result.note;
        Some(result.hits)
    };
    if note.is_none() {
        let unreadable = library.unreadable_meetings()?;
        if !unreadable.is_empty() {
            // Otherwise such a meeting silently disappears from the list.
            note = Some(format!(
                "Не прочитано встреч: {}. Повреждён meta.yaml в папках: {}",
                unreadable.len(),
                unreadable
                    .iter()
                    .filter_map(|path| path.file_name())
                    .map(|name| name.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    for meeting in library.list_meetings()? {
        let meta = meeting.read_meta()?;
        if !filter.matches(&meta) {
            continue;
        }
        let snippet = if let Some(hits) = &hits {
            let Some(hit) = hits.iter().find(|hit| hit.meeting_id == meta.id) else {
                continue;
            };
            hit.snippet.clone()
        } else {
            String::new()
        };
        rows.push(MeetingRow {
            meeting,
            snippet,
            anchor: hits
                .as_ref()
                .and_then(|hits| hits.iter().find(|h| h.meeting_id == meta.id))
                .and_then(|h| h.anchor.clone()),
            meta,
        });
    }
    if let Some(hits) = hits {
        rows.sort_by_key(|row| {
            hits.iter()
                .position(|h| h.meeting_id == row.meta.id)
                .unwrap_or(usize::MAX)
        });
    } else {
        rows.sort_by_key(|row| std::cmp::Reverse(row.meta.started_at));
    }
    Ok((rows, note))
}
pub(crate) fn templates(root: &Path) -> Vec<(String, String)> {
    let mut names: Vec<_> = ["general", "one-on-one", "client-call", "standup"]
        .into_iter()
        .map(|id| {
            let name = Template::load(root, id)
                .map(|t| t.name)
                .unwrap_or_else(|_| "Ошибка чтения шаблона".into());
            (id.to_owned(), name)
        })
        .collect();
    if let Ok(entries) = fs::read_dir(root.join(".templates")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md")
                && let Some(name) = path.file_stem().and_then(|name| name.to_str())
                && !name.starts_with("followup-")
                && !names.iter().any(|(id, _)| id == name)
                && let Ok(template) = Template::load(root, name)
            {
                names.push((name.into(), template.name));
            }
        }
    }
    names
}

// Preload once before opening capture. Own the protocol client here so Windows
// worker processes can use CREATE_NO_WINDOW; no console flashes over a call.
// The pipeline still controls retries through Asr::start.
struct AppAsr {
    config: AsrConfig,
    client: Option<notetaker_asr_proto::AsrClient>,
    preloaded: bool,
    request: u64,
    notice: Option<String>,
}
impl Asr for AppAsr {
    fn live_embedding_config(&self) -> Option<AsrConfig> {
        Some(self.config.clone())
    }
    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
    fn set_timeout(&mut self, timeout: Duration) {
        self.config.timeout = self.config.timeout.max(timeout);
        if let Some(client) = &mut self.client {
            client.set_timeout(self.config.timeout);
        }
    }
    fn cancellation_handle(&self) -> Option<notetaker_asr_proto::CancellationHandle> {
        self.client
            .as_ref()
            .map(notetaker_asr_proto::AsrClient::cancellation_handle)
    }
    fn start(&mut self) -> Result<()> {
        if self.preloaded {
            self.preloaded = false;
            return Ok(());
        }
        self.client.take();
        let (client, notice) = self.config.start_client(background_process)?;
        self.notice = notice;
        self.client = Some(client);
        Ok(())
    }
    fn diarize(
        &mut self,
        wav: &Path,
        speakers: Option<u32>,
        embeddings: bool,
    ) -> Result<notetaker_asr_proto::Diarization> {
        Ok(self
            .client
            .as_mut()
            .context("ASR не запущен")?
            .diarize(wav, "system", speakers, embeddings)?)
    }
    fn embed(
        &mut self,
        wav: &Path,
        ranges: Vec<notetaker_asr_proto::TimeRange>,
    ) -> Result<Vec<f32>> {
        Ok(self
            .client
            .as_mut()
            .context("ASR не запущен")?
            .embed(wav, ranges)?)
    }
    fn transcribe(
        &mut self,
        input: notetaker_asr_proto::AudioInput,
        channel: notetaker_capture::Channel,
        offset_ms: u64,
    ) -> Result<Vec<notetaker_asr_proto::Segment>> {
        self.transcribe_with_progress(input, channel, offset_ms, &mut |_| {})
    }
    fn transcribe_with_progress(
        &mut self,
        input: notetaker_asr_proto::AudioInput,
        channel: notetaker_capture::Channel,
        offset_ms: u64,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Vec<notetaker_asr_proto::Segment>> {
        self.request += 1;
        let channel = match channel {
            notetaker_capture::Channel::Mic => "mic",
            notetaker_capture::Channel::System => "system",
        };
        let mut segments = self
            .client
            .as_mut()
            .context("ASR не запущен")?
            .transcribe_with_progress(
                &self.request.to_string(),
                input,
                channel,
                offset_ms,
                progress,
            )?;
        for segment in &mut segments {
            segment.text = self.config.vocabulary.correct(&segment.text);
        }
        Ok(segments)
    }
}
pub(crate) fn background_process(binary: &Path) -> Process {
    let mut command = Process::new(binary);
    command.stdin(Stdio::null());
    if let Ok(path) = notetaker_core::embedding::models_dir() {
        command.env("NOTETAKER_MODELS_DIR", path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}
pub fn recording_metadata(
    library: &Library,
    settings: &Settings,
    title: &str,
    event: Option<&notetaker_core::calendar::CalendarEvent>,
    brief: Option<&notetaker_llm::Brief>,
) -> Result<(MeetingMeta, Option<notetaker_core::folders::FolderSettings>)> {
    let mut meta = MeetingMeta::new(title, Utc::now());
    meta.mode = settings.mode;
    if let Some(event) = event {
        notetaker_core::calendar::link_meeting(&mut meta, event, true);
    }
    let defaults = library.inherit_folder(&mut meta, settings.folder.as_deref())?;
    if let Some(mode) = settings.folder_mode_override {
        meta.mode = mode;
    }
    if brief.is_some_and(|brief| brief.mode == notetaker_core::Mode::Local) {
        meta.mode = notetaker_core::Mode::Local;
    }
    Ok((meta, defaults))
}

fn record(
    request: RecordRequest,
    import_file: Option<PathBuf>,
    existing: Option<Meeting>,
    events: &Events,
) {
    let mut path = None;
    let mut meeting_for_reload = None;
    let mut remembered_options = None;
    let result: Result<()> = (|| {
        let library = Library::open(&request.settings.library)?;
        let (initial_meta, folder_defaults) = recording_metadata(
            &library,
            &request.settings,
            &request.title,
            request.event.as_ref(),
            request.brief.as_deref(),
        )?;
        let binary = asr_binary()?;
        let mut config = AsrConfig::new(&request.settings.model)?;
        config.binary = binary;
        config.provider = request.settings.asr_acceleration;
        config.num_threads = request.settings.asr_threads;
        config.vocabulary = notetaker_core::Vocabulary::with_library(
            &request.settings.vocabulary,
            &request.settings.library,
        )?;
        if let Some(defaults) = &folder_defaults {
            config.vocabulary.merge(&defaults.vocabulary);
        }
        let mut asr = AppAsr {
            config,
            client: None,
            preloaded: false,
            request: 0,
            notice: None,
        };
        match asr.start() {
            Ok(()) => asr.preloaded = true,
            // A live meeting cannot be repeated: record the sound even when recognition
            // is broken. The text is recovered later from the saved audio.
            Err(error) if import_file.is_none() && existing.is_none() => {
                let _ = events.send(Event::Pipeline(PipelineEvent::Warning(format!(
                    "Распознавание недоступно: {error:#}. Звук записывается; текст можно получить после встречи кнопкой «Распознать из аудио»."
                ))));
            }
            Err(error) => {
                return Err(
                    error.context("Модель ASR недоступна. Откройте настройки и нажмите «Скачать»")
                );
            }
        }
        let config = RecordingConfig {
            folder: request.settings.folder.clone(),
            mode_override: request.settings.folder_mode_override,
            diarization: notetaker_pipeline::DiarizationConfig {
                enabled: request.settings.diarize,
                speakers: folder_defaults
                    .as_ref()
                    .and_then(|d| d.speaker_hint)
                    .or(request.settings.speakers),
                voice_library: request.settings.voice_library,
                automatic_voice_names: request.settings.automatic_voice_names,
            },
            retention: request
                .settings
                .retention_days
                .map(|days| Duration::from_secs(u64::from(days) * 86400)),
            auto_stop_after_silence: (request.settings.auto_stop_minutes > 0)
                .then(|| Duration::from_secs(u64::from(request.settings.auto_stop_minutes) * 60)),
            ..RecordingConfig::default()
        };
        let session = if let Some(meeting) = &existing {
            RecordingSession::retranscribe_with_asr(meeting.clone(), asr, config)?
        } else if let Some(file) = &import_file {
            RecordingSession::import_with_asr(
                library.clone(),
                file,
                request.settings.mode,
                asr,
                config,
            )?
        } else {
            let devices = inventory()?;
            if let Some(guard) = &request.source_guard {
                crate::recording_options::resolve(guard, &devices)?;
            }
            let options = crate::recording_options::remember(
                &devices,
                &request.settings,
                request.process_id,
                request.microphone_id.as_deref(),
            )?;
            if let Some(birth) = request.process_birth
                && !matches!(&options.source,notetaker_core::app_config::RecordingSource::Process {started_at,..} if *started_at==birth)
            {
                return Err(crate::recording_options::SourceUnavailable(
                    "Прежнее приложение завершилось. Выберите источник записи.".into(),
                )
                .into());
            }
            let microphone_id = Some(options.microphone_id.clone());
            remembered_options = Some(options);
            let [mic, system] = live_sources(LiveOptions {
                microphone_id,
                process_id: request.process_id,
                ..LiveOptions::default()
            })?;
            let sources: [Box<dyn AudioSource + Send>; 2] = [Box::new(mic), Box::new(system)];
            let mut meta = initial_meta;
            meta.started_at = Utc::now();
            meta.app = request.app;
            meta.title_source = request.title_source;
            if let Some(event) = &request.event {
                notetaker_core::calendar::link_meeting(&mut meta, event, true);
            }
            RecordingSession::start_with_asr(library.clone(), meta, sources, asr, config)?
        };
        let meeting = session.meeting().clone();
        if let Some(brief) = &request.brief {
            let notes = meeting.load_notes()?;
            let text = format!(
                "{}\n<details>\n<summary>Бриф перед встречей</summary>\n\n{}\n\n</details>\n",
                notes.value, brief.text
            );
            meeting.save_notes(&text, notes.revision)?;
        }

        path = Some(meeting.path().to_owned());
        meeting_for_reload = Some(meeting.clone());
        let document = DocumentData::read(meeting)?;
        if let Some(options) = &mut remembered_options {
            options.mode = document.meta.mode;
        }
        if events
            .send(Event::Started {
                options: remembered_options,
                importing: import_file.is_some() || existing.is_some(),
                document: Box::new(document),
                stop: session.stop_handle(),
            })
            .is_err()
        {
            session.stop();
        }
        for event in session.events() {
            let finished = matches!(event, PipelineEvent::Finished { .. });
            let _ = events.send(Event::Pipeline(event));
            if finished {
                break;
            }
        }
        session.wait()?;
        default_self_name(
            &meeting_for_reload.clone().context("Нет встречи")?,
            &request.settings.user_name,
        )?;
        library.reindex_incremental()?;
        Ok(())
    })();
    let document = meeting_for_reload
        .and_then(|meeting| DocumentData::read(meeting).ok())
        .map(Box::new);
    if import_file.is_none()
        && existing.is_none()
        && let Some(data) = document.as_ref()
    {
        match crate::ktalk::register_recording(&data.meeting) {
            Ok(task) => {
                let _ = events.send(Event::KtalkRecorded(task));
            }
            Err(error) => {
                let _ = events.send(Event::Pipeline(PipelineEvent::Warning(format!(
                    "Толк: {error:#}"
                ))));
            }
        }
    }
    let source_issue = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<crate::recording_options::SourceUnavailable>())
        .map(ToString::to_string);
    let error = result
        .err()
        .filter(|_| source_issue.is_none())
        .map(error_text);
    let _ = events.send(Event::RecordDone {
        source_issue,
        path,
        document,
        error,
    });
}

fn reveal_file(path: &Path) -> Result<()> {
    #[cfg(windows)]
    let mut command = {
        let mut command = Process::new("explorer.exe");
        command.arg(format!("/select,{}", notetaker_core::display_path(path)));
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        #[cfg(target_os = "macos")]
        let mut command = Process::new("open");
        #[cfg(not(target_os = "macos"))]
        let mut command = Process::new("xdg-open");
        command.arg(path.parent().context("Нет папки файла")?);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Не удалось открыть папку")?
        .wait()?;
    Ok(())
}

fn default_self_name(meeting: &Meeting, name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Ok(());
    }
    let loaded = meeting.load_transcript()?;
    let mut transcript = loaded.value;
    if transcript.default_self_name(name) {
        meeting.save_transcript(&transcript, loaded.revision)?;
    }
    Ok(())
}

pub fn asr_binary() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("NOTETAKER_ASR_BIN") {
        let path = PathBuf::from(path);
        ensure!(path.is_file(), "NOTETAKER_ASR_BIN не указывает на файл");
        return Ok(path);
    }
    let path = notetaker_runtime::paths::current_sibling(&format!(
        "notetaker-asr{}",
        std::env::consts::EXE_SUFFIX
    ))?;
    ensure!(
        path.is_file(),
        "Не найден {}. Поместите notetaker-asr рядом с приложением (соберите notetaker-asr-worker).",
        notetaker_core::display_path(path)
    );
    Ok(path)
}
fn download_output(
    command: &mut Process,
    cancel: &notetaker_llm::Cancellation,
) -> Result<std::process::Output> {
    use std::io::{Read, Seek};
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    command
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    let (mut child, lease) = cancel.spawn(command)?;
    let start = std::time::Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.wait();
            anyhow::bail!("Загрузка отменена");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(5) {
            cancel.cancel();
            let _ = child.wait();
            anyhow::bail!(
                "Воркер поиска не ответил за 5 с. Переустановите полный пакет приложения."
            );
        }
        thread::sleep(Duration::from_millis(20));
    };
    drop(lease);
    stdout.rewind()?;
    stderr.rewind()?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    stdout.take(65536).read_to_end(&mut out)?;
    stderr.take(65536).read_to_end(&mut err)?;
    Ok(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    })
}
fn ensure_embed_worker(events: &Events, cancel: &notetaker_llm::Cancellation) -> Result<()> {
    let binary = notetaker_core::embedding::worker_path();
    if binary.is_file() {
        ensure!(
            download_output(background_process(&binary).arg("--help"), cancel)?
                .status
                .success(),
            "Воркер поиска не запускается. Переустановите полный пакет приложения."
        );
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let _ = events;
        anyhow::bail!(
            "Не найден notetaker-embed рядом с приложением. macOS: переустановите полный .app из DMG. Для сборки: cargo build --release -p notetaker-embed-worker; NOTETAKER_EMBED_BIN задаёт другой путь"
        );
    }
    #[cfg(windows)]
    {
        use std::io::Read;
        ensure!(
            std::env::var_os("NOTETAKER_EMBED_BIN").is_none(),
            "Проверьте путь NOTETAKER_EMBED_BIN"
        );
        let version = env!("CARGO_PKG_VERSION");
        let name = format!("notetaker-embed-{version}-windows-x64.exe");
        let url = format!(
            "{}/releases/download/v{version}/{name}",
            notetaker_runtime::update::REPOSITORY
        );
        let client = reqwest::blocking::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(600))
            .build()?;
        let _ = events.send(Event::DownloadProgress(
            "Скачивание необязательного воркера поиска по смыслу".into(),
        ));
        let mut checksum = Vec::new();
        client
            .get(format!("{url}.sha256"))
            .send()?
            .error_for_status()?
            .take(4097)
            .read_to_end(&mut checksum)?;
        ensure!(checksum.len() <= 4096, "Слишком большой SHA256");
        let checksum = String::from_utf8(checksum)?;
        let dest = notetaker_core::embedding::worker_install_path()?;
        let parent = dest.parent().context("Нет каталога воркера")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        let mut response = client
            .get(url)
            .send()?
            .error_for_status()?
            .take(150 * 1024 * 1024 + 1);
        let bytes = std::io::copy(&mut response, &mut file)?;
        ensure!(bytes <= 150 * 1024 * 1024, "Слишком большой воркер");
        notetaker_runtime::update::verify_sha256(file.path(), &checksum, &name)?;
        file.as_file().sync_all()?;
        file.persist(dest).map_err(|e| e.error)?;
        let _ = events.send(Event::DownloadProgress(
            "Воркер установлен, SHA-256 проверен".into(),
        ));
        Ok(())
    }
}

fn download(model: &str, events: &Events, cancel: &notetaker_llm::Cancellation) -> Result<()> {
    let binary = if model == "semantic" {
        ensure_embed_worker(events, cancel)?;
        notetaker_core::embedding::worker_path()
    } else {
        asr_binary()?
    };
    if model == "semantic"
        && download_output(background_process(&binary).arg("check-model"), cancel)?
            .status
            .success()
    {
        return Ok(());
    }
    let mut plan = background_process(&binary);
    plan.arg("download-plan");
    if model != "semantic" {
        plan.arg(model);
    }
    let output = download_output(&mut plan, cancel)?;
    ensure!(
        output.status.success(),
        "Не удалось получить размеры моделей: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan = String::from_utf8(output.stdout)?;
    ensure!(
        !plan.trim().is_empty()
            && plan
                .lines()
                .all(|line| line.starts_with("NOTETAKER_DOWNLOAD_PLAN ")),
        "Воркер не поддерживает план загрузки. Обновите полный пакет приложения."
    );
    for line in plan.lines() {
        let _ = events.send(Event::DownloadProgress(line.into()));
    }
    let _ = events.send(Event::DownloadProgress(
        "NOTETAKER_DOWNLOAD_PLAN_END 1".into(),
    ));
    let mut command = background_process(&binary);
    command.arg("download");
    if model != "semantic" {
        command.arg(model);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (mut process, lease) = cancel.spawn(&mut command)?;
    let stderr = process.stderr.take().context("Нет stderr загрузчика")?;
    let (tx, lines) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut last_message = String::new();
    let read_result = loop {
        if cancel.is_cancelled() {
            break Err(anyhow::anyhow!("Загрузка отменена для повтора"));
        }
        match lines.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(line)) => {
                if line.starts_with("NOTETAKER_MODEL_INSTALLED ")
                    && !crate::quickstart::optional(model)
                {
                    let _ = events.send(Event::ModelStatus(
                        model.into(),
                        crate::quickstart::check_speech(model),
                    ));
                }
                if !line.starts_with("NOTETAKER_DOWNLOAD ") {
                    notetaker_runtime::diagnostics::worker_stderr(&line);
                    last_message = line.clone();
                }
                let _ = events.send(Event::DownloadProgress(line));
            }
            Ok(Err(error)) => break Err(error.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    if read_result.is_err() {
        let _ = process.kill();
    }
    let status = process.wait()?;
    drop(lease);
    drop(lines);
    let _ = reader.join();
    read_result?;
    ensure!(
        status.success(),
        "Загрузка завершилась с ошибкой ({status}): {last_message}"
    );
    Ok(())
}

fn open_call(url: &str) -> bool {
    #[cfg(windows)]
    {
        notetaker_runtime::windows::open_url(url).is_ok()
    }
    #[cfg(unix)]
    {
        notetaker_runtime::unix::open_url(url).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_periodic_model_probes_are_deduplicated() {
        let (tx, events) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let checks = ModelChecks::default();
        checks.start(Events(tx.clone()), move || {
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Default::default()
        });
        checks.start(Events(tx), Default::default);
        resume.send(()).unwrap();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(5)),
            Ok(Event::Models(_))
        ));
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn searches_skip_queued_and_in_flight_superseded_requests() {
        let (tx, events) = mpsc::channel();
        let (started, calls) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let searches = Searches::start(Events(tx), move |job| {
            started.send(job.request).unwrap();
            if job.request == 1 {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Event::Listed {
                request: job.request,
                result: Ok((vec![], None)),
                templates: vec![],
            }
        });
        let submit = |request| {
            searches.submit(ListRequest {
                request,
                cancel: Default::default(),
                root: Default::default(),
                query: String::new(),
                semantic: false,
                filter: Default::default(),
            })
        };
        submit(1);
        assert_eq!(calls.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        submit(2);
        submit(3);
        resume.send(()).unwrap();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(5)),
            Ok(Event::Listed { request: 3, .. })
        ));
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn result_channel_releases_its_owner_on_disconnect() {
        let ctx = eframe::egui::Context::default();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let mut receiver = Some(rx);
        assert!(poll_result(&ctx, &mut receiver).is_none());
        assert!(receiver.is_some());
        drop(tx);
        assert!(matches!(poll_result(&ctx, &mut receiver), Some(Err(_))));
        assert!(receiver.is_none());
    }
    #[test]
    fn settings_save_only_batches_edited_calendar_urls() {
        #[derive(Default)]
        struct Store(std::cell::RefCell<Vec<Vec<(String, String)>>>);
        impl CredentialStore for Store {
            fn read(&self, _: &str) -> Result<String> {
                panic!("settings save must not read existing URLs");
            }
            fn write(&self, _: &str, _: &str) -> Result<()> {
                panic!("settings save must batch URL writes");
            }
            fn write_many(&self, entries: &[(&str, &str)]) -> Result<()> {
                self.0.borrow_mut().push(
                    entries
                        .iter()
                        .map(|&(id, url)| (id.into(), url.into()))
                        .collect(),
                );
                Ok(())
            }
        }
        let subscription = |id: &str| notetaker_llm::calendar::Subscription {
            id: id.into(),
            name: "Календарь".into(),
        };
        let previous = Settings {
            calendars: vec![subscription("calendar-old")],
            ..Settings::default()
        };
        let mut settings = previous.clone();
        settings.user_name = "Иван".into();
        let store = Store::default();
        save_calendar_urls(&previous, &settings, &[], &store).unwrap();
        assert!(store.0.borrow().is_empty());

        settings.calendars.push(subscription("calendar-new"));
        let old = ("calendar-old".into(), "https://example.org/old.ics".into());
        let invalid = ("calendar-new".into(), "http://example.org/new.ics".into());
        assert!(
            save_calendar_urls(&previous, &settings, std::slice::from_ref(&old), &store).is_err()
        );
        assert!(save_calendar_urls(&previous, &settings, &[old.clone(), invalid], &store).is_err());
        assert!(store.0.borrow().is_empty());

        let entries = [
            old,
            ("calendar-new".into(), "https://example.org/new.ics".into()),
        ];
        save_calendar_urls(&previous, &settings, &entries, &store).unwrap();
        assert_eq!(*store.0.borrow(), [entries.to_vec()]);
    }

    #[test]
    fn configured_self_name_does_not_replace_confirmed_name() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Names", Utc::now()))
            .unwrap();
        default_self_name(&meeting, "Иван").unwrap();
        assert_eq!(
            meeting.read_transcript().unwrap().speaker_names["me"],
            "Иван"
        );
        default_self_name(&meeting, "Игорь").unwrap();
        assert_eq!(
            meeting.read_transcript().unwrap().speaker_names["me"],
            "Иван"
        );
    }
    #[test]
    fn stale_ui_save_keeps_external_files_and_reloads_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Concurrent edit", Utc::now()))
            .unwrap();
        let loaded = DocumentData::read(meeting.clone()).unwrap();
        meeting.write_notes("external").unwrap();
        let saved = Save {
            meeting: meeting.clone(),
            revisions: loaded.revisions,
            notes: Some("local".into()),
            enhanced: Some("summary".into()),
            transcript: None,
        }
        .write();
        assert!(saved.conflicts.notes);
        assert!(!saved.failed.enhanced);
        assert_eq!(saved.reloaded.unwrap().notes, "external");
        assert_eq!(meeting.read_notes().unwrap(), "external");
        assert_eq!(meeting.read_enhanced().unwrap(), "summary");
        let conflict = fs::read_dir(meeting.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().contains("notes.conflict-"))
            .unwrap();
        assert_eq!(fs::read_to_string(conflict).unwrap(), "local");
    }
    #[test]
    fn meeting_list_does_not_require_transcripts_or_a_working_index() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Visible", Utc::now()))
            .unwrap();
        fs::write(meeting.path().join("transcript.json"), "invalid JSON").unwrap();
        // A directory here makes opening/removing the index impossible.
        fs::create_dir_all(library.index_path()).unwrap();
        let rows = list(root.path(), "").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].meta.title, "Visible");
    }
    #[test]
    fn storage_save_search_and_reopen() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Созвон", Utc::now()))
            .unwrap();
        let revisions = DocumentData::read(meeting.clone()).unwrap().revisions;
        let saved = Save {
            revisions,
            meeting: meeting.clone(),
            notes: Some("Обсудить Kubernetes".into()),
            enhanced: None,
            transcript: None,
        }
        .write();
        assert!(saved.errors.is_empty());
        assert_eq!(list(root.path(), "Kuber").unwrap().len(), 1);
        let loaded = DocumentData::read(meeting).unwrap();
        assert_eq!(loaded.notes, "Обсудить Kubernetes");
        assert!(loaded.enhanced.is_empty());
        assert!(list(root.path(), "несуществующее").unwrap().is_empty());
    }
}
