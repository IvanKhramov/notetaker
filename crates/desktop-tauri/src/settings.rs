use super::*;
use llm::CredentialStore;
use notetaker_pipeline::remote_asr::{Backend as RemoteBackend, RemoteAsr};
use serde::Serialize;

impl Backend {
    pub fn configure(&mut self, change: impl FnOnce(&mut AppSettings)) -> Result<()> {
        let mut next = AppSettings::load()?;
        change(&mut next);
        next.save()?;
        self.settings.managed_policy.apply_to(&mut next);
        self.settings = next;
        Ok(())
    }
}
pub fn policy_config(s: &AppSettings) -> Result<Config> {
    let mut cfg = Config::load()?;
    let p = &s.managed_policy;
    cfg.providers.retain(|provider| {
        let local = provider.validate(Mode::Local).is_ok();
        (p.force_local_mode != Some(true) || local)
            && p.allowed_llm_providers
                .as_ref()
                .is_none_or(|ids| ids.contains(&provider.id))
            && (local
                || p.org_llm_url
                    .as_ref()
                    .is_none_or(|url| url == &provider.base_url))
    });
    if p.force_local_mode == Some(true) {
        cfg.defaults.hybrid = cfg.defaults.local.clone();
    }
    Ok(cfg)
}
pub fn effective_config(state: &Shared) -> Reply<Config> {
    let (_, s) = snapshot(state)?;
    policy_config(&s).map_err(|e| e.to_string())
}
command!(pub(crate) managed_policy_status()->Value,|b|{
    let p=&b.settings.managed_policy;
    Ok(json!({
        "locked_fields":p.locked_fields(),
        "force_local_mode":p.force_local_mode.unwrap_or_default(),
        "disable_cloud_sync":p.disable_cloud_sync.unwrap_or_default(),
        "disable_auto_updates":p.disable_auto_updates.unwrap_or_default()
    }))
});
command!(pub(crate)
    preflight_recording(
        folder: Option<String>,
        app: Option<String>,
        template: Option<String>,
    ) -> Value,
    |b| {
        let mut p = b.service.preflight_recording(
            app.as_deref().unwrap_or("Встреча"),
            folder.as_deref(),
            None,
        )?;
        let folders = b.library.load_folders()?;
        let mode = p
            .folder
            .as_ref()
            .and_then(|name| folders.value.get(name)?.mode);
        if let Some(t) = template.filter(|t| !t.is_empty() && t != "Обычный")
            && llm::Template::load(b.library.root(), template_id(&t)).is_err()
        {
            p.warnings.push("Шаблон недоступен".into());
        }
        if p.effective_mode == Mode::Hybrid
            && let Some(desc) = remote_asr_disclosure(&b.settings)
        {
            p.warnings.push(desc);
        }
        Ok(
            json!({
                "effective_mode":p.effective_mode,
                "folder_mode":mode,
                "warnings":p.warnings,
                "locked_by_policy":b.settings.managed_policy.locked_fields()
            }),
        )
    }
);
command!(pub(crate)
    save_call_detection(detect_calls: bool, auto_record_apps: Vec<String>) -> (),
    |b| {
        b.configure(|s| {
            s.detect_calls = detect_calls;
            s.auto_record_apps = auto_record_apps;
        })
    }
);
#[tauri::command]
pub(crate) fn save_dictation_config(
    app: tauri::AppHandle,
    state: State<'_, Shared>,
    enabled: bool,
    hotkey: String,
    snippets: Option<Vec<notetaker_core::app_config::DictationSnippet>>,
) -> Reply<()> {
    let mut b = state.lock().map_err(|_| "Сервис недоступен")?;
    b.configure(|s| {
        s.dictation_enabled = enabled;
        s.dictation_hotkey = hotkey;
        if let Some(items) = snippets {
            s.dictation_snippets = items;
        }
    })
    .map_err(|e| e.to_string())?;
    let err = tray::register_from_settings(&app, &b.settings)
        .err()
        .map(|e| e.to_string());
    b.hotkey_error = err;
    Ok(())
}
command!(pub(crate)
    mcp_config_snippet(client: String, scope_folder: Option<String>) -> Value,
    |b| {
        let mut args = vec!["mcp".to_string()];
        if let Some(folder) = scope_folder.filter(|s| !s.is_empty()) {
            ensure!(
                b.library.load_folders()?.value.contains_key(&folder),
                "Папка не найдена"
            );
            args.extend(["--scope-folder".into(), folder]);
        }
        if b.settings.mcp_exclude_local {
            args.push("--exclude-local".into())
        }
        let dir = match client.as_str() {
            "claude" => ".claude",
            "cursor" => ".cursor",
            "codex" => ".agents",
            _ => anyhow::bail!("Неизвестный клиент"),
        };
        let snippet = if client == "codex" {
            format!(
                "[mcp_servers.notetaker]\ncommand = \"notetaker\"\nargs = {}",
                toml::Value::try_from(args)?
            )
        } else {
            serde_json::to_string_pretty(
                &json!({"mcpServers":{"notetaker":{"command":"notetaker","args":args}}}),
            )?
        };
        Ok(
            json!({"snippet":snippet,"skill_install":format!("mkdir -p ~/{dir}/skills/notetaker && cp skills/notetaker/SKILL.md ~/{dir}/skills/notetaker/")}),
        )
    }
);

