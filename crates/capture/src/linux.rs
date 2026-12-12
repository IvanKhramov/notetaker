//! PulseAudio (including pipewire-pulse) and native PipeWire command-line recorders.
use std::{
    io::{self, Read},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::Instant,
};

use anyhow::{Context, Result, ensure};

use crate::{
    AudioFrame, AudioSource, CaptureMessage, Channel, DeviceInfo, FRAME_SAMPLES, Inventory,
    LiveOptions, SAMPLE_RATE, SourceTask, sample_offset, source::send,
};

fn pactl(args: &[&str]) -> Result<String> {
    let output = Command::new("pactl")
        .args(args)
        .output()
        .context("Не удалось запустить pactl. Установите pulseaudio-utils")?;
    ensure!(
        output.status.success(),
        "Ошибка pactl {}. Проверьте подключение к PulseAudio или pipewire-pulse",
        args.join(" ")
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn parse_sources(list: &str, source: &str, sink: &str) -> Vec<DeviceInfo> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            fields.next()?.parse::<u32>().ok()?;
            let id = fields.next()?;
            let (channel, is_default) = match id.strip_suffix(".monitor") {
                Some(output) => (Channel::System, output == sink),
                None => (Channel::Mic, id == source),
            };
            Some(DeviceInfo {
                id: id.into(),
                name: id.into(),
                channel,
                is_default,
            })
        })
        .collect()
}

pub fn inventory() -> Result<Inventory> {
    let list = pactl(&["list", "short", "sources"])?;
    let mut warnings = Vec::new();
    let mut default = |arg| {
        pactl(&[arg]).unwrap_or_else(|error| {
            warnings.push(error.to_string());
            String::new()
        })
    };
    let devices = parse_sources(
        &list,
        &default("get-default-source"),
        &default("get-default-sink"),
    );
    Ok(Inventory {
        devices,
        warnings,
        ..Inventory::default()
    })
}

pub fn live_sources(options: LiveOptions) -> Result<[LinuxSource; 2]> {
    ensure!(
        options.process_id.is_none(),
        "Запись отдельного приложения в Linux недоступна"
    );
    let sink = pactl(&["get-default-sink"]).ok().filter(|s| !s.is_empty());
    Ok([
        LinuxSource::new(Channel::Mic, options.origin, options.microphone_id),
        LinuxSource::new(Channel::System, options.origin, sink),
    ])
}

pub struct LinuxSource {
    channel: Channel,
    origin: Instant,
    // PulseAudio source for the mic, sink (without .monitor) for system audio.
    device: Option<String>,
    task: SourceTask,
    child: Option<Child>,
    stopping: Arc<AtomicBool>,
}

impl LinuxSource {
    fn new(channel: Channel, origin: Instant, device: Option<String>) -> Self {
        Self {
            channel,
            origin,
            device,
            task: SourceTask::default(),
            child: None,
            stopping: Arc::default(),
        }
    }

    fn parec(&self) -> Command {
        let device = match (self.channel, &self.device) {
            (Channel::Mic, Some(id)) => id.clone(),
            (Channel::Mic, None) => "@DEFAULT_SOURCE@".into(),
            (Channel::System, Some(sink)) => format!("{sink}.monitor"),
            (Channel::System, None) => "@DEFAULT_MONITOR@".into(),
        };
        let mut cmd = Command::new("parec");
        cmd.args([
            "--raw",
            "--format=float32le",
            "--channels=1",
            "--latency-msec=20",
        ])
        .arg(format!("--rate={SAMPLE_RATE}"))
        .arg(format!("--device={device}"));
        cmd
    }

    fn pw_record(&self, raw_flag: bool) -> Command {
        let mut cmd = Command::new("pw-record");
        if raw_flag {
            cmd.arg("--raw");
        }
        if self.channel == Channel::System {
            cmd.arg(r#"--properties={"stream.capture.sink":true}"#);
        }
        if let Some(device) = &self.device {
            cmd.arg(format!("--target={device}"));
        }
        cmd.arg("--format=f32")
            .arg(format!("--rate={SAMPLE_RATE}"))
            .args(["--channels=1", "-"]);
        cmd
    }

    fn start_command(
        &mut self,
        mut command: Command,
        sender: SyncSender<CaptureMessage>,
    ) -> Result<()> {
        ensure!(self.child.is_none(), "Захват звука уже запущен");
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        self.child = Some(child);
        self.stopping.store(false, Ordering::Relaxed);
        let stopping = Arc::clone(&self.stopping);
        let (channel, origin) = (self.channel, self.origin);
        let result = self.task.start(channel, sender, move |stop, sender| {
            let result = stream_pcm(stdout, channel, origin, stop, sender);
            if stopping.load(Ordering::Acquire) {
                Ok(())
            } else {
                result
            }
        });
        if result.is_err() {
            let _ = self.stop();
        }
        result
    }
}

impl AudioSource for LinuxSource {
    fn origin(&self) -> Option<Instant> {
        Some(self.origin)
    }

