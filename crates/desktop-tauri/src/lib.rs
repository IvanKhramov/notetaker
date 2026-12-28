//! Local Tauri IPC. Only the host resolves meeting ids to files and reads credentials.
mod audio;
mod audio_check;
mod cloud_worker;
mod probe;
mod updates;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDate, Utc};
use notetaker_capture::{LiveOptions, inventory, live_sources};
use notetaker_cloud::{
    CloudConfig, CloudProviderKind, CloudTargetConfig, SyncReport, TargetStatusSummary,
    authorize_target_with_prompt, disconnect_target, save_client_secret, sync_target,
    target_status,
};
use notetaker_core::{
    AnalysisRecord, ChatEntry, Meeting, MeetingMeta, Vocabulary,
    calendar::{EventLink, is_allowed_call_link},
    sharing::MergeChoice,
};
use notetaker_llm::{
    self as llm, AnalysisPresetInfo, AnalysisRequest, Cancellation, Config, OsCredentialStore,
    Scenarios, ktalk,
};
use notetaker_pipeline::{AsrConfig, DiarizationConfig, RecordingConfig, RecordingSession};
use notetaker_runtime::diagnostics;
use notetaker_service::{
    AppSettings, AudioDeviceDto, DigestDto, Library, MeetingDetail, MeetingEntry, MeetingListItem,
    Mode, NotetakerService, PrivacySummaryDto, RecordingPhase, RecordingStateDto,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, State};
use uuid::Uuid;

/// Installer self-check. Must not open a window or touch user profile data.
pub fn smoke_check() -> Result<()> {
    for name in ["notetaker", "notetaker-asr"] {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let path = notetaker_runtime::paths::current_sibling(&file)?;
        ensure!(path.is_file(), "missing {}", path.display());
    }
    Ok(())
}

struct Backend {
    service: NotetakerService,
    settings: AppSettings,
    library: Library,
    trash: HashMap<Uuid, PathBuf>,
    undo: HashMap<Uuid, (Uuid, notetaker_core::MergeUndo)>,
    feed_errors: HashMap<String, String>,
    import: Option<(notetaker_pipeline::StopHandle, Cancellation)>,
    dictation: dictation_worker::DictationWorker,
    audio_check: audio_check::AudioCheck,
    completed: Option<RecordingStateDto>,
    itn: bool,
    hotkey_error: Option<String>,
    events: HashMap<String, EventLink>,
}
type Shared = Arc<Mutex<Backend>>;
type Reply<T> = Result<T, String>;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// Service revision snapshots and the recording session are owned by one instance.
macro_rules! command {
    ($vis:vis $name:ident($($arg:ident:$ty:ty),* $(,)?) -> $output:ty, |$b:ident| { $($body:tt)* }) => {
        #[tauri::command]
        #[allow(clippy::too_many_arguments)]
        $vis async fn $name(state: State<'_, Shared>, $($arg: $ty),*) -> Reply<$output> {
            let shared = state.inner().clone();
            blocking(move || {
                let mut guard = shared
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
                let $b = &mut *guard;
                $($body)*
            })
            .await
        }
    };
}

mod calendar;
mod detect_worker;
mod dictation_worker;
mod documents;
mod downloads;
mod import_worker;
mod inbox_worker;
mod invariants_ipc;
mod settings;
mod tray;
use settings::{effective_config, policy_config};

fn snapshot(state: &Shared) -> Reply<(Library, AppSettings)> {
    state
        .lock()
        .map(|b| (b.library.clone(), b.settings.clone()))
        .map_err(|_| "Сервис недоступен".into())
}
impl Backend {
    // Service completion is a one-shot snapshot. Internal polls must preserve it for the UI.
    fn poll_meeting(&mut self) -> RecordingStateDto {
        let mut status = self.service.recording_status();
        if status.phase == RecordingPhase::Idle
            && let Some(id) = status.meeting_id
        {
            if self.itn
                && let Err(e) = lookup(&self.library, id).and_then(|m| import_worker::normalize(&m))
            {
                status.channel_warnings.push(e.to_string());
            }
            self.completed = Some(status.clone());
        }
        status
    }
    // Dictation and tray actions also use poll() directly for admission.
    // Keep this reservation out of the meeting status sent to the UI.
    fn poll(&mut self) -> RecordingStateDto {
        if self.audio_check.busy() {
            return RecordingStateDto {
                phase: RecordingPhase::Starting,
                ..Default::default()
            };
        }
        self.poll_meeting()
    }
    fn phase(&mut self) -> RecordingPhase {
        // Shared admission check for recording, import, call detection and exit.
        if self.dictation.busy() {
            return RecordingPhase::Starting;
        }
        self.poll().phase
    }
}
fn lookup(library: &Library, id: Uuid) -> Result<Meeting> {
    let mut matches = library
        .list_meetings_with_meta()?
        .into_iter()
        .filter(|(_, meta)| meta.id == id);
    let (m, _) = matches.next().context("Встреча не найдена")?;
    ensure!(matches.next().is_none(), "Повтор идентификатора встречи");
    m.validate_source_paths()?;
    Ok(m)
}

