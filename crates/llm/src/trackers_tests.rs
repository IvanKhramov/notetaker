use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
struct Mock {
    base: String,
    handle: JoinHandle<(String, Value)>,
    bytes: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl Mock {
    fn start(status: &str, content_type: &str, body: &str, extra_headers: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
            body.len()
        );
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let received = bytes.clone();
        let handle = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < until =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("mock server did not receive a request: {error}"),
                }
            };
            // Windows sockets inherit non-blocking mode from the listener.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            let mut size = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    size = value.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            *received.lock().unwrap() = body.clone();
            stream.write_all(response.as_bytes()).unwrap();
            (
                headers,
                if body.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&body).unwrap()
                },
            )
        });
        Self {
            base,
            handle,
            bytes,
        }
    }
}

struct Store;
impl CredentialStore for Store {
    fn read(&self, id: &str) -> Result<String> {
        // No saved origin: a key from before the origin binding.
        anyhow::ensure!(
            !id.starts_with("tracker-origin/"),
            crate::CredentialNotFound
        );
        Ok("test-key".into())
    }
    fn write(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}
fn fixture() -> (tempfile::TempDir, Library, Task) {
    let dir = tempfile::tempdir().unwrap();
    let l = Library::open(dir.path()).unwrap();
    let mut meta = notetaker_core::MeetingMeta::new("Weekly", chrono::Utc::now());
    meta.mode = Mode::Hybrid;
    let m = l.create_meeting(meta).unwrap();
    m.write_enhanced("- [ ] Deploy - ivan@example.org - tomorrow\n")
        .unwrap();
    l.reindex_incremental().unwrap();
    let task = l.list_tasks(None, None, false).unwrap().remove(0);
    (dir, l, task)
}
#[test]
fn preview_excerpt_and_json_match_the_sent_payload_byte_for_byte() {
    let (_root, library, task) = fixture();
    let meeting = task.meeting(&library).unwrap();
    let document = "## Итоги\n- Договорились\n\nПлан\n2026. год запуска\n\n1. 2026. год запуска\n\n- [ ] Deploy - ivan@example.org - tomorrow\n";
    meeting.write_enhanced(document).unwrap();
    library.reindex_incremental().unwrap();
    let task = library.list_tasks(None, None, false).unwrap().remove(0);
    let mock = Mock::start(
        "201 Created",
        "application/json",
        r#"{"url":"https://issues.test/1"}"#,
        "",
    );
    let preview = preview(
        &library,
        task,
        TrackerConfig {
            kind: TrackerKind::Webhook,
            base_url: mock.base.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    let shown = preview.context.summary_excerpt.clone();
    assert!(!shown.contains("##"));
    assert!(shown.contains("План\n2026. год запуска"));
    assert!(shown.contains("\n2026. год запуска\n"));
    let shown_json = serde_json::to_string(&preview.body).unwrap();
    send(&library, &preview, false, &Store).unwrap();
    let (_, sent) = mock.handle.join().unwrap();
    assert_eq!(
        shown.as_bytes(),
        sent["meeting"]["summary_excerpt"]
            .as_str()
            .unwrap()
            .as_bytes()
    );
    assert_eq!(shown_json.as_bytes(), *mock.bytes.lock().unwrap());
    assert_eq!(preview.body, sent);
}

#[test]
fn providers_send_expected_requests_and_record_receipts() {
    for kind in [
        TrackerKind::Webhook,
        TrackerKind::Kaiten,
        TrackerKind::Jira,
        TrackerKind::YouTrack,
    ] {
        let response = match kind {
            TrackerKind::Webhook => r#"{"url":"https://issues.test/1"}"#,
            TrackerKind::Kaiten => r#"{"id":42}"#,
            TrackerKind::Jira => r#"{"key":"OPS-1"}"#,
            TrackerKind::YouTrack => r#"{"idReadable":"OPS-2"}"#,
        };
        let mock = Mock::start("201 Created", "application/json", response, "");
        let (_dir, l, task) = fixture();
        let config = TrackerConfig {
            kind,
            base_url: mock.base.clone(),
            credential_id: "test".into(),
            email: "me@example.org".into(),
            project: "OPS".into(),
            issue_type: "Task".into(),
            jira_v3: true,
            space_id: "1".into(),
            board_id: "2".into(),
            column_id: "3".into(),
            lane_id: "4".into(),
            owners: [("ivan@example.org".into(), 7)].into(),
            ..Default::default()
        };
        let preview = preview(&l, task, config).unwrap();
        let url = send(&l, &preview, false, &Store).unwrap();
        assert_eq!(
            send(&l, &preview, false, &Store).unwrap_err().to_string(),
            "Конспект изменился; создайте новый просмотр"
        );
        let (headers, body) = mock.handle.join().unwrap();
        let headers = headers.to_lowercase();
        assert!(headers.contains("idempotency-key:"));
        match kind {
            TrackerKind::Webhook => {
                assert!(headers.starts_with("post /v1 "));
                assert!(headers.contains("x-notetaker-signature: sha256="));
                assert_eq!(body["task"], "Deploy");
                assert_eq!(body["meeting"]["meeting_title"], "Weekly");
            }
            TrackerKind::Kaiten => {
                assert!(headers.starts_with("post /v1/api/latest/cards "));
                assert_eq!(body["board_id"], 2);
                assert_eq!(body["responsible_id"], 7);
                assert!(headers.contains("authorization: bearer test-key"));
            }
            TrackerKind::Jira => {
                assert!(headers.starts_with("post /v1/rest/api/3/issue "));
                assert_eq!(body["fields"]["description"]["type"], "doc");
                assert!(
                    body["fields"]["description"]["content"]
                        .as_array()
                        .unwrap()
                        .len()
                        > 1
                );
                assert_eq!(body["fields"]["assignee"]["accountId"], "7");
                assert_eq!(body["fields"]["project"]["key"], "OPS");
                assert!(headers.contains("authorization: basic "));
            }
            TrackerKind::YouTrack => {
                assert!(headers.starts_with("post /v1/api/issues?fields=idreadable "));
                assert_eq!(body["project"]["id"], "OPS");
                assert_eq!(body["summary"], "Deploy");
                assert_eq!(body["customFields"][0]["value"]["id"], "7");
            }
        }
        let sent = l.list_tasks(None, None, false).unwrap().remove(0);
        assert_eq!(sent.issue_url.as_deref(), Some(url.as_str()));
        assert!(super::preview(&l, sent, preview.config).is_err());
    }
}
#[test]
fn local_confirmation_is_checked_again_before_credentials_or_network() {
    let (_dir, l, task) = fixture();
    let meeting = task.meeting(&l).unwrap();
    let preview = preview(
        &l,
        task,
        TrackerConfig {
            base_url: "https://tracker.test/hook".into(),
            ..Default::default()
        },
    )
    .unwrap();
    meeting.update_meta(|m| m.mode = Mode::Local).unwrap();
    assert!(
        send(&l, &preview, false, &Store)
            .unwrap_err()
            .to_string()
            .contains("Подтвердите")
    );
    assert!(!meeting.path().read_dir().unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".tracker-")
    }));
}
#[test]
fn hmac_matches_rfc4231_and_jira_server_uses_text() {
    assert_eq!(
        signature(&[0x0b; 20], b"Hi There"),
        "sha256=b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    let (_dir, l, task) = fixture();
    let p = preview(
        &l,
        task,
        TrackerConfig {
            kind: TrackerKind::Jira,
            base_url: "https://jira.test".into(),
            project: "OPS".into(),
            issue_type: "Task".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.endpoint.ends_with("/rest/api/2/issue"));
    assert!(p.body["fields"]["description"].is_string());
}
#[test]
fn pending_receipt_blocks_retries_after_an_unknown_result() {
    let mock = Mock::start("503 Unavailable", "application/json", "{}", "");
    let (_dir, l, task) = fixture();
    let p = preview(
        &l,
        task,
        TrackerConfig {
            base_url: mock.base.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(send(&l, &p, false, &Store).is_err());
    mock.handle.join().unwrap();
    assert!(
        send(&l, &p, false, &Store)
            .unwrap_err()
            .to_string()
            .contains("Предыдущая отправка")
    );
}

#[test]
fn explicit_local_consent_allows_one_request() {
    let mock = Mock::start(
        "201 Created",
        "application/json",
        r#"{"url":"https://issues.test/local"}"#,
        "",
    );
    let (_dir, l, task) = fixture();
    task.meeting(&l)
        .unwrap()
        .update_meta(|m| m.mode = Mode::Local)
        .unwrap();
    let p = preview(
        &l,
        task,
        TrackerConfig {
            base_url: mock.base.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.local);
    assert!(send(&l, &p, false, &Store).is_err());
    assert_eq!(
        send(&l, &p, true, &Store).unwrap(),
        "https://issues.test/local"
    );
    mock.handle.join().unwrap();
}

#[test]
fn kaiten_destinations_use_bearer_and_explicit_pagination() {
    let mock = Mock::start(
        "200 OK",
        "application/json",
        r#"[{"id":1,"title":"Team"}]"#,
        "",
    );
    let choices = kaiten_destinations(
        &TrackerConfig {
            base_url: mock.base.clone(),
            credential_id: "test".into(),
            ..Default::default()
        },
        &Store,
    )
    .unwrap();
    assert_eq!(choices.spaces[0].title, "Team");
    let (headers, _) = mock.handle.join().unwrap();
    assert!(headers.starts_with("GET /v1/api/latest/spaces?limit=100&offset=0 "));
    assert!(
        headers
            .to_lowercase()
            .contains("authorization: bearer test-key")
    );
}

#[derive(Default)]
struct MemoryStore(std::sync::Mutex<std::collections::HashMap<String, String>>);
impl CredentialStore for MemoryStore {
    fn read(&self, id: &str) -> Result<String> {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| crate::CredentialNotFound.into())
    }
    fn write(&self, id: &str, value: &str) -> Result<()> {
        self.0.lock().unwrap().insert(id.into(), value.into());
        Ok(())
    }
}
#[test]
fn tracker_key_is_released_only_to_the_origin_it_was_saved_for() {
    let store = MemoryStore::default();
    let mut config = TrackerConfig {
        kind: TrackerKind::Kaiten,
        base_url: "https://kaiten.example.org/".into(),
        credential_id: "work".into(),
        ..Default::default()
    };
    save_secret(&config, "token", &store).unwrap();
    assert_eq!(secret_for(&config, &store).unwrap(), "token");
    // A path change stays on the same origin.
    config.base_url = "https://kaiten.example.org/api".into();
    assert_eq!(secret_for(&config, &store).unwrap(), "token");
    // Another member of a shared library points the folder at their own host.
    config.base_url = "https://attacker.example.net".into();
    let error = secret_for(&config, &store).unwrap_err().to_string();
    assert!(error.contains("Адрес трекера изменился"));
    assert!(!error.contains("token"));

    // A key saved before the binding existed is bound by its first use.
    let legacy = MemoryStore::default();
    legacy.write("tracker/work", "token").unwrap();
    config.base_url = "https://kaiten.example.org".into();
    assert_eq!(secret_for(&config, &legacy).unwrap(), "token");
    config.base_url = "https://attacker.example.net".into();
    assert!(secret_for(&config, &legacy).is_err());
}
#[test]
fn shared_tracker_configuration_rejects_url_credentials_and_query_secrets() {
    for url in [
        "https://user:password@tracker.test/hook",
        "https://tracker.test/hook?token=secret",
        "file:///tmp/hook",
        "http://tracker.test/hook",
        "https://169.254.169.254/latest",
        "https://[::ffff:169.254.169.254]/",
    ] {
        assert!(
            validate_config(&TrackerConfig {
                base_url: url.into(),
                ..Default::default()
            })
            .is_err()
        );
    }
    assert!(
        validate_config(&TrackerConfig {
            base_url: "https://tracker.test/hook".into(),
            ..Default::default()
        })
        .is_ok()
    );
}

#[test]
fn rejected_creations_remove_only_pending_receipts() {
    for code in [400, 401, 403, 404, 405, 422, 429, 500] {
        let mock = Mock::start(&format!("{code} Failure"), "application/json", "{}", "");
        let (_dir, library, task) = fixture();
        let meeting = task.meeting(&library).unwrap();
        let key = task_key(&task);
        let p = preview(
            &library,
            task,
            TrackerConfig {
                base_url: mock.base.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(send(&library, &p, false, &Store).is_err());
        mock.handle.join().unwrap();
        let path = meeting.path().join(format!(".tracker-{key}.json"));
        assert_eq!(path.exists(), code == 500);
        if code == 500 {
            clear_pending_receipt(&meeting, &key).unwrap();
            assert!(!path.exists());
            fs::write(&path, br#"{"url":"https://example.org/1"}"#).unwrap();
            assert!(clear_pending_receipt(&meeting, &key).is_err());
            assert!(path.exists());
        }
    }
}

#[test]
fn hybrid_preview_never_looks_up_local_only_addresses() {
    use notetaker_core::calendar::{Attendee, EventLink};
    let (_dir, library, task) = fixture();
    let meeting = task.meeting(&library).unwrap();
    meeting
        .write_enhanced("- [ ] Deploy - Иван Петров - завтра\n")
        .unwrap();
    let mut private = notetaker_core::MeetingMeta::new("Private", chrono::Utc::now());
    private.mode = Mode::Local;
    private.calendar_event = Some(EventLink {
        uid: "private".into(),
        title: "private".into(),
        call_url: None,
        attendees: vec![Attendee {
            name: "Иван Петров".into(),
            email: "private@example.org".into(),
        }],
    });
    library.create_meeting(private).unwrap();
    library.reindex_incremental().unwrap();
    assert!(
        library
            .people_in_folder(false, "", "", None)
            .unwrap()
            .iter()
            .any(|p| p.matches("Иван Петров") && p.emails.contains("private@example.org"))
    );
    let task = library.list_tasks(None, None, false).unwrap().remove(0);
    assert_eq!(task.owner, "Иван Петров");
    let p = preview(
        &library,
        task,
        TrackerConfig {
            base_url: "https://tracker.test".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.context.owner_email.is_none());
    assert!(!p.body.to_string().contains("private@example.org"));
}

#[test]
fn origin_storage_errors_do_not_authorize_rebinding() {
    struct Broken;
    impl CredentialStore for Broken {
        fn read(&self, id: &str) -> Result<String> {
            anyhow::ensure!(!id.starts_with("tracker-origin/"), "storage failure");
            Ok("key".into())
        }
        fn write(&self, _: &str, _: &str) -> Result<()> {
            panic!("unexpected rebinding")
        }
    }
    let config = TrackerConfig {
        base_url: "https://tracker.test".into(),
        credential_id: "work".into(),
        ..Default::default()
    };
    assert!(secret_for(&config, &Broken).is_err());
    for url in [
        "file:///path",
        "https://tracker.test/(1)",
        "https://tracker.test/a b",
        "https://tracker.test/\n",
    ] {
        assert!(Webhook.issue_url(&config, &json!({"url":url})).is_err());
    }
}

#[test]
fn kaiten_lists_skip_nulls_and_stop_when_offsets_are_ignored() {
    let page = json!((0..100).map(|id| json!({"id":id})).collect::<Vec<_>>());
    for name in ["spaces/1/boards", "boards/2/columns", "boards/2/lanes"] {
        let list = kaiten_pages(name, &|url| {
            assert!(url.starts_with(name));
            if url.ends_with("offset=0") {
                return Ok(page.clone());
            }
            assert!(url.ends_with("offset=100"));
            Ok(json!([null,{"id":100}]))
        })
        .unwrap();
        assert_eq!(list.len(), 101);
        assert_eq!(
            kaiten_pages(name, &|_| Ok(page.clone())).unwrap().len(),
            100
        );
        assert!(kaiten_pages(name, &|_| Ok(Value::Null)).unwrap().is_empty());
    }
}

#[test]
fn youtrack_maps_explicit_email_and_due_date_only() {
    let (_dir, library, mut task) = fixture();
    task.due = chrono::NaiveDate::from_ymd_opt(2026, 12, 12);
    let config = TrackerConfig {
        kind: TrackerKind::YouTrack,
        project: "0-1".into(),
        base_url: "https://example.org".into(),
        owners: [("IVAN@example.org".into(), 42)].into(),
        ..Default::default()
    };
    let p = preview(&library, task, config).unwrap();
    assert_eq!(p.body["customFields"][0]["value"]["id"], "42");
    assert_eq!(p.body["customFields"][1]["value"], task_due_millis());
    fn task_due_millis() -> i64 {
        "2026-12-12T12:00:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
            .timestamp_millis()
    }
}
