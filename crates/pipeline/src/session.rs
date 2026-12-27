mod pause;
pub use pause::{MicMuteHandle, PauseHandle};

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use chrono::{TimeDelta, Utc};
use notetaker_asr_proto::{AudioInput, CancellationHandle};
use notetaker_capture::{
    AudioFrame, AudioSource, CaptureEvent, CaptureMessage, Channel, SAMPLE_RATE, sample_position,
};
use notetaker_core::{Library, Meeting, MeetingMeta, Segment, Source, SpeakerId};
use uuid::Uuid;

use crate::{
    Asr, AsrConfig, ChunkConfig, WorkerAsr,
    audio::{Chunk, Track},
};

#[derive(Clone, Debug)]
pub struct RecordingConfig {
    pub folder: Option<String>,
    pub mode_override: Option<notetaker_core::Mode>,
    pub chunks: ChunkConfig,
    pub diarization: crate::DiarizationConfig,
    /// Total queued/in-flight audio seconds across both channels, not wall time.
    pub max_live_lag: Duration,
    /// None keeps audio forever; zero removes Opus only after a successful final.
    pub retention: Option<Duration>,
    /// Stop after this wall-clock interval without RMS above chunks.silence_level
    /// on either track. Missing packets count as silence. None disables it.
    pub auto_stop_after_silence: Option<Duration>,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            folder: None,
            mode_override: None,
            chunks: ChunkConfig::default(),
            diarization: crate::DiarizationConfig::default(),
            max_live_lag: Duration::from_secs(60),
            retention: Some(Duration::from_secs(7 * 86400)),
            auto_stop_after_silence: Some(Duration::from_secs(15 * 60)),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PipelineEvent {
    LiveSegments(Vec<Segment>),
    LiveSpeakers(notetaker_core::Transcript),
    Lag {
        seconds: f64,
    },
    LiveDisabled,
    /// Peak amplitude (0..1) of each channel since the previous report, about four times a second.
    Levels {
        mic: f32,
        system: f32,
    },
    /// Capture stopped for silence; final transcription and Finished follow.
    AutoStopped,
    CaptureEvent(CaptureEvent),
    CaptureIssue(notetaker_core::CaptureIssue),
    Error(String),
    Warning(String),
    FinalPassProgress {
        completed: usize,
        total: usize,
    },
    Finished {
        meeting: Meeting,
    },
}

#[derive(Clone, Default)]
pub struct StopHandle {
    stopped: Arc<AtomicBool>,
    // Exactly one of discard and finalization may claim a recording.
    completion_claimed: Arc<AtomicBool>,
    cancel: CancellationHandle,
    // Preloaded clients (e.g. the desktop app) can have their own token.
    active: Arc<Mutex<Option<CancellationHandle>>>,
    edits: crate::live_speakers::Edits,
}
impl StopHandle {
    /// Non-blocking; wait for Finished (or call RecordingSession::wait) to join.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub fn name_live(&self, edit: notetaker_core::SpeakerEdit) -> bool {
        let Some(_) = crate::live_speakers::edit_id(&edit) else {
            return false;
        };
        let mut edits = self.edits.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_stopped() {
            return false;
        }
        edits.push(edit);
        true
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel_workers();
    }

    fn cancel_workers(&self) {
        self.cancel.cancel();
        if let Some(active) = &*self.active.lock().unwrap_or_else(|e| e.into_inner()) {
            active.cancel();
        }
    }

    pub(crate) fn start_asr(&self, asr: &mut impl Asr) -> Result<()> {
        anyhow::ensure!(!self.cancel.is_cancelled(), "Распознавание отменено");
        asr.set_cancellation_handle(self.cancel.clone());
        asr.start()?;
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = asr.cancellation_handle();
        if self.cancel.is_cancelled() {
            self.cancel_workers();
            anyhow::bail!("Распознавание отменено");
        }
        Ok(())
    }
}

pub struct RecordingSession {
    pause: PauseHandle,
    meeting: Meeting,
    stop: StopHandle,
    events: Receiver<PipelineEvent>,
    handle: Option<JoinHandle<Result<()>>>,
}

impl RecordingSession {
    /// Import into the existing system/them channel, preserving the file mtime.
    pub fn import(
        library: Library,
        file: &Path,
        mode: notetaker_core::Mode,
        asr: AsrConfig,
        config: RecordingConfig,
    ) -> Result<Self> {
        Self::import_with_asr(library, file, mode, WorkerAsr::new(asr), config)
    }

