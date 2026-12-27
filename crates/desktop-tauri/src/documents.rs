use super::*;
use notetaker_core::{
    AudioChannel, ExportFormat, analyze_meeting, builtin_presets, derive_chapters,
    report_export::{export_html_report, export_obsidian_markdown, write_new_export},
};
use std::io::Write;

command!(pub(crate)
    add_vocabulary_term(term: String, alias: Option<String>) -> (),
    |b| {
        Vocabulary::add_term_preserving_file(b.library.root(), &term, alias.as_deref())?;
        Ok(())
    }
);
command!(pub(crate) list_vocabulary_presets()->Vec<Value>,|b|{
    // Preset entries are private. Use an empty library to exclude user terms.
    let empty=tempfile::tempdir()?;
    builtin_presets().iter().map(|p|{
        let terms=Vocabulary::load_for_folder("",empty.path(),None,&[p.id.into()])?.terms();
        Ok(json!({
            "id":p.id,
            "name":p.title,
            "description":terms.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
            "count":terms.len(),
            "enabled":b.settings.vocabulary_presets.iter().any(|id|id==p.id)
        }))
    }).collect()
});
command!(pub(crate)
    save_vocabulary_options(presets: Vec<String>, enable_itn: bool) -> (),
    |b| {
        ensure!(
            presets
                .iter()
                .all(|id| builtin_presets().iter().any(|p| p.id == id)),
            "Неизвестный словарь"
        );
        b.configure(|s| {
            s.vocabulary_presets = presets;
            s.enable_itn = enable_itn;
        })
    }
);
#[tauri::command]
pub async fn clean_transcript_text(state: State<'_, Shared>, id: Uuid) -> Reply<String> {
    let lib = library(&state)?;
    let config = effective_config(&state)?;
    blocking(move || {
        let m = lookup(&lib, id)?;
        let mode = m.read_meta()?.mode;
        let selected = config.select_scenario(mode, llm::Scenario::Summary, None)?;
        let provider = llm::create_provider(selected, mode, Cancellation::default())?;
        llm::clean_transcript_for_sharing(&m, provider.as_ref())
    })
    .await
}

fn analytics_for(meeting: &Meeting) -> Result<Value> {
    Ok(json!({
        "analytics": analyze_meeting(meeting)?,
        "chapters": derive_chapters(meeting)?,
    }))
}

#[tauri::command]
pub async fn meeting_analytics(state: State<'_, Shared>, id: Uuid) -> Reply<Value> {
    let lib = library(&state)?;
    blocking(move || analytics_for(&lookup(&lib, id)?)).await
}

fn related_for(service: &NotetakerService, id: Uuid, limit: Option<usize>) -> Result<Value> {
    Ok(serde_json::to_value(
        service.related_meetings(id, limit.unwrap_or(4).clamp(1, 12))?,
    )?)
}

#[tauri::command]
pub async fn related_meetings(
    state: State<'_, Shared>,
    id: Uuid,
    limit: Option<usize>,
) -> Reply<Value> {
    let (lib, settings) = snapshot(&state)?;
    blocking(move || related_for(&NotetakerService::new(lib, settings), id, limit)).await
}

fn timeline_for(
    service: &NotetakerService,
    query: &str,
    folder: Option<&str>,
    limit: Option<usize>,
) -> Result<Value> {
    Ok(serde_json::to_value(service.topic_timeline(
        query,
        folder,
        limit.unwrap_or(20).clamp(1, 50),
    )?)?)
}

#[tauri::command]
pub async fn topic_timeline(
    state: State<'_, Shared>,
    query: String,
    folder: Option<String>,
    limit: Option<usize>,
) -> Reply<Value> {
    let (lib, settings) = snapshot(&state)?;
    blocking(move || {
        timeline_for(
            &NotetakerService::new(lib, settings),
            &query,
            folder.as_deref(),
            limit,
        )
    })
    .await
}

fn followup_for(
    meeting: &Meeting,
    kind: &str,
    offline: bool,
    force_local: bool,
    config: impl FnOnce() -> Result<Config>,
) -> Result<String> {
    if offline || kind == "actions" {
        return llm::format_offline_action_digest(meeting);
    }
    let kind = kind.parse()?;
    let mode = if force_local {
        Mode::Local
    } else {
        meeting.read_meta()?.mode
    };
    let selected = config()?.select_scenario(mode, llm::Scenario::Summary, None)?;
    let provider = llm::create_provider(selected, mode, Cancellation::default())?;
    llm::generate_followup(meeting, kind, provider.as_ref())
}

