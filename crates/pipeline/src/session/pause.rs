use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use notetaker_capture::{CaptureEvent, CaptureMessage, Channel, sample_position};

type Interval = (Duration, Option<Duration>);

/// Mute on the capture clock, before pause intervals compress the timeline.
#[derive(Clone)]
pub struct MicMuteHandle {
    origin: Instant,
    muted: Arc<AtomicBool>,
    intervals: Arc<Mutex<Vec<Interval>>>,
}
impl MicMuteHandle {
    pub fn set_mic_muted(&self, muted: bool) {
        let mut intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        if muted == self.is_mic_muted() {
            return;
        }
        if muted {
            intervals.push((self.origin.elapsed(), None));
        } else {
            intervals.last_mut().expect("mute start").1 = Some(self.origin.elapsed());
        }
        self.muted.store(muted, Ordering::Release);
    }
    pub fn is_mic_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }
    fn silence(&self, frame: &mut notetaker_capture::AudioFrame) {
        if frame.channel != Channel::Mic {
            return;
        }
        let intervals = self.intervals.lock().unwrap_or_else(|e| e.into_inner());
        let len = frame.samples.len();
        let offset = |at: Duration| {
            sample_position(at.saturating_sub(frame.captured_at)).min(len as u64) as usize
        };
        for &(from, to) in intervals.iter().rev() {
            if to.is_some_and(|end| end <= frame.captured_at) {
                break;
            }
            frame.samples[offset(from)..to.map_or(len, offset)].fill(0.);
        }
    }
}

/// Shared recording clock. Keep pause intervals because loopback can deliver
/// buffered frames many seconds after they were captured.
#[derive(Clone)]
pub struct PauseHandle {
    pub(super) mic: MicMuteHandle,
    origin: Instant,
    paused: Arc<AtomicBool>,
    intervals: Arc<Mutex<Vec<Interval>>>,
}

impl PauseHandle {
    pub(super) fn new(origin: Instant) -> Self {
        Self {
            origin,
            mic: MicMuteHandle {
                origin,
                muted: Arc::default(),
                intervals: Arc::default(),
            },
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
                self.mic.silence(frame);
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
    fn delayed_mic_frame_keeps_its_length_and_only_muted_samples_are_zero() {
        let pause = PauseHandle::new(Instant::now());
        *pause.mic.intervals.lock().unwrap() = vec![
            (sample_offset(2), Some(sample_offset(5))),
            (sample_offset(7), Some(sample_offset(9))),
        ];
        for channel in [Channel::Mic, Channel::System] {
            let message = CaptureMessage::Frame(AudioFrame {
                channel,
                captured_at: sample_offset(3),
                samples: vec![1.; 7],
            });
            let Some(CaptureMessage::Frame(frame)) = pause.adjust(message) else {
                panic!("lost samples")
            };
            assert_eq!(frame.captured_at, sample_offset(3));
            assert_eq!(
                frame.samples,
                if channel == Channel::Mic {
                    [0., 0., 1., 1., 0., 0., 1.]
                } else {
                    [1.; 7]
                }
            );
        }
    }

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
