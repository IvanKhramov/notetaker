use std::{collections::HashMap, fs, time::Duration};

use anyhow::{Context, Result, bail};
use notetaker_core::ArtifactContent;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::provider::{AccountInfo, CloudStorage, UploadResult};

pub const GOOGLE_DRIVE_API_BASE: &str = "https://www.googleapis.com";
const MULTIPART_LIMIT_BYTES: u64 = 4 * 1024 * 1024;

pub struct GoogleDriveClient {
    api_base: String,
    http: reqwest::blocking::Client,
    token: String,
    refresh_token_fn: Option<Box<dyn FnMut() -> Result<String>>>,
    folder_cache: HashMap<String, String>,
}

impl GoogleDriveClient {
    pub fn new(
        token: String,
        api_base: Option<String>,
        refresh_token_fn: Option<Box<dyn FnMut() -> Result<String>>>,
        initial_folder_cache: HashMap<String, String>,
    ) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .context("Создание HTTP-клиента Google Drive")?;
        Ok(Self {
            api_base: api_base
                .unwrap_or_else(|| GOOGLE_DRIVE_API_BASE.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            http,
            token,
            refresh_token_fn,
            folder_cache: initial_folder_cache,
        })
    }

    pub fn folder_cache(&self) -> &HashMap<String, String> {
        &self.folder_cache
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.token)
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

    fn escape_query(value: &str) -> String {
        value.replace('\\', "\\\\").replace('\'', "\\'")
    }

    fn find_or_create_folder(&mut self, parent_id: Option<&str>, name: &str) -> Result<String> {
        let escaped = Self::escape_query(name);
        let parent_clause = parent_id
            .map(|p| format!(" and '{}' in parents", Self::escape_query(p)))
            .unwrap_or_else(|| " and 'root' in parents".to_owned());
        let query = format!(
            "name = '{escaped}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false{parent_clause}"
        );
        let list_url = format!("{}/drive/v3/files", self.api_base);
        let response = self
            .send_with_refresh(|http, auth| {
                http.get(&list_url).header("Authorization", auth).query(&[
                    ("q", query.as_str()),
                    ("fields", "files(id,name)"),
                    ("pageSize", "1"),
                ])
            })
            .with_context(|| format!("Поиск папки {name} в Google Drive"))?;
        if !response.status().is_success() {
            bail!(
                "Google Drive не вернул список папок (HTTP {})",
                response.status()
            );
        }
        let listed: FileListResponse = response.json().context("Разбор списка папок Drive")?;
        if let Some(found) = listed.files.into_iter().next() {
            return Ok(found.id);
        }

        let mut body = json!({
            "name": name,
            "mimeType": "application/vnd.google-apps.folder",
        });
        if let Some(parent) = parent_id {
            body["parents"] = json!([parent]);
        }
        let create = self
            .send_with_refresh(|http, auth| {
                http.post(&list_url)
                    .header("Authorization", auth)
                    .query(&[("fields", "id")])
                    .json(&body)
            })
            .with_context(|| format!("Создание папки {name} в Google Drive"))?;
        if !create.status().is_success() {
            bail!(
                "Google Drive не создал папку {name} (HTTP {})",
                create.status()
            );
        }
        let created: FileIdResponse = create.json().context("Разбор созданной папки Drive")?;
        Ok(created.id)
    }

    fn update_existing_media(
        &mut self,
        file_id: &str,
        mime_type: &str,
        content: &ArtifactContent,
    ) -> Result<Option<String>> {
        let url = format!("{}/upload/drive/v3/files/{file_id}", self.api_base);
        let response = match content {
            ArtifactContent::Bytes(bytes) => self.send_with_refresh(|http, auth| {
                http.patch(&url)
                    .header("Authorization", auth)
                    .header("Content-Type", mime_type)
                    .query(&[("uploadType", "media"), ("fields", "id")])
                    .body(bytes.clone())
            })?,
            ArtifactContent::File(path) => {
                let len = fs::metadata(path)?.len();
                self.send_with_refresh(|http, auth| {
                    let file = fs::File::open(path).ok();
                    let req = http
                        .patch(&url)
                        .header("Authorization", auth)
                        .header("Content-Type", mime_type)
                        .header("Content-Length", len)
                        .query(&[("uploadType", "media"), ("fields", "id")]);
                    if let Some(file) = file {
                        req.body(reqwest::blocking::Body::sized(file, len))
                    } else {
                        req
                    }
                })?
            }
        };
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!(
                "Не удалось обновить файл в Google Drive (HTTP {})",
                response.status()
            );
        }
        let updated: FileIdResponse = response.json().context("Разбор ответа Drive PATCH")?;
        Ok(Some(updated.id))
    }

    fn upload_new_multipart(
        &mut self,
        parent_id: &str,
        file_name: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let boundary = format!("notetaker_{}", uuid::Uuid::now_v7().simple());
        let metadata = json!({
            "name": file_name,
            "parents": [parent_id],
        })
        .to_string();
        let mut body = Vec::with_capacity(metadata.len() + bytes.len() + 256);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
        body.extend_from_slice(metadata.as_bytes());
        body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
        body.extend_from_slice(format!("Content-Type: {mime_type}\r\n\r\n").as_bytes());
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let url = format!("{}/upload/drive/v3/files", self.api_base);
        let content_type = format!("multipart/related; boundary={boundary}");
        let response = self
            .send_with_refresh(|http, auth| {
                http.post(&url)
                    .header("Authorization", auth)
                    .header("Content-Type", &content_type)
                    .query(&[("uploadType", "multipart"), ("fields", "id")])
                    .body(body.clone())
            })
            .with_context(|| format!("Загрузка {file_name} в Google Drive"))?;
        if !response.status().is_success() {
            bail!(
                "Google Drive отклонил загрузку {file_name} (HTTP {})",
                response.status()
            );
        }
        let created: FileIdResponse = response.json().context("Разбор ответа Drive multipart")?;
        Ok(created.id)
    }

    fn upload_new_resumable(
        &mut self,
        parent_id: &str,
        file_name: &str,
        mime_type: &str,
        path: &std::path::Path,
    ) -> Result<String> {
        let len = fs::metadata(path)?.len();
        let init_url = format!("{}/upload/drive/v3/files", self.api_base);
        let metadata = json!({
            "name": file_name,
            "parents": [parent_id],
        });
        let init = self
            .send_with_refresh(|http, auth| {
                http.post(&init_url)
                    .header("Authorization", auth)
                    .header("X-Upload-Content-Type", mime_type)
                    .header("X-Upload-Content-Length", len.to_string())
                    .query(&[("uploadType", "resumable"), ("fields", "id")])
                    .json(&metadata)
            })
            .with_context(|| format!("Инициализация загрузки {file_name} в Google Drive"))?;
        if !init.status().is_success() {
            bail!(
                "Google Drive не открыл resumable-сессию (HTTP {})",
                init.status()
            );
        }
        let session_uri = init
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .context("Google Drive не вернул заголовок Location")?
            .to_owned();
        let file = fs::File::open(path)?;
        let put = self
            .http
            .put(&session_uri)
            .header("Content-Type", mime_type)
            .header("Content-Length", len)
            .body(reqwest::blocking::Body::sized(file, len))
            .send()
            .with_context(|| format!("Передача файла {file_name} в Google Drive"))?;
        if !put.status().is_success() {
            bail!(
                "Не удалось завершить загрузку {file_name} в Google Drive (HTTP {})",
                put.status()
            );
        }
        let created: FileIdResponse = put.json().context("Разбор ответа Drive resumable")?;
        Ok(created.id)
    }
}