#[tauri::command]
pub async fn generate_followup(
    state: State<'_, Shared>,
    id: Uuid,
    kind: String,
    offline: bool,
) -> Reply<String> {
    let (lib, settings) = snapshot(&state)?;
    let force_local = settings.managed_policy.force_local_mode == Some(true);
    blocking(move || {
        followup_for(&lookup(&lib, id)?, &kind, offline, force_local, || {
            policy_config(&settings)
        })
    })
    .await
}

// Never overwrite an arbitrary path supplied by the webview, even via symlinks.
fn validate_export_path(path: &std::path::Path, ext: &str) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext)),
        "Проверьте путь и расширение файла"
    );
    Ok(())
}

fn write_new(
    path: &std::path::Path,
    ext: &str,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    validate_export_path(path, ext)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Нет каталога")?)?;
    write(file.as_file_mut())?;
    file.persist_noclobber(path)?;
    Ok(())
}

fn export_document(
    meeting: &Meeting,
    format: ExportFormat,
    dest: Option<PathBuf>,
    downloads: impl FnOnce() -> Result<PathBuf>,
) -> Result<Value> {
    let content = match format {
        ExportFormat::Html => export_html_report(meeting)?,
        ExportFormat::Obsidian => export_obsidian_markdown(meeting)?,
        _ => {
            let transcript = meeting.read_transcript()?;
            let content = transcript.export(format)?;
            let path = if let Some(path) = dest {
                write_new(&path, format.extension(), |f| {
                    Ok(f.write_all(content.as_bytes())?)
                })?;
                path
            } else {
                meeting.export_transcript(&transcript, format)?
            };
            return Ok(json!({"path":path,"content":content}));
        }
    };
    let ext = format.extension();
    let path = if let Some(path) = dest {
        validate_export_path(&path, ext)?;
        path
    } else {
        downloads()?.join(format!(
            "notetaker-{}-{}.{ext}",
            Local::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..8]
        ))
    };
    // Reports may contain private notes. Check the resolved directory even for
    // explicit destinations so a symlink cannot put a report inside the meeting.
    let dir = path.parent().context("Нет каталога")?.canonicalize()?;
    ensure!(
        !dir.starts_with(meeting.path().canonicalize()?),
        "Выберите папку вне встречи"
    );
    write_new_export(&path, |file| Ok(file.write_all(content.as_bytes())?))?;
    Ok(json!({"path":path,"content":content}))
}

