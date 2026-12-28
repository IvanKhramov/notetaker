//! Recording diagnostics and local, revision-checked vocabulary replay.
use super::*;
use notetaker_core::replay::{replay_library, replay_meeting};
use notetaker_pipeline::browser_ingest::{
    NATIVE_HOST_NAME, install_native_host_manifests, installed_manifest_paths,
    pending_browser_recordings,
};
use notetaker_runtime::{
    browser_extension::{
        default_extension_dir, extract_extension_to, inspect_extension_dir,
        write_extension_zip_in_dir,
    },
    invariants::{InvariantSnapshot, evaluate_invariants},
    process::{Kind, max_worker_rss_bytes},
    recording::available_space,
};
use std::{fs, io::ErrorKind, path::Path, time::SystemTime};

#[derive(Clone, Default)]
pub(crate) struct RecordingCache(Arc<Mutex<Option<ActiveMeeting>>>);

struct ActiveMeeting {
    id: Uuid,
    meeting: Meeting,
    speaker_check: Option<(SystemTime, bool)>,
}

impl ActiveMeeting {
    fn has_speakers(&mut self) -> Result<bool> {
        let modified = fs::metadata(self.meeting.path().join("transcript.json"))?.modified()?;
        if let Some((cached, present)) = self.speaker_check
            && cached == modified
        {
            return Ok(present);
        }
        let meta = self.meeting.read_meta()?;
        ensure!(meta.id == self.id, "Встреча заменена во время записи");
        let present = meta.calendar_event.is_some_and(|event| {
            event
                .attendees
                .iter()
                .any(|participant| !participant.label().trim().is_empty())
        }) || self
            .meeting
            .read_transcript()?
            .speaker_identities()
            .any(|(_, speaker)| !speaker.name.trim().is_empty());
        self.speaker_check = Some((modified, present));
        Ok(present)
    }
}

#[tauri::command]
pub(crate) async fn runtime_invariants(
    state: State<'_, Shared>,
    cache: State<'_, RecordingCache>,
) -> Reply<Value> {
    let shared = state.inner().clone();
    let cache = cache.inner().clone();
    blocking(move || {
        let (library, status) = {
            let mut backend = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
            (backend.library.clone(), backend.poll_meeting())
        };
        runtime_report(&library, &status, &cache)
    })
    .await
}

fn runtime_report(
    library: &Library,
    status: &RecordingStateDto,
    cache: &RecordingCache,
) -> Result<Value> {
    const MIB: u64 = 1024 * 1024;
    let mut snapshot = InvariantSnapshot {
        recording_active: status.phase == RecordingPhase::Recording,
        recording_elapsed_secs: status.elapsed_ms / 1000,
        mic_level: status.mic_level,
        system_level: status.system_level,
        free_disk_mb: available_space(library.root()).ok().map(|v| v / MIB),
        asr_rss_mb: max_worker_rss_bytes(Kind::Asr).map(|v| v / MIB),
        // An unreadable inbox must not suppress recording health checks.
        // The settings command below reports the underlying error.
        browser_pending_packets: pending_browser_recordings(library.root())
            .map_or(0, |queue| queue.pending_packets),
        ..Default::default()
    };
    let mut active = cache
        .0
        .lock()
        .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
    if snapshot.recording_active
        && let Some(id) = status.meeting_id
    {
        if active.as_ref().is_none_or(|entry| {
            entry.id != id || entry.meeting.path().parent() != Some(library.root())
        }) {
            *active = Some(ActiveMeeting {
                id,
                meeting: lookup(library, id)?,
                speaker_check: None,
            });
        }
        let entry = active.as_mut().expect("recording cache initialized");
        let meeting = &entry.meeting;
        // The capture worker writes mono 16-bit PCM WAVs. Opus files already
        // have headers before the first frame, and WAV lengths finalize on close.
        let work = meeting.path().join("audio/.work");
        for name in ["mic.wav", "system.wav"] {
            let metadata = match fs::metadata(work.join(name)) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            snapshot.pcm_bytes_written += metadata.len().saturating_sub(44);
            // The newest capture write is the available liveness signal. Windows
            // can defer file timestamps until close, so do not infer age there.
            #[cfg(unix)]
            if let Ok(modified) = metadata.modified()
                && let Ok(age) = modified.elapsed()
            {
                let secs = age.as_secs();
                snapshot.last_heartbeat_age_secs = Some(
                    snapshot
                        .last_heartbeat_age_secs
                        .map_or(secs, |prev| prev.min(secs)),
                );
            }
        }
        if snapshot.recording_elapsed_secs > 30 {
            snapshot.has_speaker_names = entry.has_speakers()?;
        }
    } else {
        *active = None;
    }
    Ok(serde_json::to_value(evaluate_invariants(&snapshot))?)
}