command!(
    list_meetings(query: String, folder: Option<String>) -> Vec<MeetingListItem>,
    |b| { b.service.list_meetings(&query, folder.as_deref(), None) }
);
command!(list_meeting_entries() -> Vec<MeetingEntry>, |b| {
    b.service.list_meeting_entries()
});
command!(get_meeting(id: Uuid) -> MeetingDetail, |b| {
    b.service.get_meeting(id)
});
command!(demo_meeting()->MeetingDetail,|b|{Ok(b.service.demo_meeting().meeting)});
#[tauri::command]
async fn save_notes(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
    notes: String,
) -> Reply<()> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?
            .service
            .save_notes(id, &notes)?;
        worker.schedule(Some(id), Duration::from_secs(45));
        Ok(())
    })
    .await
}
#[tauri::command]
async fn save_summary(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
    enhanced: String,
) -> Reply<()> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?
            .service
            .save_summary(id, &enhanced)?;
        worker.schedule(Some(id), Duration::from_secs(45));
        Ok(())
    })
    .await
}
command!(rename_meeting(id: Uuid, title: String) -> (), |b| {
    b.service.rename_meeting(id, &title)
});
command!(
    bulk_move_folder(ids: Vec<Uuid>, folder: Option<String>) -> (),
    |b| { b.service.bulk_move_folder(&ids, folder.as_deref()) }
);
command!(list_folders()->Vec<String>,|b|{Ok(b.library.load_folders()?.value.into_keys().collect())});
command!(create_folder(name: String) -> (), |b| {
    let mut folders = b.library.load_folders()?;
    folders.value.entry(name).or_default();
    b.library.save_folders(&folders.value, folders.revision)?;
    Ok(())
});
command!(trash_meeting(id: Uuid) -> (), |b| {
    let receipt = b.service.trash_meeting(id)?;
    b.trash.insert(id, receipt.trash_path);
    Ok(())
});
command!(delete_meeting_audio(id: Uuid) -> usize, |b| {
    b.service.delete_meeting_audio(id)
});
command!(restore_trashed_meeting(id: Uuid) -> (), |b| {
    b.service
        .restore_trashed_meeting(b.trash.get(&id).context("Нет записи в корзине")?)?;
    b.trash.remove(&id);
    Ok(())
});
command!(
    merge_conflict(id: Uuid, mine: String, theirs: String, text: String) -> (),
    |b| {
        let meeting = lookup(&b.library, id)?;
        let mut conflict = meeting
            .sync_conflicts()?
            .into_iter()
            .next()
            .context("Нет конфликта")?;
        ensure!(
            conflict.mine.value == mine && conflict.theirs.value == theirs,
            "Файлы изменились. Обновите сравнение"
        );
        // Keep both original revisions. Core rechecks them under the normal write path.
        conflict.mine.value = text;
        meeting.merge_sync_conflict(&conflict, MergeChoice::Mine)?;
        b.service.get_meeting(id)?;
        Ok(())
    }
);

#[derive(Deserialize)]
struct Edit {
    id: Uuid,
    before: String,
    text: String,
    name: Option<String>,
}
#[tauri::command]
async fn edit_transcript(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
    edits: Vec<Edit>,
) -> Reply<()> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        let guard = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
        let meeting = lookup(&guard.library, id)?;
        let mut source = meeting.load_transcript()?;
        for edit in edits {
            let segment = source
                .value
                .segments
                .iter_mut()
                .find(|s| s.id == edit.id)
                .context("Реплика не найдена")?;
            ensure!(segment.text == edit.before, "Реплика уже изменена");
            if segment.text != edit.text {
                segment.text = edit.text;
                segment.edited = true;
            }
            if let Some(name) = edit.name {
                let speaker = segment.speaker.0.clone();
                source.value.rename_speaker(&speaker, &name);
            }
        }
        meeting.save_transcript(&source.value, source.revision)?;
        worker.schedule(Some(id), Duration::from_secs(45));
        Ok(())
    })
    .await
}

