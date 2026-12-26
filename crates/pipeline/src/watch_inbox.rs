//! Non-recursive polling. A successful import is committed before archival so
//! that a failed move can be retried without creating another meeting.
use crate::StopHandle;
use anyhow::{Result, ensure};
use notetaker_core::Mode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

const MAX_FAILURES: u32 = 3;

#[derive(Clone, Debug)]
pub struct WatchInboxConfig {
    pub watch_dir: PathBuf,
    pub processed_dir: Option<PathBuf>,
    pub folder: Option<String>,
    pub mode: Mode,
    pub template: Option<String>,
    pub auto_summary: bool,
    pub stability_ms: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct WatchInboxState {
    pub hashes: BTreeSet<String>,
    #[serde(default)]
    pub failed_hashes: BTreeSet<String>,
    #[serde(default)]
    pub failure_counts: BTreeMap<String, u32>,
}
/// Keep temporary bridge media outside the library, with automatic cleanup.
pub fn staged_media(bytes: &[u8]) -> Result<tempfile::TempPath> {
    use std::io::Write;
    let title = chrono::Utc::now()
        .format("Telegram %Y-%m-%d %H-%M-%S UTC.")
        .to_string();
    let mut file = tempfile::Builder::new().prefix(&title).tempfile()?;
    file.write_all(bytes)?;
    Ok(file.into_temp_path())
}

pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "m4a" | "mp3" | "ogg" | "opus" | "wav" | "flac" | "mp4" | "mov" | "mkv" | "webm"
            )
        })
}

fn stamp(path: &Path) -> io::Result<(u64, SystemTime)> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("Expected regular media file"));
    }
    Ok((meta.len(), meta.modified()?))
}