#[tauri::command]
pub(crate) async fn browser_bridge_status(state: State<'_, Shared>) -> Reply<Value> {
    let lib = library(&state)?;
    blocking(move || {
        let ext_dir = default_extension_dir()?;
        bridge_status(&lib, installed_manifest_paths()?, &ext_dir)
    })
    .await
}

fn bridge_status(lib: &Library, manifests: Vec<PathBuf>, extension_dir: &Path) -> Result<Value> {
    let queue = pending_browser_recordings(lib.root())?;
    let ext = inspect_extension_dir(extension_dir);
    Ok(json!({
        "installed": !manifests.is_empty(),
        "manifests": manifests,
        "active_recordings": queue.active_recordings,
        "pending_packets": queue.pending_packets,
        "total_bytes": queue.total_bytes,
        "host_name": NATIVE_HOST_NAME,
        "bundled_version": ext.bundled_version,
        "extension_dir": ext.dir,
        "extension_extracted": ext.extracted,
        "extension_version": ext.installed_version,
        "extension_up_to_date": ext.up_to_date,
    }))
}

#[tauri::command]
pub(crate) async fn extract_browser_extension(reveal: Option<bool>) -> Reply<Value> {
    blocking(move || {
        let dir = default_extension_dir()?;
        let report = extract_extension_to(&dir)?;
        let revealed = if reveal.unwrap_or(true) {
            notetaker_runtime::platform::open(&report.path).is_ok()
        } else {
            false
        };
        Ok(json!({
            "path": report.path,
            "version": report.version,
            "files_written": report.files_written,
            "revealed": revealed,
        }))
    })
    .await
}

#[tauri::command]
pub(crate) async fn open_browser_extension_dir() -> Reply<Value> {
    blocking(move || {
        let dir = default_extension_dir()?;
        if !inspect_extension_dir(&dir).extracted {
            extract_extension_to(&dir)?;
        }
        notetaker_runtime::platform::open(&dir)?;
        Ok(json!({ "path": dir }))
    })
    .await
}

#[tauri::command]
pub(crate) async fn save_browser_extension_zip(app: tauri::AppHandle) -> Reply<Value> {
    blocking(move || {
        let downloads = app.path().download_dir()?;
        let report = write_extension_zip_in_dir(&downloads)?;
        Ok(json!({
            "path": report.path,
            "version": report.version,
            "files_packed": report.files_packed,
            "bytes_written": report.bytes_written,
        }))
    })
    .await
}

#[tauri::command]
pub(crate) async fn install_browser_bridge(extension_id: String, browser: String) -> Reply<Value> {
    blocking(move || {
        // Only the CLI dispatches chrome-extension:// launches to the stdio host.
        let exe = notetaker_runtime::paths::current_sibling(&format!(
            "notetaker{}",
            std::env::consts::EXE_SUFFIX
        ))?;
        let manifests = install_native_host_manifests(&extension_id, &browser, &exe)?;
        Ok(json!({
            "installed": true, "manifests": manifests, "registry_updated": cfg!(windows)
        }))
    })
    .await
}

#[tauri::command]
pub(crate) async fn summary_verification(
    state: State<'_, Shared>,
    id: Uuid,
) -> Reply<Option<llm::SummaryVerification>> {
    let lib = library(&state)?;
    blocking(move || llm::read_summary_verification(&lookup(&lib, id)?)).await
}

#[tauri::command]
pub(crate) async fn replay_meeting_vocabulary(state: State<'_, Shared>, id: Uuid) -> Reply<Value> {
    let (library, settings) = snapshot(&state)?;
    blocking(move || replay_one(&library, &settings, id)).await
}

