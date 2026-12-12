use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use notetaker_capture::{CaptureEvent, CaptureMessage, sample_position};

type Interval = (Duration, Option<Duration>);

/// Shared recording clock. Keep pause intervals because loopback can deliver
/// buffered frames many seconds after they were captured.
#[derive(Clone)]
pub struct PauseHandle {
    origin: Instant,
    paused: Arc<AtomicBool>,
    intervals: Arc<Mutex<Vec<Interval>>>,
}

impl PauseHandle {
    pub(super) fn new(origin: Instant) -> Self {
        Self {
            origin,
            paused: Arc::default(),
            intervals: Arc::default(),
        }
    }

    pub fn pause(&self) {
        let mut intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_paused() {
            intervals.push((self.origin.elapsed(), None));
            self.paused.store(true, Ordering::Release);
        }
    }

    pub fn resume(&self) {
        let mut intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_paused() {
            intervals.last_mut().expect("pause start").1 = Some(self.origin.elapsed());
            self.paused.store(false, Ordering::Release);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub(super) fn elapsed(&self) -> Duration {
        let intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        active_time(self.origin.elapsed(), &intervals)
    }

    pub(super) fn adjust(&self, mut message: CaptureMessage) -> Option<CaptureMessage> {
        let intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        match &mut message {
            CaptureMessage::Frame(frame) => {
                if self.is_paused() {
                    return None;
                }
                let start = frame.captured_at;
                // Cut overlapping samples too, including frames spanning both
                // boundaries. Reverse order keeps original sample offsets valid.
                for &(from, to) in intervals.iter().rev() {
                    let to = to.expect("resumed interval");
                    if to <= start {
                        break;
                    }
                    let offset = |at: Duration| {
                        sample_position(at.saturating_sub(start)).min(frame.samples.len() as u64)
                            as usize
                    };
                    let cut = offset(from)..offset(to);
                    frame.samples.drain(cut);
                }
                if frame.samples.is_empty() {
                    return None;
                }
                frame.captured_at = active_time(start, &intervals);
            }
            CaptureMessage::Event(
                CaptureEvent::Fallback { at, .. }
                | CaptureEvent::TimestampError { at, .. }
                | CaptureEvent::Discontinuity { at, .. },
            ) => *at = active_time(*at, &intervals),
            CaptureMessage::Event(_) => {}
        }
        Some(message)
    }
}

fn active_time(at: Duration, intervals: &[Interval]) -> Duration {
    intervals.iter().fold(at, |active, &(from, to)| {
        active.saturating_sub(to.unwrap_or(at).min(at).saturating_sub(from))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_capture::{AudioFrame, Channel, sample_offset};

    #[test]
    fn delayed_frame_is_trimmed_across_multiple_pauses() {
        let pause = PauseHandle::new(Instant::now());
        *pause.intervals.lock().unwrap() = vec![
            (sample_offset(2), Some(sample_offset(5))),
            (sample_offset(7), Some(sample_offset(9))),
        ];
        let frame = |start, samples| {
            CaptureMessage::Frame(AudioFrame {
                channel: Channel::System,
                captured_at: sample_offset(start),
                samples,
            })
        };
        assert!(pause.adjust(frame(2, vec![1.; 3])).is_none());
        let Some(CaptureMessage::Frame(frame)) =
            pause.adjust(frame(3, vec![1., 2., 3., 4., 5., 6., 7.]))
        else {
            panic!("unpaused samples lost");
        };
        assert_eq!(frame.captured_at, sample_offset(2));
        assert_eq!(frame.samples, [3., 4., 7.]);
    }
}
