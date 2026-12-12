//! ICS URLs share the gateway credential abstraction; errors never include URLs.
use reqwest::{
    StatusCode,
    blocking::RequestBuilder,
    header::{ETAG, HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED},
};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::Read,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, ensure};
use notetaker_core::calendar::{CalendarEvent, SkippedEvent, parse_ics_report, timezone};
use serde::{Deserialize, Serialize};

use crate::CredentialStore;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Subscription {
    pub id: String,
    pub name: String,
}
impl Subscription {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.id.starts_with("calendar-")
                && self.id.len() <= 80
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Некорректный id календаря"
        );
        ensure!(!self.name.trim().is_empty(), "Укажите название календаря");
        Ok(())
    }
    pub fn validate_url(&self, url: &str) -> Result<()> {
        self.validate()?;
        validate_url(url).map(|_| ())
    }
    pub fn save_url(&self, url: &str, store: &dyn CredentialStore) -> Result<()> {
        self.validate_url(url)?;
        store.write(&self.id, url)
    }
}
fn validate_url(secret: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(secret).map_err(|_| anyhow::anyhow!("Некорректный адрес ICS"))?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Для подписки нужен HTTPS URL без userinfo и fragment"
    );
    Ok(url)
}

#[derive(Clone, Debug, Default)]
pub struct SubscriptionStatus {
    pub id: String,
    pub events: Vec<CalendarEvent>,
    pub skipped: Vec<SkippedEvent>,
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub error: Option<String>,
}
// Keep at most four 8 MiB feeds in memory. Reparse a 304 body for the new
// time window and timezone. Never store the secret URL as a cache key.
#[derive(Clone)]
struct CachedFeed {
    key: [u8; 32],
    etag: Option<HeaderValue>,
    modified: Option<HeaderValue>,
    text: Arc<str>,
}
static CACHE: Mutex<VecDeque<CachedFeed>> = Mutex::new(VecDeque::new());

fn fetch(mut request: RequestBuilder, key: [u8; 32]) -> Result<Arc<str>> {
    let cached = CACHE
        .lock()
        .expect("calendar cache")
        .iter()
        .find(|feed| feed.key == key)
        .cloned();
    if let Some(feed) = &cached {
        if let Some(tag) = &feed.etag {
            request = request.header(IF_NONE_MATCH, tag.clone());
        }
        if let Some(date) = &feed.modified {
            request = request.header(IF_MODIFIED_SINCE, date.clone());
        }
    }
    // Neither reqwest errors nor HTTP reason phrases are safe to display.
    let response = request
        .send()
        .map_err(|_| anyhow::anyhow!("Не удалось загрузить календарь, проверьте URL и сеть"))?;
    if response.status() == StatusCode::NOT_MODIFIED
        && let Some(feed) = cached
    {
        return Ok(feed.text);
    }
    ensure!(
        response.status().is_success(),
        "Не удалось загрузить календарь (HTTP {})",
        response.status().as_u16()
    );
    let etag = response.headers().get(ETAG).cloned();
    let modified = response.headers().get(LAST_MODIFIED).cloned();
    let mut bytes = Vec::new();
    response
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Не удалось прочитать календарь"))?;
    ensure!(bytes.len() <= 8 * 1024 * 1024, "Календарь больше 8 МБ");
    let text: Arc<str> = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("ICS должен быть UTF-8"))?
        .into();
    let mut cache = CACHE.lock().expect("calendar cache");
    cache.retain(|feed| feed.key != key);
    if etag.is_some() || modified.is_some() {
        cache.push_front(CachedFeed {
            key,
            etag,
            modified,
            text: text.clone(),
        });
        cache.truncate(4);
    }
    Ok(text)
}