#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteConfig {
    enabled: bool,
    provider: String,
    base_url: String,
    model: String,
    language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
}
impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "openai".into(),
            base_url: String::new(),
            model: "whisper-1".into(),
            language: "ru".into(),
            folder_id: None,
        }
    }
}
impl RemoteConfig {
    fn path() -> Result<PathBuf> {
        Ok(AppSettings::config_path()?.with_file_name("remote-asr.toml"))
    }
    fn load() -> Result<Self> {
        match std::fs::read_to_string(Self::path()?) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }
    fn build(&self, mode: Mode, vocabulary: Vocabulary, key: Option<String>) -> Result<RemoteAsr> {
        let backend = match self.provider.as_str() {
            "openai" => RemoteBackend::OpenAi {
                base_url: self.base_url.clone(),
                model: self.model.clone(),
                api_key: key,
                vocabulary,
            },
            "speechkit" => RemoteBackend::SpeechKit {
                endpoint: self.base_url.clone(),
                api_key: key.context("Нужен ключ SpeechKit")?,
                folder_id: self.folder_id.clone().filter(|v| !v.is_empty()),
            },
            _ => anyhow::bail!("Неизвестный провайдер ASR"),
        };
        RemoteAsr::new(mode, backend, &self.language)
    }
    fn key_id(&self) -> String {
        // A changed endpoint must never receive the old endpoint's credential.
        use sha2::{Digest, Sha256};
        format!(
            "remote-asr-{}-{:x}",
            self.provider,
            Sha256::digest(self.base_url.as_bytes())
        )
    }
}
pub fn remote_asr_disclosure(s: &AppSettings) -> Option<String> {
    let p = &s.managed_policy;
    if p.force_local_mode == Some(true) {
        return None;
    }
    let cfg = RemoteConfig::load().ok()?;
    let allowed = |name: &str| {
        p.allowed_asr_modes
            .as_ref()
            .is_none_or(|list| list.iter().any(|x| x == name))
    };
    if !cfg.enabled || !(allowed("remote") || allowed(&cfg.provider)) {
        return None;
    }
    let host = if cfg.provider == "speechkit" {
        "Yandex SpeechKit"
    } else if cfg.base_url.trim().is_empty() {
        "внешний сервер ASR"
    } else {
        cfg.base_url.trim()
    };
    Some(format!(
        "Для Hybrid-встреч звук отправляется на внешний ASR ({host}) с откатом на локальную модель. Local-встречи распознаются только на этом устройстве."
    ))
}
pub fn remote(s: &AppSettings, mode: Mode, asr: &AsrConfig) -> Result<Option<RemoteAsr>> {
    let p = &s.managed_policy;
    let cfg = RemoteConfig::load()?;
    let allowed = |name: &str| {
        p.allowed_asr_modes
            .as_ref()
            .is_none_or(|list| list.iter().any(|x| x == name))
    };
    ensure!(
        allowed("local"),
        "Локальное распознавание запрещено политикой"
    );
    if !cfg.enabled || mode == Mode::Local || !(allowed("remote") || allowed(&cfg.provider)) {
        return Ok(None);
    }
    ensure!(
        p.org_asr_url.as_ref().is_none_or(|u| u == &cfg.base_url),
        "Адрес ASR запрещён политикой"
    );
    let key = OsCredentialStore.read(&cfg.key_id()).ok();
    Ok(Some(cfg.build(mode, asr.vocabulary.clone(), key)?))
}
command!(pub(crate) get_remote_asr_config()->Value,|_b|{Ok(serde_json::to_value(RemoteConfig::load()?)?)});
command!(pub(crate)
    save_remote_asr_config(config: RemoteConfig, api_key: Option<String>) -> (),
    |b| {
        let path = RemoteConfig::path()?;
        let dir = path.parent().context("Нет каталога настроек")?;
        std::fs::create_dir_all(dir)?;

        let id = config.key_id();
        if config.enabled {
            let p = &b.settings.managed_policy;
            ensure!(
                p.force_local_mode != Some(true)
                    && p.org_asr_url
                        .as_ref()
                        .is_none_or(|url| url == &config.base_url),
                "Удалённый ASR запрещён политикой"
            );
            let key = api_key
                .clone()
                .or_else(|| OsCredentialStore.read(&id).ok());
            config.build(Mode::Hybrid, Vocabulary::default(), key)?;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        std::fs::write(tmp.path(), toml::to_string_pretty(&config)?)?;
        tmp.as_file_mut().sync_all()?;
        ensure!(
            matches!(config.provider.as_str(), "speechkit" | "openai"),
            "Неизвестный провайдер ASR"
        );
        if let Some(key) = api_key {
            if key.is_empty() {
                OsCredentialStore.delete(&id)?;
            } else {
                OsCredentialStore.write(&id, &key)?;
            }
        }
        tmp.persist(path)?;
        Ok(())
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_keys_are_scoped_to_provider_and_endpoint() {
        let mut cfg = RemoteConfig {
            provider: "openai".into(),
            base_url: "https://first.example".into(),
            ..Default::default()
        };
        let key = cfg.key_id();
        cfg.base_url = "https://second.example".into();
        assert_ne!(key, cfg.key_id());
        cfg.base_url = "https://first.example".into();
        cfg.provider = "speechkit".into();
        assert_ne!(key, cfg.key_id());
    }
    #[test]
    fn remote_config_rejects_inline_keys() {
        assert!(toml::from_str::<RemoteConfig>("api_key = 'secret'").is_err());
    }
}
