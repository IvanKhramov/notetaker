use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use notetaker_core::ExportSelection;
use notetaker_llm::{Config as LlmConfig, config_write};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudProviderKind {
    YandexDisk,
    GoogleDrive,
}

impl CloudProviderKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::YandexDisk => "Яндекс Диск",
            Self::GoogleDrive => "Google Drive",
        }
    }

    pub fn default_remote_root(self) -> &'static str {
        match self {
            Self::YandexDisk => "/notetaker",
            Self::GoogleDrive => "notetaker",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudTargetConfig {
    pub id: String,
    pub provider: CloudProviderKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub remote_root: String,
    pub enabled: bool,
    pub auto_upload: bool,
    pub include_local: bool,
    pub debounce_secs: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    pub selection: ExportSelection,
    /// Optional user-provided OAuth client ID override (never a secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
}

impl Default for CloudTargetConfig {
    fn default() -> Self {
        Self::new(CloudProviderKind::YandexDisk, None)
    }
}

impl CloudTargetConfig {
    pub fn new(provider: CloudProviderKind, label: Option<String>) -> Self {
        Self {
            id: format!(
                "{}-{}",
                match provider {
                    CloudProviderKind::YandexDisk => "yandex",
                    CloudProviderKind::GoogleDrive => "gdrive",
                },
                &Uuid::now_v7().to_string()[..8]
            ),
            provider,
            label: label
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| provider.display_name().to_owned()),
            account: None,
            remote_root: provider.default_remote_root().to_owned(),
            enabled: true,
            auto_upload: true,
            include_local: false,
            debounce_secs: 45,
            folders: Vec::new(),
            selection: ExportSelection::default(),
            oauth_client_id: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.trim().is_empty() && !self.id.chars().any(char::is_control),
            "Некорректный идентификатор подключения"
        );
        ensure!(
            !self.remote_root.trim().is_empty(),
            "Укажите папку на диске"
        );
        ensure!(
            !self.remote_root.contains(".."),
            "Путь на диске не должен содержать .."
        );
        Ok(())
    }

    pub fn normalized_remote_root(&self) -> String {
        let trimmed = self.remote_root.trim().trim_matches('/');
        if trimmed.is_empty() {
            "notetaker".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudConfig {
    #[serde(default)]
    pub targets: Vec<CloudTargetConfig>,
}

impl CloudConfig {
    pub fn config_path() -> Result<PathBuf> {
        LlmConfig::path()
    }

    pub fn load() -> Result<Self> {
        Self::load_from_path(&Self::config_path()?)
    }

    pub fn load_from_path(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("Чтение {}", path.display())),
        };
        let root: toml::Table = toml::from_str(&text)
            .map_err(|_| anyhow::anyhow!("Некорректный TOML в {}", path.display()))?;
        let Some(cloud) = root.get("cloud") else {
            return Ok(Self::default());
        };
        let config: Self = cloud
            .clone()
            .try_into()
            .map_err(|e| anyhow::anyhow!("Некорректная секция [cloud]: {e}"))?;
        for target in &config.targets {
            target.validate()?;
        }
        Ok(config)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to_path(&Self::config_path()?)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        for target in &self.targets {
            target.validate()?;
        }
        let value = toml::Value::try_from(self).context("Сериализация настроек облака")?;
        config_write::save(path, config_write::Section::Cloud, value)
    }

    pub fn upsert_target(&mut self, target: CloudTargetConfig) -> Result<()> {
        target.validate()?;
        if let Some(existing) = self.targets.iter_mut().find(|t| t.id == target.id) {
            *existing = target;
        } else {
            self.targets.push(target);
        }
        Ok(())
    }

    pub fn remove_target(&mut self, id: &str) -> bool {
        let before = self.targets.len();
        self.targets.retain(|t| t.id != id);
        self.targets.len() != before
    }

    pub fn find_target(&self, id: &str) -> Option<&CloudTargetConfig> {
        self.targets.iter().find(|t| t.id == id)
    }
}