fn archive(path: &Path, dir: &Path) -> Result<()> {
    let mut name = path.file_name().unwrap().to_owned();
    for index in 1.. {
        let dest = dir.join(&name);
        // hard_link is atomic and never overwrites a concurrent arrival.
        match fs::hard_link(path, &dest) {
            Ok(()) => return Ok(fs::remove_file(path)?),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                io::copy(&mut fs::File::open(path)?, &mut tmp)?;
                tmp.as_file().sync_all()?;
                match tmp.persist_noclobber(dest) {
                    Ok(_) => return Ok(fs::remove_file(path)?),
                    Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        }
        name = path.file_stem().unwrap().to_owned();
        name.push(format!("-{index}."));
        name.push(path.extension().unwrap());
    }
    unreachable!()
}

pub fn scan_once(
    config: &WatchInboxConfig,
    state_dir: &Path,
    import: impl FnMut(&Path, &WatchInboxConfig) -> Result<()>,
) -> Result<usize> {
    scan(config, state_dir, thread::sleep, || false, import)
}

/// A cancelled import stays in the inbox without spending a quarantine retry.
/// Already completed imports still need their journal entry and archive move.
pub fn scan_once_cancellable(
    config: &WatchInboxConfig,
    state_dir: &Path,
    stop: &StopHandle,
    import: impl FnMut(&Path, &WatchInboxConfig) -> Result<()>,
) -> Result<usize> {
    scan(
        config,
        state_dir,
        thread::sleep,
        || stop.is_stopped(),
        import,
    )
}

fn scan(
    config: &WatchInboxConfig,
    state_dir: &Path,
    wait: impl FnOnce(Duration),
    cancelled: impl Fn() -> bool,
    mut import: impl FnMut(&Path, &WatchInboxConfig) -> Result<()>,
) -> Result<usize> {
    fs::create_dir_all(state_dir)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join("watch-inbox.lock"))?;
    lock.try_lock()?;
    let manifest = state_dir.join("watch-inbox.json");
    let mut state: WatchInboxState = match fs::read(&manifest) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e.into()),
    };
    let dir = config
        .processed_dir
        .clone()
        .unwrap_or_else(|| config.watch_dir.join("processed"));
    let root = config.watch_dir.canonicalize()?;
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.canonicalize()? != root,
        "Archive must differ from inbox"
    );
    let mut pending = vec![];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && supported(&path) {
            let before = stamp(&path)?;
            if before.0 > 0 {
                pending.push((path, before));
            }
        }
    }
    if pending.is_empty() {
        return Ok(0);
    }
    pending.sort();
    wait(Duration::from_millis(config.stability_ms));
    let failed_dir = config.watch_dir.join("failed");
    let save_state = |state: &WatchInboxState| -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(state_dir)?;
        serde_json::to_writer(&mut tmp, state)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&manifest)?;
        Ok(())
    };
    let mut count = 0;
    let mut failure = None;
    for (path, before) in pending {
        if cancelled() {
            break;
        }
        let result = (|| -> Result<()> {
            if stamp(&path)? != before {
                return Ok(());
            }
            let mut digest = Sha256::new();
            io::copy(&mut fs::File::open(&path)?, &mut digest)?;
            if cancelled() || stamp(&path)? != before {
                return Ok(());
            }
            let hash = format!("{:x}", digest.finalize());
            if state.failed_hashes.contains(&hash) {
                if stamp(&path)? == before {
                    fs::create_dir_all(&failed_dir)?;
                    let _ = archive(&path, &failed_dir);
                }
                return Ok(());
            }
            if !state.hashes.contains(&hash) {
                if let Err(err) = import(&path, config) {
                    if cancelled() {
                        return Ok(());
                    }
                    let attempts = state.failure_counts.entry(hash.clone()).or_insert(0);
                    *attempts += 1;
                    if *attempts >= MAX_FAILURES {
                        state.failed_hashes.insert(hash);
                        if stamp(&path)? == before && fs::create_dir_all(&failed_dir).is_ok() {
                            let _ = archive(&path, &failed_dir);
                        }
                    }
                    let _ = save_state(&state);
                    return Err(err);
                }
                state.failure_counts.remove(&hash);
                state.hashes.insert(hash);
                save_state(&state)?;
                count += 1;
            }
            if stamp(&path)? == before {
                archive(&path, &dir)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            failure = Some(e.context(path.display().to_string()));
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(count)
}

pub fn run_watch(
    config: &WatchInboxConfig,
    state_dir: &Path,
    poll: Duration,
    stop: &StopHandle,
    mut import: impl FnMut(&Path, &WatchInboxConfig) -> Result<()>,
) -> Result<()> {
    ensure!(!poll.is_zero(), "Empty polling interval");
    while !stop.is_stopped() {
        if let Err(e) = scan_once_cancellable(config, state_dir, stop, &mut import) {
            eprintln!("Inbox: {e:#}");
        }
        let mut remaining = poll;
        while !remaining.is_zero() && !stop.is_stopped() {
            let step = remaining.min(Duration::from_millis(200));
            thread::sleep(step);
            remaining -= step;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_only_dedup_across_scans_and_safe_archive() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let cfg = WatchInboxConfig {
            watch_dir: root.into(),
            processed_dir: None,
            folder: None,
            mode: Mode::Local,
            template: None,
            auto_summary: false,
            stability_ms: 5,
        };
        let file = root.join("clip.MP3");
        fs::write(&file, "a")?;
        fs::write(root.join("ignore.txt"), "abc")?;
        scan(
            &cfg,
            root,
            |d| {
                assert_eq!(d, Duration::from_millis(5));
                fs::write(&file, "abc").unwrap()
            },
            || false,
            |_, _| panic!("unstable"),
        )?;
        assert!(scan_once(&cfg, root, |_, _| anyhow::bail!("decode")).is_err());
        assert!(file.exists());
        fs::write(root.join("processed/clip.MP3"), "old")?;
        assert_eq!(
            scan_once(&cfg, root, |_, c| {
                assert_eq!(c.mode, Mode::Local);
                Ok(())
            })?,
            1
        );
        assert_eq!(fs::read(root.join("processed/clip-1.MP3"))?, b"abc");
        assert_eq!(fs::read(root.join("processed/clip.MP3"))?, b"old");
        fs::write(root.join("copy.wav"), "abc")?;
        assert_eq!(scan_once(&cfg, root, |_, _| panic!("duplicate"))?, 0);
        assert!(root.join("processed/copy.wav").exists());
        assert!(
            fs::read_to_string(root.join("watch-inbox.json"))?
                .contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        Ok(())
    }

    #[test]
    fn cancellation_keeps_previous_retries_and_stops_the_batch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let cfg = WatchInboxConfig {
            watch_dir: root.into(),
            processed_dir: None,
            folder: None,
            mode: Mode::Local,
            template: None,
            auto_summary: false,
            stability_ms: 0,
        };
        fs::write(root.join("b.wav"), "retry")?;
        for _ in 1..MAX_FAILURES {
            assert!(scan_once(&cfg, root, |_, _| anyhow::bail!("decode")).is_err());
        }
        fs::write(root.join("a.wav"), "done")?;
        fs::write(root.join("c.wav"), "later")?;
        let stop = StopHandle::default();
        let count = scan_once_cancellable(&cfg, root, &stop, |path, _| {
            if path.ends_with("a.wav") {
                return Ok(());
            }
            assert!(path.ends_with("b.wav"));
            stop.stop();
            anyhow::bail!("cancelled")
        })?;
        assert_eq!(count, 1);
        let state: WatchInboxState =
            serde_json::from_slice(&fs::read(root.join("watch-inbox.json"))?)?;
        assert_eq!(
            state.failure_counts.values().copied().collect::<Vec<_>>(),
            [MAX_FAILURES - 1]
        );
        assert!(state.failed_hashes.is_empty());
        assert!(root.join("processed/a.wav").exists());
        assert!(root.join("b.wav").exists());
        assert!(root.join("c.wav").exists());
        Ok(())
    }

    #[test]
    fn quarantines_permanent_failures_after_retry_budget() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let cfg = WatchInboxConfig {
            watch_dir: root.into(),
            processed_dir: None,
            folder: None,
            mode: Mode::Local,
            template: None,
            auto_summary: false,
            stability_ms: 1,
        };
        let bad = root.join("broken.mp3");
        fs::write(&bad, "corrupt-bytes")?;
        for attempt in 1..MAX_FAILURES {
            assert!(scan_once(&cfg, root, |_, _| anyhow::bail!("bad media")).is_err());
            assert!(bad.exists(), "attempt {attempt} should keep file for retry");
        }
        assert!(scan_once(&cfg, root, |_, _| anyhow::bail!("bad media")).is_err());
        assert!(!bad.exists());
        assert!(root.join("failed/broken.mp3").exists());
        // Re-dropping the same corrupt payload quarantines immediately without invoking import.
        fs::write(root.join("broken-again.mp3"), "corrupt-bytes")?;
        assert_eq!(scan_once(&cfg, root, |_, _| panic!("must not retry"))?, 0);
        assert!(root.join("failed/broken-again.mp3").exists());
        Ok(())
    }
}
