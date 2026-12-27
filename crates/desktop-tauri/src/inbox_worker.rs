//! Desktop supervisor for the same per-library inbox journal used by the CLI.
use super::*;
use notetaker_core::policy::ManagedPolicy;
use notetaker_pipeline::{
    ImportOptions, ImportSource, StopHandle, import_batch,
    watch_inbox::{WatchInboxConfig, WatchInboxState, scan_once_cancellable},
};
use serde::Serialize;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    sync::mpsc,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct InboxConfig {
    enabled: bool,
    watch_dir: Option<PathBuf>,
    folder: Option<String>,
    mode: String,
    auto_summary: bool,
    interval_secs: u64,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            watch_dir: None,
            folder: None,
            mode: "local".into(),
            auto_summary: false,
            interval_secs: 5,
        }
    }
}

impl InboxConfig {
    fn path() -> Result<PathBuf> {
        Ok(AppSettings::config_path()?.with_file_name("watch-inbox.toml"))
    }

    fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let config: Self = toml::from_str(&text)?;
                config.validate()?;
                Ok(config)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if self.enabled {
            self.directory()?;
        }
        let dir = path.parent().context("Нет каталога настроек")?;
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(toml::to_string_pretty(self)?.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.interval_secs > 0, "Укажите положительный интервал");
        ensure!(
            matches!(self.mode.as_str(), "local" | "hybrid"),
            "Неизвестный режим"
        );
        if let Some(folder) = &self.folder {
            ensure!(
                folder.split('/').all(|s| !s.trim().is_empty()),
                "Некорректное имя папки"
            );
        }
        Ok(())
    }

    fn directory(&self) -> Result<&Path> {
        let dir = self.watch_dir.as_deref().context("Выберите папку")?;
        ensure!(dir.is_dir(), "Папка для импорта недоступна");
        Ok(dir)
    }

    fn checked_mode(&self, policy: &ManagedPolicy) -> Result<Mode> {
        let mode = serde_json::from_value::<Mode>(json!(self.mode))?;
        ensure!(
            mode == Mode::Local || policy.force_local_mode != Some(true),
            "Режим Hybrid запрещён политикой организации"
        );
        // import_batch always transcribes locally, even for Hybrid meetings.
        ensure!(
            policy
                .allowed_asr_modes
                .as_ref()
                .is_none_or(|m| m.iter().any(|v| v == "local")),
            "Локальное распознавание запрещено политикой"
        );
        Ok(mode)
    }
}

#[derive(Default, Serialize)]
struct Status {
    #[serde(flatten)]
    config: InboxConfig,
    running: bool,
    processed_count: usize,
    quarantined_count: usize,
    last_file: Option<String>,
    last_error: Option<String>,
    last_scan_at: Option<chrono::DateTime<Utc>>,
}

type Live = Arc<Mutex<Status>>;

#[derive(Clone)]
pub(crate) struct Inbox {
    live: Live,
    wake: mpsc::SyncSender<()>,
}

impl Inbox {
    pub(crate) fn start(shared: Shared, cloud: cloud_worker::CloudWorker) -> Result<Self> {
        let mut status = Status::default();
        match InboxConfig::path().and_then(|path| InboxConfig::load(&path)) {
            Ok(config) => status.config = config,
            Err(e) => status.last_error = Some(e.to_string()),
        }
        let live = Arc::new(Mutex::new(status));
        let (wake, rx) = mpsc::sync_channel(1);
        let worker = live.clone();
        std::thread::Builder::new()
            .name("watch-inbox".into())
            .spawn(move || {
                loop {
                    let _ = scan(&worker, &shared, &cloud, false);
                    let config = worker.lock().unwrap().config.clone();
                    if config.enabled {
                        if matches!(
                            rx.recv_timeout(Duration::from_secs(config.interval_secs)),
                            Err(mpsc::RecvTimeoutError::Disconnected)
                        ) {
                            break;
                        }
                    } else if rx.recv().is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { live, wake })
    }
}

// Reserve the same slot that start_recording, import_media and the tray check.
// Hold the slot, never the Backend mutex, during stability checks and ASR.
struct Reservation(Shared);
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut backend) = self.0.lock() {
            backend.import = None;
        }
    }
}