    fn start(&mut self, sender: SyncSender<CaptureMessage>) -> Result<()> {
        match self.start_command(self.parec(), sender.clone()) {
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                // Older pw-record always writes raw PCM to "-", newer releases
                // default to an AU container and provide --raw.
                let help = Command::new("pw-record").arg("--help").output()
                    .context("Для записи звука установите parec (pulseaudio-utils) или pw-record (pipewire-bin)")?;
                let raw_flag = String::from_utf8_lossy(&help.stdout).contains("--raw");
                self.start_command(self.pw_record(raw_flag), sender)
                    .context("Не удалось запустить pw-record")
            }
            result => result.context("Не удалось запустить parec"),
        }
    }

    fn stop(&mut self) -> Result<()> {
        // Interrupt a blocking pipe read before joining the worker. The extra
        // flag distinguishes our own EOF from a recorder that died mid-session.
        self.stopping.store(true, Ordering::Release);
        let result = self.child.take().map(|mut child| {
            let _ = child.kill();
            child.wait()
        });
        self.task.stop()?;
        result
            .transpose()
            .context("Не удалось завершить запись звука")?;
        Ok(())
    }
}

impl Drop for LinuxSource {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn decode_pcm(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| {
            let value = f32::from_le_bytes(chunk);
            if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        })
        .collect()
}