#[derive(Deserialize)]
struct AboutResponse {
    #[serde(default)]
    user: Option<DriveUser>,
    #[serde(default, rename = "storageQuota")]
    storage_quota: Option<DriveQuota>,
}

#[derive(Deserialize)]
struct DriveUser {
    #[serde(default, rename = "emailAddress")]
    email_address: Option<String>,
    #[serde(default, rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct DriveQuota {
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    usage: Option<String>,
}

#[derive(Deserialize)]
struct FileListResponse {
    #[serde(default)]
    files: Vec<FileIdResponse>,
}

#[derive(Deserialize)]
struct FileIdResponse {
    id: String,
}

impl CloudStorage for GoogleDriveClient {
    fn account_info(&mut self) -> Result<AccountInfo> {
        let url = format!("{}/drive/v3/about", self.api_base);
        let response = self
            .send_with_refresh(|http, auth| {
                http.get(&url)
                    .header("Authorization", auth)
                    .query(&[("fields", "user(emailAddress,displayName),storageQuota")])
            })
            .context("Запрос сведений Google Drive")?;
        if !response.status().is_success() {
            bail!("Ошибка доступа к Google Drive (HTTP {})", response.status());
        }
        let about: AboutResponse = response.json().context("Разбор ответа Google Drive")?;
        let account = about
            .user
            .as_ref()
            .and_then(|u| u.email_address.clone().or_else(|| u.display_name.clone()))
            .unwrap_or_else(|| "Google Drive".to_owned());
        let display_name = about.user.and_then(|u| u.display_name);
        let total_space = about
            .storage_quota
            .as_ref()
            .and_then(|q| q.limit.as_deref()?.parse().ok());
        let used_space = about
            .storage_quota
            .as_ref()
            .and_then(|q| q.usage.as_deref()?.parse().ok());
        Ok(AccountInfo {
            account,
            display_name,
            total_space,
            used_space,
        })
    }

    fn ensure_dir(&mut self, full_remote_dir: &str) -> Result<String> {
        let trimmed = full_remote_dir.trim().trim_matches('/');
        if trimmed.is_empty() {
            return Ok("root".to_owned());
        }
        if let Some(cached) = self.folder_cache.get(trimmed) {
            return Ok(cached.clone());
        }
        let mut parent: Option<String> = None;
        let mut current = String::new();
        for part in trimmed.split('/').filter(|p| !p.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            let id = if let Some(cached) = self.folder_cache.get(&current) {
                cached.clone()
            } else {
                let id = self.find_or_create_folder(parent.as_deref(), part)?;
                self.folder_cache.insert(current.clone(), id.clone());
                id
            };
            parent = Some(id);
        }
        Ok(parent.unwrap_or_else(|| "root".to_owned()))
    }

    fn upload_file(
        &mut self,
        parent_id: &str,
        _full_remote_path: &str,
        file_name: &str,
        mime_type: &str,
        existing_remote_id: Option<&str>,
        content: &ArtifactContent,
    ) -> Result<UploadResult> {
        if let Some(file_id) = existing_remote_id
            && let Some(updated_id) = self.update_existing_media(file_id, mime_type, content)?
        {
            return Ok(UploadResult {
                remote_id: updated_id,
            });
        }
        let id = match content {
            ArtifactContent::Bytes(bytes) => {
                self.upload_new_multipart(parent_id, file_name, mime_type, bytes)?
            }
            ArtifactContent::File(path) => {
                let len = fs::metadata(path)?.len();
                if len <= MULTIPART_LIMIT_BYTES {
                    let bytes = fs::read(path)?;
                    self.upload_new_multipart(parent_id, file_name, mime_type, &bytes)?
                } else {
                    self.upload_new_resumable(parent_id, file_name, mime_type, path)?
                }
            }
        };
        Ok(UploadResult { remote_id: id })
    }
}
