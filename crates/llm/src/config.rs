use std::{
    collections::HashSet,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use directories::ProjectDirs;
use notetaker_core::{Mode, policy::ManagedPolicy};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub ktalk: Option<crate::ktalk::Settings>,
    #[serde(default)]
    pub cloud: Option<toml::Value>,
    pub defaults: Defaults,
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub scenarios: Scenarios,
    /// Opt-in HTTP embeddings. Only loopback providers can index Local sources.
    #[serde(default)]
    pub embeddings: ModelChoice,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub local: String,
    pub hybrid: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scenarios {
    pub summary: ModelChoice,
    pub chat: ModelChoice,
    pub analysis: ModelChoice,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelChoice {
    /// Empty fields inherit the privacy-specific default provider and its model.
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Copy)]
pub enum Scenario {
    Summary,
    Chat,
    Analysis,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    ClaudeCli,
    CodexCli,
    /// The llama.cpp server notetaker downloads and runs on loopback.
    Builtin,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub id: String,
    pub kind: ProviderKind,
    /// API root, including /v1 where required (never a completions/messages URL).
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    /// Name of an environment variable, never an API key itself.
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub key_source: KeySource,
    #[serde(default = "default_context")]
    pub context_tokens: usize,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum KeySource {
    #[default]
    Env,
    Credential,
}

fn default_context() -> usize {
    150_000
}

impl ProviderKind {
    pub fn is_cli(self) -> bool {
        matches!(self, Self::ClaudeCli | Self::CodexCli)
    }
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        let dirs = ProjectDirs::from("", "", "notetaker")
            .context("cannot locate the notetaker configuration directory")?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    /// Resolve both initial and mid-request choices against the same restrictions.
    pub fn apply_policy(&mut self, policy: &ManagedPolicy) {
        self.providers
            .retain(|provider| provider.allowed_by(policy));
        if policy.force_local_mode == Some(true) {
            self.defaults.hybrid = self.defaults.local.clone();
        }
    }

    pub fn load() -> Result<Self> {
        Self::from_path(&Self::path()?)
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read {}; see docs/llm.md", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self> {
        // Do not echo TOML excerpts: a user may accidentally paste a secret.
        let config: Self = toml::from_str(text).map_err(|_| {
            anyhow::anyhow!("invalid LLM config.toml; see docs/llm.md for the schema")
        })?;
        let mut ids = HashSet::new();
        for provider in &config.providers {
            ensure!(
                ids.insert(&provider.id),
                "duplicate provider id in config.toml"
            );
            provider.validate(Mode::Hybrid)?;
        }
        // A remote Local default only fails Local meetings at select(); it must
        // not block Hybrid meetings from loading the same config.
        for id in [&config.defaults.local, &config.defaults.hybrid] {
            ensure!(
                config.providers.iter().any(|provider| &provider.id == id),
                "AI для этого режима не выбран. Откройте «Настройки → AI»."
            );
        }
        for choice in [
            &config.scenarios.summary,
            &config.scenarios.chat,
            &config.scenarios.analysis,
            &config.embeddings,
        ] {
            ensure!(
                choice.provider.is_empty()
                    || config.providers.iter().any(|p| p.id == choice.provider),
                "Провайдер сценария не настроен"
            );
        }
        if !config.embeddings.provider.is_empty() {
            ensure!(
                !config.embeddings.model.trim().is_empty(),
                "Укажите модель embeddings"
            );
            ensure!(
                config
                    .select(Mode::Hybrid, Some(&config.embeddings.provider))?
                    .kind
                    == ProviderKind::Openai,
                "Embeddings требуют OpenAI-совместимый API"
            );
        }
        Ok(config)
    }

    /// An explicitly selected cloud scenario never bypasses a Local meeting.
    /// Local falls back to the local default, without a cloud-specific model.
    pub fn select_scenario(
        &self,
        mode: Mode,
        scenario: Scenario,
        override_id: Option<&str>,
    ) -> Result<ProviderConfig> {
        if let Some(id) = override_id {
            return Ok(self.select(mode, Some(id))?.clone());
        }
        let choice = match scenario {
            Scenario::Summary => &self.scenarios.summary,
            Scenario::Chat => &self.scenarios.chat,
            Scenario::Analysis => &self.scenarios.analysis,
        };
        let mut provider = if choice.provider.is_empty() {
            self.select(mode, None)?.clone()
        } else if mode == Mode::Local && self.select(mode, Some(&choice.provider)).is_err() {
            return Ok(self.select(mode, None)?.clone());
        } else {
            self.select(mode, Some(&choice.provider))?.clone()
        };
        if !(mode == Mode::Local && choice.provider.is_empty()) && !choice.model.trim().is_empty() {
            provider.model = choice.model.clone();
        }
        provider.validate(mode)?;
        Ok(provider)
    }

    pub fn select(&self, mode: Mode, id: Option<&str>) -> Result<&ProviderConfig> {
        let id = id.unwrap_or(match mode {
            Mode::Local => &self.defaults.local,
            Mode::Hybrid => &self.defaults.hybrid,
        });
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.id == id)
            .context("AI для этого режима не выбран. Откройте «Настройки → AI».")?;
        provider.validate(mode)?;
        Ok(provider)
    }
}

impl ProviderConfig {
    pub(crate) fn allowed_by(&self, policy: &ManagedPolicy) -> bool {
        let local = self.validate(Mode::Local).is_ok();
        (policy.force_local_mode != Some(true) || local)
            && policy
                .allowed_llm_providers
                .as_ref()
                .is_none_or(|ids| ids.contains(&self.id))
            && (local
                || policy
                    .org_llm_url
                    .as_ref()
                    .is_none_or(|url| url == &self.base_url))
    }

    /// Validate privacy before reading a key, constructing a client, or doing I/O.
    pub fn validate(&self, mode: Mode) -> Result<reqwest::Url> {
        ensure!(
            !self.id.trim().is_empty() && !self.id.chars().any(char::is_control),
            "LLM provider id must not be empty"
        );
        ensure!(
            self.context_tokens > 0,
            "LLM context_tokens must be positive"
        );
        if self.kind == ProviderKind::Builtin {
            // The address is chosen at launch and is always 127.0.0.1.
            ensure!(
                self.key_source == KeySource::Env && self.api_key_env.is_none(),
                "Встроенный AI не использует ключи"
            );
            return Ok(reqwest::Url::parse("http://127.0.0.1/").expect("static URL"));
        }
        if self.kind.is_cli() {
            ensure!(
                mode != Mode::Local,
                "Режим Local запрещает облачные CLI-провайдеры. Выберите Hybrid для этой встречи."
            );
            ensure!(
                self.key_source == KeySource::Env && self.api_key_env.is_none(),
                "CLI использует собственный вход; ключи не настраиваются"
            );
            return Ok(reqwest::Url::parse("https://cli.invalid").expect("static URL"));
        }
        let url = reqwest::Url::parse(&self.base_url)
            .map_err(|_| anyhow::anyhow!("invalid LLM base_url"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
            "LLM base_url must be an HTTP(S) URL with a host"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "LLM base_url must not contain credentials, a query, or a fragment"
        );
        if mode == Mode::Local {
            let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
            let loopback = host.eq_ignore_ascii_case("localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
            if !loopback {
                bail!(
                    "Встреча в режиме Local: нужен локальный AI (localhost). Переключите встречу в Hybrid или настройте локальный AI."
                );
            }
        }
        ensure!(
            !self.model.trim().is_empty(),
            "LLM provider model must not be empty"
        );
        ensure!(
            self.api_key_env
                .as_ref()
                .is_none_or(|name| !name.is_empty()),
            "api_key_env must name an environment variable"
        );
        Ok(url)
    }
}

#[cfg(test)]
mod scenario_tests {
    use super::*;
    #[test]
    fn scenarios_inherit_defaults_override_models_and_fall_back_for_local() {
        let base = "[defaults]\nlocal='local'\nhybrid='cloud'\n[[providers]]\nid='local'\nkind='openai'\nbase_url='http://localhost:11434/v1'\nmodel='local-model'\n[[providers]]\nid='cloud'\nkind='openai'\nbase_url='https://example.invalid/v1'\nmodel='default-cloud'\n";
        let inherited =
            Config::parse(&format!("{base}\n[scenarios.chat]\nmodel='cloud-only'")).unwrap();
        assert_eq!(
            inherited
                .select_scenario(Mode::Local, Scenario::Chat, None)
                .unwrap()
                .model,
            "local-model"
        );
        let config = Config::parse(base).unwrap();
        assert_eq!(
            config
                .select_scenario(Mode::Hybrid, Scenario::Chat, None)
                .unwrap()
                .model,
            "default-cloud"
        );
        let config = Config::parse(&format!("{base}\n[scenarios.chat]\nprovider='cloud'\nmodel='chat-model'\n[scenarios.summary]\nprovider='local'\nmodel='summary-model'\n")).unwrap();
        assert_eq!(
            config
                .select_scenario(Mode::Hybrid, Scenario::Chat, None)
                .unwrap()
                .model,
            "chat-model"
        );
        assert_eq!(
            config
                .select_scenario(Mode::Hybrid, Scenario::Summary, None)
                .unwrap()
                .model,
            "summary-model"
        );
        let local = config
            .select_scenario(Mode::Local, Scenario::Chat, None)
            .unwrap();
        assert_eq!(local.id, "local");
        assert_eq!(local.model, "local-model");
        assert!(
            config
                .select_scenario(Mode::Local, Scenario::Chat, Some("cloud"))
                .is_err()
        );
        assert_eq!(
            config
                .select_scenario(Mode::Hybrid, Scenario::Summary, Some("cloud"))
                .unwrap()
                .model,
            "default-cloud"
        );
    }
}