command!(
    build_digest(start: NaiveDate, end: NaiveDate, folder: Option<String>) -> DigestDto,
    |b| { b.service.build_digest(start, end, folder.as_deref()) }
);
command!(privacy_summary()->PrivacySummaryDto,|b|{
    let mut summary = b.service.privacy_summary();
    if let Some(desc) = settings::remote_asr_disclosure(&b.settings) {
        summary.transcription = desc;
    }
    Ok(summary)
});
#[tauri::command]
async fn readiness_checklist(state: State<'_, Shared>) -> Reply<Vec<Value>> {
    let (lib, s) = snapshot(&state)?;
    blocking(move || {
        Ok(NotetakerService::new(lib, s)
            .readiness_checklist()
            .into_iter()
            .map(|r| {
                let (kind, hint) = match r.label.as_str() {
                    "Место для записи" => ("disk", "Освободите место на диске"),
                    "Модель распознавания" => ("model", "Скачайте модель"),
                    "Микрофон" | "Системный звук" => {
                        ("permission", "Проверьте разрешения и устройства")
                    }
                    _ => ("other", "Проверьте настройки"),
                };
                json!({
                    "label":r.label,
                    "detail":r.detail,
                    "ready":r.ready,
                    "kind":kind,
                    "action_hint":(!r.ready).then_some(hint)
                })
            })
            .collect())
    })
    .await
}
command!(preferences()->Value,|b|{
    let s=&b.settings;
    let mut providers=vec!["По умолчанию".to_string()];
    if let Ok(config)=policy_config(s){
        providers.extend(config.providers.iter().filter(|p|p.validate(s.mode).is_ok()).map(|p|p.id.clone()));
    }
    let onboarded = s.onboarding_complete.unwrap_or_else(|| {
        AppSettings::config_path().is_ok_and(|p| p.is_file())
            || !b.library.list_meetings().unwrap_or_default().is_empty()
    });
    Ok(json!({
        "dictationEnabled":s.dictation_enabled,
        "dictationHotkey":s.dictation_hotkey,
        "detectCalls":s.detect_calls,"autoRecordApps":s.auto_record_apps,"enableItn":s.enable_itn,"vocabularyPresets":s.vocabulary_presets,"name":s.user_name,"dark":s.theme.as_str()==Some("dark"),"onboarded":onboarded,
        "calendar":!s.calendars.is_empty(),"calendarIgnored":s.calendar_ignored,"retentionDays":s.retention_days,"provider":"По умолчанию","providers":providers,"hybrid":s.mode==Mode::Hybrid}))
});
command!(
    set_retention_days(days: Option<u32>) -> PrivacySummaryDto,
    |b| {
        b.service.set_retention_days(days)?;
        b.configure(|s| s.retention_days = days)?;
        let mut summary = b.service.privacy_summary();
        if let Some(desc) = settings::remote_asr_disclosure(&b.settings) {
            summary.transcription = desc;
        }
        Ok(summary)
    }
);
command!(
    save_preferences(
        name: String,
        dark: bool,
        onboarded: bool,
        calendar_ignored: Option<Vec<String>>,
    ) -> (),
    |b| {
        b.configure(|s| {
            s.user_name = name;
            s.theme = toml::Value::String(if dark { "dark" } else { "light" }.into());
            s.onboarding_complete = Some(onboarded);
            if let Some(patterns) = calendar_ignored {
                s.calendar_ignored = notetaker_core::calendar::normalize_ignored_patterns(patterns);
            }
        })?;
        Ok(())
    }
);
fn autostart_state() -> (bool, bool) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        (true, notetaker_runtime::platform::autostart())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        (false, false)
    }
}
command!(app_info() -> Value, |_b| {
    let (can_autostart, autostart) = autostart_state();
    Ok(json!({
        "version": updates::current_version(),
        "can_autostart": can_autostart,
        "autostart": autostart,
        "update_error": updates::previous_update_failure(),
    }))
});
command!(set_autostart(enabled: bool) -> bool, |_b| {
    #[cfg(any(windows, target_os = "macos"))]
    {
        notetaker_runtime::platform::set_autostart(enabled)?;
        Ok(notetaker_runtime::platform::autostart())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = enabled;
        anyhow::bail!("Автозапуск доступен только в Windows и macOS")
    }
});
command!(open_logs_folder() -> (), |_b| {
    let dir = diagnostics::directory().context("Нет каталога логов")?;
    std::fs::create_dir_all(&dir)?;
    notetaker_runtime::platform::open(&dir)
});
command!(open_external_url(url: String) -> (), |_b| {
    notetaker_runtime::platform::open_url(&url)
});
command!(open_os_settings(uri: String) -> (), |_b| {
    notetaker_runtime::platform::open_os_settings(&uri)
});
fn sources() -> Result<Vec<(String, u32)>> {
    let inventory = inventory()?;
    Ok(inventory
        .processes
        .iter()
        .filter(|p| {
            inventory
                .sessions
                .iter()
                .any(|s| s.active && s.pid == p.pid)
        })
        .map(|p| (format!("{} ({})", p.exe, p.pid), p.pid))
        .collect())
}
command!(list_sources()->Vec<String>,|_b|{
    let mut result=vec!["Система".to_owned()];
    result.extend(sources()?.into_iter().map(|(name,_)|name));
    Ok(result)
});
command!(list_audio_devices()->Vec<AudioDeviceDto>,|b|{b.service.list_audio_devices()});
command!(live_transcript(id: Uuid) -> Vec<Value>, |b| {
    let transcript = lookup(&b.library, id)?.read_transcript()?;
    Ok(transcript
        .segments
        .iter()
        .map(|s| {
            json!({
                "id":s.id,"speaker":transcript.speaker_name(&s.speaker.0),
                "text":s.text,"seconds":s.start_ms as f64/1000.0
            })
        })
        .collect())
});
#[tauri::command]
async fn recording_status(
    window: tauri::WebviewWindow,
    state: State<'_, Shared>,
) -> Reply<RecordingStateDto> {
    let main = window.label() == "main";
    let shared = state.inner().clone();
    blocking(move || {
        let mut b = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
        let status = b.poll_meeting();
        Ok(if main {
            b.completed.take().unwrap_or(status)
        } else {
            status
        })
    })
    .await
}
command!(set_mic_muted(muted: bool) -> bool, |b| {
    b.service.set_mic_muted(muted)
});
command!(discard_recording()->Option<String>,|b|{
    Ok(b.service.discard_recording()?.map(|r|{b.trash.insert(r.meeting_id,r.trash_path);r.meeting_id.to_string()}))
});
command!(add_bookmark()->(),|b|{
    let status=b.poll();
    ensure!(matches!(status.phase,RecordingPhase::Recording|RecordingPhase::Paused),"Нет активной записи");
    let m=lookup(&b.library,status.meeting_id.context("Нет активной встречи")?)?;
    let mark=notetaker_core::Bookmark{id:Uuid::new_v4(),at_ms:status.elapsed_ms,label:None};
    m.update_transcript(|t|t.bookmarks.push(mark.clone()))?;
    Ok(())
});
command!(pause_recording()->(),|b|{b.service.pause_recording()});
command!(resume_recording()->(),|b|{b.service.resume_recording()});
command!(stop_recording()->(),|b|{b.service.stop_recording()});

