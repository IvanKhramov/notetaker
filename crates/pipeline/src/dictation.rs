//! One local worker per dictation session, independent of meeting capture.
use crate::{Asr, AsrConfig, WorkerAsr};
use anyhow::{Result, ensure};
use notetaker_asr_proto::AudioInput;
use notetaker_capture::{AudioSource, CaptureEvent, CaptureMessage, Channel, live_sources};
use notetaker_core::{
    Mode,
    dictation::{DictationFormatting, DictationSnippet, apply_snippets, format_dictation},
    normalize_russian_itn,
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

pub struct DictationEngine {
    worker: Box<dyn Asr>,
    pub snippets: Vec<DictationSnippet>,
    pub formatting: DictationFormatting,
    pub enable_itn: bool,
}
impl DictationEngine {
    pub fn new(config: AsrConfig) -> Result<Self> {
        Self::with_worker(Box::new(WorkerAsr::new(config)))
    }
    fn with_worker(mut worker: Box<dyn Asr>) -> Result<Self> {
        worker.start()?;
        Ok(Self {
            worker,
            snippets: vec![],
            formatting: Default::default(),
            enable_itn: false,
        })
    }
    pub fn transcribe(&mut self, input: AudioInput) -> Result<String> {
        // WorkerAsr already calls Vocabulary::correct for each segment.
        let mut text = self
            .worker
            .transcribe(input, Channel::Mic, 0)?
            .into_iter()
            .map(|s| s.text)
            .collect::<Vec<_>>()
            .join(" ");
        if self.enable_itn {
            text = normalize_russian_itn(&text);
        }
        Ok(format_dictation(
            &apply_snippets(&text, &self.snippets),
            &self.formatting,
        ))
    }
    pub fn record(&mut self, duration: Duration, stop: impl Fn() -> bool) -> Result<String> {
        ensure!(
            duration <= Duration::from_secs(120),
            "Dictation limit is 120 seconds"
        );
        let [mut mic, _] = live_sources(Default::default())?;
        let (tx, rx) = mpsc::sync_channel(64);
        mic.start(tx)?;
        let start = Instant::now();
        let mut samples = vec![];
        let mut failed = false;
        while start.elapsed() < duration && !stop() {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(CaptureMessage::Frame(frame)) if frame.channel == Channel::Mic => {
                    samples.extend(frame.samples)
                }
                Ok(CaptureMessage::Event(
                    CaptureEvent::Error { .. } | CaptureEvent::PermissionDenied { .. },
                )) => {
                    failed = true;
                    break;
                }
                Ok(CaptureMessage::Event(CaptureEvent::Stopped { .. }))
                | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => {}
            }
        }
        mic.stop()?;
        ensure!(!failed && !samples.is_empty(), "No microphone audio");
        self.transcribe(AudioInput::pcm(&samples))
    }
}

/// Adapters must classify the actual endpoint, including CLI-backed providers.
pub trait Provider {
    fn is_local(&self) -> bool;
    fn transform(&self, selected: &str, instruction: &str) -> Result<String>;
}
pub fn transform_selected_text(
    selected: &str,
    voice_instruction: &str,
    mode: Mode,
    provider: &dyn Provider,
) -> Result<String> {
    ensure!(
        mode != Mode::Local || provider.is_local(),
        "Local mode forbids remote transformations"
    );
    ensure!(
        !selected.trim().is_empty() && !voice_instruction.trim().is_empty(),
        "Missing selection or instruction"
    );
    provider.transform(selected, voice_instruction)
}

pub trait PasteTarget {
    /// Compare with the window captured before recording.
    fn has_focus(&self) -> bool;
    fn clipboard_text(&self) -> Result<String>;
    fn set_clipboard_text(&mut self, text: &str) -> Result<()>;
    /// Wait until the destination has consumed the clipboard.
    fn paste(&mut self) -> Result<()>;
}
pub struct ClipboardGuard<'a> {
    target: &'a mut dyn PasteTarget,
    previous: Option<String>,
}
impl ClipboardGuard<'_> {
    pub fn paste(target: &mut dyn PasteTarget, text: &str) -> Result<()> {
        ensure!(target.has_focus(), "Focus changed");
        let previous = target.clipboard_text()?;
        let mut guard = ClipboardGuard {
            target,
            previous: Some(previous),
        };
        guard.target.set_clipboard_text(text)?;
        ensure!(guard.target.has_focus(), "Focus changed");
        let pasted = guard.target.paste();
        let previous = guard.previous.take().expect("saved clipboard");
        let restored = guard.target.set_clipboard_text(&previous);
        pasted.and(restored)
    }
}
impl Drop for ClipboardGuard<'_> {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            let _ = self.target.set_clipboard_text(previous);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuses_worker_and_formats_after_itn() -> Result<()> {
        struct Mic(bool);
        impl Asr for Mic {
            fn start(&mut self) -> Result<()> {
                assert!(!self.0);
                self.0 = true;
                Ok(())
            }
            fn transcribe(
                &mut self,
                _: AudioInput,
                channel: Channel,
                offset: u64,
            ) -> Result<Vec<notetaker_asr_proto::Segment>> {
                assert!(self.0);
                assert_eq!((channel, offset), (Channel::Mic, 0));
                Ok(vec![notetaker_asr_proto::Segment {
                    start_ms: 0,
                    end_ms: 100,
                    text: "5 процентов.".into(),
                    lang: None,
                    ..Default::default()
                }])
            }
        }
        let mut engine = DictationEngine::with_worker(Box::new(Mic(false)))?;
        engine.enable_itn = true;
        engine.snippets.push(DictationSnippet {
            trigger: "5%".into(),
            replacement: "Скидка".into(),
            case_sensitive: false,
        });
        engine.formatting.lowercase_start = true;
        for input in [
            AudioInput::pcm(&[0.]),
            AudioInput::WavPath("sample.wav".into()),
        ] {
            assert_eq!(engine.transcribe(input)?, "скидка.");
        }
        Ok(())
    }
    struct Remote;
    impl Provider for Remote {
        fn is_local(&self) -> bool {
            false
        }
        fn transform(&self, _: &str, _: &str) -> Result<String> {
            panic!("remote request")
        }
    }
    #[test]
    fn local_refuses_before_request() {
        assert!(transform_selected_text("private", "shorten", Mode::Local, &Remote).is_err());
    }
    struct Target(String);
    impl PasteTarget for Target {
        fn has_focus(&self) -> bool {
            self.0 == "old"
        }
        fn clipboard_text(&self) -> Result<String> {
            Ok(self.0.clone())
        }
        fn set_clipboard_text(&mut self, text: &str) -> Result<()> {
            self.0 = text.into();
            Ok(())
        }
        fn paste(&mut self) -> Result<()> {
            panic!("focus lost")
        }
    }
    #[test]
    fn restores_on_focus_loss() {
        let mut target = Target("old".into());
        assert!(ClipboardGuard::paste(&mut target, "new").is_err());
        assert_eq!(target.0, "old");
    }
}
