use std::{
    process::Command,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use notetaker_capture::{CaptureEvent, Channel as Input, Permission, inventory};
use notetaker_core::{
    Channel, MeetingMeta, Mode, app_config::RecordingSource, calendar::EventLink,
};
use notetaker_pipeline::{AsrConfig, PauseHandle, PipelineEvent, RecordingSession};
use notetaker_runtime::recording::check_space;
use uuid::Uuid;

use crate::{NotetakerService, dto::*};

impl NotetakerService {
    /// The calendar integration supplies current event links without subscription URLs.
    pub fn set_calendar_events(&mut self, events: impl IntoIterator<Item = EventLink>) {
        self.events = events
            .into_iter()
            .map(|event| (event.uid.clone(), event))
            .collect();
    }

    pub fn preflight_recording(
        &self,
        title: &str,
        folder: Option<&str>,
        calendar_event_id: Option<&str>,
    ) -> Result<RecordingPreflight> {
        let mut meta = MeetingMeta::new(title, Utc::now());
        meta.mode = self.settings.mode;
        meta.calendar_event = calendar_event_id.filter(|id| !id.is_empty()).map(|id| {
            self.events.get(id).cloned().unwrap_or_else(|| EventLink {
                uid: id.into(),
                title: title.into(),
                attendees: vec![],
                call_url: None,
            })
        });
        let mut reason = self.inherit_recording_folder(&mut meta, folder)?;
        if let Some(mode) = self.settings.folder_mode_override {
            meta.mode = mode;
            reason = InheritanceReason::Manual;
        }
        let mut warnings = Vec::new();
        if self.settings.mode == Mode::Local && meta.mode == Mode::Hybrid {
            warnings.push("Режим изменился с локального на гибридный. Текст встречи может получить внешний ИИ.".into());
        }
        if let Err(error) = check_space(self.library.root()) {
            warnings.push(error.to_string());
        }
        let saved = self.settings.last_recording.as_ref();
        let source = saved.map_or(RecordingSource::System, |s| s.source.clone());
        let mut microphone_id = saved
            .map(|s| s.microphone_id.clone())
            .filter(|id| !id.is_empty());
        match inventory() {
            Ok(inv) => {
                warnings.extend(inv.warnings);
                if microphone_id.is_none() {
                    microphone_id = inv
                        .devices
                        .iter()
                        .find(|d| d.channel == Input::Mic && d.is_default)
                        .map(|d| d.id.clone());
                }
                if !inv
                    .devices
                    .iter()
                    .any(|d| d.channel == Input::Mic && Some(&d.id) == microphone_id.as_ref())
                {
                    warnings.push("Микрофон недоступен. Выберите устройство записи.".into());
                }
                if !inv.devices.iter().any(|d| {
                    d.channel == Input::System
                        && d.is_default
                        && saved.is_none_or(|s| s.output_id == d.id)
                }) {
                    warnings.push("Проверьте устройство системного звука.".into());
                }
                if let RecordingSource::Process {
                    pid,
                    started_at,
                    exe,
                } = &source
                    && !inv.processes.iter().any(|p| {
                        p.pid == *pid
                            && *started_at != 0
                            && p.started_at == *started_at
                            && p.exe == *exe
                    })
                {
                    warnings
                        .push("Прежнее приложение недоступно. Выберите источник записи.".into());
                }
            }
            Err(_) => {
                warnings.push("Не удалось проверить устройства записи на этой системе.".into())
            }
        }
        Ok(RecordingPreflight {
            source,
            microphone_id,
            folder: meta.folder,
            template: meta.template,
            effective_mode: meta.mode,
            inheritance_reason: reason,
            warnings,
            detected_service: notetaker_detect::parse_call_title(title).map(|hint| hint.service),
        })
    }

    fn inherit_recording_folder(
        &self,
        meta: &mut MeetingMeta,
        folder: Option<&str>,
    ) -> Result<InheritanceReason> {
        if let Some(folder) = folder {
            // An explicit empty selection means "unassigned", even for a series.
            if !folder.is_empty() {
                meta.folder = Some(folder.to_owned());
                self.library.inherit_folder(meta, None)?;
            }
            return Ok(InheritanceReason::Manual);
        }
        if let Some(event) = &meta.calendar_event {
            // Core owns the rule matcher. With no UID and no selected folder
            // only a calendar rule can match, even when history agrees with it.
            let mut probe = meta.clone();
            probe.calendar_event = Some(EventLink {
                uid: String::new(),
                ..event.clone()
            });
            self.library.inherit_folder(&mut probe, None)?;
            if probe.folder.is_some() {
                probe.calendar_event = meta.calendar_event.take();
                *meta = probe;
                return Ok(InheritanceReason::CalendarRule);
            }
            self.library.inherit_folder(meta, None)?;
            if meta.folder.is_some() {
                return Ok(InheritanceReason::SeriesHistory);
            }
        }
        if let Some(folder) = self.settings.folder.as_ref().filter(|f| !f.is_empty()) {
            meta.folder = Some(folder.clone());
            self.library.inherit_folder(meta, None)?;
            return Ok(InheritanceReason::FolderSetting);
        }
        Ok(InheritanceReason::Default)
    }

    pub fn list_audio_devices(&self) -> Result<Vec<AudioDeviceDto>> {
        Ok(inventory()?
            .devices
            .into_iter()
            .map(|d| AudioDeviceDto {
                id: d.id,
                name: d.name,
                is_default: d.is_default,
                channel: match d.channel {
                    Input::Mic => Channel::Mic,
                    Input::System => Channel::System,
                },
            })
            .collect())
    }

    pub fn readiness_checklist(&self) -> Vec<ReadinessItem> {
        let space = check_space(self.library.root());
        let model = AsrConfig::new(&self.settings.model).is_ok_and(|config| {
            if !config.binary.is_file() {
                return false;
            }
            notetaker_runtime::process::output(
                Command::new(config.binary)
                    .env("NOTETAKER_MODELS_DIR", self.settings.models_path())
                    .args(["check-model", &self.settings.model]),
            )
            .is_ok_and(|out| out.status.success())
        });
        let mut items = vec![
            ReadinessItem {
                label: "Место для записи".into(),
                ready: space.is_ok(),
                detail: space
                    .err()
                    .map_or_else(|| "Требуется не менее 500 МБ.".into(), |e| e.to_string()),
            },
            ReadinessItem {
                label: "Модель распознавания".into(),
                ready: model,
                detail: self.settings.model.clone(),
            },
        ];
        let devices = self.list_audio_devices();
        for ((channel, label), permission) in [
            (Channel::Mic, "Микрофон"),
            (Channel::System, "Системный звук"),
        ]
        .into_iter()
        .zip(notetaker_capture::permissions())
        {
            let device = devices
                .as_ref()
                .ok()
                .and_then(|all| all.iter().find(|d| d.channel == channel && d.is_default));
            let blocked = matches!(permission, Permission::Denied | Permission::NotAsked);
            items.push(ReadinessItem {
                label: label.into(),
                ready: device.is_some() && !blocked,
                detail: if blocked {
                    "Нужно разрешение на запись.".into()
                } else {
                    device.map_or_else(|| "Устройство недоступно.".into(), |d| d.name.clone())
                },
            });
        }
        items
    }

    /// Adopt a freshly started pipeline. The caller chooses live or file sources.
    pub fn attach_recording(&mut self, session: RecordingSession) -> Result<()> {
        ensure!(self.recording.is_none(), "Запись уже идёт");
        ensure!(
            session.meeting().path().parent() == Some(self.library.root()),
            "Запись из другой библиотеки"
        );
        let meta = session.meeting().read_meta()?;
        let phase = if session.is_paused() {
            RecordingPhase::Paused
        } else {
            RecordingPhase::Recording
        };
        self.recording = Some(RecordingHandle {
            pause: session.pause_handle(),
            session,
            diarize: self.settings.diarize,
            clock: Instant::now(),
            elapsed: Duration::ZERO,
            state: RecordingStateDto {
                meeting_id: Some(meta.id),
                meeting_title: Some(meta.title),
                phase,
                ..Default::default()
            },
        });
        Ok(())
    }

    /// Drain pipeline events. Return the completed snapshot once, then idle.
    pub fn recording_status(&mut self) -> RecordingStateDto {
        let Some(active) = &mut self.recording else {
            return RecordingStateDto::default();
        };
        let finished = active.refresh();
        if !finished {
            return active.state.clone();
        }
        let active = self.recording.take().unwrap();
        let mut state = active.state;
        if let Err(error) = active.session.wait() {
            state.channel_warnings.push(error.to_string());
        } else {
            state.milestones.push(Milestone::Ready);
        }
        state.phase = RecordingPhase::Idle;
        state.eta_secs = None;
        state
    }

    fn live(&mut self) -> Result<&mut RecordingHandle> {
        self.recording_status();
        self.recording
            .as_mut()
            .filter(|r| r.state.phase != RecordingPhase::Finalizing)
            .context("Нет активной записи")
    }

    pub fn pause_recording(&mut self) -> Result<()> {
        let active = self.live()?;
        active.pause.pause();
        active.transition(RecordingPhase::Paused);
        Ok(())
    }

    pub fn resume_recording(&mut self) -> Result<()> {
        let active = self.live()?;
        active.pause.resume();
        active.transition(RecordingPhase::Recording);
        Ok(())
    }

    pub fn stop_recording(&mut self) -> Result<()> {
        let active = self.live()?;
        active.session.stop();
        active.transition(RecordingPhase::Finalizing);
        Ok(())
    }
}

pub(crate) struct RecordingHandle {
    session: RecordingSession,
    pause: PauseHandle,
    diarize: bool,
    clock: Instant,
    elapsed: Duration,
    state: RecordingStateDto,
}

impl RecordingHandle {
    pub(crate) fn id(&self) -> Uuid {
        self.state.meeting_id.expect("attached session")
    }

    pub(crate) fn status(&self) -> MeetingStatus {
        match self.state.phase {
            RecordingPhase::Finalizing => MeetingStatus::Processing,
            _ => MeetingStatus::Recording,
        }
    }

    fn transition(&mut self, phase: RecordingPhase) {
        let now = Instant::now();
        if self.state.phase == RecordingPhase::Recording {
            self.elapsed += now.duration_since(self.clock);
        }
        self.state.elapsed_ms = self.elapsed.as_millis() as u64;
        if phase != RecordingPhase::Recording {
            self.state.mic_level = 0.;
            self.state.system_level = 0.;
        }
        if self.state.phase == RecordingPhase::Recording || phase != self.state.phase {
            self.clock = now;
        }
        self.state.phase = phase;
    }

    fn refresh(&mut self) -> bool {
        loop {
            match self.session.events().try_recv() {
                Ok(PipelineEvent::Levels { mic, system }) => {
                    self.state.mic_level = mic;
                    self.state.system_level = system;
                }
                Ok(PipelineEvent::CaptureIssue(issue)) => {
                    let channel = if issue.channel == Channel::Mic {
                        "Микрофон"
                    } else {
                        "Системный звук"
                    };
                    self.state
                        .channel_warnings
                        .push(format!("{channel}: {}", issue.reason));
                }
                Ok(PipelineEvent::CaptureEvent(CaptureEvent::PermissionDenied { channel })) => {
                    let channel = if channel == Input::Mic {
                        "микрофона"
                    } else {
                        "системного звука"
                    };
                    self.state
                        .channel_warnings
                        .push(format!("Нет разрешения на запись {channel}."));
                }
                Ok(PipelineEvent::Warning(message) | PipelineEvent::Error(message)) => {
                    self.state.channel_warnings.push(message)
                }
                Ok(PipelineEvent::AutoStopped) => self.transition(RecordingPhase::Finalizing),
                Ok(PipelineEvent::FinalPassProgress { completed, total }) => {
                    self.transition(RecordingPhase::Finalizing);
                    if self.state.milestones.is_empty() {
                        self.state
                            .milestones
                            .extend([Milestone::AudioSaved, Milestone::Transcribing]);
                    }
                    self.state.eta_secs = (completed > 0 && completed < total).then(|| {
                        (self.clock.elapsed().as_secs_f64() * (total - completed) as f64
                            / completed as f64)
                            .ceil() as u64
                    });
                    if self.diarize
                        && completed == total
                        && self.state.milestones.last() == Some(&Milestone::Transcribing)
                    {
                        self.state.milestones.push(Milestone::Diarizing);
                    }
                }
                Ok(PipelineEvent::Finished { .. }) | Err(TryRecvError::Disconnected) => {
                    self.transition(RecordingPhase::Finalizing);
                    return true;
                }
                Err(TryRecvError::Empty) => {
                    self.transition(self.state.phase);
                    return false;
                }
                _ => {}
            }
        }
    }
}
