use super::*;
use llm::{
    CredentialStore,
    calendar::{Subscription, SubscriptionStatus},
};

fn subscriptions(s: &AppSettings) -> Result<Vec<Subscription>> {
    s.calendars
        .iter()
        .cloned()
        .map(|v| Ok(v.try_into()?))
        .collect()
}

// Test credentials never leave memory or replace a saved subscription.
struct TestUrl(String);
impl CredentialStore for TestUrl {
    fn read(&self, _: &str) -> Result<String> {
        Ok(self.0.clone())
    }
    fn write(&self, _: &str, _: &str) -> Result<()> {
        anyhow::bail!("Только чтение")
    }
}
fn test(feed: &Subscription, url: String, zone: &str) -> Result<SubscriptionStatus> {
    feed.validate_url(&url)?;
    let status = llm::calendar::refresh(
        std::slice::from_ref(feed),
        zone,
        Utc::now(),
        &TestUrl(url),
        &Cancellation::default(),
    )?
    .pop()
    .context("Нет ответа календаря")?;
    if let Some(error) = status.error {
        anyhow::bail!(error)
    }
    Ok(status)
}
#[tauri::command]
pub async fn test_calendar_feed(state: State<'_, Shared>, url: String) -> Reply<Value> {
    let zone = state
        .lock()
        .map_err(|_| "Сервис недоступен")?
        .settings
        .calendar_timezone
        .clone();
    blocking(move || {
        let feed = Subscription {
            id: "calendar-test".into(),
            name: "ICS".into(),
        };
        Ok(match test(&feed, url, &zone) {
            Ok(s) => json!({
                "ok":true,
                "events_count":s.events.len(),
                "skipped":s.skipped.len(),
                "error":null
            }),
            Err(e) => json!({"ok":false,"events_count":0,"skipped":0,"error":e.to_string()}),
        })
    })
    .await
}
#[tauri::command]
pub async fn list_calendar_feeds(state: State<'_, Shared>) -> Reply<Vec<Value>> {
    let shared = state.inner().clone();
    blocking(move || {
        let (feeds, errors) = {
            let b = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
            (subscriptions(&b.settings)?, b.feed_errors.clone())
        };
        Ok(feeds
            .into_iter()
            .map(|s| {
                json!({
                    "id":s.id,
                    "name":s.name,
                    "enabled":true,
                    "has_url":OsCredentialStore.read(&s.id).is_ok(),
                    "last_error":errors.get(&s.id)
                })
            })
            .collect())
    })
    .await
}
#[tauri::command]
pub async fn add_calendar_feed(
    state: State<'_, Shared>,
    name: String,
    url: String,
) -> Reply<Value> {
    let shared = state.inner().clone();
    let zone = state
        .lock()
        .map_err(|_| "Сервис недоступен")?
        .settings
        .calendar_timezone
        .clone();
    blocking(move || {
        let feed = Subscription {
            id: format!("calendar-{}", Uuid::new_v4()),
            name: name.trim().to_owned(),
        };
        let count = test(&feed, url.clone(), &zone)?.events.len();
        let entry = toml::Value::try_from(&feed)?;
        feed.save_url(&url, &OsCredentialStore)?;
        let result = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Сервис недоступен"))
            .and_then(|mut b| b.configure(|s| s.calendars.push(entry)));
        if let Err(e) = result {
            let _ = OsCredentialStore.delete(&feed.id);
            return Err(e);
        }
        Ok(json!({"id":feed.id,"name":feed.name,"events_count":count}))
    })
    .await
}
command!(pub(crate) remove_calendar_feed(id: String) -> (), |b| {
    let feeds = subscriptions(&b.settings)?;
    let i = feeds
        .iter()
        .position(|s| s.id == id)
        .context("Календарь не найден")?;
    feeds[i].validate()?;
    let entry = b.settings.calendars[i].clone();
    b.configure(|s| {
        s.calendars.remove(i);
    })?;
    if let Err(e) = OsCredentialStore.delete(&id)
        && !e.is::<llm::CredentialNotFound>()
    {
        b.configure(|s| s.calendars.insert(i, entry))?;
        return Err(e);
    }
    b.feed_errors.remove(&id);
    b.events.clear();
    b.service.set_calendar_events([]);
    Ok(())
});
