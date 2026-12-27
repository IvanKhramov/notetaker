//! Recording continues independently of the single, sequential ASR worker.
mod asr;
mod asr_calibration;
pub mod browser_ingest;
pub mod cascade;
mod diarization;
pub mod dictation;
mod voices;
pub mod watch_inbox;
mod work;
pub use diarization::{DiarizationConfig, rediarize};
pub use voices::{
    HistoricalEnrollment, LearningSpaceError, cleanup_learning_temp, learn_recording,
    named_voice_embedding, remember_named_voices,
};
mod audio;
mod decode;
mod echo;
mod import;
pub mod url_import;
pub use url_import::{DownloadOptions, ImportOptions, ImportProgress, ImportSource, import_batch};
mod prosody;
pub use prosody::{
    ProsodyStage, has_prosody_audio, recompute_prosody, recompute_prosody_cancellable,
};
mod recover;
pub use echo::suppress_echo;
pub mod live_speakers;
pub mod remote_asr;
mod session;

pub use asr::{Asr, AsrConfig, WorkerAsr};
pub use asr_calibration::AsrCalibration;
pub use audio::ChunkConfig;
pub use session::{
    MicMuteHandle, PauseHandle, PipelineEvent, RecordingConfig, RecordingSession, StopHandle,
};