    pub fn import_with_asr(
        library: Library,
        file: &Path,
        mode: notetaker_core::Mode,
        asr: impl Asr,
        config: RecordingConfig,
    ) -> Result<Self> {
        Self::import_source(
            library,
            file,
            mode,
            asr,
            config,
            StopHandle::default(),
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn import_source(
        library: Library,
        file: &Path,
        mode: notetaker_core::Mode,
        asr: impl Asr,
        config: RecordingConfig,
        stop: StopHandle,
        download: Option<tempfile::TempDir>,
        untrusted: bool,
    ) -> Result<Self> {
        anyhow::ensure!(!stop.is_stopped(), "Импорт отменён");
        let file = file.canonicalize().context("Не удалось открыть запись")?;
        let metadata = fs::metadata(&file)?;
        anyhow::ensure!(metadata.is_file(), "Ожидается файл записи");
        let mut meta = MeetingMeta::new(
            file.file_stem()
                .context("Нет имени файла")?
                .to_string_lossy(),
            metadata
                .modified()
                .context("Не удалось прочитать дату файла")?
                .into(),
        );
        meta.mode = mode;
        library.inherit_folder(&mut meta, config.folder.as_deref())?;
        if let Some(mode) = config.mode_override {
            meta.mode = mode;
        }
        let meeting = library.create_meeting(meta)?;
        let (events_tx, events) = mpsc::channel();
        stop.completion_claimed.store(true, Ordering::Release);
        let worker_stop = stop.clone();
        let worker_meeting = meeting.clone();
        let handle = thread::Builder::new()
            .name("import".into())
            .spawn(move || {
                let result = crate::import::run(
                    &worker_meeting,
                    &file,
                    untrusted || download.is_some(),
                    asr,
                    config,
                    worker_stop,
                    &events_tx,
                );
                drop(download);
                if result.is_err()
                    && !worker_meeting.system_audio_path().exists()
                    && !worker_meeting.mic_audio_path().exists()
                    && worker_meeting
                        .read_transcript()
                        .map_or(true, |t| t.segments.is_empty())
                {
                    let _ = fs::remove_dir_all(worker_meeting.path());
                    if let Err(error) = &result {
                        let _ = events_tx.send(PipelineEvent::Error(format!("{error:#}")));
                    }
                    return result;
                }
                finish(&worker_meeting, &events_tx, result)
            })?;
        Ok(Self {
            pause: PauseHandle::new(Instant::now()),
            meeting,
            stop,
            events,
            handle: Some(handle),
        })
    }

    /// Runs the final pass again from the saved audio of an existing meeting.
    pub fn retranscribe_with_asr(
        meeting: Meeting,
        asr: impl Asr,
        config: RecordingConfig,
    ) -> Result<Self> {
        let (events_tx, events) = mpsc::channel();
        let stop = StopHandle::default();
        stop.completion_claimed.store(true, Ordering::Release);
        let worker_stop = stop.clone();
        let worker_meeting = meeting.clone();
        let handle = thread::Builder::new()
            .name("retranscribe".into())
            .spawn(move || {
                let result =
                    crate::recover::run(&worker_meeting, asr, config, worker_stop, &events_tx);
                finish(&worker_meeting, &events_tx, result)
            })?;
        Ok(Self {
            pause: PauseHandle::new(Instant::now()),
            meeting,
            stop,
            events,
            handle: Some(handle),
        })
    }

    pub fn start(
        library: Library,
        meta: MeetingMeta,
        sources: [Box<dyn AudioSource + Send>; 2],
        asr: AsrConfig,
        config: RecordingConfig,
    ) -> Result<Self> {
        Self::start_with_asr(library, meta, sources, WorkerAsr::new(asr), config)
    }

    pub fn start_with_asr(
        library: Library,
        meta: MeetingMeta,
        sources: [Box<dyn AudioSource + Send>; 2],
        asr: impl Asr,
        config: RecordingConfig,
    ) -> Result<Self> {
        config.chunks.validate()?;
        notetaker_runtime::recording::check_space(library.root())?;
        if let Some(retention) = config.retention {
            TimeDelta::from_std(retention).context("retention too large")?;
            Utc::now()
                .checked_add_signed(TimeDelta::from_std(retention)?)
                .context("retention timestamp out of range")?;
        }
        let mut meta = meta;
        meta.ended_at = None;
        meta.audio_expires_at = None; // Retention starts only once recording stops.
        let meeting = library.create_meeting(meta)?;
        let (events_tx, events) = mpsc::channel();
        if let Err(error) = crate::work::sweep(&library) {
            let _ = events_tx.send(PipelineEvent::Warning(format!(
                "temporary audio cleanup: {error:#}"
            )));
        }
        if let Err(error) = library.sweep_audio(Utc::now()) {
            let _ = events_tx.send(PipelineEvent::Error(format!("audio retention: {error:#}")));
        }
        let stop = StopHandle::default();
        let worker_stop = stop.clone();
        let worker_meeting = meeting.clone();
        let origin = sources
            .iter()
            .find_map(|source| source.origin())
            .unwrap_or_else(Instant::now);
        let pause = PauseHandle::new(origin);
        let worker_pause = pause.clone();
        let handle = thread::Builder::new()
            .name("recording".into())
            .spawn(move || {
                let result = record(
                    &worker_meeting,
                    sources,
                    worker_pause,
                    asr,
                    config,
                    worker_stop,
                    &events_tx,
                );
                finish(&worker_meeting, &events_tx, result)
            })?;
        Ok(Self {
            pause,
            meeting,
            stop,
            events,
            handle: Some(handle),
        })
    }

    pub fn meeting(&self) -> &Meeting {
        &self.meeting
    }
    pub fn events(&self) -> &Receiver<PipelineEvent> {
        &self.events
    }
    pub fn mic_mute_handle(&self) -> MicMuteHandle {
        self.pause.mic.clone()
    }
    pub fn set_mic_muted(&self, muted: bool) {
        self.pause.mic.set_mic_muted(muted);
    }
    pub fn is_mic_muted(&self) -> bool {
        self.pause.mic.is_mic_muted()
    }
    pub fn discard(self) -> Result<()> {
        anyhow::ensure!(
            !self.stop.completion_claimed.swap(true, Ordering::AcqRel),
            "Запись уже завершается"
        );
        self.stop();
        self.wait().map(drop)
    }
    pub fn pause_handle(&self) -> PauseHandle {
        self.pause.clone()
    }
    pub fn pause(&self) {
        self.pause.pause();
    }
    pub fn resume(&self) {
        self.pause.resume();
    }
    pub fn is_paused(&self) -> bool {
        self.pause.is_paused()
    }
    pub fn stop_handle(&self) -> StopHandle {
        self.stop.clone()
    }
    pub fn stop(&self) {
        self.stop.stop();
    }

    pub fn wait(mut self) -> Result<Meeting> {
        self.handle
            .take()
            .expect("session handle")
            .join()
            .map_err(|_| anyhow!("recording thread panicked"))??;
        Ok(self.meeting.clone())
    }
}

impl Drop for RecordingSession {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.stop();
            let _ = handle.join();
        }
    }
}

