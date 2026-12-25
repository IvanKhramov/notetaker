use super::*;
use notetaker_core::{AudioChannel, ExportFormat, builtin_presets};
use std::io::Write;

command!(pub(crate)
    add_vocabulary_term(term: String, alias: Option<String>) -> (),
    |b| {
        Vocabulary::add_term_to_library(b.library.root(), &term, alias.as_deref())?;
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

// Never overwrite an arbitrary path supplied by the webview, even via symlinks.
fn write_new(
    path: &std::path::Path,
    ext: &str,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext)),
        "Проверьте путь и расширение файла"
    );
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Нет каталога")?)?;
    write(file.as_file_mut())?;
    file.persist_noclobber(path)?;
    Ok(())
}
#[tauri::command]
pub async fn export_meeting(
    state: State<'_, Shared>,
    id: Uuid,
    format: String,
    dest_path: Option<String>,
) -> Reply<Value> {
    let lib = library(&state)?;
    blocking(move || {
        let m = lookup(&lib, id)?;
        let transcript = m.read_transcript()?;
        let format = format.parse::<ExportFormat>().map_err(anyhow::Error::msg)?;
        let content = transcript.export(format)?;
        let path = if let Some(dest) = dest_path {
            let path = PathBuf::from(dest);
            write_new(&path, format.extension(), |f| {
                Ok(f.write_all(content.as_bytes())?)
            })?;
            path
        } else {
            m.export_transcript(&transcript, format)?
        };
        Ok(json!({"path":path,"content":content}))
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
