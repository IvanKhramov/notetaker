use std::{
    io::{Read, Write},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, de::DeserializeOwned};

#[derive(Debug)]
pub struct NetworkError(pub String);
impl std::fmt::Display for NetworkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NetworkError {}
const LIMIT: u64 = 16 * 1024 * 1024;
pub(super) const MAX_TIME_MS: i64 = 86_400_000;
pub(super) fn malformed() -> anyhow::Error {
    anyhow::anyhow!("Некорректная структура ответа Толка: недопустимое время")
}
pub(super) fn valid_time(start: i64, end: i64) -> Result<()> {
    ensure!(
        start >= 0 && start <= end && end <= MAX_TIME_MS,
        malformed()
    );
    Ok(())
}

#[cfg(not(test))]
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);
const REQUEST_GAP: Duration = Duration::from_millis(1501);
/// The client timeout restarts on every read, so a body dripped byte by byte
/// would never end. The whole body has to arrive within this time.
const BODY_DEADLINE: Duration = Duration::from_secs(120);

#[cfg(test)]
fn read_body(body: impl Read, deadline: Instant) -> Result<Vec<u8>> {
    read_body_cancel(body, deadline, &crate::Cancellation::default())
}
fn read_body_cancel(
    mut body: impl Read,
    deadline: Instant,
    cancel: &crate::Cancellation,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        ensure!(!cancel.is_cancelled(), "Операция Толка отменена");
        let read = body
            .read(&mut chunk)
            .map_err(|_| NetworkError("Не удалось прочитать ответ Толка".into()))?;
        if read == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&chunk[..read]);
        ensure!(bytes.len() as u64 <= LIMIT, "Ответ Толка больше 16 МиБ");
        ensure!(
            Instant::now() < deadline,
            "Толк отвечает слишком медленно: ответ не получен за 2 минуты"
        );
    }
}
fn pace_requests(
    state: &Mutex<Option<Instant>>,
    now: impl Fn() -> Instant,
    sleep: impl Fn(Duration),
    cancel: &crate::Cancellation,
) -> Result<()> {
    loop {
        ensure!(!cancel.is_cancelled(), "Операция Толка отменена");
        let mut last = state.lock().unwrap_or_else(|e| e.into_inner());
        let current = now();
        let remaining = last.map_or(Duration::ZERO, |previous| {
            REQUEST_GAP.saturating_sub(current.saturating_duration_since(previous))
        });
        if remaining.is_zero() {
            *last = Some(current);
            return Ok(());
        }
        drop(last);
        sleep(remaining.min(Duration::from_millis(50)));
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    /// Present for participants. The profile of the key owner has only names.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub firstname: String,
    #[serde(default)]
    pub surname: String,
}
impl User {
    pub fn name(&self) -> String {
        format!("{} {}", self.firstname.trim(), self.surname.trim())
            .trim()
            .into()
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Participant {
    pub is_anonymous: bool,
    pub anonymous_id: Option<String>,
    pub anonymous_name: Option<String>,
    pub user_info: Option<User>,
}
impl Participant {
    pub fn identity(&self) -> Result<(String, String)> {
        let (id, name) = if self.is_anonymous {
            (
                format!(
                    "guest:{}",
                    self.anonymous_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| anyhow::anyhow!("У гостя Толка отсутствует ID"))?
                ),
                self.anonymous_name.clone().unwrap_or_default(),
            )
        } else {
            let user = self
                .user_info
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("У участника Толка отсутствует userInfo"))?;
            ensure!(!user.key.is_empty(), "У участника Толка отсутствует ID");
            (format!("user:{}", user.key), user.name())
        };
        ensure!(!name.trim().is_empty(), "У участника Толка отсутствует имя");
        Ok((id, name.trim().into()))
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    #[serde(default)]
    pub qualities: Vec<RecordingQuality>,
    #[serde(default)]
    pub has_audio_record: bool,
    pub transcription: Option<TranscriptionStatus>,
    pub id: String,
    pub title: String,
    pub created_date: DateTime<Utc>,
    pub duration: u32,
    pub status: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingQuality {
    pub name: String,
    pub file_url: Option<String>,
    pub status: String,
}
#[derive(Clone, Debug, Deserialize)]
pub struct TranscriptionStatus {
    pub status: String,
}
impl Recording {
    pub fn smallest_quality(&self) -> Result<&RecordingQuality> {
        self.qualities
            .iter()
            .filter(|q| {
                q.status == "complete" && q.file_url.as_ref().is_some_and(|s| !s.is_empty())
            })
            .filter_map(|q| {
                let name = q.name.trim().to_ascii_lowercase();
                let height = match name.as_str() {
                    "audio" | "mp3" => 0,
                    _ => {
                        let (height, fps) = name.split_once('p').unwrap_or((&name, ""));
                        if !fps.bytes().all(|c| c.is_ascii_digit()) {
                            return None;
                        }
                        height.parse::<u32>().ok().filter(|h| *h > 0)?
                    }
                };
                Some((height, q))
            })
            .min_by_key(|(height, _)| *height)
            .map(|(_, q)| q)
            .ok_or_else(|| anyhow::anyhow!("Нет готового качества записи Толка"))
    }
}
pub const AUDIO_LIMIT: u64 = 300_000_000;
fn stream_audio(
    mut body: impl Read,
    mut out: impl Write,
    limit: u64,
    deadline: Instant,
    cancel: &crate::Cancellation,
) -> Result<u64> {
    let mut bytes = 0;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        ensure!(!cancel.is_cancelled(), "Операция Толка отменена");
        ensure!(
            Instant::now() < deadline,
            "Превышен срок загрузки записи Толка"
        );
        let n = body
            .read(&mut chunk)
            .map_err(|_| NetworkError("Не удалось прочитать запись Толка".into()))?;
        ensure!(
            Instant::now() < deadline,
            "Превышен срок загрузки записи Толка"
        );
        ensure!(
            n as u64 <= limit.saturating_sub(bytes),
            "Запись Толка больше 300 МБ"
        );
        if n == 0 {
            break;
        }
        out.write_all(&chunk[..n])
            .map_err(|_| anyhow::anyhow!("Не удалось сохранить временную запись"))?;
        bytes += n as u64;
    }
    ensure!(!cancel.is_cancelled(), "Операция Толка отменена");
    Ok(bytes)
}
#[derive(Debug, Deserialize)]
pub struct Recordings {
    pub recordings: Vec<Recording>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Transcript {
    pub status: String,
    pub tracks: Vec<Track>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Track {
    pub speaker: Participant,
    pub chunks: Vec<Chunk>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chunk {
    pub start_time_offset_in_millis: i64,
    pub end_time_offset_in_millis: i64,
    pub words: Vec<Word>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Word {
    pub text: String,
    pub start_time_offset_in_millis: i64,
    pub end_time_offset_in_millis: i64,
}

impl Transcript {
    pub(super) fn validate(&self) -> Result<()> {
        for track in &self.tracks {
            track.speaker.identity()?;
            for chunk in &track.chunks {
                valid_time(
                    chunk.start_time_offset_in_millis,
                    chunk.end_time_offset_in_millis,
                )?;
                for word in &chunk.words {
                    valid_time(
                        word.start_time_offset_in_millis,
                        word.end_time_offset_in_millis,
                    )?;
                }
            }
        }
        Ok(())
    }
}

pub struct Client {
    cancel: crate::Cancellation,
    base: reqwest::Url,
    http: reqwest::blocking::Client,
    key: reqwest::header::HeaderValue,
}
pub(super) fn base_url(base: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(base).map_err(|_| anyhow::anyhow!("Некорректный адрес Толка"))?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "Для Толка нужен HTTPS адрес пространства без пути, query и userinfo"
    );
    Ok(url)
}
impl Client {
    pub fn new(base: &str, key: &str) -> Result<Self> {
        Self::build(base_url(base)?, key)
    }
    fn build(base: reqwest::Url, key: &str) -> Result<Self> {
        ensure!(!key.trim().is_empty(), "Пустой ключ Толка");
        let mut key = reqwest::header::HeaderValue::from_str(key)
            .map_err(|_| anyhow::anyhow!("Некорректный ключ Толка"))?;
        key.set_sensitive(true);
        Ok(Self {
            cancel: Default::default(),
            base,
            key,
            http: reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                // reqwest 0.12 blocking polls Read outside Tokio. Its timeout resets per read.
                // The streaming loops enforce the separate total body deadlines.
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| anyhow::anyhow!("Не удалось создать клиент Толка"))?,
        })
    }
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }
    pub fn with_cancellation(mut self, cancel: crate::Cancellation) -> Self {
        self.cancel = cancel;
        self
    }
    fn response(&self, url: reqwest::Url) -> Result<reqwest::blocking::Response> {
        let response = crate::provider::retry_http(
            &self.cancel,
            |code| code == 429,
            || {
                #[cfg(not(test))]
                pace_requests(
                    &LAST_REQUEST,
                    Instant::now,
                    std::thread::sleep,
                    &self.cancel,
                )?;
                let request = self.http.get(url.clone()).header("X-Auth-Token", &self.key);
                self.cancel.wait(move || {
                    request.send().map_err(|_| {
                        NetworkError("Не удалось получить данные Толка: сеть или таймаут".into())
                            .into()
                    })
                })
            },
        )?;
        let code = response.status().as_u16();
        ensure!(
            code != 429,
            NetworkError("Толк: превышен лимит 50 запросов в минуту; повторите позже".into())
        );
        ensure!(
            code != 401,
            NetworkError("Толк: ключ не принят (HTTP 401)".into())
        );
        ensure!(
            !response.status().is_redirection(),
            NetworkError(format!("Толк: HTTP {code}; редиректы запрещены"))
        );
        ensure!(
            response.status().is_success(),
            NetworkError(format!("Толк: HTTP {code}"))
        );
        Ok(response)
    }
    pub fn download_recording(&self, recording: &Recording, out: &mut impl Write) -> Result<u64> {
        let quality = recording.smallest_quality()?;
        let url = self
            .base
            .join(
                quality
                    .file_url
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Нет адреса записи Толка"))?,
            )
            .map_err(|_| anyhow::anyhow!("Некорректный адрес записи Толка"))?;
        ensure!(
            url.origin() == self.base.origin()
                && url.scheme() == self.base.scheme()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none(),
            "Запись Толка должна находиться на настроенном HTTPS host"
        );
        let response = self.response(url)?;
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= AUDIO_LIMIT),
            "Запись Толка больше 300 МБ"
        );
        stream_audio(
            response,
            out,
            AUDIO_LIMIT,
            Instant::now() + Duration::from_secs(600),
            &self.cancel,
        )
    }
    fn get<T: DeserializeOwned>(&self, path: &[&str], query: &[(&str, String)]) -> Result<T> {
        ensure!(!self.cancel.is_cancelled(), "Операция Толка отменена");
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Некорректный адрес Толка"))?
            .clear()
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v)));
        }
        let response = self.response(url)?;
        // The wait lets a cancelled request return without its transport timeout.
        let cancel = self.cancel.clone();
        let bytes = self
            .cancel
            .wait(move || read_body_cancel(response, Instant::now() + BODY_DEADLINE, &cancel))?;
        ensure!(!self.cancel.is_cancelled(), "Операция Толка отменена");
        serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Некорректная структура ответа Толка"))
    }
    pub fn profile(&self) -> Result<User> {
        let user: User = self.get(&["api", "Users", "profile"], &[])?;
        ensure!(!user.name().is_empty(), "В профиле Толка отсутствует имя");
        Ok(user)
    }
    pub fn recordings(&self, query: &str, skip: usize, top: usize) -> Result<Vec<Recording>> {
        Ok(self
            .get::<Recordings>(
                &["api", "Recordings"],
                &[
                    ("query", query.into()),
                    ("skip", skip.to_string()),
                    ("top", top.to_string()),
                ],
            )?
            .recordings)
    }
    pub fn transcript(&self, id: &str) -> Result<Transcript> {
        let transcript: Transcript = self.get(&["api", "recordings", id, "transcript"], &[])?;
        if transcript.status != "complete" {
            return Err(super::TranscriptNotReady.into());
        }
        transcript
            .validate()
            .map_err(|error| super::InvalidTranscript(error.to_string()))?;
        Ok(transcript)
    }
}

#[cfg(test)]
mod tests;
