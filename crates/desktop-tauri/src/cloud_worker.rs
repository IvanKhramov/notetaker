//! Debounced background auto-upload worker for configured cloud targets.
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use notetaker_cloud::{CloudConfig, sync_target};
use notetaker_core::{Library, MeetingMeta};
use notetaker_llm::{Cancellation, OsCredentialStore};
use serde_json::json;
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

#[derive(Default)]
struct PendingJobs {
    /// `None` means a full library sync; `Some(id)` syncs one meeting.
    due: HashMap<Option<Uuid>, Instant>,
    shutdown: bool,
}

#[derive(Clone)]
pub struct CloudWorker {
    app: AppHandle,
    inner: Arc<(Mutex<PendingJobs>, Condvar)>,
}

impl CloudWorker {
    pub fn start(app: AppHandle, library: Library, user_name: String, disabled: bool) -> Self {
        let inner = Arc::new((Mutex::new(PendingJobs::default()), Condvar::new()));
        if disabled {
            inner.0.lock().unwrap().shutdown = true;
            return Self { app, inner };
        }
        let state = inner.clone();
        let worker = Self {
            app: app.clone(),
            inner,
        };
        std::thread::spawn(move || {
            let (lock, cvar) = &*state;
            loop {
                let next_job = {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if guard.shutdown {
                            return;
                        }
                        let now = Instant::now();
                        let ready = guard
                            .due
                            .iter()
                            .find(|(_, deadline)| **deadline <= now)
                            .map(|(k, _)| *k);
                        if let Some(key) = ready {
                            guard.due.remove(&key);
                            break key;
                        }
                        if let Some(earliest) = guard.due.values().min().copied() {
                            let wait = earliest.saturating_duration_since(now);
                            let (g, _) = cvar
                                .wait_timeout(guard, wait)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = g;
                        } else {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                };
                run_auto_sync(&app, &library, &user_name, next_job);
            }
        });
        worker
    }

    pub(crate) fn meeting_imported(&self, meta: &MeetingMeta) {
        let _ = self.app.emit(
            "notetaker://meeting-imported",
            json!({ "id": meta.id.to_string(), "title": meta.title }),
        );
    }

    /// Schedules an automatic cloud upload for `meeting_id` (or full library when `None`).
    pub fn schedule(&self, meeting_id: Option<Uuid>, delay: Duration) {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            return;
        }
        let deadline = Instant::now() + delay;
        guard
            .due
            .entry(meeting_id)
            .and_modify(|existing| {
                if deadline < *existing {
                    *existing = deadline;
                }
            })
            .or_insert(deadline);
        cvar.notify_one();
    }
}

fn run_auto_sync(app: &AppHandle, library: &Library, user_name: &str, meeting_id: Option<Uuid>) {
    let Ok(cfg) = CloudConfig::load() else {
        return;
    };
    let store = OsCredentialStore;
    let cancel = Cancellation::default();
    for target in cfg.targets.iter().filter(|t| t.enabled && t.auto_upload) {
        let _ = app.emit(
            "notetaker://cloud-sync",
            json!({
                "phase": "started",
                "target_id": target.id,
                "meeting_id": meeting_id,
            }),
        );
        match sync_target(
            library,
            target,
            &store,
            user_name,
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
        ) {
            Ok(report) => {
                let _ = app.emit(
                    "notetaker://cloud-sync",
                    json!({
                        "phase": "finished",
                        "report": report,
                    }),
                );
            }
            Err(err) => {
                let _ = app.emit(
                    "notetaker://cloud-sync",
                    json!({
                        "phase": "error",
                        "target_id": target.id,
                        "error": err.to_string(),
                    }),
                );
            }
        }
    }
}

#[tauri::command]
pub async fn cloud_preview_sync(
    state: tauri::State<'_, super::Shared>,
    target_id: String,
) -> super::Reply<serde_json::Value> {
    use anyhow::Context;
    let (lib, s) = super::snapshot(&state)?;
    super::blocking(move || {
        let cfg = CloudConfig::load()?;
        let target = cfg
            .find_target(&target_id)
            .context("Облачное подключение не найдено")?;
        let plan = notetaker_cloud::preview_sync_plan(&lib, target, &s.user_name)?;
        let mut value = serde_json::to_value(&plan)?;
        value["target_label"] = json!(target.label);
        value["total_meetings"] = json!(plan.meetings);
        value["local_included"] = json!(plan.included_local);
        value["local_skipped"] = json!(plan.skipped_local);
        let categories = [
            ("summaries", "Итоги"),
            ("transcripts", "Транскрипты"),
            ("notes", "Заметки"),
            ("chats", "Чаты"),
            ("tasks", "Задачи"),
            ("analyses", "Анализы"),
            ("attachments", "Вложения"),
            ("audio_files", "Аудио"),
            ("ai_bundles", "ИИ"),
            ("bookmarks", "Закладки"),
            ("metadata", "Метаданные"),
        ]
        .map(|(key, label)| {
            json!({
                "key":key,
                "label":label,
                "files":value[key]["count"],
                "bytes":value[key]["bytes"]
            })
        });
        value["categories"] = json!(categories);
        Ok(value)
    })
    .await
}
