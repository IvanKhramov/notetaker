use std::{collections::HashSet, fs, time::Duration};

use anyhow::{Context, Result, bail};
use notetaker_core::ArtifactContent;
use reqwest::StatusCode;
use serde::Deserialize;

use crate::provider::{AccountInfo, CloudStorage, UploadResult};

pub const YANDEX_DISK_API_BASE: &str = "https://cloud-api.yandex.net";

pub struct YandexDiskClient {
    api_base: String,
    http: reqwest::blocking::Client,
    token: String,
    refresh_token_fn: Option<Box<dyn FnMut() -> Result<String>>>,
    ensured_dirs: HashSet<String>,
}

impl YandexDiskClient {
    pub fn new(
        token: String,
        api_base: Option<String>,
        refresh_token_fn: Option<Box<dyn FnMut() -> Result<String>>>,
    ) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .context("Создание HTTP-клиента Яндекс Диска")?;
        Ok(Self {
            api_base: api_base
                .unwrap_or_else(|| YANDEX_DISK_API_BASE.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            http,
            token,
            refresh_token_fn,
            ensured_dirs: HashSet::new(),
        })
    }

    fn auth_header(&self) -> String {
        format!("OAuth {}", self.token)
    }

    fn send_with_refresh(
        &mut self,
        mut build: impl FnMut(&reqwest::blocking::Client, &str) -> reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::Response> {
        let auth = self.auth_header();
        let response = build(&self.http, &auth).send()?;
        if response.status() == StatusCode::UNAUTHORIZED
            && let Some(ref mut refresh) = self.refresh_token_fn
        {
            self.token = refresh()?;
            let new_auth = self.auth_header();
            return Ok(build(&self.http, &new_auth).send()?);
        }
        Ok(response)
    }

    fn disk_path(path: &str) -> String {
        let trimmed = path.trim().trim_matches('/');
        if trimmed.is_empty() {
            "disk:/".to_owned()
        } else {
            format!("disk:/{trimmed}")
        }
    }

    fn ensure_single_dir(&mut self, path: &str) -> Result<()> {
        let normalized = Self::disk_path(path);
        if self.ensured_dirs.contains(&normalized) {
            return Ok(());
        }
        let url = format!("{}/v1/disk/resources", self.api_base);
        let response = self
            .send_with_refresh(|http, auth| {
                http.put(&url)
                    .header("Authorization", auth)
                    .query(&[("path", normalized.as_str())])
            })
            .with_context(|| format!("Создание папки {normalized} на Яндекс Диске"))?;
        let status = response.status();
        // 201 Created, 409 Conflict (already exists) are both valid.
        if status.is_success() || status == StatusCode::CONFLICT {
            self.ensured_dirs.insert(normalized);
            return Ok(());
        }
        bail!("Яндекс Диск не создал папку {normalized} (HTTP {status})");
    }
}

#[derive(Deserialize)]
struct DiskInfoResponse {
    #[serde(default)]
    total_space: Option<u64>,
    #[serde(default)]
    used_space: Option<u64>,
    #[serde(default)]
    user: Option<DiskUser>,
}

#[derive(Deserialize)]
struct DiskUser {
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct UploadHrefResponse {
    href: String,
}

impl CloudStorage for YandexDiskClient {
    fn account_info(&mut self) -> Result<AccountInfo> {
        let url = format!("{}/v1/disk", self.api_base);
        let response = self
            .send_with_refresh(|http, auth| http.get(&url).header("Authorization", auth))
            .context("Запрос сведений Яндекс Диска")?;
        if !response.status().is_success() {
            bail!("Ошибка доступа к Яндекс Диску (HTTP {})", response.status());
        }
        let info: DiskInfoResponse = response.json().context("Разбор ответа Яндекс Диска")?;
        let account = info
            .user
            .as_ref()
            .and_then(|u| u.login.clone().or_else(|| u.display_name.clone()))
            .unwrap_or_else(|| "Яндекс Диск".to_owned());
        let display_name = info.user.and_then(|u| u.display_name);
        Ok(AccountInfo {
            account,
            display_name,
            total_space: info.total_space,
            used_space: info.used_space,
        })
    }

    fn ensure_dir(&mut self, full_remote_dir: &str) -> Result<String> {
        let trimmed = full_remote_dir.trim().trim_matches('/');
        if trimmed.is_empty() {
            return Ok("disk:/".to_owned());
        }
        let mut current = String::new();
        for part in trimmed.split('/').filter(|p| !p.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            self.ensure_single_dir(&current)?;
        }
        Ok(Self::disk_path(&current))
    }

    fn upload_file(
        &mut self,
        _parent_id: &str,
        full_remote_path: &str,
        _file_name: &str,
        mime_type: &str,
        _existing_remote_id: Option<&str>,
        content: &ArtifactContent,
    ) -> Result<UploadResult> {
        let remote = Self::disk_path(full_remote_path);
        let url = format!("{}/v1/disk/resources/upload", self.api_base);
        let response = self
            .send_with_refresh(|http, auth| {
                http.get(&url)
                    .header("Authorization", auth)
                    .query(&[("path", remote.as_str()), ("overwrite", "true")])
            })
            .with_context(|| format!("Получение URL загрузки для {remote}"))?;
        if !response.status().is_success() {
            bail!(
                "Яндекс Диск отказал в загрузке {remote} (HTTP {})",
                response.status()
            );
        }
        let href: UploadHrefResponse = response.json().context("Разбор upload href")?;

        let put = match content {
            ArtifactContent::Bytes(bytes) => self
                .http
                .put(&href.href)
                .header("Content-Type", mime_type)
                .body(bytes.clone())
                .send()
                .with_context(|| format!("Загрузка файла {remote}"))?,
            ArtifactContent::File(path) => {
                let file = fs::File::open(path)
                    .with_context(|| format!("Открытие файла {}", path.display()))?;
                let len = file.metadata()?.len();
                self.http
                    .put(&href.href)
                    .header("Content-Type", mime_type)
                    .header("Content-Length", len)
                    .body(reqwest::blocking::Body::sized(file, len))
                    .send()
                    .with_context(|| format!("Загрузка файла {remote}"))?
            }
        };
        if !put.status().is_success() {
            bail!(
                "Не удалось загрузить файл {remote} на Яндекс Диск (HTTP {})",
                put.status()
            );
        }
        Ok(UploadResult { remote_id: remote })
    }
}
