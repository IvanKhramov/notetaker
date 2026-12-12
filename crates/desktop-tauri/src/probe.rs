//! Measure both channels in memory. Closing onboarding invalidates the running probe.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use notetaker_capture::{AudioSource, CaptureMessage, Channel, LiveOptions, live_sources};
use tauri::State;

#[derive(Default)]
pub struct Probe(Arc<AtomicU64>);

#[tauri::command]
pub fn cancel_rehearsal(probe: State<'_, Probe>) {
    probe.inner().0.fetch_add(1, Ordering::AcqRel);
}

#[tauri::command]
pub async fn rehearse(
    probe: State<'_, Probe>,
    levels: tauri::ipc::Channel<[f32; 2]>,
) -> super::Reply<[bool; 2]> {
    let generation = probe.inner().0.clone();
    let id = generation.fetch_add(1, Ordering::AcqRel) + 1;
    super::blocking(move || {
        let mut sources = live_sources(LiveOptions::default())?;
        let (tx, rx) = mpsc::sync_channel(128);
        let result: anyhow::Result<_> = (|| {
            for source in &mut sources {
                source.start(tx.clone())?
            }
            drop(tx);
            let started = Instant::now();
            let mut sent = started;
            let mut peaks = [0.0_f32; 2];
            let mut signal = [false; 2];
            while started.elapsed() < Duration::from_secs(5)
                && generation.load(Ordering::Acquire) == id
            {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(CaptureMessage::Frame(frame)) => {
                        let i = usize::from(frame.channel != Channel::Mic);
                        for sample in frame.samples {
                            peaks[i] = peaks[i].max(sample.abs())
                        }
                        signal[i] |= peaks[i] > 0.001;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    _ => {}
                }
                if sent.elapsed() >= Duration::from_millis(100) {
                    levels.send(peaks)?;
                    peaks = [0.0; 2];
                    sent = Instant::now();
                }
            }
            Ok(signal)
        })();
        let [mic, system] = &mut sources;
        let stopped = [mic.stop(), system.stop()];
        let signal = result?;
        for stop in stopped {
            stop?;
        }
        Ok(signal)
    })
    .await
}