fn template_id(label: &str) -> &str {
    match label {
        "Кратко" => "standup",
        "План действий" => "followup-team",
        "Обычный" | "" => "general",
        _ => label,
    }
}

command!(
    create_meeting(
        title: String,
        folder: Option<String>,
        notes: String,
        series: Option<String>,
    ) -> MeetingDetail,
    |b| {
        let mut meta = MeetingMeta::new(title, Utc::now());
        meta.folder = folder;
        meta.calendar_event = series.and_then(|key| b.events.get(&key).cloned());
        meta.ended_at = Some(meta.started_at);
        let id = meta.id;
        b.library.create_meeting(meta)?;
        b.service.save_notes(id, &notes)?;
        b.service.get_meeting(id)
    }
);

command!(
    start_recording(
        title: String,
        folder: Option<String>,
        template: String,
        microphone: Option<String>,
        source: String,
        series: Option<String>,
        open_call_link: Option<bool>,
    ) -> MeetingDetail,
    |b| {
        ensure!(
            b.import.is_none() && b.phase() == RecordingPhase::Idle,
            "Запись уже идёт"
        );
        let preflight =
            b.service
                .preflight_recording(&title, folder.as_deref(), series.as_deref())?;
        ensure!(
            b.settings.mode != Mode::Local || preflight.effective_mode == Mode::Local,
            "В папке включён гибридный режим. Проверьте настройки перед записью."
        );
        let mut meta = MeetingMeta::new(title, Utc::now());
        meta.folder = preflight.folder;
        meta.mode = preflight.effective_mode;
        meta.template = if template == "Обычный" {
            preflight.template
        } else {
            Some(template_id(&template).into())
        };
        meta.calendar_event = series.and_then(|key| b.events.get(&key).cloned());
        let link = meta
            .calendar_event
            .as_ref()
            .and_then(|e| e.call_url.clone())
            .filter(|url| is_allowed_call_link(url));
        let id = meta.id;
        let process_id = if source == "Система" {
            None
        } else {
            Some(
                sources()?
                    .into_iter()
                    .find(|(name, _)| *name == source)
                    .context("Источник больше не доступен")?
                    .1,
            )
        };
        let [mic, system] = live_sources(LiveOptions {
            process_id,
            microphone_id: microphone.or(preflight.microphone_id),
            ..Default::default()
        })?;
        let (asr, options) =
            import_worker::options(&b.settings, &b.library, meta.folder.as_deref(), meta.mode)?;
        let remote = settings::remote(&b.settings, meta.mode, &asr)?;
        b.itn = b.settings.enable_itn;
        b.completed = None;
        if let Some(url) = link.filter(|_| open_call_link.unwrap_or(false)) {
            notetaker_runtime::platform::open_url(&url)?;
        }
        let inputs: [Box<dyn notetaker_capture::AudioSource + Send>; 2] =
            [Box::new(mic), Box::new(system)];
        let session = if let Some(remote) = remote {
            let provider = notetaker_pipeline::remote_asr::FallbackAsr::new(
                remote,
                notetaker_pipeline::WorkerAsr::new(asr),
            );
            RecordingSession::start_with_asr(b.library.clone(), meta, inputs, provider, options)?
        } else {
            RecordingSession::start(b.library.clone(), meta, inputs, asr, options)?
        };
        b.service.attach_recording(session)?;

        b.service.get_meeting(id)
    }
);

// Network and model operations must never hold the recording mutex.
fn library(state: &State<'_, Shared>) -> Reply<Library> {
    state
        .lock()
        .map(|b| b.library.clone())
        .map_err(|_| "Сервис недоступен".into())
}

#[tauri::command]
async fn meeting_audio(
    state: State<'_, Shared>,
    id: Uuid,
    channel: Option<String>,
) -> Reply<tauri::ipc::Response> {
    let lib = library(&state)?;
    blocking(move || {
        let m = lookup(&lib, id)?;
        let wav = audio::wav(
            &m.mic_audio_path(),
            &m.system_audio_path(),
            channel.as_deref().unwrap_or("all"),
        )?;
        Ok(tauri::ipc::Response::new(wav))
    })
    .await
}

#[tauri::command]
async fn ask(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    question: String,
    provider: Option<String>,
    id: Option<Uuid>,
    folder: Option<String>,
) -> Reply<String> {
    let lib = library(&state)?;
    let cfg = effective_config(&state)?;
    let worker = cloud.inner().clone();
    blocking(move || {
        let meeting = id.map(|id| lookup(&lib, id)).transpose()?;
        let scope = match (&meeting, folder.as_deref()) {
            (Some(m), _) => llm::ChatScope::Meeting(m),
            (_, Some(f)) => llm::ChatScope::Folder(f),
            _ => llm::ChatScope::All,
        };
        let mut config = cfg;
        if let Some(provider) = provider {
            config.scenarios.chat = llm::ModelChoice {
                provider,
                model: String::new(),
            };
        }
        let (result, _) = llm::ask_and_save(
            &lib,
            scope,
            &question,
            &config,
            Cancellation::default(),
            &mut |_| {},
        )?;
        worker.schedule(id, Duration::from_secs(30));
        Ok(result.turn.answer)
    })
    .await
}