fn scan(
    live: &Live,
    shared: &Shared,
    cloud: &cloud_worker::CloudWorker,
    manual: bool,
) -> Result<()> {
    let stop = StopHandle::default();
    let cancel = Cancellation::default();
    let (config, library, settings) = {
        let mut status = live.lock().unwrap();
        if !manual && !status.config.enabled {
            return Ok(());
        }
        let mut backend = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
        if backend.import.is_some() || backend.phase() != RecordingPhase::Idle {
            ensure!(!manual, "Идёт запись или импорт");
            return Ok(());
        }
        backend.import = Some((stop.clone(), cancel.clone()));
        status.running = true;
        (
            status.config.clone(),
            backend.library.clone(),
            backend.settings.clone(),
        )
    };
    let _reservation = Reservation(shared.clone());
    let result = scan_files(&config, &library, &settings, live, cloud, &stop, &cancel);
    let mut status = live.lock().unwrap();
    status.running = false;
    status.last_scan_at = Some(Utc::now());
    status.last_error = result.err().map(|e| format!("{e:#}"));
    Ok(())
}

fn scan_files(
    config: &InboxConfig,
    library: &Library,
    settings: &AppSettings,
    live: &Live,
    cloud: &cloud_worker::CloudWorker,
    stop: &StopHandle,
    cancel: &Cancellation,
) -> Result<()> {
    let dir = config.directory()?;
    let requested = config.checked_mode(&settings.managed_policy)?;
    let folder = config.folder.as_deref();
    let defaults = library.load_folders()?;
    let folder_mode = folder.and_then(|f| defaults.value.get(f)?.mode);
    let mode = if settings.mode == Mode::Local
        || folder_mode == Some(Mode::Local)
        || settings.folder_mode_override == Some(Mode::Local)
    {
        Mode::Local
    } else {
        requested
    };
    let (asr, recording) = import_worker::options(settings, library, folder, mode)?;
    let options = ImportOptions {
        library: library.clone(),
        mode,
        asr,
        recording,
        download: Default::default(),
    };
    let watch = WatchInboxConfig {
        watch_dir: dir.into(),
        processed_dir: None,
        folder: config.folder.clone(),
        mode,
        template: None,
        auto_summary: config.auto_summary,
        stability_ms: 1500,
    };
    let mut enrichment_error = None;
    let mut imported = Vec::new();
    let result = scan_and_count(&watch, &library.local_state_dir(), live, stop, |source| {
        let meeting = import_batch(&options, [source], stop, |_, _| {})
            .pop()
            .context("Импорт отменён")??;
        // Commit the media hash even if optional enrichment fails.
        if let Err(e) = enrich(&meeting, settings, watch.auto_summary, cancel, cloud)
            && !cancel.is_cancelled()
        {
            enrichment_error = Some(e);
        }
        imported.push(meeting);
        Ok(())
    });
    if !imported.is_empty() {
        library.reindex_incremental()?;
        for meeting in imported {
            match meeting.read_meta() {
                Ok(meta) => cloud.meeting_imported(&meta),
                Err(e) => enrichment_error = Some(e.into()),
            }
        }
    }
    result?;
    if let Some(error) = enrichment_error {
        return Err(error);
    }
    Ok(())
}

