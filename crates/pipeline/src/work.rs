//! Disposable WAVs share a per-meeting lock with crash cleanup. Keep the
//! lock outside audio/ so an audio retention sweep cannot unlink its inode.
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use notetaker_core::{Library, Meeting};

pub(crate) struct AudioWork {
    path: PathBuf,
    _lock: fs::File,
}

fn lock(meeting: &Meeting) -> io::Result<fs::File> {
    notetaker_runtime::file_lock::exclusive(
        &meeting.path().join(".audio-work.lock"),
        Duration::ZERO,
    )
}

impl AudioWork {
    pub(crate) fn create(meeting: &Meeting) -> Result<Self> {
        let lock = lock(meeting)?;
        let audio = meeting.path().join("audio");
        cleanup(&audio)?;
        let path = audio.join(".work");
        fs::create_dir(&path)?;
        Ok(Self { path, _lock: lock })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for AudioWork {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            notetaker_runtime::diagnostics::event("temporary audio cleanup failed");
        }
    }
}

fn cleanup(audio: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(audio)?.is_dir() {
        return Err(io::Error::other("invalid audio directory"));
    }
    for entry in fs::read_dir(audio)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        // Earlier imports and retries used tempfile's .tmpXXXXXX directories.
        // Only remove those containing known scratch files.
        if name == ".work"
            || (name
                .to_str()
                .and_then(|s| s.strip_prefix(".tmp"))
                .is_some_and(|id| id.len() == 6 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
                && fs::read_dir(entry.path())?.all(|file| {
                    file.is_ok_and(|file| {
                        matches!(
                            file.file_name().to_str(),
                            Some("mic.wav" | "system.wav" | "import.wav")
                        ) && file.file_type().is_ok_and(|kind| kind.is_file())
                    })
                }))
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn sweep(library: &Library) -> Result<()> {
    for meeting in library.list_meetings()? {
        let audio = meeting.path().join("audio");
        if !audio.is_dir() || !fs::symlink_metadata(&audio)?.is_dir() {
            continue;
        }
        if !fs::read_dir(&audio)?
            .any(|e| e.is_ok_and(|e| e.file_type().is_ok_and(|kind| kind.is_dir())))
        {
            continue;
        }
        let Ok(_lock) = lock(&meeting) else { continue };
        cleanup(&audio)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_skips_active_work_and_unrelated_directories() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new("Test", chrono::Utc::now()))
            .unwrap();
        let audio = meeting.path().join("audio");
        let active = AudioWork::create(&meeting).unwrap();
        fs::write(active.path().join("mic.wav"), []).unwrap();
        sweep(&library).unwrap();
        assert!(active.path().join("mic.wav").exists());
        drop(active);
        assert!(!audio.join(".work").exists());
        for name in [".work", ".tmp123AbC", ".tmpABC123", "keep"] {
            fs::create_dir(audio.join(name)).unwrap();
        }
        fs::write(audio.join(".tmp123AbC/import.wav"), []).unwrap();
        fs::write(audio.join(".tmpABC123/unrelated"), []).unwrap();
        sweep(&library).unwrap();
        assert!(!audio.join(".work").exists());
        assert!(!audio.join(".tmp123AbC").exists());
        assert!(audio.join(".tmpABC123/unrelated").exists());
        assert!(audio.join("keep").exists());
    }
}