#[tauri::command]
pub async fn export_meeting(
    app: tauri::AppHandle,
    state: State<'_, Shared>,
    id: Uuid,
    format: String,
    dest_path: Option<String>,
) -> Reply<Value> {
    let lib = library(&state)?;
    blocking(move || {
        let format = format.parse().map_err(anyhow::Error::msg)?;
        export_document(
            &lookup(&lib, id)?,
            format,
            dest_path.map(PathBuf::from),
            || Ok(app.path().download_dir()?),
        )
    })
    .await
}
#[tauri::command]
pub async fn export_meeting_wav(
    state: State<'_, Shared>,
    id: Uuid,
    channel: Option<String>,
    dest_path: Option<String>,
) -> Reply<Value> {
    let (lib, settings) = snapshot(&state)?;
    blocking(move || {
        let meeting = lookup(&lib, id)?;
        let name = channel.as_deref().unwrap_or("all");
        let track = match name {
            "all" | "mix" => AudioChannel::All,
            "mic" => AudioChannel::Mic,
            "system" => AudioChannel::System,
            _ => anyhow::bail!("Неизвестный аудиоканал"),
        };
        let service = NotetakerService::new(lib, settings);
        let path = dest_path.map(PathBuf::from).unwrap_or_else(|| {
            // Keep default WAV exports inside `audio/` so delete_audio and retention sweep remove them too.
            meeting
                .path()
                .join("audio")
                .join(format!("export-{name}-{}.wav", Uuid::new_v4()))
        });
        write_new(&path, "wav", |f| service.export_wav(id, track, f))?;
        Ok(json!({"path":path}))
    })
    .await
}
command!(pub(crate)
    rename_or_merge_speaker(id: Uuid, speaker_id: String, name: String) -> Value,
    |b| {
        let meeting = lookup(&b.library, id)?;
        let mut t = meeting.load_transcript()?;
        let target = t.value.speaker_ids().into_iter().find(|other| {
            other != &speaker_id
                && t.value.speaker_name(other).trim().to_lowercase() == name.trim().to_lowercase()
        });
        let undo = t.value.rename_or_merge_speaker(&speaker_id, &name)?;
        meeting.save_transcript(&t.value, t.revision)?;
        b.undo.remove(&id);
        let token = undo.map(|undo| {
            let token = Uuid::new_v4();
            b.undo.insert(id, (token, undo));
            token
        });
        Ok(
            json!({
                "merged":token.is_some(),
                "merged_into":target.filter(|_|token.is_some()),
                "undo_token":token
            }),
        )
    }
);
command!(pub(crate)
    undo_speaker_merge(id: Uuid, undo_token: String) -> (),
    |b| {
        let token = Uuid::parse_str(&undo_token)?;
        let (_, undo) = b
            .undo
            .get(&id)
            .filter(|(key, _)| *key == token)
            .context("Отмена недоступна")?;
        let meeting = lookup(&b.library, id)?;
        let mut t = meeting.load_transcript()?;
        t.value.undo_merge(undo)?;
        meeting.save_transcript(&t.value, t.revision)?;
        b.undo.remove(&id);
        Ok(())
    }
);
command!(pub(crate) list_templates()->Vec<Value>,|b|{
    let root=b.library.root();
    let mut ids=std::collections::BTreeMap::new();
    for id in ["general","one-on-one","client-call","standup","followup-team","followup-client"]{
        ids.insert(id.to_owned(),true);
    }
    let dir=root.join(".templates");
    if dir.is_dir(){
        for entry in std::fs::read_dir(dir)?{
            let entry=entry?;
            if entry.file_type()?.is_file() && let Some(id)=entry.file_name().to_str().and_then(|n|n.strip_suffix(".md")){
                ids.insert(id.to_string(),false);
            }
        }
    }
    Ok(ids.into_iter().filter_map(|(id,builtin)|{
        let t=llm::Template::load(root,&id).ok()?;
        Some(json!({"id":id,"name":t.name,"description":t.description,"builtin":builtin}))
    }).collect())
});
#[tauri::command]
pub async fn run_quick_view(
    state: State<'_, Shared>,
    cloud: State<'_, cloud_worker::CloudWorker>,
    id: Uuid,
    kind: String,
) -> Reply<AnalysisRecord> {
    let (title, prompt) = match kind.as_str() {
        "brief" => (
            "Кратко",
            "Кратко изложи суть встречи и главные выводы в 3–5 пунктах.",
        ),
        "protocol" => (
            "Протокол",
            "Составь протокол встречи: участники, обсуждения, решения и открытые вопросы.",
        ),
        "tasks" => (
            "Задачи",
            "Выпиши задачи, ответственных и сроки. Отметь, какие данные не указаны.",
        ),
        _ => return Err("Неизвестное представление".into()),
    };
    run_analysis(
        state,
        cloud,
        AnalysisRequest {
            scope: llm::AnalysisScope::Meeting { id },
            selection: Default::default(),
            preset: None,
            prompt: prompt.into(),
            title: Some(title.into()),
            provider_override: None,
            model_override: None,
            save: true,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn related_rows_exclude_source_and_bound_limits() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let source = MeetingMeta::new("Запуск", Utc::now());
        let id = source.id;
        lib.create_meeting(source)?;
        for i in 0..13 {
            lib.create_meeting(MeetingMeta::new(format!("Запуск {i}"), Utc::now()))?;
        }
        let service = NotetakerService::new(lib, AppSettings::default());
        for (limit, count) in [(None, 4), (Some(0), 1), (Some(99), 12)] {
            let rows = related_for(&service, id, limit)?;
            let rows = rows.as_array().unwrap();
            assert_eq!(rows.len(), count);
            assert!(rows.iter().all(|row| row["id"] != json!(id)));
            assert_eq!(rows[0]["reasons"], json!(["Общие темы: запуск"]));
        }
        Ok(())
    }

    #[test]
    fn timeline_filters_before_limiting_and_returns_mentions() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let now = Utc::now();
        for i in 0..51 {
            let mut meta = MeetingMeta::new("План", now + chrono::Duration::minutes(i));
            if i == 50 {
                meta.folder = Some("Проект/Бета".into());
            }
            lib.create_meeting(meta)?.write_notes("Запуск и запуск")?;
        }
        let service = NotetakerService::new(lib, AppSettings::default());
        for (limit, count) in [(None, 20), (Some(0), 1), (Some(99), 50)] {
            let rows = timeline_for(&service, "запуск", None, limit)?;
            assert_eq!(rows.as_array().unwrap().len(), count);
        }
        let rows = timeline_for(&service, "запуск", Some("Проект"), Some(1))?;
        assert_eq!(rows[0]["folder"], "Проект/Бета");
        assert_eq!(rows[0]["match_count"], 2);
        assert_eq!(rows[0]["excerpt"], "Запуск и запуск");
        assert!(rows[0]["meeting_id"].is_string());
        Ok(())
    }

    #[test]
    fn offline_insights_and_actions_do_not_load_provider_settings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let meeting =
            Library::open(root.path())?.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        meeting.write_enhanced("## Задачи\n- [ ] Выпустить обновление")?;
        meeting.update_transcript(|t| {
            t.bookmarks.push(notetaker_core::Bookmark {
                id: Uuid::new_v4(),
                at_ms: 1375,
                label: Some("Обновление".into()),
            })
        })?;
        let insights = analytics_for(&meeting)?;
        assert_eq!(insights["analytics"]["total_turns"], 0);
        assert_eq!(insights["chapters"][1]["start_ms"], 1375);
        assert_eq!(insights["chapters"][1]["title"], "Обновление");
        for (kind, offline) in [("actions", false), ("email", true)] {
            let draft = followup_for(&meeting, kind, offline, false, || panic!("offline"))?;
            assert!(draft.contains("Выпустить обновление"));
        }
        let error =
            followup_for(&meeting, "brief", false, false, || anyhow::bail!("policy")).unwrap_err();
        assert_eq!(error.to_string(), "policy");
        let remote: Config = serde_json::from_value(json!({
            "defaults": {"local": "remote", "hybrid": "remote"},
            "providers": [{"id":"remote","kind":"openai","base_url":"https://example.invalid/v1","model":"test"}]
        }))?;
        let error =
            followup_for(&meeting, "email", false, false, || Ok(remote.clone())).unwrap_err();
        assert!(error.to_string().contains("Local"));
        let mut hybrid_meta = MeetingMeta::new("Гибрид", Utc::now());
        hybrid_meta.mode = Mode::Hybrid;
        let hybrid = Library::open(root.path())?.create_meeting(hybrid_meta)?;
        let error = followup_for(&hybrid, "email", false, true, || Ok(remote)).unwrap_err();
        assert!(error.to_string().contains("Local"));
        Ok(())
    }

    #[test]
    fn reports_are_new_files_outside_the_meeting() -> Result<()> {
        let root = tempfile::tempdir()?;
        let downloads = tempfile::tempdir()?;
        let meeting =
            Library::open(root.path())?.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        meeting.write_notes("Детали встречи")?;
        let files = || std::fs::read_dir(meeting.path()).unwrap().count();
        let before = files();
        for format in [ExportFormat::Html, ExportFormat::Obsidian] {
            let result = export_document(&meeting, format, None, || Ok(downloads.path().into()))?;
            let path = PathBuf::from(result["path"].as_str().unwrap());
            assert_eq!(path.parent().unwrap(), downloads.path());
            assert_eq!(path.extension().unwrap(), format.extension());
            let content = std::fs::read_to_string(&path)?;
            assert_eq!(content, result["content"]);
            assert!(content.contains("Детали встречи"));
            assert!(export_document(&meeting, format, Some(path), || unreachable!()).is_err());
            assert!(export_document(&meeting, format, None, || Ok(meeting.path().into())).is_err());
        }
        assert_eq!(files(), before);
        Ok(())
    }

    #[test]
    fn explicit_export_does_not_replace_originals_or_leave_partial_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("notes.txt");
        assert!(write_new(&path, "md", |_| Ok(())).is_err());
        assert!(write_new(&path, "txt", |_| anyhow::bail!("interrupted")).is_err());
        assert!(!path.exists());
        write_new(&path, "txt", |file| Ok(file.write_all(b"original")?))?;
        assert!(write_new(&path, "txt", |_| Ok(())).is_err());
        assert_eq!(std::fs::read(path)?, b"original");
        Ok(())
    }
}
