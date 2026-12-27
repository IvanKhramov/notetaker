use super::*;
use notetaker_pipeline::{
    ImportOptions, ImportProgress, ImportSource, PipelineEvent, StopHandle, import_batch,
};
use tauri::ipc::Channel;

#[tauri::command]
pub async fn pick_import_files() -> Reply<Vec<String>> {
    #[cfg(any(windows, target_os = "macos"))]
    return blocking(|| {
        Ok(rfd::FileDialog::new()
            .pick_files()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect())
    })
    .await;
    #[cfg(not(any(windows, target_os = "macos")))]
    Ok(vec![])
}

pub fn options(
    s: &AppSettings,
    lib: &Library,
    folder: Option<&str>,
    mode: Mode,
) -> Result<(AsrConfig, RecordingConfig)> {
    let mut asr = AsrConfig::new(&s.model)?;
    asr.provider = s.asr_acceleration;
    asr.num_threads = s.asr_threads;
    asr.vocabulary =
        Vocabulary::load_for_folder(&s.vocabulary, lib.root(), folder, &s.vocabulary_presets)?;
    let folders = lib.load_folders()?;
    let config = RecordingConfig {
        folder: folder.map(str::to_owned),
        mode_override: Some(mode),
        diarization: DiarizationConfig {
            enabled: s.diarize,
            speakers: folder
                .and_then(|f| folders.value.get(f)?.speaker_hint)
                .or(s.speakers),
            voice_library: s.voice_library,
            automatic_voice_names: s.automatic_voice_names,
        },
        retention: s
            .retention_days
            .map(|d| Duration::from_secs(u64::from(d) * 86400)),
        auto_stop_after_silence: (s.auto_stop_minutes > 0)
            .then(|| Duration::from_secs(u64::from(s.auto_stop_minutes) * 60)),
        ..Default::default()
    };
    Ok((asr, config))
}
pub fn normalize(m: &Meeting) -> Result<()> {
    let mut doc = m.load_transcript()?;
    let mut changed = false;
    for segment in doc.value.segments.iter_mut().filter(|s| !s.edited) {
        let text = notetaker_core::normalize_russian_itn(&segment.text);
        if text != segment.text {
            segment.text = text;
            changed = true;
        }
    }
    if changed {
        m.save_transcript(&doc.value, doc.revision)?;
    }
    Ok(())
}
fn finish(
    m: &Meeting,
    s: &AppSettings,
    summary: bool,
    cancel: &Cancellation,
    worker: &cloud_worker::CloudWorker,
) -> Result<MeetingMeta> {
    let meta = m.read_meta()?;
    if s.enable_itn {
        normalize(m)?;
    }
    if summary && !cancel.is_cancelled() {
        let result = (|| -> Result<()> {
            let config = policy_config(s)?;
            let selected = config.select_scenario(meta.mode, llm::Scenario::Summary, None)?;
            let provider = llm::create_summary_provider(selected, meta.mode, cancel.clone(), None)?;
            let id = meta.template.as_deref().unwrap_or("general");
            let template = llm::Template::load(&s.library, id)?;
            llm::enhance_meeting_if_unedited(m, id, &template, provider.as_ref(), &mut |_| {})?;
            Ok(())
        })();
        if result.is_err() {
            diagnostics::event("Не удалось создать автоматическое резюме");
        }
    }
    worker.schedule(Some(meta.id), Duration::from_secs(2));
    Ok(m.read_meta()?)
}
struct Job(Shared);
impl Drop for Job {
    fn drop(&mut self) {
        if let Ok(mut b) = self.0.lock() {
            b.import = None;
        }
    }
}
fn begin(
    shared: &Shared,
    stop: StopHandle,
    cancel: &Cancellation,
) -> Result<(Job, Library, AppSettings)> {
    let mut b = shared
        .lock()
        .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
    ensure!(
        b.import.is_none() && b.phase() == RecordingPhase::Idle,
        "Идёт запись или импорт"
    );
    ensure!(
        b.settings
            .managed_policy
            .allowed_asr_modes
            .as_ref()
            .is_none_or(|m| m.iter().any(|v| v == "local")),
        "Локальное распознавание запрещено политикой"
    );
    b.import = Some((stop, cancel.clone()));
    Ok((Job(shared.clone()), b.library.clone(), b.settings.clone()))
}
#[tauri::command]
pub async fn import_media(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    sources: Vec<String>,
    folder: Option<String>,
    mode: Option<String>,
    auto_summary: Option<bool>,
    progress: Channel<Value>,
) -> Reply<Vec<Value>> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        ensure!(!sources.is_empty(), "Выберите файлы");
        let stop = StopHandle::default();
        let cancel = Cancellation::default();
        let (_job, lib, s) = begin(&shared, stop.clone(), &cancel)?;
        let folder = folder.filter(|f| !f.is_empty());
        let folders = lib.load_folders()?;
        let inherited = folder
            .as_ref()
            .and_then(|f| folders.value.get(f)?.mode)
            .unwrap_or(s.mode);
        let requested = mode
            .map(|m| serde_json::from_value::<Mode>(json!(m.to_lowercase())))
            .transpose()?
            .unwrap_or(inherited);
        let mode = if s.mode == Mode::Local
            || inherited == Mode::Local
            || s.folder_mode_override == Some(Mode::Local)
        {
            Mode::Local
        } else {
            requested
        };
        let (asr, recording) = options(&s, &lib, folder.as_deref(), mode)?;
        let opts = ImportOptions {
            library: lib.clone(),
            mode,
            asr,
            recording,
            download: Default::default(),
        };
        let mut results = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            let item = (|| -> Result<_> {
                ensure!(!cancel.is_cancelled(), "Импорт отменён");
                let input = if source.starts_with("https://") {
                    ImportSource::Url(source.clone())
                } else {
                    ensure!(
                        !source.contains("://"),
                        "Поддерживаются только ссылки HTTPS"
                    );
                    ImportSource::File(source.into())
                };
                let _ = progress
                    .send(json!({"index":index,"source":source,"stage":"start","percent":0}));
                let on_progress = |_: usize, event: ImportProgress<'_>| {
                    let update = match event {
                        ImportProgress::Downloaded(bytes) => json!({
                            "index":index,
                            "source":source,
                            "stage":"download",
                            "downloaded_bytes":bytes
                        }),
                        ImportProgress::Pipeline(PipelineEvent::FinalPassProgress {
                            completed,
                            total,
                        }) => json!({
                            "index":index,
                            "source":source,
                            "stage":"transcribe",
                            "percent":completed*100/(*total).max(1)
                        }),
                        _ => return,
                    };
                    let _ = progress.send(update);
                };
                let meeting = import_batch(&opts, [input], &stop, on_progress)
                    .pop()
                    .context("Импорт отменён")??;
                finish(
                    &meeting,
                    &s,
                    auto_summary.unwrap_or(s.auto_summary),
                    &cancel,
                    &worker,
                )
            })();
            let _ = progress.send(
                json!({"index":index,"source":source,"stage":if item.is_ok(){"done"}else{"error"}}),
            );
            results.push(match item {
                Ok(meta) => {
                    json!({"source":source,"meeting_id":meta.id,"title":meta.title,"error":null})
                }
                Err(e) => {
                    json!({"source":source,"meeting_id":null,"title":null,"error":e.to_string()})
                }
            });
        }
        let _ = lib.reindex_incremental();
        Ok(results)
    })
    .await
}
command!(pub(crate) cancel_import()->(),|b|{if let Some((stop,cancel))=&b.import{stop.stop();cancel.cancel();}Ok(())});
#[tauri::command]
pub async fn recover_meeting_audio(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
) -> Reply<MeetingDetail> {
    let shared = state.inner().clone();
    let worker = cloud.inner().clone();
    blocking(move || {
        let cancel = Cancellation::default();
        let (_job, lib, s) = begin(&shared, StopHandle::default(), &cancel)?;
        let mut service = NotetakerService::new(lib.clone(), s.clone());
        service.recover_meeting_audio(id)?;
        finish(&lookup(&lib, id)?, &s, s.auto_summary, &cancel, &worker)?;
        shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?
            .service
            .get_meeting(id)
    })
    .await
}
