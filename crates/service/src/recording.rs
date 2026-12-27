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
        state.mic_muted = false;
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

    pub fn set_mic_muted(&mut self, muted: bool) -> Result<bool> {
        let active = self.live()?;
        active.session.set_mic_muted(muted);
        active.state.mic_muted = active.session.is_mic_muted();
        Ok(active.state.mic_muted)
    }

    pub fn discard_recording(&mut self) -> Result<Option<TrashReceipt>> {
        if self.recording.is_none() {
            return Ok(None);
        }
        let id = self.live()?.id();
        self.recording
            .take()
            .expect("live recording")
            .session
            .discard()?;
        self.trash_meeting(id).map(Some)
    }

    /// Synchronous so the exclusive service borrow covers the entire recovery.
    pub fn recover_meeting_audio(&mut self, id: Uuid) -> Result<()> {
        ensure!(self.recording.is_none(), "Запись уже идёт");
        let mut config = AsrConfig::new(&self.settings.model)?;
        config.provider = self.settings.asr_acceleration;
        config.num_threads = self.settings.asr_threads;
        config.vocabulary = notetaker_core::Vocabulary::load(self.library.root())?;
        self.recover_with_asr(id, notetaker_pipeline::WorkerAsr::new(config))
    }

    fn recover_with_asr(&mut self, id: Uuid, asr: impl notetaker_pipeline::Asr) -> Result<()> {
        ensure!(self.recording.is_none(), "Запись уже идёт");
        let mut matches = self
            .library
            .list_meetings_with_meta()?
            .into_iter()
            .filter(|(_, meta)| meta.id == id);
        let (meeting, meta) = matches.next().context("Встреча не найдена")?;
        ensure!(
            matches.next().is_none(),
            "В библиотеке несколько встреч с одним идентификатором"
        );
        meeting.validate_source_paths()?;
        let folder = meta
            .folder
            .as_ref()
            .and_then(|name| self.library.load_folders().ok()?.value.get(name).cloned());
        let config = notetaker_pipeline::RecordingConfig {
            diarization: notetaker_pipeline::DiarizationConfig {
                enabled: self.settings.diarize,
                speakers: folder
                    .and_then(|f| f.speaker_hint)
                    .or(self.settings.speakers),
                voice_library: self.settings.voice_library,
                automatic_voice_names: self.settings.automatic_voice_names,
            },
            retention: self
                .settings
                .retention_days
                .map(|days| Duration::from_secs(u64::from(days) * 86400)),
            ..Default::default()
        };
        RecordingSession::retranscribe_with_asr(meeting, asr, config)?.wait()?;
        self.library.reindex_incremental()?;
        Ok(())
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
        self.state.mic_muted = self.session.is_mic_muted();
        loop {
            match self.session.events().try_recv() {
                Ok(PipelineEvent::Levels { mic, system }) => {
                    self.state.mic_level = if self.state.mic_muted { 0. } else { mic };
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

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_asr_proto::{AudioInput, Segment};
    use notetaker_capture::{AudioSource, CaptureMessage, TrackWriter};
    use notetaker_pipeline::{Asr, RecordingConfig};

    struct Fake;
    impl Asr for Fake {
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn transcribe(&mut self, _: AudioInput, _: Input, _: u64) -> Result<Vec<Segment>> {
            Ok(vec![Segment {
                start_ms: 0,
                end_ms: 100,
                text: "restored".into(),
                lang: None,
                ..Default::default()
            }])
        }
    }

    #[test]
    fn recovery_keeps_the_original_meeting_and_user_content() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = crate::Library::open(root.path())?;
        let mut service = NotetakerService::new(library.clone(), Default::default());
        let mut meta = MeetingMeta::new("Исходная встреча", Utc::now());
        meta.ended_at = Some(meta.started_at + chrono::TimeDelta::seconds(1));
        let meeting = library.create_meeting(meta.clone())?;
        meeting.write_notes("Мои заметки")?;
        let attachment = meeting.path().join("attachments/test.txt");
        std::fs::create_dir_all(attachment.parent().unwrap())?;
        std::fs::write(&attachment, "file")?;
        let mut track = TrackWriter::create(meeting.system_audio_path())?;
        track.write_samples(&[0.25; 16000])?;
        track.finish()?;
        meeting.update_transcript(|t| {
            t.segments.push(notetaker_core::Segment {
                id: Uuid::now_v7(),
                channel: Channel::System,
                start_ms: 120,
                end_ms: 250,
                speaker: notetaker_core::SpeakerId("user".into()),
                text: "edited".into(),
                edited: true,
                source: notetaker_core::Source::Final,
                lang: None,
            })
        })?;
        service.recover_with_asr(meta.id, Fake)?;
        assert_eq!(library.list_meetings_with_meta()?.len(), 1);
        assert_eq!(meeting.read_meta()?.id, meta.id);
        assert_eq!(meeting.read_meta()?.title, meta.title);
        assert_eq!(meeting.read_notes()?, "Мои заметки");
        assert_eq!(std::fs::read_to_string(attachment)?, "file");
        let t = meeting.read_transcript()?;
        assert_eq!(
            t.segments
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            ["restored", "edited"]
        );
        Ok(())
    }

    #[derive(Default)]
    struct Quiet(Option<std::sync::mpsc::SyncSender<CaptureMessage>>);
    impl AudioSource for Quiet {
        fn start(&mut self, sender: std::sync::mpsc::SyncSender<CaptureMessage>) -> Result<()> {
            self.0 = Some(sender);
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            self.0 = None;
            Ok(())
        }
    }

    #[test]
    fn discard_moves_a_paused_recording_to_trash() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = crate::Library::open(root.path())?;
        let mut service = NotetakerService::new(library.clone(), Default::default());
        let meta = MeetingMeta::new("Draft", Utc::now());
        let id = meta.id;
        let session = RecordingSession::start_with_asr(
            library,
            meta,
            [Box::<Quiet>::default(), Box::<Quiet>::default()],
            Fake,
            RecordingConfig::default(),
        )?;
        let path = session.meeting().path().to_owned();
        service.attach_recording(session)?;
        assert!(service.set_mic_muted(true)?);
        assert!(service.recording_status().mic_muted);
        service.pause_recording()?;
        assert!(service.recover_meeting_audio(id).is_err());
        let receipt = service.discard_recording()?.unwrap();
        assert_eq!(receipt.meeting_id, id);
        assert!(receipt.trash_path.is_dir());
        assert!(!path.exists());
        assert!(!service.recording_status().mic_muted);
        assert!(service.discard_recording()?.is_none());
        Ok(())
    }
}
