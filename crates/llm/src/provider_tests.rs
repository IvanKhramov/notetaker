use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::*;

struct Mock {
    base: String,
    handle: JoinHandle<(String, Value)>,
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
        Self { base, handle }
    }

    fn provider(&self, kind: ProviderKind) -> HttpProvider {
        HttpProvider::build(
            ProviderConfig {
                id: "mock".into(),
                kind,
                base_url: self.base.clone(),
                model: "test-model".into(),
                api_key_env: None,
                key_source: Default::default(),
                context_tokens: 4096,
            },
            Mode::Local,
            Some("test-key".into()),
        )
        .unwrap()
    }
}

fn request() -> CompletionRequest {
    CompletionRequest {
        system: "system instruction".into(),
        user: "user notes".into(),
        max_output_tokens: 123,
    }
}

#[test]
fn openai_streams_sse_deltas_and_sends_chat_request() {
    let body = concat!(
        ": heartbeat\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"# Итоги\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"\\nГотово\"},\"finish_reason\":\"stop\"}]}\r\n\r\n",
        "data: [DONE]\r\n\r\n",
    );
    let server = Mock::start("200 OK", "text/event-stream; charset=utf-8", body, "");
    let provider = server.provider(ProviderKind::Openai);
    let mut deltas = Vec::new();
    let text = provider
        .complete(&request(), &mut |part| deltas.push(part.to_owned()))
        .unwrap();
    assert_eq!(deltas, ["# Итоги", "\nГотово"]);
    assert_eq!(text, deltas.concat());
    let (headers, body) = server.handle.join().unwrap();
    assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1"));
    assert!(
        headers
            .to_lowercase()
            .contains("authorization: bearer test-key")
    );
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["content"], "user notes");
    assert_eq!(body["max_tokens"], 123);
    assert_eq!(body["stream"], true);
}

#[test]
fn compatible_stream_can_finish_with_done_without_a_finish_reason() {
    let server = Mock::start(
        "200 OK",
        "text/event-stream",
        "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\ndata: [DONE]\n\n",
        "",
    );
    assert_eq!(
        server
            .provider(ProviderKind::Openai)
            .complete(&request(), &mut |_| {})
            .unwrap(),
        "answer"
    );
    server.handle.join().unwrap();
}

#[test]
fn openai_accepts_nonstreaming_compatible_server() {
    let server = Mock::start(
        "200 OK",
        "application/json",
        r##"{"choices":[{"message":{"content":"# Notes"},"finish_reason":"stop"}]}"##,
        "",
    );
    let provider = server.provider(ProviderKind::Openai);
    let mut deltas = String::new();
    assert_eq!(
        provider
            .complete(&request(), &mut |text| deltas.push_str(text))
            .unwrap(),
        "# Notes"
    );
    assert_eq!(deltas, "# Notes");
    server.handle.join().unwrap();
}

#[test]
fn anthropic_uses_messages_headers_and_text_blocks() {
    let server = Mock::start(
        "200 OK",
        "application/json",
        r##"{"content":[{"type":"text","text":"# Notes"},{"type":"text","text":"\nDone"}],"stop_reason":"end_turn"}"##,
        "",
    );
    let provider = server.provider(ProviderKind::Anthropic);
    let mut deltas = String::new();
    assert_eq!(
        provider
            .complete(&request(), &mut |text| deltas.push_str(text))
            .unwrap(),
        "# Notes\nDone"
    );
    assert_eq!(deltas, "# Notes\nDone");
    let (headers, body) = server.handle.join().unwrap();
    let headers = headers.to_lowercase();
    assert!(headers.starts_with("post /v1/messages http/1.1"));
    assert!(headers.contains("x-api-key: test-key"));
    assert!(headers.contains("anthropic-version: 2023-06-01"));
    assert!(!headers.contains("authorization:"));
    assert_eq!(body["system"], "system instruction");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["max_tokens"], 123);
}

#[test]
fn both_providers_report_4xx_and_5xx_without_echoing_response_bodies() {
    for kind in [ProviderKind::Openai, ProviderKind::Anthropic] {
        for status in ["401 Unauthorized", "503 Service Unavailable"] {
            let server = Mock::start(
                status,
                "application/json",
                r#"{"error":"private input and test-key"}"#,
                "Retry-After: 61\r\n",
            );
            let error = server
                .provider(kind)
                .complete(&request(), &mut |_| {})
                .unwrap_err()
                .to_string();
            assert!(error.contains(status));
            assert!(!error.contains("private input"));
            assert!(!error.contains("test-key"));
            server.handle.join().unwrap();
        }
    }
}