#[tauri::command]
async fn get_chat_history(
    state: State<'_, Shared>,
    id: Option<Uuid>,
    folder: Option<String>,
) -> Reply<Vec<ChatEntry>> {
    let lib = library(&state)?;
    blocking(move || {
        if let Some(id) = id {
            Ok(lookup(&lib, id)?.read_chat()?.entries)
        } else {
            Ok(lib.read_global_chat(folder.as_deref())?)
        }
    })
    .await
}

#[tauri::command]
async fn clear_chat_history(
    state: State<'_, Shared>,
    id: Option<Uuid>,
    folder: Option<String>,
) -> Reply<()> {
    let lib = library(&state)?;
    blocking(move || {
        if let Some(id) = id {
            lookup(&lib, id)?.clear_chat()?;
        } else {
            lib.clear_global_chat(folder.as_deref())?;
        }
        Ok(())
    })
    .await
}

#[tauri::command]
async fn get_llm_scenarios() -> Reply<Scenarios> {
    blocking(|| Ok(Config::load().map(|c| c.scenarios).unwrap_or_default())).await
}

#[tauri::command]
async fn save_llm_scenarios(scenarios: Scenarios) -> Reply<()> {
    blocking(move || {
        let path = Config::path()?;
        let value = toml::Value::try_from(&scenarios)?;
        llm::config_write::save(&path, llm::config_write::Section::Scenarios, value)
    })
    .await
}

#[tauri::command]
async fn analysis_presets() -> Reply<Vec<AnalysisPresetInfo>> {
    Ok(llm::analysis_presets())
}

#[tauri::command]
async fn list_analyses(state: State<'_, Shared>, id: Option<Uuid>) -> Reply<Vec<AnalysisRecord>> {
    let lib = library(&state)?;
    blocking(move || {
        if let Some(id) = id {
            Ok(lookup(&lib, id)?.list_analyses()?)
        } else {
            Ok(lib.list_global_analyses()?)
        }
    })
    .await
}

#[tauri::command]
async fn run_analysis(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    request: AnalysisRequest,
) -> Reply<AnalysisRecord> {
    let lib = library(&state)?;
    let cfg = effective_config(&state)?;
    let worker = cloud.inner().clone();
    let meeting_id = match &request.scope {
        llm::AnalysisScope::Meeting { id } => Some(*id),
        _ => None,
    };
    blocking(move || {
        let config = cfg;
        let record = llm::run_analysis(
            &lib,
            &request,
            &config,
            Cancellation::default(),
            &mut |_| {},
        )?;
        if request.save {
            worker.schedule(meeting_id, Duration::from_secs(10));
        }
        Ok(record)
    })
    .await
}

#[tauri::command]
async fn cloud_list_targets(state: State<'_, Shared>) -> Reply<Vec<TargetStatusSummary>> {
    let lib = library(&state)?;
    blocking(move || {
        let cfg = CloudConfig::load()?;
        let store = OsCredentialStore;
        Ok(cfg
            .targets
            .iter()
            .map(|t| target_status(&lib, t, &store))
            .collect())
    })
    .await
}

#[derive(Default)]
struct CloudAuthCancel(Mutex<Option<Cancellation>>);