#[tauri::command]
pub(crate) async fn replay_library_vocabulary(
    state: State<'_, Shared>,
    folder: Option<String>,
) -> Reply<Value> {
    let (library, settings) = snapshot(&state)?;
    blocking(move || replay_scope(&library, &settings, folder.as_deref())).await
}

fn replay_one(library: &Library, settings: &AppSettings, id: Uuid) -> Result<Value> {
    let meeting = lookup(library, id)?;
    let vocabulary = Vocabulary::load_for_folder(
        &settings.vocabulary,
        library.root(),
        meeting.read_meta()?.folder.as_deref(),
        &settings.vocabulary_presets,
    )?;
    let mut report = replay_meeting(&meeting, &vocabulary, settings.enable_itn)?;
    if report.meetings_updated > 0 {
        library.reindex_incremental()?;
        report.reindexed = true;
    }
    Ok(serde_json::to_value(report)?)
}

fn replay_scope(library: &Library, settings: &AppSettings, folder: Option<&str>) -> Result<Value> {
    Ok(serde_json::to_value(replay_library(
        library,
        folder,
        &settings.vocabulary,
        &settings.vocabulary_presets,
        settings.enable_itn,
    )?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_core::{Channel, Segment, Source, SpeakerId, folders::FolderSettings};

    #[test]
    fn browser_bridge_status_and_invariants_include_stopped_recordings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let ext_dir = root.path().join("chrome-extension");
        let bundled = notetaker_runtime::browser_extension::bundled_version();
        assert_eq!(
            bridge_status(&lib, vec![], &ext_dir)?,
            json!({
                "installed": false, "manifests": [], "active_recordings": 0,
                "pending_packets": 0, "total_bytes": 0, "host_name": "com.notetaker.browser_bridge",
                "bundled_version": bundled,
                "extension_dir": ext_dir,
                "extension_extracted": false,
                "extension_version": Value::Null,
                "extension_up_to_date": false,
            })
        );
        let report = extract_extension_to(&ext_dir)?;
        assert_eq!(report.version, bundled);
        let extracted_status = bridge_status(&lib, vec![], &ext_dir)?;
        assert_eq!(extracted_status["extension_extracted"], true);
        assert_eq!(extracted_status["extension_up_to_date"], true);
        assert_eq!(extracted_status["extension_version"], bundled);

        let batch = serde_json::to_vec(&json!({
            "v": 2, "type": "batch", "recordingId": "call-1", "host": "meet.example.org",
            "startedAtMs": 1000, "packets": [
                {"order": 1, "kind": "audio", "trackId": "r_1", "ts": 1000,
                 "latestTs": 1003, "sampleRate": 16000, "pcmBase64": "AQAC".repeat(32)},
                {"order": 2, "kind": "stop", "trackId": "", "ts": 1003,
                 "latestTs": 1003, "sampleRate": 16000}
            ]
        }))?;
        let mut frame = (batch.len() as u32).to_le_bytes().to_vec();
        frame.extend(batch);
        notetaker_pipeline::browser_ingest::serve_native_messaging(
            lib.root(),
            frame.as_slice(),
            std::io::sink(),
        )?;
        let status = bridge_status(&lib, vec!["host.json".into()], &ext_dir)?;
        assert_eq!(status["installed"], true);
        assert_eq!(status["manifests"], json!(["host.json"]));
        assert_eq!(status["active_recordings"], 0);
        assert_eq!(status["pending_packets"], 2);
        assert!(status["total_bytes"].as_u64().unwrap() >= 96);
        let report = runtime_report(&lib, &Default::default(), &Default::default())?;
        assert!(
            report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["code"] == "browser_queue_pending"
                    && issue["detail"].as_str().unwrap().contains('2'))
        );
        Ok(())
    }

    #[test]
    fn install_browser_bridge_rejects_invalid_extension_id_and_browser() {
        for (id, browser, reason) in [
            ("abcdefghijklmnopabcdefghijklmnox", "chrome", "extension ID"),
            ("abcdefghijklmnopabcdefghijklmnop", "firefox", "browser"),
        ] {
            let error =
                tauri::async_runtime::block_on(install_browser_bridge(id.into(), browser.into()))
                    .unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn verification_is_optional_and_rejects_untyped_json() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = lib.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        assert!(llm::read_summary_verification(&meeting)?.is_none());
        let path = meeting.path().join("summary-verification.json");
        let verification = json!({"claims":[{"supported":true,"sources":[1,2]}]});
        fs::write(&path, serde_json::to_vec(&verification)?)?;
        assert!(llm::read_summary_verification(&meeting).is_err());
        fs::write(path, b"{")?;
        assert!(llm::read_summary_verification(&meeting).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn verification_cannot_read_another_meetings_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = lib.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        let other = lib.create_meeting(MeetingMeta::new("Итоги", Utc::now()))?;
        std::os::unix::fs::symlink(
            other.path().join("transcript.json"),
            meeting.path().join("summary-verification.json"),
        )?;
        assert!(llm::read_summary_verification(&meeting).is_err());
        Ok(())
    }

    #[test]
    fn runtime_report_serializes_live_pcm_and_speaker_checks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meta = MeetingMeta::new("Запись", Utc::now());
        let status = RecordingStateDto {
            phase: RecordingPhase::Recording,
            meeting_id: Some(meta.id),
            elapsed_ms: 31_000,
            system_level: 0.5,
            ..Default::default()
        };
        let meeting = lib.create_meeting(meta)?;
        let cache = RecordingCache::default();
        let work = meeting.path().join("audio/.work");
        fs::create_dir(&work)?;
        fs::write(work.join("mic.wav"), [0; 44])?;
        #[cfg(unix)]
        fs::File::open(work.join("mic.wav"))?
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(20))?;
        let report = runtime_report(&lib, &status, &cache)?;
        assert_eq!(report["healthy"], false);
        assert!(report["summary"].is_string());
        let issues = report["issues"].as_array().unwrap();
        assert_eq!(issues[0]["code"], "silent_recording_with_active_level");
        assert_eq!(issues[0]["severity"], "error");
        assert!(issues[0]["action_hint"].is_string());
        assert_eq!(issues[1]["code"], "missing_speaker_names");
        #[cfg(unix)]
        assert_eq!(issues[2]["code"], "stale_status_heartbeat");
        // A second scan or transcript read would fail. The unchanged mtime
        // should reuse both the resolved path and the speaker result.
        let transcript = meeting.path().join("transcript.json");
        let saved = fs::read(&transcript)?;
        let modified = fs::metadata(&transcript)?.modified()?;
        fs::write(&transcript, b"{")?;
        fs::File::options()
            .write(true)
            .open(&transcript)?
            .set_modified(modified)?;
        let meta = meeting.path().join("meta.yaml");
        let hidden = meeting.path().join("hidden.yaml");
        fs::rename(&meta, &hidden)?;
        runtime_report(&lib, &status, &cache)?;
        fs::rename(&hidden, &meta)?;
        fs::write(&transcript, saved)?;
        fs::write(work.join("system.wav"), [0; 46])?;
        meeting.update_transcript(|transcript| {
            transcript.rename_speaker("S1", "Анна");
        })?;
        fs::File::options()
            .write(true)
            .open(&transcript)?
            .set_modified(modified + Duration::from_secs(2))?;
        let report = runtime_report(&lib, &status, &cache)?;
        assert!(
            report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .all(
                    |issue| issue["code"] != "silent_recording_with_active_level"
                        && issue["code"] != "missing_speaker_names"
                        && issue["code"] != "stale_status_heartbeat"
                )
        );
        Ok(())
    }

    fn create_meeting(lib: &Library, folder: &str) -> Result<Meeting> {
        let mut meta = MeetingMeta::new("План", Utc::now());
        meta.folder = Some(folder.into());
        let meeting = lib.create_meeting(meta)?;
        meeting.update_transcript(|transcript| {
            for edited in [false, true] {
                transcript.segments.push(Segment {
                    id: Uuid::new_v4(),
                    speaker: SpeakerId("S1".into()),
                    channel: Channel::Mic,
                    start_ms: 0,
                    end_ms: 100,
                    text: "кубер".into(),
                    source: Source::Final,
                    edited,
                    lang: None,
                });
            }
        })?;
        Ok(meeting)
    }

    #[test]
    fn replay_preserves_manual_edits_and_only_reindexes_changes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = create_meeting(&lib, "Команда")?;
        let meta = meeting.read_meta()?;
        let before = meeting.read_transcript()?;
        let settings = AppSettings {
            vocabulary: "Kubernetes = кубер".into(),
            ..Default::default()
        };
        lib.reindex_incremental()?;
        assert!(lib.search("Kubernetes", 10)?.is_empty());
        let run = || replay_one(&lib, &settings, meta.id);
        assert_eq!(
            run()?,
            json!({
                "meetings_scanned":1, "meetings_updated":1, "segments_updated":1,
                "edited_segments_preserved":1, "reindexed":true
            })
        );
        let after = meeting.read_transcript()?;
        assert_eq!(after.segments[0].text, "Kubernetes");
        assert!(!after.segments[0].edited);
        assert_eq!(after.segments[1], before.segments[1]);
        assert_eq!(lib.search("Kubernetes", 10)?[0].meeting_id, meta.id);
        assert_eq!(
            run()?,
            json!({
                "meetings_scanned":1, "meetings_updated":0, "segments_updated":0,
                "edited_segments_preserved":1, "reindexed":false
            })
        );
        Ok(())
    }

    #[test]
    fn both_replay_commands_resolve_folder_presets_and_itn_from_raw() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = create_meeting(&lib, "Team")?;
        let id = meeting.read_meta()?.id;
        let mut folders = lib.load_folders()?;
        folders.value.insert(
            "Team".into(),
            FolderSettings {
                vocabulary: "Deckhouse".into(),
                ..Default::default()
            },
        );
        lib.save_folders(&folders.value, folders.revision)?;
        let raw = json!({"version":1, "tracks":[{
            "channel":"mic",
            "base_words":[
                {"w":"декхаус","t0_ms":0,"t1_ms":20},
                {"w":"докер","t0_ms":20,"t1_ms":40},
                {"w":"5","t0_ms":40,"t1_ms":60},
                {"w":"процентов","t0_ms":60,"t1_ms":80}
            ],
            "donor_words":[{"w":"deckhouse","t0_ms":0,"t1_ms":20}]
        }]});
        fs::write(meeting.path().join("asr-raw.json"), raw.to_string())?;
        let mut settings = AppSettings {
            vocabulary_presets: vec!["it-devops".into()],
            enable_itn: true,
            ..Default::default()
        };
        replay_one(&lib, &settings, id)?;
        assert_eq!(
            meeting.read_transcript()?.segments[0].text,
            "Deckhouse Docker 5%"
        );
        settings.enable_itn = false;
        replay_scope(&lib, &settings, Some("Team"))?;
        assert_eq!(
            meeting.read_transcript()?.segments[0].text,
            "Deckhouse Docker 5 процентов"
        );
        Ok(())
    }

    #[test]
    fn library_replay_respects_subtree_and_effective_folder_vocabulary() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let team = create_meeting(&lib, "Team")?;
        let child = create_meeting(&lib, "Team/A")?;
        let other = create_meeting(&lib, "Teamwork")?;
        let mut folders = lib.load_folders()?;
        folders.value.insert(
            "Team/A".into(),
            FolderSettings {
                vocabulary: "Kubernetes = кубер".into(),
                ..Default::default()
            },
        );
        lib.save_folders(&folders.value, folders.revision)?;
        let settings = AppSettings {
            vocabulary: "K8s = кубер".into(),
            ..Default::default()
        };
        let report = replay_scope(&lib, &settings, Some("Team"))?;
        assert_eq!(report["meetings_scanned"], 2);
        assert_eq!(report["meetings_updated"], 2);
        assert_eq!(report["edited_segments_preserved"], 2);
        assert_eq!(team.read_transcript()?.segments[0].text, "K8s");
        assert_eq!(child.read_transcript()?.segments[0].text, "Kubernetes");
        assert_eq!(other.read_transcript()?.segments[0].text, "кубер");
        let all = replay_scope(&lib, &settings, None)?;
        assert_eq!(all["meetings_scanned"], 3);
        assert_eq!(all["meetings_updated"], 1);
        assert_eq!(other.read_transcript()?.segments[0].text, "K8s");
        Ok(())
    }
}