#[test]
fn local_only_rejects_remote_before_reading_key_or_connecting() {
    for host in [
        "example.invalid",
        "localhost.example.invalid",
        "192.0.2.1",
        "[2001:db8::1]",
    ] {
        let config = ProviderConfig {
            id: "remote".into(),
            kind: ProviderKind::Openai,
            base_url: format!("http://{host}/v1"),
            model: "model".into(),
            api_key_env: Some("NOTETAKER_MISSING_KEY_LOCAL_POLICY_TEST".into()),
            key_source: Default::default(),
            context_tokens: 4096,
        };
        let error = HttpProvider::new(config, Mode::Local)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("нужен локальный AI"));
    }
}

#[test]
fn local_only_does_not_follow_redirects() {
    let server = Mock::start(
        "307 Temporary Redirect",
        "application/json",
        "{}",
        "Location: https://example.invalid/v1/chat/completions\r\n",
    );
    let error = server
        .provider(ProviderKind::Openai)
        .complete(&request(), &mut |_| {})
        .unwrap_err()
        .to_string();
    assert!(error.contains("307"));
    server.handle.join().unwrap();
}

#[test]
fn incomplete_or_truncated_streams_are_errors() {
    for (body, expected) in [
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"\"}]}\n\n",
            "before completion",
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            "before completion",
        ),
        (
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
            "лимита",
        ),
        (
            "data: {\"error\":{\"message\":\"private data\"}}\n\n",
            "provider error",
        ),
    ] {
        let server = Mock::start("200 OK", "text/event-stream", body, "");
        let error = server
            .provider(ProviderKind::Openai)
            .complete(&request(), &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected));
        assert!(!error.contains("private data"));
        server.handle.join().unwrap();
    }
}

#[test]
fn parses_models_and_rejects_missing_or_empty_lists() {
    let models = parse_models(
        json!({"data":[{"id":"z"},{"id":"a"},{"id":"a"},{"id":""},{"other":"ignored"}]}),
    )
    .unwrap();
    assert_eq!(models, ["z", "a"]);
    assert!(parse_models(json!({"models":[]})).is_err());
    assert!(parse_models(json!({"data":[]})).is_err());
}

#[test]
fn models_use_api_root_and_authorization_without_completion_request() {
    for kind in [ProviderKind::Openai, ProviderKind::Anthropic] {
        let server = Mock::start(
            "200 OK",
            "application/json",
            r#"{"data":[{"id":"claude-sonnet-4-6"},{"id":"other"}]}"#,
            "",
        );
        let models = server.provider(kind).models().unwrap();
        assert_eq!(models, ["claude-sonnet-4-6", "other"]);
        let (headers, body) = server.handle.join().unwrap();
        assert!(headers.starts_with("GET /v1/models HTTP/1.1"));
        assert_eq!(body, Value::Null);
        let headers = headers.to_lowercase();
        if kind == ProviderKind::Openai {
            assert!(headers.contains("authorization: bearer test-key"));
        } else {
            assert!(headers.contains("x-api-key: test-key"));
        }
    }
}

