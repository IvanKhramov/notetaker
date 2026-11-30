//! Desktop distribution utilities, shared by GUI and CLI without UI/ML dependencies.
pub mod diagnostics;
pub mod file_lock;
pub mod gpu_addon;
pub mod local_llm;
pub mod paths;
pub mod process;
#[cfg(feature = "distribution")]
pub mod report;
#[cfg(feature = "distribution")]
pub mod update;
#[cfg(windows)]
pub mod windows;

#[cfg(unix)]
pub mod unix;
#[cfg(unix)]
pub use unix as platform;
#[cfg(windows)]
pub use windows as platform;

pub mod recording;
