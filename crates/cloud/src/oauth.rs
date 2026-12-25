use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use notetaker_llm::{Cancellation, CredentialStore};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::config::CloudProviderKind;

const DEFAULT_YANDEX_CLIENT_ID: Option<&str> = option_env!("NOTETAKER_YANDEX_CLIENT_ID");
const DEFAULT_YANDEX_CLIENT_SECRET: Option<&str> = option_env!("NOTETAKER_YANDEX_CLIENT_SECRET");
const DEFAULT_GOOGLE_CLIENT_ID: Option<&str> = option_env!("NOTETAKER_GOOGLE_CLIENT_ID");
const DEFAULT_GOOGLE_CLIENT_SECRET: Option<&str> = option_env!("NOTETAKER_GOOGLE_CLIENT_SECRET");

#[derive(Clone, Debug)]
pub struct OAuthEndpoints {
    pub auth_url: String,
    pub token_url: String,
    pub device_code_url: Option<String>,
    pub scopes: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCodePrompt {
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
}

impl DeviceCodePrompt {
    /// Returns the verification URL with `user_code` prefilled as a query parameter.
    pub fn verification_url_complete(&self) -> String {
        match Url::parse(&self.verification_url) {
            Ok(mut url) => {
                url.query_pairs_mut()
                    .append_pair("user_code", &self.user_code);
                url.into()
            }
            Err(_) => self.verification_url.clone(),
        }
    }
}

impl OAuthEndpoints {
    pub fn for_provider(provider: CloudProviderKind) -> Self {
        match provider {
            CloudProviderKind::YandexDisk => Self {
                auth_url: "https://oauth.yandex.ru/authorize".into(),
                token_url: "https://oauth.yandex.ru/token".into(),
                device_code_url: Some("https://oauth.yandex.ru/device/code".into()),
                scopes: "cloud_api:disk.read cloud_api:disk.write cloud_api:disk.info".into(),
            },
            CloudProviderKind::GoogleDrive => Self {
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token_url: "https://oauth2.googleapis.com/token".into(),
                device_code_url: None,
                scopes: "https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/userinfo.email"
                    .into(),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredAccessToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub struct OAuthAppCredentials {
    pub client_id: String,
    pub client_secret: Option<String>,
}

pub fn access_credential_id(target_id: &str) -> String {
    format!("cloud.{target_id}.access")
}

pub fn refresh_credential_id(target_id: &str) -> String {
    format!("cloud.{target_id}.refresh")
}

pub fn client_secret_credential_id(target_id: &str) -> String {
    format!("cloud.{target_id}.client_secret")
}

pub fn resolve_client_credentials(
    provider: CloudProviderKind,
    target_id: &str,
    configured_client_id: Option<&str>,
    store: &dyn CredentialStore,
) -> Result<OAuthAppCredentials> {
    let (env_id_key, env_secret_key, default_id, default_secret) = match provider {
        CloudProviderKind::YandexDisk => (
            "NOTETAKER_YANDEX_CLIENT_ID",
            "NOTETAKER_YANDEX_CLIENT_SECRET",
            DEFAULT_YANDEX_CLIENT_ID,
            DEFAULT_YANDEX_CLIENT_SECRET,
        ),
        CloudProviderKind::GoogleDrive => (
            "NOTETAKER_GOOGLE_CLIENT_ID",
            "NOTETAKER_GOOGLE_CLIENT_SECRET",
            DEFAULT_GOOGLE_CLIENT_ID,
            DEFAULT_GOOGLE_CLIENT_SECRET,
        ),
    };
    let client_id = configured_client_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var(env_id_key).ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| default_id.filter(|s| !s.trim().is_empty()).map(str::to_owned))
        .with_context(|| {
            format!(
                "Для {} не задан OAuth Client ID (укажите в «Настройки → Подключения → Дополнительно» или переменной {env_id_key})",
                provider.display_name()
            )
        })?;

    let client_secret = store
        .read(&client_secret_credential_id(target_id))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var(env_secret_key)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            default_secret
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        });

    Ok(OAuthAppCredentials {
        client_id,
        client_secret,
    })
}

pub fn save_client_secret(
    store: &dyn CredentialStore,
    target_id: &str,
    secret: Option<&str>,
) -> Result<()> {
    let key = client_secret_credential_id(target_id);
    match secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => store.write(&key, value),
        None => {
            let _ = store.delete(&key);
            Ok(())
        }
    }
}

pub fn store_tokens(
    store: &dyn CredentialStore,
    target_id: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    expires_in_secs: Option<i64>,
) -> Result<()> {
    ensure!(
        !access_token.trim().is_empty(),
        "Пустой access_token от OAuth"
    );
    let expires_at = expires_in_secs
        .filter(|&s| s > 0)
        .map(|secs| Utc::now() + TimeDelta::seconds(secs));
    let payload = serde_json::to_string(&StoredAccessToken {
        access_token: access_token.to_owned(),
        expires_at,
    })?;
    store.write(&access_credential_id(target_id), &payload)?;
    if let Some(refresh) = refresh_token.filter(|s| !s.trim().is_empty()) {
        store.write(&refresh_credential_id(target_id), refresh)?;
    }
    Ok(())
}

pub fn has_stored_tokens(store: &dyn CredentialStore, target_id: &str) -> bool {
    store.read(&access_credential_id(target_id)).is_ok()
        || store.read(&refresh_credential_id(target_id)).is_ok()
}

pub fn delete_tokens(store: &dyn CredentialStore, target_id: &str) -> Result<()> {
    let access = access_credential_id(target_id);
    let refresh = refresh_credential_id(target_id);
    let secret = client_secret_credential_id(target_id);
    let _ = store.delete(&access);
    let _ = store.delete(&refresh);
    let _ = store.delete(&secret);
    Ok(())
}

pub fn random_urlsafe(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn build_authorize_url(
    provider: CloudProviderKind,
    endpoints: &OAuthEndpoints,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> Result<String> {
    let mut url = Url::parse(&endpoints.auth_url).context("Некорректный auth_url")?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("state", state);
        pairs.append_pair("code_challenge", code_challenge);
        pairs.append_pair("code_challenge_method", "S256");
        if !endpoints.scopes.trim().is_empty() {
            pairs.append_pair("scope", &endpoints.scopes);
        }
        match provider {
            CloudProviderKind::GoogleDrive => {
                pairs.append_pair("access_type", "offline");
                pairs.append_pair("prompt", "select_account consent");
            }
            CloudProviderKind::YandexDisk => {
                pairs.append_pair("force_confirm", "yes");
            }
        }
    }
    Ok(url.into())
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

/// Bind a loopback HTTP listener. Allows pinning a specific port via env when a
/// registered OAuth app requires a fixed callback port.
fn bind_loopback_listener(provider: CloudProviderKind) -> Result<(TcpListener, SocketAddr)> {
    let preferred_port = match provider {
        CloudProviderKind::YandexDisk => std::env::var("NOTETAKER_YANDEX_REDIRECT_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok()),
        CloudProviderKind::GoogleDrive => std::env::var("NOTETAKER_GOOGLE_REDIRECT_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok()),
    };
    let listener = match preferred_port {
        Some(port) => TcpListener::bind(("127.0.0.1", port))
            .with_context(|| format!("Не удалось занять локальный порт 127.0.0.1:{port}"))?,
        None => TcpListener::bind(("127.0.0.1", 0))
            .context("Не удалось открыть локальный порт для OAuth")?,
    };
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

fn parse_callback_query(request_line: &str) -> Result<HashMap<String, String>> {
    let path = request_line
        .split_whitespace()
        .nth(1)
        .context("Пустой HTTP-запрос callback")?;
    let url =
        Url::parse(&format!("http://127.0.0.1{path}")).context("Некорректный callback URL")?;
    Ok(url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect())
}

fn write_http_html(mut stream: std::net::TcpStream, status: &str, title: &str, body: &str) {
    let html = format!(
        "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:system-ui,-apple-system,sans-serif;max-width:460px;margin:12vh auto;padding:24px;color:#111;line-height:1.5}}\
         h1{{font-size:20px;margin:0 0 8px}}p{{color:#555}}</style></head>\
         <body><h1>{title}</h1><p>{body}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Runs a browser-based OAuth 2.0 + PKCE authorization flow with loopback callback.
#[allow(clippy::too_many_arguments)]
pub fn authorize_via_browser(
    provider: CloudProviderKind,
    target_id: &str,
    creds: &OAuthAppCredentials,
    endpoints: &OAuthEndpoints,
    store: &dyn CredentialStore,
    cancel: &Cancellation,
    timeout: Duration,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<StoredAccessToken> {
    let (listener, addr) = bind_loopback_listener(provider)?;
    let redirect_uri = format!("http://127.0.0.1:{}/callback", addr.port());
    let state = random_urlsafe(24);
    let verifier = random_urlsafe(48);
    let challenge = pkce_challenge(&verifier);

    let auth_url = build_authorize_url(
        provider,
        endpoints,
        &creds.client_id,
        &redirect_uri,
        &state,
        &challenge,
    )?;
    open_browser(&auth_url)?;

    let deadline = Instant::now() + timeout;
    let code = loop {
        ensure!(!cancel.is_cancelled(), "Авторизация отменена");
        ensure!(
            Instant::now() < deadline,
            "Время ожидания авторизации в браузере истекло"
        );
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut reader = BufReader::new(&stream);
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
                    continue;
                }
                // Ignore browser favicon requests while waiting for the real callback.
                if request_line.contains("/favicon.ico") {
                    let _ =
                        (&stream).write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    continue;
                }
                let params = parse_callback_query(&request_line)?;
                if let Some(err) = params.get("error") {
                    let desc = params
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or(err);
                    write_http_html(
                        stream,
                        "400 Bad Request",
                        "Авторизация не выполнена",
                        "Доступ не был предоставлен. Вы можете закрыть вкладку и попробовать снова в notetaker.",
                    );
                    bail!("OAuth отклонён: {desc}");
                }
                if params.get("state").map(String::as_str) != Some(state.as_str()) {
                    write_http_html(
                        stream,
                        "400 Bad Request",
                        "Ошибка проверки состояния",
                        "Параметр state не совпал. Закройте вкладку и повторите вход в notetaker.",
                    );
                    bail!("OAuth state mismatch");
                }
                let Some(code) = params.get("code").filter(|c| !c.is_empty()).cloned() else {
                    write_http_html(
                        stream,
                        "400 Bad Request",
                        "Нет кода авторизации",
                        "Провайдер не вернул код авторизации.",
                    );
                    bail!("Провайдер не вернул код авторизации");
                };
                write_http_html(
                    stream,
                    "200 OK",
                    "Готово! Вход выполнен",
                    "Авторизация в notetaker завершена. Можно закрыть эту вкладку и вернуться в приложение.",
                );
                break code;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(e) => return Err(e).context("Ожидание ответа OAuth от браузера"),
        }
    };

    exchange_code(
        &endpoints.token_url,
        creds,
        &code,
        &redirect_uri,
        &verifier,
        target_id,
        store,
    )
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_url: String,
    #[serde(default = "default_device_expires")]
    expires_in: u64,
    #[serde(default = "default_device_interval")]
    interval: u64,
}

fn default_device_expires() -> u64 {
    300
}

fn default_device_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct OAuthErrorResponse {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

/// Runs OAuth 2.0 Device Code flow (used by Yandex Disk API apps where redirect_uri is fixed).
pub fn authorize_via_device_code(
    target_id: &str,
    creds: &OAuthAppCredentials,
    endpoints: &OAuthEndpoints,
    store: &dyn CredentialStore,
    cancel: &Cancellation,
    on_prompt: impl FnOnce(&DeviceCodePrompt) -> Result<()>,
) -> Result<StoredAccessToken> {
    let device_url = endpoints
        .device_code_url
        .as_deref()
        .context("Провайдер не поддерживает Device Flow")?;
    let client = http_client()?;
    let response = client
        .post(device_url)
        .form(&[("client_id", creds.client_id.as_str())])
        .send()
        .context("Запрос кода подтверждения OAuth")?;
    if !response.status().is_success() {
        bail!(
            "Не удалось получить код подтверждения (HTTP {})",
            response.status()
        );
    }
    let started: DeviceCodeResponse = response.json().context("Разбор ответа device/code")?;
    let prompt = DeviceCodePrompt {
        user_code: started.user_code.clone(),
        verification_url: started.verification_url.clone(),
        expires_in: started.expires_in,
    };
    on_prompt(&prompt)?;

    let mut poll_secs = started.interval.clamp(1, 30);
    let deadline = Instant::now() + Duration::from_secs(started.expires_in.clamp(30, 600));
    loop {
        let mut waited = Duration::ZERO;
        let step = Duration::from_millis(200);
        let wait_total = Duration::from_secs(poll_secs);
        while waited < wait_total {
            ensure!(!cancel.is_cancelled(), "Авторизация отменена");
            ensure!(
                Instant::now() < deadline,
                "Время ожидания подтверждения в браузере истекло"
            );
            std::thread::sleep(step);
            waited += step;
        }

        let mut form = vec![
            ("grant_type", "device_code"),
            ("code", started.device_code.as_str()),
            ("client_id", creds.client_id.as_str()),
        ];
        if let Some(secret) = creds.client_secret.as_deref() {
            form.push(("client_secret", secret));
        }
        let resp = client
            .post(&endpoints.token_url)
            .form(&form)
            .send()
            .context("Проверка статуса авторизации в браузере")?;
        if resp.status().is_success() {
            let token: TokenResponse = resp.json().context("Разбор ответа OAuth token")?;
            store_tokens(
                store,
                target_id,
                &token.access_token,
                token.refresh_token.as_deref(),
                token.expires_in,
            )?;
            let expires_at = token
                .expires_in
                .filter(|&s| s > 0)
                .map(|s| Utc::now() + TimeDelta::seconds(s));
            return Ok(StoredAccessToken {
                access_token: token.access_token,
                expires_at,
            });
        }
        let status = resp.status();
        let err_body = resp.json::<OAuthErrorResponse>().ok();
        match err_body.as_ref().map(|e| e.error.as_str()) {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                poll_secs = (poll_secs + 5).min(30);
                continue;
            }
            Some("access_denied") => bail!("Доступ отклонён пользователем в браузере"),
            Some("expired_token") => bail!("Срок действия кода подтверждения истёк"),
            Some(code) if !code.is_empty() => {
                let desc = err_body
                    .as_ref()
                    .map(|e| e.error_description.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(code);
                bail!("Ошибка авторизации OAuth: {desc}");
            }
            _ => bail!("Ошибка проверки авторизации OAuth (HTTP {status})"),
        }
    }
}

fn http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("Создание HTTP-клиента OAuth")
}

fn exchange_code(
    token_url: &str,
    creds: &OAuthAppCredentials,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    target_id: &str,
    store: &dyn CredentialStore,
) -> Result<StoredAccessToken> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", creds.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = creds.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let response = http_client()?
        .post(token_url)
        .form(&form)
        .send()
        .context("Обмен кода авторизации на токен")?;
    let status = response.status();
    if !status.is_success() {
        bail!("Ошибка обмена OAuth-кода (HTTP {status})");
    }
    let token: TokenResponse = response.json().context("Разбор ответа OAuth token")?;
    store_tokens(
        store,
        target_id,
        &token.access_token,
        token.refresh_token.as_deref(),
        token.expires_in,
    )?;
    let expires_at = token
        .expires_in
        .filter(|&s| s > 0)
        .map(|s| Utc::now() + TimeDelta::seconds(s));
    Ok(StoredAccessToken {
        access_token: token.access_token,
        expires_at,
    })
}

pub fn refresh_access_token(
    token_url: &str,
    creds: &OAuthAppCredentials,
    target_id: &str,
    store: &dyn CredentialStore,
) -> Result<StoredAccessToken> {
    let refresh_token = store
        .read(&refresh_credential_id(target_id))
        .context("Нет refresh-токена. Выполните повторный вход через браузер.")?;
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.as_str()),
        ("client_id", creds.client_id.as_str()),
    ];
    if let Some(secret) = creds.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let response = http_client()?
        .post(token_url)
        .form(&form)
        .send()
        .context("Обновление OAuth-токена")?;
    let status = response.status();
    if !status.is_success() {
        bail!("Не удалось обновить токен (HTTP {status}). Войдите в аккаунт заново.");
    }
    let token: TokenResponse = response.json().context("Разбор обновлённого токена")?;
    store_tokens(
        store,
        target_id,
        &token.access_token,
        token.refresh_token.as_deref(),
        token.expires_in,
    )?;
    let expires_at = token
        .expires_in
        .filter(|&s| s > 0)
        .map(|s| Utc::now() + TimeDelta::seconds(s));
    Ok(StoredAccessToken {
        access_token: token.access_token,
        expires_at,
    })
}

/// Returns a currently valid access token, transparently refreshing if near expiry.
pub fn valid_access_token(
    provider: CloudProviderKind,
    target_id: &str,
    configured_client_id: Option<&str>,
    endpoints: &OAuthEndpoints,
    store: &dyn CredentialStore,
    force_refresh: bool,
) -> Result<String> {
    if !force_refresh
        && let Ok(raw) = store.read(&access_credential_id(target_id))
        && let Ok(stored) = serde_json::from_str::<StoredAccessToken>(&raw)
    {
        let still_valid = stored
            .expires_at
            .is_none_or(|exp| exp > Utc::now() + TimeDelta::seconds(120));
        if still_valid && !stored.access_token.trim().is_empty() {
            return Ok(stored.access_token);
        }
    }
    let creds = resolve_client_credentials(provider, target_id, configured_client_id, store)?;
    Ok(refresh_access_token(&endpoints.token_url, &creds, target_id, store)?.access_token)
}
