use std::{
    sync::mpsc::SyncSender,
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use chrono::Utc;
use notetaker_asr_proto::{AudioInput, Segment};
use notetaker_capture::{AudioSource, CaptureMessage, Channel};
use notetaker_core::MeetingMeta;
use notetaker_pipeline::{Asr, RecordingConfig, RecordingSession};
use notetaker_service::*;

#[derive(Default)]
struct QuietSource(Option<SyncSender<CaptureMessage>>);

impl AudioSource for QuietSource {
    fn start(&mut self, sender: SyncSender<CaptureMessage>) -> Result<()> {
        self.0 = Some(sender);
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        self.0 = None;
        Ok(())
    }
}

struct Silence;

impl Asr for Silence {
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn transcribe(&mut self, _: AudioInput, _: Channel, _: u64) -> Result<Vec<Segment>> {
        Ok(Vec::new())
    }
}

#[test]
fn real_session_pauses_freezes_resumes_and_finalizes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let mut service = NotetakerService::new(library.clone(), AppSettings::default());
    assert_eq!(service.recording_status().phase, RecordingPhase::Idle);
    assert!(service.pause_recording().is_err());
    let meta = MeetingMeta::new("Тестовая запись", Utc::now());
    let id = meta.id;
    let session = RecordingSession::start_with_asr(
        library,
        meta,
        [Box::<QuietSource>::default(), Box::<QuietSource>::default()],
        Silence,
        RecordingConfig::default(),
    )?;
    let pause = session.pause_handle();
    service.attach_recording(session)?;
    assert_eq!(service.recording_status().meeting_id, Some(id));
    assert_eq!(
        service.list_meetings("", None, None)?[0].status,
        MeetingStatus::Recording
    );
    assert!(service.trash_meeting(id).is_err());
    service.pause_recording()?;
    assert!(pause.is_paused());
    let paused = service.recording_status();
    thread::sleep(Duration::from_millis(15));
    assert_eq!(paused.phase, RecordingPhase::Paused);
    assert_eq!(service.recording_status().elapsed_ms, paused.elapsed_ms);
    service.resume_recording()?;
    assert!(!pause.is_paused());
    thread::sleep(Duration::from_millis(20));
    assert!(service.recording_status().elapsed_ms > paused.elapsed_ms);
    service.stop_recording()?;
    assert_eq!(
        service.list_meetings("", None, None)?[0].status,
        MeetingStatus::Processing
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = service.recording_status();
        if state.phase == RecordingPhase::Idle {
            assert_eq!(
                state.milestones.last(),
                Some(&Milestone::Ready),
                "{state:?}"
            );
            assert!(state.milestones.contains(&Milestone::Transcribing));
            break;
        }
        assert!(Instant::now() < deadline, "{state:?}");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(service.recording_status().meeting_id.is_none());
    assert!(service.resume_recording().is_err());
    Ok(())
}