fn scan_and_count(
    watch: &WatchInboxConfig,
    state_dir: &Path,
    live: &Live,
    stop: &StopHandle,
    mut import: impl FnMut(ImportSource) -> Result<()>,
) -> Result<()> {
    // cancel_import stops the pipeline before cancelling the optional summary.
    let result = scan_once_cancellable(watch, state_dir, stop, |path, _| {
        live.lock().unwrap().last_file = path.file_name().map(|s| s.to_string_lossy().into_owned());
        import(ImportSource::UntrustedFile(path.into()))
    });
    // A scan can report an error after committing other files in this batch.
    let journal: WatchInboxState = match fs::read(state_dir.join("watch-inbox.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == ErrorKind::NotFound => WatchInboxState::default(),
        Err(e) => return Err(e.into()),
    };
    let mut status = live.lock().unwrap();
    status.processed_count = journal.hashes.len();
    status.quarantined_count = journal.failed_hashes.len();
    result.map(|_| ())
}

fn enrich(
    meeting: &Meeting,
    settings: &AppSettings,
    summary: bool,
    cancel: &Cancellation,
    cloud: &cloud_worker::CloudWorker,
) -> Result<()> {
    let meta = meeting.read_meta()?;
    if settings.enable_itn {
        import_worker::normalize(meeting)?;
    }
    let result = (|| -> Result<()> {
        if summary && !cancel.is_cancelled() {
            let config = policy_config(settings)?;
            let selected = config.select_scenario(meta.mode, llm::Scenario::Summary, None)?;
            let provider = llm::create_summary_provider(selected, meta.mode, cancel.clone(), None)?;
            let id = meta.template.as_deref().unwrap_or("general");
            let template = llm::Template::load(&settings.library, id)?;
            llm::enhance_meeting_if_unedited(
                meeting,
                id,
                &template,
                provider.as_ref(),
                &mut |_| {},
            )?;
        }
        Ok(())
    })();
    cloud.schedule(Some(meta.id), Duration::from_secs(2));
    result
}

#[tauri::command]
pub(crate) async fn pick_folder() -> Reply<Option<String>> {
    #[cfg(any(windows, target_os = "macos"))]
    return blocking(|| {
        Ok(rfd::FileDialog::new()
            .pick_folder()
            .map(|p| p.to_string_lossy().into_owned()))
    })
    .await;
    #[cfg(not(any(windows, target_os = "macos")))]
    Ok(None)
}

#[tauri::command]
pub(crate) fn watch_inbox_status(inbox: State<'_, Inbox>) -> Reply<Value> {
    serde_json::to_value(&*inbox.live.lock().unwrap()).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn save_watch_inbox(
    _app: tauri::AppHandle,
    state: State<'_, Shared>,
    inbox: State<'_, Inbox>,
    mut config: InboxConfig,
) -> Reply<Value> {
    let inbox = inbox.inner().clone();
    let (_, settings) = snapshot(&state)?;
    blocking(move || {
        config.folder = config.folder.filter(|f| !f.trim().is_empty());
        if config.enabled {
            config.checked_mode(&settings.managed_policy)?;
        }
        let mut status = inbox.live.lock().unwrap();
        config.save(&InboxConfig::path()?)?;
        status.config = config;
        status.last_error = None;
        let _ = inbox.wake.try_send(());
        Ok(serde_json::to_value(&*status)?)
    })
    .await
}

#[tauri::command]
pub(crate) async fn scan_watch_inbox_now(
    app: tauri::AppHandle,
    state: State<'_, Shared>,
    inbox: State<'_, Inbox>,
) -> Reply<Value> {
    let cloud = app.state::<cloud_worker::CloudWorker>().inner().clone();
    let shared = state.inner().clone();
    let live = inbox.live.clone();
    blocking(move || {
        scan(&live, &shared, &cloud, true)?;
        Ok(serde_json::to_value(&*live.lock().unwrap())?)
    })
    .await
}

command!(pub(crate) list_templates_detailed() -> Vec<Value>, |b| {
    b.service.list_templates_detailed()?.into_iter()
        .map(|detail| Ok(serde_json::to_value(detail)?)).collect()
});
command!(pub(crate) save_user_template(id: String, name: String, description: String, body: String) -> Value, |b| {
    Ok(serde_json::to_value(b.service.save_user_template(&id, &name, &description, &body)?)?)
});
command!(pub(crate) delete_user_template(id: String) -> (), |b| {
    b.service.delete_user_template(&id)
});
command!(pub(crate) duplicate_template(source_id: String, new_id: String, new_name: String) -> Value, |b| {
    Ok(serde_json::to_value(b.service.duplicate_template(&source_id, &new_id, &new_name)?)?)
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_counts_partial_success_quarantine_and_dedup() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let state_dir = dir.join("state");
        let live = Live::default();
        let stop = StopHandle::default();
        let watch = WatchInboxConfig {
            watch_dir: dir.into(),
            processed_dir: None,
            folder: None,
            mode: Mode::Local,
            template: None,
            auto_summary: false,
            stability_ms: 0,
        };
        fs::write(dir.join("a.wav"), "good")?;
        fs::write(dir.join("bad.mp3"), "bad")?;
        let mut attempts = 0;
        for _ in 0..3 {
            assert!(
                scan_and_count(&watch, &state_dir, &live, &stop, |source| {
                    let ImportSource::UntrustedFile(path) = source else {
                        panic!("watch folder must use native-only decoding");
                    };
                    attempts += 1;
                    ensure!(path.ends_with("a.wav"), "decode");
                    Ok(())
                })
                .is_err()
            );
        }
        assert_eq!(attempts, 4);
        assert!(dir.join("processed/a.wav").exists());
        assert!(dir.join("failed/bad.mp3").exists());
        fs::write(dir.join("copy.wav"), "good")?;
        scan_and_count(&watch, &state_dir, &live, &stop, |_| panic!("duplicate"))?;
        let status = live.lock().unwrap();
        assert_eq!(status.last_file.as_deref(), Some("bad.mp3"));
        assert_eq!((status.processed_count, status.quarantined_count), (1, 1));
        Ok(())
    }

    #[test]
    fn config_round_trip_is_separate_from_app_settings() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config/watch-inbox.toml");
        assert_eq!(InboxConfig::load(&path)?, InboxConfig::default());
        let mut cfg = InboxConfig {
            enabled: true,
            watch_dir: Some(temp.path().join("Входящие")),
            folder: Some("Teams/One".into()),
            mode: "hybrid".into(),
            auto_summary: true,
            interval_secs: 17,
        };
        assert!(cfg.save(&path).is_err());
        fs::create_dir(cfg.watch_dir.as_ref().unwrap())?;
        cfg.save(&path)?;
        assert_eq!(InboxConfig::load(&path)?, cfg);
        assert!(!path.with_file_name("app.toml").exists());
        let status = serde_json::to_value(Status {
            config: cfg.clone(),
            ..Default::default()
        })?;
        assert_eq!(status["watch_dir"], json!(cfg.watch_dir));
        assert_eq!(status["interval_secs"], 17);
        assert_eq!(status["running"], false);
        assert_eq!(status["last_scan_at"], Value::Null);
        cfg.enabled = false;
        cfg.watch_dir = None;
        cfg.save(&path)?;
        assert_eq!(InboxConfig::load(&path)?, cfg);
        cfg.interval_secs = 0;
        assert!(cfg.save(&path).is_err());
        assert_eq!(InboxConfig::load(&path)?.interval_secs, 17);
        fs::write(&path, "enabled = true\nmode = 'invalid'")?;
        assert!(InboxConfig::load(&path).is_err());
        Ok(())
    }

    #[test]
    fn policy_checks_meeting_mode_and_actual_import_asr() -> Result<()> {
        let mut policy = ManagedPolicy {
            force_local_mode: Some(true),
            allowed_asr_modes: Some(vec!["local".into()]),
            ..Default::default()
        };
        let local = InboxConfig::default();
        let hybrid = InboxConfig {
            mode: "hybrid".into(),
            ..Default::default()
        };
        assert_eq!(local.checked_mode(&policy)?, Mode::Local);
        assert!(hybrid.checked_mode(&policy).is_err());
        policy.force_local_mode = None;
        assert_eq!(hybrid.checked_mode(&policy)?, Mode::Hybrid);
        for denied in [vec![], vec!["remote".into()]] {
            policy.allowed_asr_modes = Some(denied);
            assert!(local.checked_mode(&policy).is_err());
            assert!(hybrid.checked_mode(&policy).is_err());
        }
        Ok(())
    }
}
