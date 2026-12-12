//! Blocking, UI-independent facade. Run disk and pipeline operations off the UI thread.
//! A service owns one editor's revision snapshots and at most one recording session.
mod demo;
mod diff;
mod document;
pub mod dto;
mod recording;
mod service;

pub use diff::diff_text;
pub use dto::*;
pub use notetaker_core::{Library, Mode, app_config::AppSettings};
pub use service::NotetakerService;
