//! Short in-memory sound check. Only measurements leave the capture worker.
use std::{
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use notetaker_capture::{
    AudioSource, CaptureEvent, CaptureMessage, Channel, LevelMeter, LiveOptions, SILENCE_DBFS,
    live_sources,
};
use serde_json::{Value, json};
use tauri::{State, ipc};

use super::{RecordingPhase, Reply, Shared};

const TICK: Duration = Duration::from_millis(100);

fn duration(seconds: Option<i64>) -> Duration {
    Duration::from_secs(seconds.unwrap_or(5).clamp(1, 15) as u64)
}

#[derive(Clone, Default)]
pub(crate) struct AudioCheck(Arc<Mutex<Option<Run>>>);

struct Run {
    channel_id: u32,
    cancelled: bool,
}

impl AudioCheck {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Run>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn busy(&self) -> bool {
        self.lock().is_some()
    }

    // Called while holding Backend's admission lock, like recording and dictation.
    fn reserve(
        &self,
        id: u32,
        meeting: RecordingPhase,
        importing: bool,
        dictating: bool,
    ) -> Reply<Reservation> {
        let mut slot = self.lock();
        if slot.is_some() {
            return Err("Проверка звука уже идёт".into());
        }
        if meeting != RecordingPhase::Idle || importing || dictating {
            return Err("Сначала завершите запись, импорт или диктовку".into());
        }
        *slot = Some(Run {
            channel_id: id,
            cancelled: false,
        });
        Ok(Reservation(self.clone()))
    }

    fn cancel(&self, id: Option<u32>) {
        if let Some(run) = self.lock().as_mut()
            && id.is_none_or(|id| id == run.channel_id)
        {
            run.cancelled = true;
        }
    }
}

struct Reservation(AudioCheck);

impl Drop for Reservation {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

struct Sources<S: AudioSource>([S; 2]);

impl<S: AudioSource> Drop for Sources<S> {
    fn drop(&mut self) {
        for source in &mut self.0 {
            let _ = source.stop();
        }
    }
}

#[derive(Default)]
struct Meter {
    window: LevelMeter,
    heard: bool,
    clipped: bool,
    failed: bool,
}

impl Meter {
    fn read(&mut self) -> (f64, f64) {
        let levels = std::mem::take(&mut self.window).levels();
        let peak = if levels.peak_dbfs <= SILENCE_DBFS {
            0.0
        } else {
            10.0_f64.powf(levels.peak_dbfs / 20.0).min(1.0)
        };
        // Keep evidence across windows so a pause cannot erase speech or clipping.
        self.heard |= !levels.is_silent(-50.0);
        self.clipped |= peak >= 0.99;
        (levels.rms.min(1.0), peak)
    }

    fn silent(&self) -> bool {
        self.failed || !self.heard
    }

    fn verdict(&self) -> &'static str {
        if self.silent() {
            "Микрофон не слышен — проверьте доступ или устройство"
        } else if self.clipped {
            "Сигнал микрофона перегружен (клиппинг)"
        } else {
            "Микрофон работает чисто"
        }
    }
}

#[derive(Default)]
struct Meters {
    mic: Meter,
    system: Meter,
}

impl Meters {
    fn get(&mut self, channel: Channel) -> &mut Meter {
        match channel {
            Channel::Mic => &mut self.mic,
            Channel::System => &mut self.system,
        }
    }

    fn sample(&mut self, elapsed: Duration, limit: Duration, cancelled: bool) -> Value {
        let (mic_level, mic_peak) = self.mic.read();
        let (system_level, system_peak) = self.system.read();
        let running = elapsed < limit && !cancelled;
        let summary = if cancelled {
            "Проверка остановлена"
        } else if running {
            ""
        } else {
            self.mic.verdict()
        };
        json!({
            "elapsed_ms": elapsed.min(limit).as_millis(), "duration_ms": limit.as_millis(),
            "mic_level": mic_level, "system_level": system_level,
            "mic_peak": mic_peak, "system_peak": system_peak,
            "mic_clipping": self.mic.clipped, "mic_silent": self.mic.silent(),
            "system_silent": self.system.silent(), "running": running, "summary": summary,
        })
    }
}

fn measure<S: AudioSource>(
    reservation: Reservation,
    sources: [S; 2],
    limit: Duration,
    samples: &ipc::Channel<Value>,
) -> Result<Value> {
    let cancelled = || {
        reservation
            .0
            .lock()
            .as_ref()
            .is_none_or(|run| run.cancelled)
    };
    let mut meters = Meters::default();
    let mut sources = Sources(sources);
    let (tx, rx) = mpsc::sync_channel(128);
    for source in &mut sources.0 {
        if cancelled() {
            return Ok(meters.sample(Duration::ZERO, limit, true));
        }
        source
            .start(tx.clone())
            .context("Не удалось открыть аудиоустройство. Проверьте доступ к звуку")?;
    }
    drop(tx);
    let start = Instant::now();
    let mut next = TICK;
    loop {
        let elapsed = start.elapsed();
        let stopped = cancelled();
        if stopped || elapsed >= limit {
            return Ok(meters.sample(elapsed, limit, stopped));
        }
        if elapsed >= next {
            samples.send(meters.sample(elapsed, limit, false))?;
            next = (elapsed + TICK).min(limit);
            continue;
        }
        match rx.recv_timeout(next - elapsed) {
            Ok(CaptureMessage::Frame(frame)) => {
                meters.get(frame.channel).window.push(&frame.samples);
            }
            Ok(CaptureMessage::Event(
                CaptureEvent::PermissionDenied { channel } | CaptureEvent::Error { channel, .. },
            )) => {
                meters.get(channel).failed = true;
            }
            Ok(CaptureMessage::Event(CaptureEvent::Recovery { channel, restored })) => {
                meters.get(channel).failed = !restored;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                ensure!(
                    cancelled(),
                    "Не удалось получить звук. Проверьте разрешения и устройства"
                );
            }
            _ => {}
        }
    }
}

#[tauri::command]
pub(crate) async fn start_audio_check(
    state: State<'_, Shared>,
    check: State<'_, AudioCheck>,
    duration_secs: Option<i64>,
    samples: ipc::Channel<Value>,
) -> Reply<()> {
    let (reservation, microphone_id) = {
        let mut backend = state.lock().map_err(|_| "Сервис недоступен")?;
        let reservation = check.reserve(
            samples.id(),
            backend.poll_meeting().phase,
            backend.import.is_some(),
            backend.dictation.busy(),
        )?;
        let microphone_id = backend
            .settings
            .last_recording
            .as_ref()
            .map(|s| s.microphone_id.clone())
            .filter(|id| !id.is_empty());
        (reservation, microphone_id)
    };
    let limit = duration(duration_secs);
    tauri::async_runtime::spawn(async move {
        let stream = samples.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let sources = live_sources(LiveOptions {
                microphone_id,
                ..Default::default()
            })?;
            measure(reservation, sources, limit, &stream)
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Сбой проверки звука. Попробуйте ещё раз.")));
        // The sources and reservation have been dropped before the UI can retry.
        let final_sample = result.unwrap_or_else(|error| {
            let mut sample = Meters::default().sample(Duration::ZERO, limit, true);
            sample["summary"] = json!(error.to_string());
            sample["error"] = json!(true);
            sample
        });
        let _ = samples.send(final_sample);
    });
    Ok(())
}

#[tauri::command]
pub(crate) fn stop_audio_check(check: State<'_, AudioCheck>, channel_id: Option<u32>) {
    check.cancel(channel_id);
}

#[tauri::command]
pub(crate) fn audio_check_status(check: State<'_, AudioCheck>) -> Value {
    let running = check.busy();
    json!({"running": running, "phase": if running { "running" } else { "idle" }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn duration_is_bounded() {
        for (input, seconds) in [(None, 5), (Some(-1), 1), (Some(7), 7), (Some(40), 15)] {
            assert_eq!(duration(input), Duration::from_secs(seconds));
        }
    }

    #[test]
    fn rms_peak_and_verdict_are_independent_per_channel() {
        let mut meters = Meters::default();
        meters.get(Channel::Mic).window.push(&[0., -0.5, 0., 0.]);
        meters.get(Channel::System).window.push(&[1.5, -1.5]);
        let live = meters.sample(TICK, duration(None), false);
        assert_eq!(live["mic_level"], 0.25);
        assert!((live["mic_peak"].as_f64().unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(live["system_level"], 1.0);
        assert_eq!(live["system_peak"], 1.0);
        assert_eq!(live["mic_clipping"], false);
        assert_eq!(live["system_silent"], false);
        assert_eq!(live["running"], true);
        let end = meters.sample(duration(None), duration(None), false);
        assert_eq!(end["mic_level"], 0.);
        assert_eq!(end["mic_silent"], false);
        assert_eq!(end["running"], false);
        assert_eq!(end["summary"], "Микрофон работает чисто");
    }

    #[test]
    fn silence_invalid_samples_clipping_and_cancellation() {
        let mut meters = Meters::default();
        meters.mic.window.push(&[f32::NAN, f32::INFINITY, 0.001]);
        let quiet = meters.sample(TICK, TICK, false);
        assert_eq!(quiet["mic_silent"], true);
        assert_eq!(quiet["system_silent"], true);
        assert_eq!(
            quiet["summary"],
            "Микрофон не слышен — проверьте доступ или устройство"
        );
        meters.mic.window.push(&[-1.0]);
        assert_eq!(
            meters.sample(TICK, duration(None), false)["mic_clipping"],
            true
        );
        assert_eq!(
            meters.sample(TICK, TICK, false)["summary"],
            "Сигнал микрофона перегружен (клиппинг)"
        );
        let stopped = meters.sample(TICK, duration(None), true);
        assert_eq!(stopped["running"], false);
        assert_eq!(stopped["summary"], "Проверка остановлена");
    }

    #[test]
    fn excludes_meetings_import_dictation_and_concurrent_checks() {
        use RecordingPhase::*;
        let check = AudioCheck::default();
        for phase in [Starting, Recording, Paused, Finalizing] {
            assert!(check.reserve(1, phase, false, false).is_err());
        }
        assert!(check.reserve(1, Idle, true, false).is_err());
        assert!(check.reserve(1, Idle, false, true).is_err());
        let guard = check.reserve(1, Idle, false, false).unwrap();
        check.cancel(Some(2));
        assert!(!check.lock().as_ref().unwrap().cancelled);
        check.cancel(Some(1));
        assert!(check.lock().as_ref().unwrap().cancelled);
        assert!(check.reserve(2, Idle, false, false).is_err());
        drop(guard);
        assert!(!check.busy());
    }

    struct TestSource<'a> {
        channel: Channel,
        check: &'a AudioCheck,
        stopped: &'a AtomicUsize,
        sender: Option<mpsc::SyncSender<CaptureMessage>>,
    }

    impl AudioSource for TestSource<'_> {
        fn start(&mut self, tx: mpsc::SyncSender<CaptureMessage>) -> Result<()> {
            tx.send(CaptureMessage::Frame(notetaker_capture::AudioFrame {
                channel: self.channel,
                samples: vec![
                    if self.channel == Channel::Mic {
                        0.5
                    } else {
                        0.25
                    };
                    320
                ],
                captured_at: Duration::ZERO,
            }))?;
            self.sender = Some(tx);
            Ok(())
        }

        fn stop(&mut self) -> Result<()> {
            if self.check.busy() && self.sender.take().is_some() {
                self.stopped.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
    }

    fn run_test_sources(
        check: &AudioCheck,
        stopped: &AtomicUsize,
        stream: ipc::Channel<Value>,
    ) -> Result<Value> {
        let guard = check
            .reserve(1, RecordingPhase::Idle, false, false)
            .unwrap();
        let sources = [Channel::Mic, Channel::System].map(|channel| TestSource {
            channel,
            check,
            stopped,
            sender: None,
        });
        measure(guard, sources, duration(None), &stream)
    }

    #[test]
    fn streams_both_sources_and_cancels_on_first_tick() {
        let check = AudioCheck::default();
        let stopped = AtomicUsize::new(0);
        let control = check.clone();
        let stream = ipc::Channel::new(move |body| {
            let sample = body.deserialize::<Value>().unwrap();
            assert_eq!(sample["mic_level"], 0.5);
            assert_eq!(sample["system_level"], 0.25);
            assert_eq!(sample["running"], true);
            control.cancel(None);
            Ok(())
        });
        let end = run_test_sources(&check, &stopped, stream).unwrap();
        assert_eq!(end["summary"], "Проверка остановлена");
        assert_eq!(stopped.load(Ordering::Relaxed), 2);
        assert!(!check.busy());
    }

    #[test]
    fn panic_stops_both_sources_before_releasing_admission() {
        let check = AudioCheck::default();
        let stopped = AtomicUsize::new(0);
        let result = std::panic::catch_unwind(|| {
            let stream = ipc::Channel::new(|_| panic!("channel failed"));
            run_test_sources(&check, &stopped, stream)
        });
        assert!(result.is_err());
        assert_eq!(stopped.load(Ordering::Relaxed), 2);
        assert!(!check.busy());
        assert!(check.reserve(2, RecordingPhase::Idle, false, false).is_ok());
    }
}