struct Sources([Box<dyn AudioSource + Send>; 2]);
impl Sources {
    fn stop(&mut self, events: &Sender<PipelineEvent>) {
        for source in &mut self.0 {
            if let Err(error) = source.stop() {
                let _ = events.send(PipelineEvent::Error(format!("capture stop: {error:#}")));
            }
        }
    }
}
impl Drop for Sources {
    fn drop(&mut self) {
        for source in &mut self.0 {
            let _ = source.stop();
        }
    }
}

struct Queue {
    enabled: AtomicBool,
    pending: AtomicU64,
    max: Duration,
    events: Sender<PipelineEvent>,
}

impl Queue {
    fn disable(&self) {
        if self.enabled.swap(false, Ordering::AcqRel) {
            let _ = self.events.send(PipelineEvent::LiveDisabled);
        }
    }

    fn enqueue(&self, chunk: Chunk, jobs: &Sender<Job>) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let count = chunk.samples.len() as u64;
        let pending = self.pending.fetch_add(count, Ordering::AcqRel) + count;
        let seconds = pending as f64 / f64::from(SAMPLE_RATE);
        let _ = self.events.send(PipelineEvent::Lag { seconds });
        if seconds > self.max.as_secs_f64() || jobs.send(Job::Live(chunk)).is_err() {
            self.pending.fetch_sub(count, Ordering::AcqRel);
            self.disable();
        }
    }
}

enum Job {
    Live(Chunk),
    Final([PathBuf; 2]),
}