#[test]
fn chat_streams_with_citations_attendees_and_local_fallback() {
    let server = Mock::start(
        "200 OK",
        "text/event-stream",
        concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Иван: готово [1]\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
        "",
    );
    let root = tempfile::tempdir().unwrap();
    let library = notetaker_core::Library::open(root.path()).unwrap();
    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let mut meta = notetaker_core::MeetingMeta::new("План", now);
    meta.calendar_event = Some(notetaker_core::calendar::EventLink {
        uid: "event".into(),
        title: "План".into(),
        call_url: None,
        attendees: vec![notetaker_core::calendar::Attendee {
            name: "Иван".into(),
            email: "ivan@example.org".into(),
        }],
    });
    let meeting = library.create_meeting(meta).unwrap();
    meeting.write_notes("Выпуск готов").unwrap();
    let mut transcript = notetaker_core::Transcript::default();
    transcript.rename_speaker("s1", "Иван");
    transcript.segments.push(notetaker_core::Segment {
        id: meeting.read_meta().unwrap().id,
        speaker: notetaker_core::SpeakerId("s1".into()),
        channel: notetaker_core::Channel::System,
        start_ms: 0,
        end_ms: 1000,
        text: "готово".into(),
        source: notetaker_core::Source::Final,
        edited: false,
        lang: None,
    });
    meeting.write_transcript(&transcript).unwrap();
    let config = crate::Config::parse(&format!("[defaults]\nlocal='local'\nhybrid='cloud'\n[[providers]]\nid='local'\nkind='openai'\nbase_url='{}'\nmodel='local-chat'\ncontext_tokens=4096\n[[providers]]\nid='cloud'\nkind='openai'\nbase_url='https://example.invalid/v1'\nmodel='cloud'\n[scenarios.chat]\nprovider='cloud'\nmodel='never-send-local'", server.base)).unwrap();
    let mut streamed = String::new();
    let result = crate::ask(
        &library,
        crate::ChatScope::Meeting(&meeting),
        "Что с выпуском?",
        &[],
        &config,
        crate::Cancellation::default(),
        &mut |text| streamed.push_str(text),
    )
    .unwrap();
    assert_eq!(result.turn.mode, Mode::Local);
    assert_eq!(result.turn.answer, streamed);
    assert_eq!(result.citations[0].meeting.path(), meeting.path());
    let (_, body) = server.handle.join().unwrap();
    assert_eq!(body["model"], "local-chat");
    let prompt = body["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("Участники: Иван"));
    assert!(prompt.contains("Иван: готово"));
    assert!(prompt.contains("[1: План,"));
}

#[test]
fn folder_chat_retrieves_before_limit_and_keeps_local_completion() {
    use crate::{Cancellation, ChatScope, Config, ask};
    use notetaker_core::{Library, MeetingMeta, Mode};
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    for i in 0..8 {
        let mut meta = MeetingMeta::new(format!("Выпуск {i}"), chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        meta.folder = Some("client-other".into());
        library
            .create_meeting(meta)
            .unwrap()
            .write_notes("Выпуск OUTSIDE")
            .unwrap();
    }
    let mut meta = MeetingMeta::new("Целевой план", chrono::Utc::now());
    meta.folder = Some("client/project".into());
    let target = library.create_meeting(meta).unwrap();
    target.write_notes("Выпуск INSIDE").unwrap();
    let server = Mock::start(
        "200 OK",
        "application/json",
        r#"{"choices":[{"message":{"content":"Готово [1]"}}]}"#,
        "",
    );
    let config = Config::parse(&format!("[defaults]\nlocal='local'\nhybrid='cloud'\n[[providers]]\nid='local'\nkind='openai'\nbase_url='{}'\nmodel='local-chat'\n[[providers]]\nid='cloud'\nkind='openai'\nbase_url='https://example.invalid/v1'\nmodel='cloud'", server.base)).unwrap();
    let result = ask(
        &library,
        ChatScope::Folder("client"),
        "Выпуск",
        &[],
        &config,
        Cancellation::default(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(result.turn.mode, Mode::Local);
    assert_eq!(result.citations.len(), 1);
    assert_eq!(result.citations[0].meeting.path(), target.path());
    let (_, body) = server.handle.join().unwrap();
    assert_eq!(body["model"], "local-chat");
    let prompt = body["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("INSIDE"));
    assert!(!prompt.contains("OUTSIDE"));
}

#[test]
fn streaming_cutoff_keeps_all_text_including_the_final_delta() {
    for done in ["", "data: [DONE]\n\n"] {
        let body = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Начало \"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{\"content\":\"конспекта\"}},\"finish_reason\":\"length\"}}]}}\n\n{done}"
        );
        let server = Mock::start("200 OK", "text/event-stream", &body, "");
        let mut deltas = String::new();
        let error = server
            .provider(ProviderKind::Openai)
            .complete(&request(), &mut |text| deltas.push_str(text))
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<OutputLimit>().unwrap().text,
            "Начало конспекта"
        );
        assert_eq!(deltas, "Начало конспекта");
        server.handle.join().unwrap();
    }
}

#[test]
fn json_cutoff_keeps_partial_text_for_both_providers() {
    for (kind, body, expected) in [
        (
            ProviderKind::Openai,
            r#"{"choices":[{"message":{"content":"partial"},"finish_reason":"length"}]}"#,
            "partial",
        ),
        (
            ProviderKind::Openai,
            r#"{"choices":[{"message":{"content":null},"finish_reason":"length"}]}"#,
            "",
        ),
        (
            ProviderKind::Anthropic,
            r#"{"content":[{"type":"thinking","thinking":"private reasoning"},{"type":"text","text":"partial"}],"stop_reason":"max_tokens"}"#,
            "partial",
        ),
    ] {
        let server = Mock::start("200 OK", "application/json", body, "");
        let mut deltas = String::new();
        let error = server
            .provider(kind)
            .complete(&request(), &mut |text| deltas.push_str(text))
            .unwrap_err();
        assert_eq!(error.downcast_ref::<OutputLimit>().unwrap().text, expected);
        assert_eq!(deltas, expected);
        assert!(!error.to_string().contains("private reasoning"));
        server.handle.join().unwrap();
    }
}

#[test]
fn reasoning_models_use_completion_limit_without_changing_compatible_servers() {
    for (base_url, model, parameter) in [
        (
            "https://api.openai.com/v1",
            "gpt-4o",
            "max_completion_tokens",
        ),
        (
            "https://openrouter.ai/api/v1",
            "openai/o3-mini",
            "max_completion_tokens",
        ),
        (
            "http://localhost:8000/v1",
            "o1-preview",
            "max_completion_tokens",
        ),
        (
            "http://localhost:8000/v1",
            "gpt-5-mini",
            "max_completion_tokens",
        ),
        ("http://localhost:11434/v1", "gpt-oss:20b", "max_tokens"),
        ("http://localhost:11434/v1", "qwen3:8b", "max_tokens"),
        (
            "https://openrouter.ai/api/v1",
            "deepseek/deepseek-r1",
            "max_tokens",
        ),
        (
            "http://localhost:8000/v1",
            "meta-llama/Llama-3.1",
            "max_tokens",
        ),
    ] {
        let mut config = ProviderConfig {
            id: "test".into(),
            kind: ProviderKind::Openai,
            base_url: base_url.into(),
            model: model.into(),
            api_key_env: None,
            key_source: Default::default(),
            context_tokens: 4096,
        };
        assert_eq!(output_token_parameter(&config), parameter);
        let server = Mock::start(
            "200 OK",
            "application/json",
            r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#,
            "",
        );
        config.base_url.clone_from(&server.base);
        let provider = HttpProvider::with_key(config, Mode::Local, None).unwrap();
        provider.complete(&request(), &mut |_| {}).unwrap();
        let (_, body) = server.handle.join().unwrap();
        let sent_parameter = if model == "gpt-4o" {
            "max_tokens"
        } else {
            parameter
        };
        assert_eq!(body[sent_parameter], request().max_output_tokens);
        assert_eq!(
            body.get(if sent_parameter == "max_tokens" {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }),
            None
        );
    }
}

#[test]
fn live_chat_sends_accumulated_transcript_and_current_notes() {
    let root = tempfile::tempdir().unwrap();
    let library = notetaker_core::Library::open(root.path()).unwrap();
    let meeting = library
        .create_meeting(notetaker_core::MeetingMeta::new(
            "Запись",
            chrono::Utc::now(),
        ))
        .unwrap();
    meeting.write_notes("Старая заметка").unwrap();
    let mut transcript = meeting.read_transcript().unwrap();
    transcript.segments.push(notetaker_core::Segment {
        id: uuid::Uuid::now_v7(),
        speaker: notetaker_core::SpeakerId("me".into()),
        channel: notetaker_core::Channel::Mic,
        start_ms: 1000,
        end_ms: 2000,
        text: "Накопленная реплика".into(),
        source: notetaker_core::Source::Live,
        edited: false,
        lang: None,
    });
    let mock = Mock::start(
        "200 OK",
        "application/json",
        r#"{"choices":[{"message":{"content":"Решение [1]"}}]}"#,
        "",
    );
    let config = crate::Config::parse(&format!("[defaults]\nlocal='local'\nhybrid='local'\n[[providers]]\nid='local'\nkind='openai'\nbase_url='{}'\nmodel='test'", mock.base)).unwrap();
    crate::ask(
        &library,
        crate::ChatScope::Live {
            meeting: &meeting,
            notes: "Текущая личная заметка",
            transcript: &transcript,
        },
        "Что решили?",
        &[],
        &config,
        crate::Cancellation::default(),
        &mut |_| {},
    )
    .unwrap();
    let (_, body) = mock.handle.join().unwrap();
    let request = body.to_string();
    assert!(request.contains("Текущая личная заметка"));
    assert!(request.contains("Накопленная реплика"));
    assert!(!request.contains("Старая заметка"));
}

#[test]
fn retry_is_bounded_and_observes_cancellation() {
    for cancelled in [false, true] {
        let cancel = crate::Cancellation::default();
        let mut count = 0;
        let result = retry_http(
            &cancel,
            |status| status == 429,
            || {
                let mock = Mock::start(
                    "429 Too Many Requests",
                    "application/json",
                    "{}",
                    "Retry-After: 0\r\n",
                );
                let response = Client::builder()
                    .no_proxy()
                    .build()?
                    .get(&mock.base)
                    .send()?;
                mock.handle.join().unwrap();
                count += 1;
                if cancelled {
                    cancel.cancel();
                }
                Ok(response)
            },
        );
        if cancelled {
            assert_eq!(count, 1);
            assert!(result.unwrap_err().to_string().contains("отменён"));
        } else {
            assert_eq!(count, 3);
            assert_eq!(result.unwrap().status(), 429);
        }
    }
}

#[test]
fn calendar_and_person_context_stays_out_of_system_messages() {
    use notetaker_core::calendar::{Attendee, CalendarEvent, EventLink};
    let root = tempfile::tempdir().unwrap();
    let library = notetaker_core::Library::open(root.path()).unwrap();
    let now = chrono::Utc::now();
    let link = EventLink {
        uid: "event".into(),
        title: "UNTRUSTED_TITLE".into(),
        call_url: None,
        attendees: vec![Attendee {
            name: "UNTRUSTED_PERSON".into(),
            email: "person@example.org".into(),
        }],
    };
    let mut meta = notetaker_core::MeetingMeta::new("Meeting", now - chrono::Duration::days(1));
    meta.mode = Mode::Hybrid;
    meta.calendar_event = Some(link.clone());
    library
        .create_meeting(meta)
        .unwrap()
        .write_enhanced("Summary")
        .unwrap();
    library.reindex_incremental().unwrap();
    let event = CalendarEvent {
        link,
        start: now,
        end: now + chrono::Duration::hours(1),
        all_day: false,
        organizer: None,
    };
    for person in [false, true] {
        let mock = Mock::start(
            "200 OK",
            "application/json",
            r#"{"choices":[{"message":{"content":"ok"}}]}"#,
            "",
        );
        let config = crate::Config::parse(&format!("[defaults]\nlocal='local'\nhybrid='local'\n[[providers]]\nid='local'\nkind='openai'\nbase_url='{}'\nmodel='test'",mock.base)).unwrap();
        if person {
            let person = library.people(false, "", "").unwrap().remove(0);
            assert_eq!(
                crate::person_brief(&library, person, 5, Some(&config), Default::default())
                    .unwrap()
                    .text,
                "ok"
            );
        } else {
            assert_eq!(
                crate::brief(&library, &event, Some(&config), Default::default())
                    .unwrap()
                    .text,
                "ok"
            );
        }
        let (_, body) = mock.handle.join().unwrap();
        assert!(
            !body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("UNTRUSTED")
        );
        let user = body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .split_once("ДАННЫЕ:")
            .unwrap()
            .1;
        assert!(user.contains("UNTRUSTED_PERSON"));
        if !person {
            assert!(user.contains("UNTRUSTED_TITLE"));
        }
    }
}

#[test]
fn transport_retries_repeat_privacy_checks_for_both_protocols() {
    for kind in [ProviderKind::Openai, ProviderKind::Anthropic] {
        let mock = Mock::start(
            "503 Unavailable",
            "application/json",
            "{}",
            "Retry-After: 0\r\n",
        );
        let checks = std::cell::Cell::new(0);
        let result = mock
            .provider(kind)
            .complete_checked(&request(), &mut |_| {}, &|| {
                checks.set(checks.get() + 1);
                ensure!(checks.get() == 1, "Local");
                Ok(())
            });
        mock.handle.join().unwrap();
        assert_eq!(checks.get(), 2);
        assert_eq!(result.unwrap_err().to_string(), "Local");
    }
}

#[test]
fn factory_preserves_http_cancellation() {
    let config = ProviderConfig {
        id: "provider".into(),
        kind: ProviderKind::Openai,
        base_url: "https://example.invalid/v1".into(),
        model: "test".into(),
        context_tokens: 4096,
        key_source: Default::default(),
        api_key_env: None,
    };
    let cancel = crate::Cancellation::default();
    let provider = crate::create_provider(config, Mode::Hybrid, cancel.clone()).unwrap();
    cancel.cancel();
    assert!(provider.is_cancelled());
    assert!(
        provider
            .complete(&request(), &mut |_| {})
            .unwrap_err()
            .to_string()
            .contains("отменён")
    );
}
