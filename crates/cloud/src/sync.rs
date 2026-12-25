use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use notetaker_core::{
    ExportArtifact, Library, Mode, build_library_artifacts, build_meeting_artifacts,
};
use notetaker_llm::{Cancellation, CredentialStore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    config::{CloudConfig, CloudProviderKind, CloudTargetConfig},
    gdrive::GoogleDriveClient,
    oauth::{
        DeviceCodePrompt, OAuthEndpoints, authorize_via_browser, authorize_via_device_code,
        delete_tokens, has_stored_tokens, resolve_client_credentials, valid_access_token,
    },
    provider::{AccountInfo, CloudStorage},
    yandex::YandexDiskClient,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncedFileState {
    pub sha256: String,
    pub remote_id: String,
    pub uploaded_at: DateTime<Utc>,
    pub size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncManifest {
    #[serde(default)]
    pub files: BTreeMap<String, SyncedFileState>,
    #[serde(default)]
    pub folder_ids: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_uploaded: usize,
    #[serde(default)]
    pub last_skipped: usize,
    #[serde(default)]
    pub last_skipped_local: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncProgress {
    pub target_id: String,
    pub completed: usize,
    pub total: usize,
    pub current_path: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncReport {
    pub target_id: String,
    pub uploaded: usize,
    pub skipped_unchanged: usize,
    pub skipped_local: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetStatusSummary {
    pub target: CloudTargetConfig,
    pub authorized: bool,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub synced_files: usize,
    pub last_uploaded: usize,
    pub last_skipped_local: usize,
}

pub fn manifest_path(library: &Library, target_id: &str) -> Result<PathBuf> {
    let dir = library.local_state_dir().join("cloud-sync");
    fs::create_dir_all(&dir)?;
    let safe_id: String = target_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(dir.join(format!("{safe_id}.json")))
}

pub fn load_manifest(library: &Library, target_id: &str) -> Result<SyncManifest> {
    let path = manifest_path(library, target_id)?;
    match fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SyncManifest::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_manifest(library: &Library, target_id: &str, manifest: &SyncManifest) -> Result<()> {
    let path = manifest_path(library, target_id)?;
    let parent = path.parent().context("sync manifest parent missing")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&serde_json::to_vec_pretty(manifest)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

pub fn target_status(
    library: &Library,
    target: &CloudTargetConfig,
    store: &dyn CredentialStore,
) -> TargetStatusSummary {
    let manifest = load_manifest(library, &target.id).unwrap_or_default();
    TargetStatusSummary {
        target: target.clone(),
        authorized: has_stored_tokens(store, &target.id),
        last_sync_at: manifest.last_sync_at,
        last_error: manifest.last_error,
        synced_files: manifest.files.len(),
        last_uploaded: manifest.last_uploaded,
        last_skipped_local: manifest.last_skipped_local,
    }
}

/// Interactive browser OAuth authorization for a cloud target, followed by account verification.
pub fn authorize_target_in_browser(
    target: &mut CloudTargetConfig,
    store: &dyn CredentialStore,
    cancel: &Cancellation,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<AccountInfo> {
    authorize_target_with_prompt(target, store, cancel, open_browser, |_| {})
}

/// Interactive browser OAuth authorization with optional device-code UI callback
/// (invoked for Yandex Disk Device Flow before opening the browser).
pub fn authorize_target_with_prompt(
    target: &mut CloudTargetConfig,
    store: &dyn CredentialStore,
    cancel: &Cancellation,
    open_browser: impl FnOnce(&str) -> Result<()>,
    on_device_code: impl FnOnce(&DeviceCodePrompt),
) -> Result<AccountInfo> {
    let endpoints = OAuthEndpoints::for_provider(target.provider);
    let creds = resolve_client_credentials(
        target.provider,
        &target.id,
        target.oauth_client_id.as_deref(),
        store,
    )?;
    let token = if endpoints.device_code_url.is_some() {
        authorize_via_device_code(&target.id, &creds, &endpoints, store, cancel, |prompt| {
            on_device_code(prompt);
            open_browser(&prompt.verification_url_complete())
        })?
    } else {
        authorize_via_browser(
            target.provider,
            &target.id,
            &creds,
            &endpoints,
            store,
            cancel,
            Duration::from_secs(300),
            open_browser,
        )?
    };
    let mut client = build_storage_client(target, token.access_token, None, HashMap::new(), None)?;
    let info = client.account_info()?;
    target.account = Some(info.account.clone());
    if target.label == target.provider.display_name() {
        target.label = format!("{} ({})", target.provider.display_name(), info.account);
    }
    Ok(info)
}

pub fn disconnect_target(
    library: &Library,
    config: &mut CloudConfig,
    target_id: &str,
    store: &dyn CredentialStore,
) -> Result<()> {
    delete_tokens(store, target_id)?;
    config.remove_target(target_id);
    if let Ok(path) = manifest_path(library, target_id)
        && path.exists()
    {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

enum StorageBackend {
    Yandex(YandexDiskClient),
    GDrive(GoogleDriveClient),
}

impl StorageBackend {
    fn folder_cache(&self) -> Option<&HashMap<String, String>> {
        match self {
            Self::Yandex(_) => None,
            Self::GDrive(c) => Some(c.folder_cache()),
        }
    }
}

impl CloudStorage for StorageBackend {
    fn account_info(&mut self) -> Result<AccountInfo> {
        match self {
            Self::Yandex(c) => c.account_info(),
            Self::GDrive(c) => c.account_info(),
        }
    }
    fn ensure_dir(&mut self, full_remote_dir: &str) -> Result<String> {
        match self {
            Self::Yandex(c) => c.ensure_dir(full_remote_dir),
            Self::GDrive(c) => c.ensure_dir(full_remote_dir),
        }
    }
    fn upload_file(
        &mut self,
        parent_id: &str,
        full_remote_path: &str,
        file_name: &str,
        mime_type: &str,
        existing_remote_id: Option<&str>,
        content: &notetaker_core::ArtifactContent,
    ) -> Result<crate::provider::UploadResult> {
        match self {
            Self::Yandex(c) => c.upload_file(
                parent_id,
                full_remote_path,
                file_name,
                mime_type,
                existing_remote_id,
                content,
            ),
            Self::GDrive(c) => c.upload_file(
                parent_id,
                full_remote_path,
                file_name,
                mime_type,
                existing_remote_id,
                content,
            ),
        }
    }
}

fn build_storage_client(
    target: &CloudTargetConfig,
    access_token: String,
    api_base_override: Option<String>,
    folder_cache: HashMap<String, String>,
    refresh_fn: Option<Box<dyn FnMut() -> Result<String>>>,
) -> Result<StorageBackend> {
    match target.provider {
        CloudProviderKind::YandexDisk => Ok(StorageBackend::Yandex(YandexDiskClient::new(
            access_token,
            api_base_override,
            refresh_fn,
        )?)),
        CloudProviderKind::GoogleDrive => Ok(StorageBackend::GDrive(GoogleDriveClient::new(
            access_token,
            api_base_override,
            refresh_fn,
            folder_cache,
        )?)),
    }
}

fn split_remote_path(root: &str, rel: &str) -> (String, String, String) {
    let clean_root = root.trim().trim_matches('/');
    let clean_rel = rel.trim().trim_matches('/');
    let full = if clean_root.is_empty() {
        clean_rel.to_owned()
    } else {
        format!("{clean_root}/{clean_rel}")
    };
    match full.rsplit_once('/') {
        Some((dir, name)) => (dir.to_owned(), name.to_owned(), full),
        None => (String::new(), full.clone(), full),
    }
}

/// Counts physical export files (including each representation and global rollups).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PreviewCategory {
    pub count: usize,
    pub bytes: u64,
}

/// Full first-sync disclosure, before manifest deduplication.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncPreviewDto {
    pub meetings: usize,
    pub included_local: usize,
    pub skipped_local: usize,
    pub sample_titles: Vec<String>,
    pub total_bytes: u64,
    pub total_files: usize,
    pub summaries: PreviewCategory,
    pub transcripts: PreviewCategory,
    pub notes: PreviewCategory,
    pub chats: PreviewCategory,
    pub tasks: PreviewCategory,
    pub analyses: PreviewCategory,
    pub attachments: PreviewCategory,
    pub audio_files: PreviewCategory,
    pub ai_bundles: PreviewCategory,
    pub bookmarks: PreviewCategory,
    pub metadata: PreviewCategory,
}

/// Build the exact upload payload locally. No credentials, network or sync state required.
pub fn preview_sync_plan(
    library: &Library,
    target: &CloudTargetConfig,
    user_name: &str,
) -> Result<SyncPreviewDto> {
    let (files, skipped_local) = collect_artifacts(library, target, user_name, None)?;
    let mut preview = SyncPreviewDto {
        skipped_local,
        total_files: files.len(),
        ..Default::default()
    };
    for file in files {
        let path = file.relative_path.as_str();
        if path == "manifest.json" {
            #[derive(Deserialize)]
            struct Manifest {
                meetings: Vec<notetaker_core::LibraryManifestEntry>,
            }
            let notetaker_core::ArtifactContent::Bytes(bytes) = &file.content else {
                anyhow::bail!("Expected an in-memory export manifest");
            };
            let manifest: Manifest = serde_json::from_slice(bytes)?;
            preview.meetings = manifest.meetings.len();
            preview.included_local = manifest
                .meetings
                .iter()
                .filter(|m| m.mode == Mode::Local)
                .count();
            preview.sample_titles = manifest
                .meetings
                .into_iter()
                .take(5)
                .map(|m| m.title)
                .collect();
        }
        // Classify directories first, so an attachment called tasks.json stays an attachment.
        let mut parts = path.split('/');
        let kind = match parts.next() {
            Some("meetings") => parts.nth(1),
            Some("_global") => parts.next(),
            _ => None,
        };
        let category = match kind.unwrap_or_default() {
            "summary.md" => &mut preview.summaries,
            "transcript.md" | "transcript.json" => &mut preview.transcripts,
            "notes.md" => &mut preview.notes,
            "chat.md" | "chat.json" | "chats.md" | "chats.json" => &mut preview.chats,
            "tasks.md" | "tasks.json" => &mut preview.tasks,
            "analyses" => &mut preview.analyses,
            "attachments" => &mut preview.attachments,
            "audio" => &mut preview.audio_files,
            "bundle.md" | "bundle.json" => &mut preview.ai_bundles,
            "bookmarks.md" => &mut preview.bookmarks,
            _ => &mut preview.metadata,
        };
        category.count += 1;
        category.bytes += file.size;
        preview.total_bytes += file.size;
    }
    Ok(preview)
}

fn collect_artifacts(
    library: &Library,
    target: &CloudTargetConfig,
    user_name: &str,
    meeting_id: Option<Uuid>,
) -> Result<(Vec<ExportArtifact>, usize)> {
    if let Some(id) = meeting_id {
        let mut found = None;
        for (m, meta) in library.list_meetings_with_meta()? {
            if meta.id == id {
                found = Some((m, meta));
                break;
            }
        }
        let Some((meeting, meta)) = found else {
            return Ok((Vec::new(), 0));
        };
        if meta.mode == Mode::Local && !target.include_local {
            return Ok((Vec::new(), 1));
        }
        if !target.folders.is_empty()
            && !meta
                .folder
                .as_deref()
                .is_some_and(|f| target.folders.iter().any(|w| w == f))
        {
            return Ok((Vec::new(), 0));
        }
        let artifacts = build_meeting_artifacts(&meeting, &target.selection, user_name)?;
        Ok((artifacts, 0))
    } else {
        let plan = build_library_artifacts(
            library,
            &target.selection,
            target.include_local,
            &target.folders,
            user_name,
        )?;
        Ok((plan.artifacts, plan.skipped_local))
    }
}

/// Synchronizes selected artifacts to a cloud target with SHA-256 deduplication.
#[allow(clippy::too_many_arguments)]
pub fn sync_target_with_client(
    library: &Library,
    target: &CloudTargetConfig,
    storage: &mut dyn CloudStorage,
    folder_cache_snapshot: Option<&HashMap<String, String>>,
    user_name: &str,
    meeting_id: Option<Uuid>,
    dry_run: bool,
    cancel: &Cancellation,
    mut on_progress: impl FnMut(&SyncProgress),
) -> Result<SyncReport> {
    let mut manifest = load_manifest(library, &target.id)?;
    let (artifacts, skipped_local) = collect_artifacts(library, target, user_name, meeting_id)?;
    let mut report = SyncReport {
        target_id: target.id.clone(),
        skipped_local,
        ..Default::default()
    };

    let mut pending = Vec::new();
    for artifact in artifacts {
        let unchanged = manifest
            .files
            .get(&artifact.relative_path)
            .is_some_and(|prev| prev.sha256 == artifact.sha256);
        if unchanged {
            report.skipped_unchanged += 1;
        } else {
            pending.push(artifact);
        }
    }

    if dry_run {
        report.uploaded = pending.len();
        return Ok(report);
    }

    let total = pending.len();
    let root = target.normalized_remote_root();
    for (idx, artifact) in pending.into_iter().enumerate() {
        ensure!(!cancel.is_cancelled(), "Синхронизация отменена");
        on_progress(&SyncProgress {
            target_id: target.id.clone(),
            completed: idx,
            total,
            current_path: artifact.relative_path.clone(),
        });
        let (dir, name, full_path) = split_remote_path(&root, &artifact.relative_path);
        let existing_id = manifest
            .files
            .get(&artifact.relative_path)
            .map(|f| f.remote_id.clone());

        let result = storage.ensure_dir(&dir).and_then(|parent_id| {
            storage.upload_file(
                &parent_id,
                &full_path,
                &name,
                &artifact.mime_type,
                existing_id.as_deref(),
                &artifact.content,
            )
        });

        match result {
            Ok(uploaded) => {
                manifest.files.insert(
                    artifact.relative_path.clone(),
                    SyncedFileState {
                        sha256: artifact.sha256,
                        remote_id: uploaded.remote_id,
                        uploaded_at: Utc::now(),
                        size: artifact.size,
                    },
                );
                report.uploaded += 1;
            }
            Err(err) => {
                report.failed += 1;
                report
                    .errors
                    .push(format!("{}: {err:#}", artifact.relative_path));
            }
        }
    }

    if let Some(cache) = folder_cache_snapshot {
        for (k, v) in cache {
            manifest.folder_ids.insert(k.clone(), v.clone());
        }
    }
    manifest.last_sync_at = Some(Utc::now());
    manifest.last_uploaded = report.uploaded;
    manifest.last_skipped = report.skipped_unchanged;
    manifest.last_skipped_local = report.skipped_local;
    manifest.last_error = report.errors.first().cloned();
    save_manifest(library, &target.id, &manifest)?;

    on_progress(&SyncProgress {
        target_id: target.id.clone(),
        completed: total,
        total,
        current_path: String::new(),
    });
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
pub fn sync_target(
    library: &Library,
    target: &CloudTargetConfig,
    store: &dyn CredentialStore,
    user_name: &str,
    meeting_id: Option<Uuid>,
    dry_run: bool,
    cancel: &Cancellation,
    on_progress: impl FnMut(&SyncProgress),
) -> Result<SyncReport> {
    if dry_run {
        struct DryRunStorage;
        impl CloudStorage for DryRunStorage {
            fn account_info(&mut self) -> Result<AccountInfo> {
                unreachable!()
            }
            fn ensure_dir(&mut self, _: &str) -> Result<String> {
                unreachable!()
            }
            fn upload_file(
                &mut self,
                _: &str,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&str>,
                _: &notetaker_core::ArtifactContent,
            ) -> Result<crate::provider::UploadResult> {
                unreachable!()
            }
        }
        let mut dummy = DryRunStorage;
        return sync_target_with_client(
            library,
            target,
            &mut dummy,
            None,
            user_name,
            meeting_id,
            true,
            cancel,
            on_progress,
        );
    }

    let endpoints = OAuthEndpoints::for_provider(target.provider);
    let token = valid_access_token(
        target.provider,
        &target.id,
        target.oauth_client_id.as_deref(),
        &endpoints,
        store,
        false,
    )?;
    let manifest = load_manifest(library, &target.id)?;
    let folder_cache: HashMap<String, String> = manifest
        .folder_ids
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut backend = build_storage_client(target, token, None, folder_cache, None)?;
    let report = sync_target_with_client(
        library,
        target,
        &mut backend,
        None,
        user_name,
        meeting_id,
        false,
        cancel,
        on_progress,
    )?;
    if let Some(cache) = backend.folder_cache() {
        let mut updated = load_manifest(library, &target.id)?;
        for (k, v) in cache {
            updated.folder_ids.insert(k.clone(), v.clone());
        }
        save_manifest(library, &target.id, &updated)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    use notetaker_core::{ExportSelection, MeetingMeta};
    use notetaker_llm::CredentialNotFound;
    #[test]
    fn preview_matches_first_sync_without_leaking_local_titles() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        library
            .create_meeting(MeetingMeta::new("Private", Utc::now()))
            .unwrap();
        let mut meta = MeetingMeta::new("Public", Utc::now());
        meta.mode = Mode::Hybrid;
        meta.folder = Some("team".into());
        let meeting = library.create_meeting(meta).unwrap();
        use notetaker_core::{
            AnalysisRecord, Channel, ChatEntry, ChatHistoryScope, Segment, Source, SpeakerId,
        };
        let id = meeting.read_meta().unwrap().id;
        let mut transcript = meeting.read_transcript().unwrap();
        transcript.segments.push(Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("s1".into()),
            channel: Channel::Mic,
            start_ms: 0,
            end_ms: 300,
            text: "Hello".into(),
            source: Source::Final,
            edited: false,
            lang: None,
        });
        meeting.write_transcript(&transcript).unwrap();
        meeting
            .append_chat_entry(ChatEntry {
                id: Uuid::now_v7(),
                asked_at: Utc::now(),
                question: "Who?".into(),
                answer: "Alice".into(),
                mode: Mode::Hybrid,
                provider: None,
                model: None,
                scope: ChatHistoryScope::Meeting { id },
                citations: vec![],
            })
            .unwrap();
        meeting
            .save_analysis(&AnalysisRecord {
                id: Uuid::now_v7(),
                created_at: Utc::now(),
                title: "Actions".into(),
                prompt: "List".into(),
                preset: None,
                provider: "test".into(),
                model: String::new(),
                mode: Mode::Hybrid,
                scope: ChatHistoryScope::Meeting { id },
                meeting_ids: vec![id],
                included_sections: vec![],
                content: "Review".into(),
                file_name: String::new(),
            })
            .unwrap();
        meeting.write_notes("notes").unwrap();
        meeting
            .write_enhanced("- [ ] Task - Alice - завтра\n")
            .unwrap();
        fs::create_dir_all(meeting.path().join("attachments")).unwrap();
        fs::write(meeting.path().join("attachments/tasks.json"), b"123").unwrap();
        fs::write(meeting.mic_audio_path(), b"audio").unwrap();
        let mut target = CloudTargetConfig::new(CloudProviderKind::YandexDisk, None);
        target.selection = ExportSelection::everything();
        target.include_local = false;
        let p = preview_sync_plan(&library, &target, "").unwrap();
        assert_eq!((p.meetings, p.included_local, p.skipped_local), (1, 0, 1));
        assert_eq!(p.sample_titles, ["Public"]);
        assert_eq!((p.notes.count, p.notes.bytes), (1, 5));
        assert_eq!(p.summaries.count, 1);
        assert_eq!(p.tasks.count, 3);
        assert_eq!(p.ai_bundles.count, 2);
        assert_eq!(p.attachments.bytes, 3);
        assert_eq!(p.audio_files.bytes, 5);
        assert_eq!(p.metadata.count, 2);
        assert_eq!(p.transcripts.count, 2);
        assert_eq!(p.chats.count, 2);
        assert_eq!(p.analyses.count, 2);
        assert_eq!(p.total_files, 17);
        assert_eq!(
            p.total_bytes,
            p.summaries.bytes
                + p.chats.bytes
                + p.transcripts.bytes
                + p.analyses.bytes
                + p.notes.bytes
                + p.tasks.bytes
                + p.ai_bundles.bytes
                + p.attachments.bytes
                + p.audio_files.bytes
                + p.metadata.bytes
        );
        assert!(!library.local_state_dir().join("cloud-sync").exists());
        target.include_local = true;
        let p = preview_sync_plan(&library, &target, "").unwrap();
        assert_eq!((p.meetings, p.included_local, p.skipped_local), (2, 1, 0));
        target.folders = vec!["team".into()];
        assert_eq!(
            preview_sync_plan(&library, &target, "")
                .unwrap()
                .sample_titles,
            ["Public"]
        );
    }

    #[derive(Default)]
    struct MemStore(Mutex<HashMap<String, String>>);
    impl CredentialStore for MemStore {
        fn read(&self, id: &str) -> Result<String> {
            self.0
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow::Error::new(CredentialNotFound))
        }
        fn write(&self, id: &str, key: &str) -> Result<()> {
            self.0.lock().unwrap().insert(id.into(), key.into());
            Ok(())
        }
        fn delete(&self, id: &str) -> Result<()> {
            self.0.lock().unwrap().remove(id);
            Ok(())
        }
    }

    #[test]
    fn oauth_browser_loopback_exchanges_code_and_stores_split_tokens() {
        // Start a mock token endpoint.
        let token_server = TcpListener::bind("127.0.0.1:0").unwrap();
        let token_addr = token_server.local_addr().unwrap();
        let token_handle = std::thread::spawn(move || {
            let (mut stream, _) = token_server.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.contains("grant_type=authorization_code"));
            assert!(req.contains("code=test-auth-code"));
            assert!(req.contains("code_verifier="));
            let body = r#"{"access_token":"tok-123","refresh_token":"ref-456","expires_in":3600}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let store = MemStore::default();
        let endpoints = OAuthEndpoints {
            auth_url: "https://example.invalid/authorize".into(),
            token_url: format!("http://{token_addr}/token"),
            device_code_url: None,
            scopes: "drive.file".into(),
        };
        let creds = crate::oauth::OAuthAppCredentials {
            client_id: "cid-1".into(),
            client_secret: None,
        };
        let stored = authorize_via_browser(
            CloudProviderKind::GoogleDrive,
            "gdrive-test",
            &creds,
            &endpoints,
            &store,
            &Cancellation::default(),
            Duration::from_secs(10),
            |auth_url| {
                let parsed = url::Url::parse(auth_url).unwrap();
                let params: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
                let redirect = params.get("redirect_uri").unwrap().clone();
                let state = params.get("state").unwrap().clone();
                assert_eq!(params.get("code_challenge_method").unwrap(), "S256");
                std::thread::spawn(move || {
                    let callback = format!("{redirect}?code=test-auth-code&state={state}");
                    let resp = reqwest::blocking::get(callback).unwrap();
                    assert!(resp.status().is_success());
                });
                Ok(())
            },
        )
        .unwrap();

        token_handle.join().unwrap();
        assert_eq!(stored.access_token, "tok-123");
        assert!(has_stored_tokens(&store, "gdrive-test"));
        assert_eq!(
            store
                .read(&crate::oauth::refresh_credential_id("gdrive-test"))
                .unwrap(),
            "ref-456"
        );
    }

    #[test]
    fn yandex_sync_deduplicates_unchanged_and_uploads_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path()).unwrap();
        let mut meta = MeetingMeta::new("Релиз 0.43", Utc::now());
        meta.mode = Mode::Hybrid;
        let meeting = lib.create_meeting(meta).unwrap();
        let notes = meeting.load_notes().unwrap();
        meeting.save_notes("Заметка 1", notes.revision).unwrap();
        let summary = meeting.load_enhanced().unwrap();
        meeting
            .save_enhanced("Итоги встречи", summary.revision)
            .unwrap();

        let uploaded_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = uploaded_paths.clone();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let server_url = format!("http://{addr}");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop.clone();
        server.set_nonblocking(true).unwrap();

        let handle = std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                match server.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line.is_empty() {
                            continue;
                        }
                        let mut content_len = 0usize;
                        loop {
                            let mut header = String::new();
                            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                                break;
                            }
                            if let Some((k, v)) = header.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        if content_len > 0 {
                            let mut body = vec![0u8; content_len];
                            let _ = reader.read_exact(&mut body);
                        }
                        let parts: Vec<_> = line.split_whitespace().collect();
                        let method = parts.first().copied().unwrap_or("");
                        let path = parts.get(1).copied().unwrap_or("");
                        let (status, body) = if method == "PUT"
                            && path.starts_with("/v1/disk/resources?")
                        {
                            ("201 Created", "{}".to_owned())
                        } else if method == "GET" && path.starts_with("/v1/disk/resources/upload?")
                        {
                            let parsed =
                                url::Url::parse(&format!("http://127.0.0.1{path}")).unwrap();
                            let remote = parsed
                                .query_pairs()
                                .find(|(k, _)| k == "path")
                                .map(|(_, v)| v.into_owned())
                                .unwrap_or_default();
                            recorded.lock().unwrap().push(remote);
                            (
                                "200 OK",
                                format!(r#"{{"href":"{server_url}/upload-target"}}"#),
                            )
                        } else if method == "PUT" && path == "/upload-target" {
                            ("201 Created", String::new())
                        } else {
                            ("404 Not Found", String::new())
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut target = CloudTargetConfig::new(CloudProviderKind::YandexDisk, None);
        target.selection = ExportSelection {
            all: false,
            summary: true,
            notes: true,
            transcript: false,
            chat: false,
            tasks: false,
            bookmarks: false,
            analyses: false,
            attachments: false,
            audio: false,
            ai_bundle: true,
        };

        let mut client =
            YandexDiskClient::new("tok".into(), Some(format!("http://{addr}")), None).unwrap();
        let first = sync_target_with_client(
            &lib,
            &target,
            &mut client,
            None,
            "Иван",
            None,
            false,
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(first.failed, 0);
        assert!(first.uploaded >= 4); // summary, notes, bundle.md, bundle.json, INDEX.md, manifest.json

        // Second run with no changes must upload 0 files.
        let second = sync_target_with_client(
            &lib,
            &target,
            &mut client,
            None,
            "Иван",
            None,
            false,
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(second.uploaded, 0);
        assert_eq!(second.skipped_unchanged, first.uploaded);

        // Editing notes triggers upload of only changed files (notes.md + bundles).
        let notes = meeting.load_notes().unwrap();
        meeting
            .save_notes("Заметка 1\nНовая строка", notes.revision)
            .unwrap();
        let third = sync_target_with_client(
            &lib,
            &target,
            &mut client,
            None,
            "Иван",
            None,
            false,
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        assert!(third.uploaded >= 2 && third.uploaded < first.uploaded);

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        handle.join().unwrap();
        assert!(
            uploaded_paths
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.ends_with("/bundle.md"))
        );
    }

    #[test]
    fn gdrive_sync_creates_folders_uploads_multipart_and_patches_updates() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path()).unwrap();
        let mut meta = MeetingMeta::new("Дизайн-ревью", Utc::now());
        meta.mode = Mode::Hybrid;
        let meeting = lib.create_meeting(meta).unwrap();
        let summary = meeting.load_enhanced().unwrap();
        meeting
            .save_enhanced("Итоги дизайн-ревью", summary.revision)
            .unwrap();

        let patched_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let patched_rec = patched_ids.clone();
        let next_id = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop.clone();
        server.set_nonblocking(true).unwrap();

        let handle = std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                match server.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line.is_empty() {
                            continue;
                        }
                        let mut content_len = 0usize;
                        loop {
                            let mut header = String::new();
                            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                                break;
                            }
                            if let Some((k, v)) = header.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        if content_len > 0 {
                            let mut body = vec![0u8; content_len];
                            let _ = reader.read_exact(&mut body);
                        }
                        let parts: Vec<_> = line.split_whitespace().collect();
                        let method = parts.first().copied().unwrap_or("");
                        let path = parts.get(1).copied().unwrap_or("");
                        let (status, body) = if method == "GET"
                            && path.starts_with("/drive/v3/files")
                        {
                            ("200 OK", r#"{"files":[]}"#.to_owned())
                        } else if method == "POST" && path.starts_with("/drive/v3/files") {
                            let id = next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            ("200 OK", format!(r#"{{"id":"folder-{id}"}}"#))
                        } else if method == "POST"
                            && path.starts_with("/upload/drive/v3/files?uploadType=multipart")
                        {
                            let id = next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            ("200 OK", format!(r#"{{"id":"file-{id}"}}"#))
                        } else if method == "PATCH" && path.starts_with("/upload/drive/v3/files/") {
                            let file_id = path
                                .trim_start_matches("/upload/drive/v3/files/")
                                .split('?')
                                .next()
                                .unwrap_or("")
                                .to_owned();
                            patched_rec.lock().unwrap().push(file_id.clone());
                            ("200 OK", format!(r#"{{"id":"{file_id}"}}"#))
                        } else {
                            ("404 Not Found", String::new())
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut target = CloudTargetConfig::new(CloudProviderKind::GoogleDrive, None);
        target.selection = ExportSelection {
            all: false,
            summary: true,
            transcript: false,
            notes: false,
            chat: false,
            tasks: false,
            bookmarks: false,
            analyses: false,
            attachments: false,
            audio: false,
            ai_bundle: false,
        };
        let mut client = GoogleDriveClient::new(
            "tok".into(),
            Some(format!("http://{addr}")),
            None,
            HashMap::new(),
        )
        .unwrap();
        let first = sync_target_with_client(
            &lib,
            &target,
            &mut client,
            None,
            "Иван",
            None,
            false,
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(first.failed, 0);
        assert!(first.uploaded >= 1);

        let summary = meeting.load_enhanced().unwrap();
        meeting
            .save_enhanced("Итоги дизайн-ревью v2", summary.revision)
            .unwrap();
        let second = sync_target_with_client(
            &lib,
            &target,
            &mut client,
            None,
            "Иван",
            None,
            false,
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(second.failed, 0);
        assert!(second.uploaded >= 1);

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        handle.join().unwrap();
        assert!(!patched_ids.lock().unwrap().is_empty());
    }

    #[test]
    fn cloud_config_roundtrip_preserves_llm_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[defaults]\nlocal = 'builtin'\nhybrid = 'builtin'\n[[providers]]\nid = 'builtin'\nkind = 'builtin'\n",
        )
        .unwrap();
        let mut cfg = CloudConfig::default();
        cfg.upsert_target(CloudTargetConfig::new(CloudProviderKind::YandexDisk, None))
            .unwrap();
        cfg.save_to_path(&path).unwrap();

        // Both LLM Config and CloudConfig parse the same file cleanly!
        let llm_cfg = notetaker_llm::Config::from_path(&path).unwrap();
        assert_eq!(llm_cfg.defaults.local, "builtin");
        let reloaded = CloudConfig::load_from_path(&path).unwrap();
        assert_eq!(reloaded.targets.len(), 1);
    }

    #[test]
    fn oauth_yandex_device_code_polls_pending_and_stores_tokens() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls_srv = polls.clone();
        let handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = server.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body_bytes = vec![0u8; content_len];
                if content_len > 0 {
                    reader.read_exact(&mut body_bytes).unwrap();
                }
                let body_str = String::from_utf8_lossy(&body_bytes).to_string();
                let (status, resp_body) = if line.contains("/device/code") {
                    assert!(body_str.contains("client_id=ya-cid"));
                    (
                        "200 OK",
                        r#"{"device_code":"dev-99","user_code":"abcd1234","verification_url":"https://ya.ru/device","expires_in":120,"interval":1}"#,
                    )
                } else {
                    assert!(body_str.contains("grant_type=device_code"));
                    assert!(body_str.contains("code=dev-99"));
                    assert!(body_str.contains("client_secret=ya-sec"));
                    let n = polls_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if n == 0 {
                        (
                            "400 Bad Request",
                            r#"{"error":"authorization_pending","error_description":"Waiting"}"#,
                        )
                    } else {
                        (
                            "200 OK",
                            r#"{"access_token":"ya-tok-1","refresh_token":"ya-ref-1","expires_in":3600}"#,
                        )
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let store = MemStore::default();
        let endpoints = OAuthEndpoints {
            auth_url: "https://oauth.yandex.ru/authorize".into(),
            token_url: format!("http://{addr}/token"),
            device_code_url: Some(format!("http://{addr}/device/code")),
            scopes: "cloud_api:disk.read".into(),
        };
        let creds = crate::oauth::OAuthAppCredentials {
            client_id: "ya-cid".into(),
            client_secret: Some("ya-sec".into()),
        };
        let mut seen_code = String::new();
        let stored = authorize_via_device_code(
            "yandex-dev-test",
            &creds,
            &endpoints,
            &store,
            &Cancellation::default(),
            |prompt| {
                seen_code = prompt.user_code.clone();
                assert_eq!(prompt.verification_url, "https://ya.ru/device");
                assert_eq!(
                    prompt.verification_url_complete(),
                    "https://ya.ru/device?user_code=abcd1234"
                );
                Ok(())
            },
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!(seen_code, "abcd1234");
        assert_eq!(stored.access_token, "ya-tok-1");
        assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            store
                .read(&crate::oauth::refresh_credential_id("yandex-dev-test"))
                .unwrap(),
            "ya-ref-1"
        );
    }
}