fn record(
    meeting: &Meeting,
    sources: [Box<dyn AudioSource + Send>; 2],
    pause: PauseHandle,
    asr: impl Asr,
    config: RecordingConfig,
    stop: StopHandle,
    events: &Sender<PipelineEvent>,
) -> Result<()> {
    let work = crate::work::AudioWork::create(meeting)?;
    let wavs = [work.path().join("mic.wav"), work.path().join("system.wav")];
    let mut tracks = [
        Track::create(
            &meeting.mic_audio_path(),
            &wavs[0],
            Channel::Mic,
            config.chunks.clone(),
        )?,
        Track::create(
            &meeting.system_audio_path(),
            &wavs[1],
            Channel::System,
            config.chunks.clone(),
        )?,
    ];
    let queue = Arc::new(Queue {
        enabled: AtomicBool::new(true),
        pending: AtomicU64::new(0),
        max: config.max_live_lag,
        events: events.clone(),
    });
    let (jobs_tx, jobs_rx) = mpsc::channel();
    let asr_queue = Arc::clone(&queue);
    let asr_meeting = meeting.clone();
    let diarization = config.diarization.clone();
    let live_stop = stop.clone();
    let asr_handle = thread::Builder::new()
        .name("session-asr".into())
        .spawn(move || {
            run_asr(
                asr,
                &asr_meeting,
                jobs_rx,
                &asr_queue,
                &diarization,
                live_stop,
            )
        })?;
    // Always join ASR, including disk/capture errors. Dropping jobs_tx cancels the
    // consumer rather than leaving a detached worker holding the model in RAM.
    let mut pending_metadata = None;
    let captured = (|| -> Result<()> {
        let _sleep = match notetaker_runtime::recording::SleepGuard::acquire() {
            Ok(guard) => Some(guard),
            Err(error) => {
                let _ = events.send(PipelineEvent::Warning(format!(
                    "Не удалось запретить сон на время записи: {error}"
                )));
                None
            }
        };
        let mut sources = Sources(sources);
        let (tx, rx) = mpsc::sync_channel(256);
        let mut stopped = [false; 2];
        let mut silence =
            SilenceTimer::new(config.auto_stop_after_silence, config.chunks.silence_level);
        for (i, source) in sources.0.iter_mut().enumerate() {
            if let Err(error) = source.start(tx.clone()) {
                stopped[i] = true;
                capture_issue(
                    meeting,
                    if i == 0 {
                        Channel::Mic
                    } else {
                        Channel::System
                    },
                    0,
                    format!("capture start: {error:#}"),
                    events,
                )?;
            }
        }
        drop(tx);
        let mut explicit_end = None;
        // A capture or disk error ends the recording, but the audio written so far is
        // still finalized and recognized. Skipping that left an unreadable opus file.
        let mut failure: Option<anyhow::Error> = None;
        let mut levels = [0f32; 2];
        let mut levels_at = Duration::ZERO;
        let mut space_check_at = Instant::now();
        let mut space_warned = false;
        loop {
            if stop.is_stopped() {
                queue.enabled.store(false, Ordering::Release);
                explicit_end = Some(sample_position(pause.elapsed()));
                sources.stop(events);
                for message in rx.try_iter().filter_map(|message| pause.adjust(message)) {
                    if let Err(error) = capture(
                        message,
                        meeting,
                        &mut tracks,
                        &queue,
                        &jobs_tx,
                        &mut stopped,
                    ) {
                        failure.get_or_insert(error);
                        break;
                    }
                }
                break;
            }
            if stopped.iter().all(|s| *s) {
                break;
            }
            if !space_warned && space_check_at.elapsed() >= Duration::from_secs(5) {
                space_check_at = Instant::now();
                if let Err(error) = notetaker_runtime::recording::check_space(meeting.path()) {
                    space_warned = true;
                    let _ = events.send(PipelineEvent::Warning(format!(
                        "Проверьте свободное место: {error}"
                    )));
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(message) => {
                    let Some(message) = pause.adjust(message) else {
                        continue;
                    };
                    if let CaptureMessage::Frame(frame) = &message {
                        silence.observe(pause.elapsed(), frame);
                        let level = &mut levels[channel_index(frame.channel)];
                        *level = frame
                            .samples
                            .iter()
                            .fold(*level, |peak, sample| peak.max(sample.abs()));
                    }
                    if let Err(error) = capture(
                        message,
                        meeting,
                        &mut tracks,
                        &queue,
                        &jobs_tx,
                        &mut stopped,
                    ) {
                        failure = Some(error);
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let elapsed = pause.elapsed();
            if elapsed.saturating_sub(levels_at) >= Duration::from_millis(250) {
                levels_at = elapsed;
                let [mic, system] = std::mem::take(&mut levels);
                let _ = events.send(PipelineEvent::Levels { mic, system });
            }
            if !pause.is_paused()
                && silence.expired(elapsed)
                && stop
                    .stopped
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                let _ = events.send(PipelineEvent::AutoStopped);
            }
        }
        queue.enabled.store(false, Ordering::Release);
        stop.cancel_workers();
        sources.stop(events);
        let ended = Utc::now();
        let end = tracks
            .iter()
            .map(Track::position)
            .max()
            .unwrap_or(0)
            .max(explicit_end.unwrap_or(0));
        for track in &mut tracks {
            if let Err(error) = track.pad_to(end, false, |_| unreachable!()) {
                failure.get_or_insert(error);
            }
        }
        for track in tracks {
            if let Err(error) = track.finish() {
                failure.get_or_insert(error);
            }
        }
        if stop.completion_claimed.swap(true, Ordering::AcqRel) {
            return failure.map_or(Ok(()), Err);
        }
        let expires = config
            .retention
            .map(|r| -> Result<_> {
                ended
                    .checked_add_signed(TimeDelta::from_std(r)?)
                    .context("retention timestamp out of range")
            })
            .transpose()?;
        if queue_final(
            meeting,
            ended,
            &jobs_tx,
            wavs,
            events,
            Duration::from_secs(30),
        )? || expires.is_some()
        {
            pending_metadata = Some((ended, expires));
        }
        failure.map_or(Ok(()), Err)
    })();
    stop.cancel_workers();
    drop(jobs_tx);
    let recognized = asr_handle
        .join()
        .map_err(|_| anyhow!("ASR thread panicked"))?;
    // The final job must run even when metadata was temporarily locked.
    drop(work);
    let success = captured.is_ok() && recognized.is_ok();
    if let Some((ended, expires)) = pending_metadata {
        let expires = if !success && config.retention == Some(Duration::ZERO) {
            None
        } else {
            expires
        };
        save_end_metadata(meeting, ended, expires, events, Duration::from_secs(30));
    }
    captured?;
    recognized?;
    if config.retention == Some(Duration::ZERO) {
        remove_expired(&meeting.mic_audio_path())?;
        remove_expired(&meeting.system_audio_path())?;
    }
    Ok(())
}

pub(crate) fn remove_expired(path: &Path) -> Result<()> {
    // Another meeting's retention sweep may have run since expiry was published.
    match fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn finish(meeting: &Meeting, events: &Sender<PipelineEvent>, result: Result<()>) -> Result<()> {
    let cleanup = meeting
        .update_transcript(crate::live_speakers::clear_identities)
        .map_err(Into::into);
    let result = result.and(cleanup);
    match &result {
        Ok(()) => {
            let _ = events.send(PipelineEvent::Finished {
                meeting: meeting.clone(),
            });
        }
        Err(error) => {
            let _ = events.send(PipelineEvent::Error(format!("{error:#}")));
        }
    }
    result
}

/// A single timer since sound on either channel is equivalent to requiring both
/// channels to be quiet. Wall time also covers WASAPI's no-packet silence.
struct SilenceTimer {
    timeout: Option<Duration>,
    level: f32,
    last_sound: Duration,
}
impl SilenceTimer {
    fn new(timeout: Option<Duration>, level: f32) -> Self {
        Self {
            timeout,
            level,
            last_sound: Duration::ZERO,
        }
    }

    fn observe(&mut self, now: Duration, frame: &AudioFrame) {
        if frame.samples.is_empty() {
            return;
        }
        let rms =
            (frame.samples.iter().map(|s| s * s).sum::<f32>() / frame.samples.len() as f32).sqrt();
        // Invalid input must not be mistaken for evidence of silence.
        if !rms.is_finite() || rms > self.level {
            self.last_sound = now;
        }
    }

    fn expired(&self, now: Duration) -> bool {
        self.timeout
            .is_some_and(|timeout| now.saturating_sub(self.last_sound) >= timeout)
    }
}

fn capture(
    message: CaptureMessage,
    meeting: &Meeting,
    tracks: &mut [Track; 2],
    queue: &Queue,
    jobs: &Sender<Job>,
    stopped: &mut [bool; 2],
) -> Result<()> {
    match message {
        CaptureMessage::Frame(frame) => {
            let index = channel_index(frame.channel);
            tracks[index].frame(frame, queue.enabled.load(Ordering::Acquire), |c| {
                queue.enqueue(c, jobs)
            })?;
        }
        CaptureMessage::Event(event) => {
            if let CaptureEvent::Recovery { channel, restored } = &event {
                let name = if *channel == Channel::Mic {
                    "Микрофон"
                } else {
                    "Системный звук"
                };
                let message = if *restored {
                    format!("{name}: запись восстановлена.")
                } else {
                    format!("{name}: устройство недоступно. Пробуем подключиться снова.")
                };
                if !*restored {
                    // Keep the gap in the meeting metadata, as an interruption always was.
                    capture_issue(
                        meeting,
                        *channel,
                        tracks[channel_index(*channel)].position() * 1000 / u64::from(SAMPLE_RATE),
                        "устройство отключилось, запись канала прерывалась".into(),
                        &queue.events,
                    )?;
                }
                let _ = queue.events.send(PipelineEvent::Warning(message));
            }
            if let CaptureEvent::Error { channel, message } = &event {
                capture_issue(
                    meeting,
                    *channel,
                    tracks[channel_index(*channel)].position() * 1000 / u64::from(SAMPLE_RATE),
                    message.clone(),
                    &queue.events,
                )?;
            }
            if let CaptureEvent::Stopped { channel } = &event {
                stopped[channel_index(*channel)] = true;
            }
            let _ = queue.events.send(PipelineEvent::CaptureEvent(event));
        }
    }
    Ok(())
}

fn save_end_metadata(
    meeting: &Meeting,
    ended: chrono::DateTime<Utc>,
    expires: Option<chrono::DateTime<Utc>>,
    events: &Sender<PipelineEvent>,
    timeout: Duration,
) -> bool {
    if let Err(error) = meeting.update_meta_with_timeout(timeout, |meta| {
        meta.ended_at = Some(ended);
        meta.audio_expires_at = expires;
    }) {
        notetaker_runtime::diagnostics::event("recording end metadata save failed");
        let _ = events.send(PipelineEvent::Warning(format!(
            "Не удалось сохранить время завершения записи: {error}. Чистовой проход не отменён."
        )));
        return false;
    }
    true
}

/// Return true when metadata needs one more attempt after the final job.
fn queue_final(
    meeting: &Meeting,
    ended: chrono::DateTime<Utc>,
    jobs: &Sender<Job>,
    wavs: [PathBuf; 2],
    events: &Sender<PipelineEvent>,
    timeout: Duration,
) -> Result<bool> {
    // Retention sweeps can run concurrently with the final job.
    let saved = save_end_metadata(meeting, ended, None, events, timeout);
    jobs.send(Job::Final(wavs)).context("ASR thread stopped")?;
    Ok(!saved)
}

fn capture_issue(
    meeting: &Meeting,
    channel: Channel,
    from_ms: u64,
    reason: String,
    events: &Sender<PipelineEvent>,
) -> Result<()> {
    let issue = notetaker_core::CaptureIssue {
        channel: match channel {
            Channel::Mic => notetaker_core::Channel::Mic,
            Channel::System => notetaker_core::Channel::System,
        },
        from_ms,
        reason,
    };
    if let Err(error) = meeting.update_meta(|meta| meta.capture_issues.push(issue.clone())) {
        if !matches!(&error, notetaker_core::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut)
        {
            return Err(error.into());
        }
        notetaker_runtime::diagnostics::event("capture issue metadata lock timed out");
        let _ = events.send(PipelineEvent::Warning(
            "Не удалось сохранить сведения о сбое захвата: файлы встречи заняты. Запись продолжается.".into()));
    }
    let _ = events.send(PipelineEvent::CaptureIssue(issue));
    Ok(())
}

fn channel_index(channel: Channel) -> usize {
    match channel {
        Channel::Mic => 0,
        Channel::System => 1,
    }
}

struct Recognizer<A> {
    asr: A,
    stop: StopHandle,
    ready: bool,
    restarted: bool,
    failed: Option<String>,
}
impl<A: Asr> Recognizer<A> {
    fn new(asr: A, stop: StopHandle) -> Self {
        Self {
            asr,
            stop,
            ready: false,
            restarted: false,
            failed: None,
        }
    }

    fn transcribe(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset: u64,
        queue: &Queue,
    ) -> Result<Vec<notetaker_asr_proto::Segment>> {
        if let Some(error) = &self.failed {
            return Err(anyhow!(error.clone()));
        }
        loop {
            let result = (|| {
                if !self.ready {
                    self.stop.start_asr(&mut self.asr)?;
                    if let Some(notice) = self.asr.take_notice() {
                        let _ = queue.events.send(PipelineEvent::Warning(notice));
                    }
                    self.ready = true;
                }
                if let AudioInput::WavPath(path) = &input {
                    let wav = hound::WavReader::open(path)?;
                    let duration = Duration::from_secs_f64(
                        f64::from(wav.duration()) / f64::from(wav.spec().sample_rate),
                    );
                    self.asr.set_timeout(
                        Duration::from_secs(300).saturating_add(duration.saturating_mul(4)),
                    );
                }
                self.asr.transcribe(input.clone(), channel, offset)
            })();
            match result {
                Ok(segments) => {
                    // One restart per failure, not per session: crashes an hour apart
                    // must not cost the final pass.
                    self.restarted = false;
                    return Ok(segments);
                }
                Err(error) if self.stop.cancel.is_cancelled() => return Err(error),
                Err(error) => {
                    let message = format!("ASR: {error:#}");
                    let _ = queue.events.send(PipelineEvent::Error(message.clone()));
                    if self.restarted {
                        self.failed = Some(message);
                        return Err(error);
                    }
                    self.restarted = true;
                    self.ready = false;
                }
            }
        }
    }
}

fn run_asr(
    asr: impl Asr,
    meeting: &Meeting,
    jobs: Receiver<Job>,
    queue: &Queue,
    diarization: &crate::DiarizationConfig,
    live_stop: StopHandle,
) -> Result<()> {
    let live_edits = live_stop.edits.clone();
    let mut speakers = if diarization.enabled {
        asr.live_embedding_config().and_then(|config| {
            crate::live_speakers::Worker::start(
                config,
                meeting.clone(),
                diarization.clone(),
                queue.events.clone(),
                live_stop.cancel.clone(),
                live_edits.clone(),
            )
            .ok()
        })
    } else {
        None
    };
    let mut asr = Recognizer::new(asr, live_stop);
    for job in jobs {
        match job {
            Job::Live(chunk) => {
                let count = chunk.samples.len() as u64;
                if queue.enabled.load(Ordering::Acquire) {
                    match asr.transcribe(
                        AudioInput::pcm(&chunk.samples),
                        chunk.channel,
                        chunk.start * 1000 / u64::from(SAMPLE_RATE),
                        queue,
                    ) {
                        Ok(segments) if queue.enabled.load(Ordering::Acquire) => {
                            let mut segments = convert(segments, chunk.channel, Source::Live);
                            // The final pass rewrites these segments, so a failed live
                            // write must not stop recognition for the rest of the meeting.
                            let saved = meeting.update_transcript(|transcript| {
                                transcript.segments.extend(segments.clone());
                                sort(&mut transcript.segments);
                                crate::echo::suppress_echo(&mut transcript.segments);
                                segments.retain(|segment| {
                                    transcript
                                        .segments
                                        .iter()
                                        .any(|retained| retained.id == segment.id)
                                });
                            });
                            match saved {
                                Ok(()) => {
                                    let _ = queue
                                        .events
                                        .send(PipelineEvent::LiveSegments(segments.clone()));
                                    if chunk.channel == Channel::System
                                        && let Some(speakers) = &speakers
                                    {
                                        let samples = Arc::new(chunk.samples);
                                        for segment in &segments {
                                            speakers.enqueue(
                                                segment,
                                                chunk.start * 1000 / u64::from(SAMPLE_RATE),
                                                samples.clone(),
                                            );
                                        }
                                    }
                                }
                                Err(error) => {
                                    let _ = queue.events.send(PipelineEvent::Warning(format!(
                                        "Не удалось сохранить текст во время записи: {error}"
                                    )));
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(_) => queue.disable(),
                    }
                }
                let pending = queue.pending.fetch_sub(count, Ordering::AcqRel) - count;
                let _ = queue.events.send(PipelineEvent::Lag {
                    seconds: pending as f64 / f64::from(SAMPLE_RATE),
                });
            }
            Job::Final(wavs) => {
                // Live failures and cancellation must not poison the authoritative pass.
                let mut asr = Recognizer::new(asr.asr, StopHandle::default());
                let live_clusters = speakers
                    .as_mut()
                    .map(crate::live_speakers::Worker::finish)
                    .unwrap_or_default();
                let mut live_names = meeting.read_transcript()?;
                crate::live_speakers::apply_pending(&mut live_names, &live_edits);
                let mut final_segments = Vec::new();
                let mut raw = Vec::new();
                let _ = queue.events.send(PipelineEvent::FinalPassProgress {
                    completed: 0,
                    total: 2,
                });
                for (i, (wav, channel)) in
                    wavs.iter().zip([Channel::Mic, Channel::System]).enumerate()
                {
                    final_segments.extend(crate::asr::convert_final(
                        &mut raw,
                        asr.transcribe(AudioInput::WavPath(wav.clone()), channel, 0, queue)?,
                        channel,
                    ));
                    let _ = queue.events.send(PipelineEvent::FinalPassProgress {
                        completed: i + 1,
                        total: 2,
                    });
                }
                // Reload immediately before replacement to respect UI edits made
                // during capture or while the full-file requests were running.
                meeting.update_transcript(|transcript| {
                    transcript.segments = replace_final(
                        std::mem::take(&mut transcript.segments),
                        final_segments.clone(),
                    );
                    crate::echo::suppress_echo(&mut transcript.segments);
                })?;
                let diarization = crate::diarization::final_pass(
                    meeting,
                    &mut asr.asr,
                    &wavs[1],
                    Some(&wavs[0]),
                    diarization,
                    &queue.events,
                    Some((&live_clusters, &live_names)),
                );
                asr.asr.finish_final_pass(
                    meeting,
                    raw,
                    diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
                )?;
                crate::prosody::final_pass(
                    meeting,
                    Some(&wavs[1]),
                    Some(&wavs[0]),
                    diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
                    &queue.events,
                );
                return Ok(());
            }
        }
    }
    Ok(())
}

pub(crate) fn convert(
    segments: Vec<notetaker_asr_proto::Segment>,
    channel: Channel,
    source: Source,
) -> Vec<Segment> {
    let (channel, speaker) = match channel {
        Channel::Mic => (notetaker_core::Channel::Mic, "me"),
        Channel::System => (notetaker_core::Channel::System, "them"),
    };
    let mut segments: Vec<_> = segments
        .into_iter()
        .map(|s| Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId(speaker.into()),
            channel,
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            text: s.text,
            source,
            edited: false,
            lang: s.lang,
        })
        .collect();
    sort(&mut segments);
    segments
}

pub(crate) fn sort(segments: &mut [Segment]) {
    segments.sort_by_key(|s| {
        (
            s.start_ms,
            s.end_ms,
            match s.channel {
                notetaker_core::Channel::Mic => 0,
                notetaker_core::Channel::System => 1,
            },
        )
    });
}

pub(crate) fn replace_final(existing: Vec<Segment>, final_segments: Vec<Segment>) -> Vec<Segment> {
    let mut edited: Vec<_> = existing.into_iter().filter(|s| s.edited).collect();
    let retained: Vec<_> = final_segments
        .into_iter()
        .filter(|s| {
            let mut ranges: Vec<_> = edited
                .iter()
                .filter(|e| {
                    e.channel == s.channel && s.start_ms < e.end_ms && e.start_ms < s.end_ms
                })
                .map(|e| (e.start_ms.max(s.start_ms), e.end_ms.min(s.end_ms)))
                .collect();
            ranges.sort_unstable();
            let mut covered = 0;
            let mut end = s.start_ms;
            for (start, next_end) in ranges {
                covered += next_end.saturating_sub(start.max(end));
                end = end.max(next_end);
            }
            // Boundaries move between live and final ASR. Keep final evidence
            // unless edits cover a strict majority; a small boundary overlap
            // must not discard an entire phrase. Count the union, not duplicates.
            covered <= s.end_ms.saturating_sub(s.start_ms) / 2
        })
        .collect();
    edited.extend(retained);
    sort(&mut edited);
    edited
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_and_failed_operations_clean_identities_before_publishing() {
        use crate::live_speakers::tests::{assert_no_live_identities, named_live_transcript};
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Синтетическая встреча", Utc::now()))
            .unwrap();
        for success in [false, true] {
            meeting.write_transcript(&named_live_transcript()).unwrap();
            let (events, received) = mpsc::channel();
            let result = if success {
                Ok(())
            } else {
                Err(anyhow!("Распознавание отменено"))
            };
            assert_eq!(finish(&meeting, &events, result).is_ok(), success);
            let event = received.try_recv().unwrap();
            assert!(matches!(event, PipelineEvent::Finished { .. }) == success);
            if !success {
                assert!(matches!(event, PipelineEvent::Error(_)));
            }
            assert_no_live_identities(&meeting.read_transcript().unwrap());
        }
    }
    #[test]
    fn recovery_failure_before_diarization_cleans_old_live_identities() {
        use crate::live_speakers::tests::{assert_no_live_identities, named_live_transcript};
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Синтетическая встреча", Utc::now()))
            .unwrap();
        meeting.write_transcript(&named_live_transcript()).unwrap();
        struct Unused;
        impl Asr for Unused {
            fn start(&mut self) -> Result<()> {
                unreachable!()
            }
            fn transcribe(
                &mut self,
                _: AudioInput,
                _: Channel,
                _: u64,
            ) -> Result<Vec<notetaker_asr_proto::Segment>> {
                unreachable!()
            }
        }
        let session = RecordingSession::retranscribe_with_asr(
            meeting.clone(),
            Unused,
            RecordingConfig::default(),
        )
        .unwrap();
        assert!(session.wait().is_err());
        assert_no_live_identities(&meeting.read_transcript().unwrap());
    }

    #[test]
    fn silence_timer_resets_for_either_channel_and_can_be_disabled() {
        let at = Duration::from_secs;
        let mut timer = SilenceTimer::new(Some(at(10)), 0.01);
        assert!(!timer.expired(at(9)));
        for (channel, now) in [(Channel::Mic, 9), (Channel::System, 18)] {
            timer.observe(
                at(now),
                &AudioFrame {
                    channel,
                    samples: vec![0.1; 320],
                    captured_at: at(now),
                },
            );
            assert!(!timer.expired(at(now + 9)));
        }
        timer.observe(
            at(27),
            &AudioFrame {
                channel: Channel::Mic,
                samples: vec![0.001; 320],
                captured_at: at(27),
            },
        );
        assert!(timer.expired(at(28)));
        assert!(!SilenceTimer::new(None, 0.01).expired(at(10000)));
    }

    #[test]
    fn final_replacement_preserves_other_channels_and_minor_overlaps() {
        let segment = |start, end, source, edited| {
            let mut s = convert(
                vec![notetaker_asr_proto::Segment {
                    start_ms: start,
                    end_ms: end,
                    text: "text".into(),
                    lang: None,
                    ..Default::default()
                }],
                Channel::Mic,
                source,
            )
            .remove(0);
            s.edited = edited;
            s
        };
        let edit = segment(100, 200, Source::Live, true);
        let final_edit = segment(500, 600, Source::Final, true);
        let mut other_channel = segment(150, 170, Source::Final, false);
        other_channel.channel = notetaker_core::Channel::System;
        let result = replace_final(
            vec![
                segment(0, 100, Source::Live, false),
                edit.clone(),
                final_edit.clone(),
            ],
            vec![
                segment(0, 100, Source::Final, false),
                segment(90, 110, Source::Final, false),
                other_channel.clone(),
                segment(110, 190, Source::Final, false),
                segment(200, 300, Source::Final, false),
                segment(490, 510, Source::Final, false),
            ],
        );
        assert_eq!(result.len(), 7);
        assert!(result.contains(&edit));
        assert!(result.contains(&final_edit));
        assert!(result.contains(&other_channel));
        assert!(result.iter().any(|s| s.start_ms == 90)); // Exactly half survives.
        assert!(result.iter().any(|s| s.start_ms == 490));
        assert!(!result.iter().any(|s| s.start_ms == 110)); // Majority edited.
        assert!(result.iter().any(|s| s.start_ms == 200)); // Touching endpoints survive.
    }
    #[test]
    fn final_overlap_counts_union_and_only_strict_majority() {
        let base = convert(
            vec![notetaker_asr_proto::Segment {
                start_ms: 0,
                end_ms: 100,
                text: "final".into(),
                lang: None,
                ..Default::default()
            }],
            Channel::Mic,
            Source::Final,
        )
        .remove(0);
        let edit = |start, end| Segment {
            id: Uuid::now_v7(),
            start_ms: start,
            end_ms: end,
            edited: true,
            ..base.clone()
        };
        for (edits, retained) in [
            (vec![edit(0, 30), edit(20, 40)], true), // Overlap is not counted twice.
            (vec![edit(0, 25), edit(75, 100)], true),
            (vec![edit(0, 26), edit(75, 100)], false),
        ] {
            assert_eq!(
                replace_final(edits, vec![base.clone()]).contains(&base),
                retained
            );
        }
    }
}

#[cfg(test)]
mod metadata_contention_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Meeting, fs::File) {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Locked", Utc::now()))
            .unwrap();
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(meeting.path().join(".notetaker.lock"))
            .unwrap();
        holder.try_lock().unwrap();
        (dir, meeting, holder)
    }

    #[test]
    fn metadata_timeout_still_queues_final_and_retries_afterward() {
        let (_dir, meeting, holder) = fixture();
        let (jobs, rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let ended = Utc::now();
        let wavs = [PathBuf::from("mic.wav"), PathBuf::from("system.wav")];
        let pending = queue_final(
            &meeting,
            ended,
            &jobs,
            wavs.clone(),
            &events,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(pending);
        assert!(matches!(rx.try_recv().unwrap(), Job::Final(paths) if paths == wavs));
        assert!(
            matches!(event_rx.try_recv().unwrap(), PipelineEvent::Warning(message)
            if message.contains("Чистовой проход не отменён"))
        );
        assert!(meeting.read_meta().unwrap().ended_at.is_none());
        // Simulate completion of the final job, then retry the pending update.
        drop(holder);
        assert!(save_end_metadata(
            &meeting,
            ended,
            None,
            &events,
            Duration::from_secs(1)
        ));
        assert_eq!(meeting.read_meta().unwrap().ended_at, Some(ended));
    }

    #[test]
    fn capture_issue_timeout_warns_and_keeps_recording() {
        let (_dir, meeting, _holder) = fixture();
        let (events, rx) = mpsc::channel();
        capture_issue(&meeting, Channel::Mic, 42, "device lost".into(), &events).unwrap();
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PipelineEvent::Warning(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PipelineEvent::CaptureIssue(issue) if issue.from_ms == 42))
        );
    }
}