#[tauri::command]
fn cloud_cancel_connect(cancel_state: State<'_, CloudAuthCancel>) {
    if let Ok(mut guard) = cancel_state.0.lock()
        && let Some(cancel) = guard.take()
    {
        cancel.cancel();
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn cloud_connect_browser(
    state: State<'_, Shared>,
    cancel_state: State<'_, CloudAuthCancel>,
    provider: CloudProviderKind,
    label: Option<String>,
    remote_root: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    target_id: Option<String>,
    on_code: tauri::ipc::Channel<Value>,
) -> Reply<TargetStatusSummary> {
    let lib = library(&state)?;
    let cancel = Cancellation::default();
    if let Ok(mut guard) = cancel_state.0.lock()
        && let Some(prev) = guard.replace(cancel.clone())
    {
        prev.cancel();
    }
    blocking(move || {
        let store = OsCredentialStore;
        let mut cfg = CloudConfig::load()?;
        let mut target = target_id
            .as_deref()
            .and_then(|id| cfg.find_target(id).cloned())
            .unwrap_or_else(|| {
                let mut created = CloudTargetConfig::new(provider, label.clone());
                // Require explicit disclosure preview confirmation (#150) before auto-uploading.
                created.auto_upload = false;
                created
            });
        if let Some(label) = label.filter(|s| !s.trim().is_empty()) {
            target.label = label;
        }
        if let Some(root) = remote_root.filter(|s| !s.trim().is_empty()) {
            target.remote_root = root;
        }
        if client_id.is_some() {
            target.oauth_client_id = client_id.filter(|s| !s.trim().is_empty());
        }
        if let Some(secret) = client_secret.as_deref() {
            save_client_secret(&store, &target.id, Some(secret))?;
        }
        authorize_target_with_prompt(
            &mut target,
            &store,
            &cancel,
            notetaker_runtime::platform::open_url,
            |prompt| {
                let _ = on_code.send(json!({
                    "provider": provider,
                    "user_code": prompt.user_code,
                    "verification_url": prompt.verification_url_complete(),
                    "expires_in": prompt.expires_in,
                }));
            },
        )?;
        cfg.upsert_target(target.clone())?;
        cfg.save()?;
        Ok(target_status(&lib, &target, &store))
    })
    .await
}

#[tauri::command]
async fn cloud_save_target(
    state: State<'_, Shared>,
    target: CloudTargetConfig,
) -> Reply<TargetStatusSummary> {
    let lib = library(&state)?;
    blocking(move || {
        let mut cfg = CloudConfig::load()?;
        cfg.upsert_target(target.clone())?;
        cfg.save()?;
        Ok(target_status(&lib, &target, &OsCredentialStore))
    })
    .await
}

#[tauri::command]
async fn cloud_disconnect_target(state: State<'_, Shared>, id: String) -> Reply<()> {
    let lib = library(&state)?;
    blocking(move || {
        let mut cfg = CloudConfig::load()?;
        disconnect_target(&lib, &mut cfg, &id, &OsCredentialStore)?;
        cfg.save()?;
        Ok(())
    })
    .await
}

#[tauri::command]
async fn cloud_sync_now(
    app: tauri::AppHandle,
    state: State<'_, Shared>,
    target_id: Option<String>,
    meeting_id: Option<Uuid>,
) -> Reply<Vec<SyncReport>> {
    if snapshot(&state)?.1.managed_policy.disable_cloud_sync == Some(true) {
        return Err("Синхронизация запрещена политикой".into());
    }
    let (lib, user_name) = state
        .lock()
        .map(|b| (b.library.clone(), b.settings.user_name.clone()))
        .map_err(|_| "Сервис недоступен".to_owned())?;
    blocking(move || {
        let cfg = CloudConfig::load()?;
        let store = OsCredentialStore;
        let cancel = Cancellation::default();
        let targets: Vec<_> = match target_id {
            Some(ref id) => vec![
                cfg.find_target(id)
                    .context("Облачное подключение не найдено")?
                    .clone(),
            ],
            None => cfg.targets.iter().filter(|t| t.enabled).cloned().collect(),
        };
        let mut reports = Vec::new();
        for target in &targets {
            let report = sync_target(
                &lib,
                target,
                &store,
                &user_name,
                meeting_id,
                false,
                &cancel,
                |progress| {
                    let _ = app.emit(
                        "notetaker://cloud-sync",
                        json!({
                            "phase": "progress",
                            "target_id": progress.target_id,
                            "completed": progress.completed,
                            "total": progress.total,
                            "current_path": progress.current_path,
                        }),
                    );
                },
            )?;
            reports.push(report);
        }
        Ok(reports)
    })
    .await
}

#[tauri::command]
async fn summary_candidate(
    state: State<'_, Shared>,
    id: Uuid,
    template: String,
    provider: Option<String>,
) -> Reply<String> {
    let lib = library(&state)?;
    let cfg = effective_config(&state)?;
    blocking(move || {
        let m = lookup(&lib, id)?;
        let meta = m.read_meta()?;
        let selected =
            cfg.select_scenario(meta.mode, llm::Scenario::Summary, provider.as_deref())?;
        let provider = llm::create_summary_provider(
            selected,
            meta.mode,
            Cancellation::default(),
            provider.as_deref(),
        )?;
        let tpl_id = if template == "Обычный" {
            meta.template.as_deref().unwrap_or("general")
        } else {
            template_id(&template)
        };
        let tpl = llm::Template::load(lib.root(), tpl_id)?;
        llm::summary_candidate(&m, id, tpl_id, &tpl, provider.as_ref())
    })
    .await
}

#[tauri::command]
async fn auto_summarize(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
    provider: Option<String>,
) -> Reply<Value> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        let (auto_summary, lib, settings) = {
            let b = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
            (
                b.settings.auto_summary,
                b.library.clone(),
                b.settings.clone(),
            )
        };
        if !auto_summary {
            worker.schedule(Some(id), Duration::from_secs(2));
            return Ok(json!({ "generated": false, "skipped": true, "warnings": [] }));
        }
        let m = lookup(&lib, id)?;
        let meta = m.read_meta()?;
        let transcript = m.read_transcript()?;
        let notes = m.read_notes()?;
        if transcript.segments.is_empty() && notes.trim().is_empty() {
            worker.schedule(Some(id), Duration::from_secs(2));
            return Ok(json!({ "generated": false, "skipped": true, "warnings": [] }));
        }
        let tpl_id = meta.template.as_deref().unwrap_or("general");
        let tpl = llm::Template::load(lib.root(), tpl_id)?;
        let selected = policy_config(&settings)?.select_scenario(
            meta.mode,
            llm::Scenario::Summary,
            provider.as_deref(),
        )?;
        let llm_provider = llm::create_summary_provider(
            selected,
            meta.mode,
            Cancellation::default(),
            provider.as_deref(),
        )?;
        let outcome =
            llm::enhance_meeting_if_unedited(&m, tpl_id, &tpl, llm_provider.as_ref(), &mut |_| {})?;
        let _ = lib.reindex_incremental();
        worker.schedule(Some(id), Duration::from_secs(2));
        let detail = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?
            .service
            .get_meeting(id)?;
        Ok(json!({
            "generated": true,
            "skipped": false,
            "warnings": outcome.warnings,
            "meeting": detail,
        }))
    })
    .await
}