pub fn refresh(
    subscriptions: &[Subscription],
    zone: &str,
    now: chrono::DateTime<chrono::Utc>,
    store: &dyn CredentialStore,
    cancel: &crate::Cancellation,
) -> Result<Vec<SubscriptionStatus>> {
    let zone = timezone(zone)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| anyhow::anyhow!("Не удалось создать клиент календаря"))?;
    Ok(subscriptions
        .iter()
        .map(|subscription| {
            let load = || -> Result<notetaker_core::calendar::ParsedCalendar> {
                subscription.validate()?;
                let secret = store.read(&subscription.id)?;
                let url = validate_url(&secret)?;
                let key = Sha256::new()
                    .chain_update(subscription.id.as_bytes())
                    .chain_update([0])
                    .chain_update(url.as_str().as_bytes())
                    .finalize()
                    .into();
                let request = client.get(url);
                let text = cancel.wait(move || fetch(request, key))?;
                Ok(parse_ics_report(
                    &text,
                    now - chrono::Duration::days(2),
                    now + chrono::Duration::days(14),
                    zone,
                )?)
            };
            match load() {
                Ok(report) => SubscriptionStatus {
                    id: subscription.id.clone(),
                    events: report.events,
                    skipped: report.skipped,
                    updated_at: Some(now),
                    error: None,
                },
                Err(error) => SubscriptionStatus {
                    id: subscription.id.clone(),
                    error: Some(format!("{error:#}")),
                    ..Default::default()
                },
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conditional_refresh_reuses_body_and_never_prints_the_url() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/test?secret=TEST", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for status in ["200 OK", "304 Not Modified", "403 Forbidden"] {
                let (mut stream, _) = listener.accept().unwrap();
                let headers = BufReader::new(&stream)
                    .lines()
                    .map_while(std::io::Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .to_lowercase();
                if status.starts_with("304") {
                    assert!(headers.contains("if-none-match: \"test\""));
                    assert!(headers.contains("if-modified-since: mon, 01 jun 2026 12:00:00 gmt"));
                }
                let body = if status.starts_with("200") {
                    "calendar"
                } else {
                    ""
                };
                write!(stream, "HTTP/1.1 {status}\r\nETag: \"test\"\r\nLast-Modified: Mon, 01 Jun 2026 12:00:00 GMT\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let client = reqwest::blocking::Client::new();
        for _ in 0..2 {
            assert_eq!(&*fetch(client.get(&url), [42; 32]).unwrap(), "calendar");
        }
        let error = fetch(client.get(&url), [42; 32]).unwrap_err().to_string();
        assert!(error.contains("403") && !error.contains("TEST"));
        server.join().unwrap();
    }
    #[test]
    fn cancelled_refresh_does_not_start_a_request() {
        let cancel = crate::Cancellation::default();
        cancel.cancel();
        let store = Memory(RefCell::new("https://127.0.0.1:1/calendar.ics".into()));
        let reports = refresh(
            &[Subscription {
                id: "calendar-test".into(),
                name: "Тест".into(),
            }],
            "UTC",
            chrono::Utc::now(),
            &store,
            &cancel,
        )
        .unwrap();
        assert_eq!(reports[0].error.as_deref(), Some("Операция отменена"));
        assert!(reports[0].events.is_empty());
    }
    use std::cell::RefCell;
    struct Memory(RefCell<String>);
    impl CredentialStore for Memory {
        fn read(&self, _: &str) -> Result<String> {
            Ok(self.0.borrow().clone())
        }
        fn write(&self, _: &str, secret: &str) -> Result<()> {
            *self.0.borrow_mut() = secret.into();
            Ok(())
        }
    }
    #[test]
    fn secret_url_only_reaches_credential_store() {
        let sub = Subscription {
            id: "calendar-test".into(),
            name: "Работа".into(),
        };
        let store = Memory(RefCell::default());
        sub.save_url("https://example.org/private.ics?token=TEST", &store)
            .unwrap();
        assert!(store.read(&sub.id).unwrap().contains("token=TEST"));
        assert!(!toml::to_string(&sub).unwrap().contains("TEST"));
        let error = sub
            .save_url("http://secret.example.org/token=TEST", &store)
            .unwrap_err();
        assert!(!format!("{error:#}").contains("TEST"));
    }
}