fn stream_pcm(
    mut reader: impl Read,
    channel: Channel,
    origin: Instant,
    stop: &AtomicBool,
    sender: &SyncSender<CaptureMessage>,
) -> Result<()> {
    let mut bytes = [0; FRAME_SAMPLES * 4];
    let duration = sample_offset(FRAME_SAMPLES as u64);
    let mut next = None;
    while !stop.load(Ordering::Relaxed) {
        reader
            .read_exact(&mut bytes)
            .context("Поток записи звука прерван. Проверьте устройство и звуковой сервер")?;
        let captured_at = next.unwrap_or_else(|| origin.elapsed().saturating_sub(duration));
        let frame = AudioFrame {
            channel,
            samples: decode_pcm(&bytes),
            captured_at,
        };
        if !send(sender, stop, CaptureMessage::Frame(frame)) {
            break;
        }
        next = Some(captured_at + duration);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CaptureEvent;
    use std::{sync::mpsc::sync_channel, time::Duration};

    #[test]
    fn pactl_separates_monitors_and_marks_both_defaults() {
        let devices = parse_sources(
            "23\talsa_output.hdmi.monitor\tPipeWire\ts32le 2ch 48000Hz\tIDLE\n\
             24  alsa_input.usb  module-alsa-card.c  s16le 1ch 44100Hz  RUNNING\n\
             25  alsa_output.bt.monitor  PipeWire  float32le 2ch 48000Hz  SUSPENDED\n\
             91  microphone.monitor.extra  PipeWire\n\nbad line\n42\n",
            "alsa_input.usb",
            "alsa_output.bt",
        );
        let actual: Vec<_> = devices
            .iter()
            .map(|d| (d.id.as_str(), d.channel, d.is_default))
            .collect();
        assert_eq!(
            actual,
            [
                ("alsa_output.hdmi.monitor", Channel::System, false),
                ("alsa_input.usb", Channel::Mic, true),
                ("alsa_output.bt.monitor", Channel::System, true),
                ("microphone.monitor.extra", Channel::Mic, false),
            ]
        );
        let devices = parse_sources("3 other.monitor PipeWire", "other.monitor", "");
        assert!(!devices[0].is_default);
    }

    #[test]
    fn recorders_select_the_mic_and_monitor_separately() {
        let origin = Instant::now();
        let mic = LinuxSource::new(Channel::Mic, origin, Some("input.usb".into()));
        let system = LinuxSource::new(Channel::System, origin, Some("output.bt".into()));
        assert_eq!(mic.origin(), Some(origin));
        assert!(mic.parec().get_args().any(|a| a == "--device=input.usb"));
        assert!(
            system
                .parec()
                .get_args()
                .any(|a| a == "--device=output.bt.monitor")
        );
        let default = LinuxSource::new(Channel::System, origin, None);
        assert!(
            default
                .parec()
                .get_args()
                .any(|a| a == "--device=@DEFAULT_MONITOR@")
        );
        assert!(
            mic.pw_record(false)
                .get_args()
                .any(|a| a == "--target=input.usb")
        );
        assert!(!mic.pw_record(false).get_args().any(|a| a == "--raw"));
        let command = system.pw_record(true);
        for arg in [
            "--target=output.bt",
            r#"--properties={"stream.capture.sink":true}"#,
            "--raw",
            "--rate=16000",
            "--format=f32",
            "--channels=1",
            "-",
        ] {
            assert!(command.get_args().any(|a| a == arg));
        }
    }

    #[test]
    fn process_capture_cannot_silently_record_the_whole_desktop() {
        assert!(
            live_sources(LiveOptions {
                process_id: Some(42),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn pcm_is_little_endian_finite_and_bounded() {
        let bytes: Vec<_> = [
            0.125,
            -0.25,
            1.25,
            -2.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
        assert_eq!(decode_pcm(&bytes), [0.125, -0.25, 1.0, -1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn fragmented_reads_produce_sample_aligned_frames_and_report_truncation() {
        let (tx, rx) = sync_channel(3);
        let bytes = [
            0.25f32.to_le_bytes().repeat(FRAME_SAMPLES),
            (-0.5f32).to_le_bytes().repeat(FRAME_SAMPLES),
            vec![1, 2],
        ]
        .concat();
        let stream = bytes[..7].chain(&bytes[7..]);
        let origin = Instant::now() - Duration::from_secs(1);
        assert!(
            stream_pcm(
                stream,
                Channel::System,
                origin,
                &AtomicBool::new(false),
                &tx
            )
            .is_err()
        );
        let frames: Vec<_> = rx
            .try_iter()
            .map(|msg| match msg {
                CaptureMessage::Frame(frame) => frame,
                _ => panic!("expected audio"),
            })
            .collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].channel, Channel::System);
        assert_eq!(frames[0].samples, vec![0.25; FRAME_SAMPLES]);
        assert_eq!(frames[1].samples, vec![-0.5; FRAME_SAMPLES]);
        assert!(frames[0].captured_at >= Duration::from_millis(980));
        assert_eq!(
            frames[1].captured_at - frames[0].captured_at,
            Duration::from_millis(20)
        );
    }

    #[test]
    fn unexpected_eof_reaches_both_receiver_and_stop() {
        let (tx, rx) = sync_channel(2);
        let mut source = LinuxSource::new(Channel::Mic, Instant::now(), None);
        source.start_command(Command::new("false"), tx).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            CaptureMessage::Event(CaptureEvent::Error {
                channel: Channel::Mic,
                ..
            })
        ));
        assert!(matches!(
            rx.recv().unwrap(),
            CaptureMessage::Event(CaptureEvent::Stopped { .. })
        ));
        assert!(source.stop().is_err());
        source.stop().unwrap();
    }

    #[test]
    fn stop_and_drop_reap_blocked_recorders_and_allow_restart() {
        let mut source = LinuxSource::new(Channel::Mic, Instant::now(), None);
        let (tx, _rx) = sync_channel(1);
        let mut silent = Command::new("sleep");
        silent.arg("60");
        source.start_command(silent, tx.clone()).unwrap();
        let pid = source.child.as_ref().unwrap().id();
        assert!(
            source
                .start_command(Command::new("false"), tx.clone())
                .is_err()
        );
        source.stop().unwrap();
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());

        let (tx, rx) = sync_channel(1);
        let mut busy = Command::new("cat");
        busy.arg("/dev/zero");
        source.start_command(busy, tx).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            CaptureMessage::Frame(_)
        ));
        let pid = source.child.as_ref().unwrap().id();
        drop(source);
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }
}