#[tauri::command]
async fn ktalk_names(state: State<'_, Shared>, id: Uuid) -> Reply<Vec<String>> {
    let lib = library(&state)?;
    blocking(move || {
        let meeting = lookup(&lib, id)?;
        let config = ktalk::Settings::from_path(&Config::path()?)?.context("Толк не подключён")?;
        let client = config.client(&OsCredentialStore)?;
        let recording = ktalk::select_recording(&client, &meeting, None)?;
        let remote = client.transcript(&recording.id)?;
        let transcript = meeting.read_transcript()?;
        let plan = ktalk::plan(
            &transcript,
            meeting.read_meta()?.started_at,
            recording,
            &remote,
            None,
        )?;
        Ok(transcript
            .segments
            .iter()
            .map(|s| {
                let speaker = &s.speaker.0;
                let mut names = plan.rows.iter().filter(|r| r.speaker == *speaker);
                if let Some(row) = names.next()
                    && names.next().is_none()
                    && transcript.speaker_identity(speaker).is_none()
                {
                    return row.participant.clone();
                }
                transcript.speaker_name(speaker).to_owned()
            })
            .collect())
    })
    .await
}

#[tauri::command]
async fn calendar_events(state: State<'_, Shared>) -> Reply<Vec<Value>> {
    let shared = state.inner().clone();
    blocking(move || {
        let settings = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?
            .settings
            .clone();
        let subscriptions = settings
            .calendars
            .into_iter()
            .map(|s| s.try_into())
            .collect::<Result<Vec<llm::calendar::Subscription>, _>>()?;
        if subscriptions.is_empty() {
            return Ok(vec![]);
        }
        let now = Utc::now();
        let statuses = llm::calendar::refresh(
            &subscriptions,
            &settings.calendar_timezone,
            now,
            &OsCredentialStore,
            &Cancellation::default(),
        )?;
        let errors = statuses
            .iter()
            .filter_map(|s| Some((s.id.clone(), s.error.clone()?)))
            .collect();
        let mut events = statuses
            .into_iter()
            .flat_map(|s| s.events)
            .filter(|e| {
                !e.all_day
                    && e.end > now
                    && !notetaker_core::calendar::is_ignored_event(
                        &e.link.title,
                        &settings.calendar_ignored,
                    )
            })
            .collect::<Vec<_>>();
        events.sort_by_key(|e| e.start);
        events.truncate(3);
        let mut b = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
        b.feed_errors = errors;
        b.service
            .set_calendar_events(events.iter().map(|e| e.link.clone()));
        b.events = events
            .iter()
            .map(|e| (e.link.uid.clone(), e.link.clone()))
            .collect();
        events
            .into_iter()
            .map(|e| {
                let p = b
                    .service
                    .preflight_recording(&e.link.title, None, Some(&e.link.uid))?;
                Ok(json!({
                    "title":e.link.title,
                    "time":e.start.with_timezone(&Local).format("%d.%m %H:%M").to_string(),
                    "folder":p.folder.unwrap_or_default(),
                    "series":e.link.uid,
                    "endMs":e.end.timestamp_millis(),
                    "url":e.link.call_url.filter(|u|is_allowed_call_link(u))
                }))
            })
            .collect()
    })
    .await
}

#[tauri::command]
async fn check_updates(state: State<'_, Shared>) -> Reply<updates::UpdateCheck> {
    if snapshot(&state)?.1.managed_policy.disable_auto_updates == Some(true) {
        return Err("Обновления запрещены политикой".into());
    }
    blocking(updates::check).await
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle, state: State<'_, Shared>) -> Reply<String> {
    if snapshot(&state)?.1.managed_policy.disable_auto_updates == Some(true) {
        return Err("Обновления запрещены политикой".into());
    }
    let idle = state
        .lock()
        .map(|mut b| b.import.is_none() && b.phase() == RecordingPhase::Idle)
        .map_err(|_| "Сервис недоступен".to_owned())?;
    if !idle {
        return Err("Завершите запись и обработку перед установкой обновления.".into());
    }
    match blocking(updates::install_and_prepare).await? {
        updates::InstallOutcome::RelaunchAfterExit(message) => {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                app.exit(0);
            });
            Ok(message)
        }
        updates::InstallOutcome::OpenedManual(message) => Ok(message),
    }
}

pub fn run() -> Result<()> {
    updates::cleanup_finished();
    #[cfg(target_os = "macos")]
    if let Err(error) = notetaker_runtime::platform::refresh_autostart() {
        diagnostics::event(&format!("autostart refresh failed: {error:#}"));
    }
    let mut settings = AppSettings::load()?;
    notetaker_core::policy::ManagedPolicy::load()?.apply_to(&mut settings);
    let cloud_disabled = settings.managed_policy.disable_cloud_sync == Some(true);
    let library = Library::open(&settings.library)?;
    let cloud_library = library.clone();
    let cloud_user_name = settings.user_name.clone();
    let dictation = dictation_worker::DictationWorker::new();
    let audio_check = audio_check::AudioCheck::default();
    let shared: Shared = Arc::new(Mutex::new(Backend {
        service: NotetakerService::new(library.clone(), settings.clone()),
        library,
        settings,
        trash: HashMap::new(),
        undo: HashMap::new(),
        feed_errors: HashMap::new(),
        import: None,
        dictation: dictation.clone(),
        audio_check: audio_check.clone(),
        completed: None,
        itn: false,
        hotkey_error: None,
        events: HashMap::new(),
    }));
    let watcher_state = shared.clone();
    tauri::Builder::default()
        .manage(probe::Probe::default())
        .manage(invariants_ipc::RecordingCache::default())
        .manage(CloudAuthCancel::default())
        .manage(downloads::Download::default())
        .manage(dictation)
        .manage(audio_check)
        .manage(shared)
        .setup(move |app| {
            let worker = cloud_worker::CloudWorker::start(
                app.handle().clone(),
                cloud_library,
                cloud_user_name,
                cloud_disabled,
            );
            app.manage(inbox_worker::Inbox::start(watcher_state.clone(), worker.clone())?);
            app.manage(worker);
            tray::setup(app)?;
            detect_worker::start(app.handle().clone());
            let handle = app.handle().clone();
            let state = watcher_state.clone();
            std::thread::spawn(move || {
                loop {
                    let quit = notetaker_runtime::platform::Instance::quit_requested();
                    let show = notetaker_runtime::platform::Instance::show_requested();
                    if quit {
                        let busy = state
                            .lock()
                            .is_ok_and(|mut b| b.import.is_some() || b.phase() != RecordingPhase::Idle);
                        if busy {
                            notetaker_runtime::platform::Instance::refuse_quit();
                            if let Some(window) = handle.get_webview_window("main") {
                                let _ = window.unminimize();
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                            let _ = handle.emit(
                                "notetaker://notice",
                                "Перед установкой или удалением завершите запись и обработку, затем повторите попытку.",
                            );
                        } else {
                            handle.exit(0);
                            return;
                        }
                    }
                    if show && let Some(window) = handle.get_webview_window("main") {
                        let _ = window.unminimize();
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            add_bookmark,
            set_mic_muted,
            discard_recording,
            invariants_ipc::runtime_invariants,
            invariants_ipc::browser_bridge_status,
            invariants_ipc::install_browser_bridge,
            invariants_ipc::extract_browser_extension,
            invariants_ipc::open_browser_extension_dir,
            invariants_ipc::save_browser_extension_zip,
            invariants_ipc::summary_verification,
            invariants_ipc::replay_meeting_vocabulary,
            invariants_ipc::replay_library_vocabulary,
            calendar::test_calendar_feed,
            calendar::list_calendar_feeds,
            calendar::add_calendar_feed,
            calendar::remove_calendar_feed,
            documents::add_vocabulary_term,
            documents::list_vocabulary_presets,
            documents::save_vocabulary_options,
            documents::clean_transcript_text,
            documents::meeting_analytics,
            documents::related_meetings,
            documents::topic_timeline,
            documents::generate_followup,
            documents::export_meeting,
            documents::export_meeting_wav,
            documents::rename_or_merge_speaker,
            documents::undo_speaker_merge,
            documents::list_templates,
            documents::run_quick_view,
            downloads::asr_download_plan,
            downloads::asr_download_start,
            downloads::asr_download_cancel,
            import_worker::pick_import_files,
            import_worker::import_media,
            import_worker::cancel_import,
            import_worker::recover_meeting_audio,
            settings::managed_policy_status,
            settings::preflight_recording,
            settings::save_call_detection,
            dictation_worker::save_desktop_dictation_config,
            dictation_worker::dictation_status,
            dictation_worker::start_dictation,
            dictation_worker::stop_dictation,
            dictation_worker::cancel_dictation,
            dictation_worker::toggle_dictation,
            dictation_worker::dictation_history,
            dictation_worker::undo_last_dictation,
            settings::mcp_config_snippet,
            settings::get_remote_asr_config,
            settings::save_remote_asr_config,
            tray::toggle_indicator,
            tray::hotkey_status,
            tray::save_hotkeys,
            cloud_worker::cloud_preview_sync,
            probe::rehearse,
            probe::cancel_rehearsal,
            audio_check::start_audio_check,
            audio_check::stop_audio_check,
            audio_check::audio_check_status,
            list_meetings,
            list_meeting_entries,
            get_meeting,
            demo_meeting,
            save_notes,
            save_summary,
            rename_meeting,
            bulk_move_folder,
            list_folders,
            create_folder,
            trash_meeting,
            delete_meeting_audio,
            restore_trashed_meeting,
            merge_conflict,
            edit_transcript,
            build_digest,
            privacy_summary,
            readiness_checklist,
            preferences,
            save_preferences,
            set_retention_days,
            app_info,
            set_autostart,
            open_logs_folder,
            open_external_url,
            open_os_settings,
            check_updates,
            install_update,
            list_sources,
            list_audio_devices,
            live_transcript,
            recording_status,
            pause_recording,
            resume_recording,
            stop_recording,
            create_meeting,
            start_recording,
            meeting_audio,
            ask,
            get_chat_history,
            clear_chat_history,
            get_llm_scenarios,
            save_llm_scenarios,
            analysis_presets,
            list_analyses,
            run_analysis,
            cloud_list_targets,
            cloud_connect_browser,
            cloud_cancel_connect,
            cloud_save_target,
            cloud_disconnect_target,
            cloud_sync_now,
            summary_candidate,
            auto_summarize,
            ktalk_names,
            calendar_events,
            inbox_worker::pick_folder,
            inbox_worker::watch_inbox_status,
            inbox_worker::save_watch_inbox,
            inbox_worker::scan_watch_inbox_now,
            inbox_worker::list_templates_detailed,
            inbox_worker::save_user_template,
            inbox_worker::delete_user_template,
            inbox_worker::duplicate_template
        ])
        .build(tauri::generate_context!())?
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<dictation_worker::DictationWorker>().shutdown();
            }
        });
    Ok(())
}
