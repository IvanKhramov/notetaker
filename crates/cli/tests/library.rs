use notetaker_core::{Library, MeetingMeta};
use serde_json::Value;
use std::process::Command;

fn cli(root: &std::path::Path, command: &str) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_notetaker"));
    cli.env("XDG_CONFIG_HOME", root.join(".config"))
        .arg(command)
        .arg("--library")
        .arg(root);
    cli
}

fn json(cli: &mut Command) -> Value {
    let output = cli.arg("--json").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn list_and_show_use_the_same_ids_and_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let library = Library::open(root).unwrap();
    let mut meta = MeetingMeta::new("Budget", "2026-05-10T12:00:00Z".parse().unwrap());
    meta.ended_at = Some(meta.started_at + chrono::Duration::minutes(3));
    meta.folder = Some("team/sub".into());
    let id = meta.id.to_string();
    let meeting = library.create_meeting(meta).unwrap();
    meeting.write_notes("draft").unwrap();
    meeting.write_enhanced("approved").unwrap();
    library
        .create_meeting(MeetingMeta::new("Other", chrono::Utc::now()))
        .unwrap();
    let list = json(cli(root, "list").args(["--folder", "team", "--limit", "1"]));
    assert_eq!(list[0]["id"], id);
    assert_eq!(list[0]["duration_seconds"], 180);
    assert_eq!(list[0]["mode"], "local");
    assert_eq!(
        json(cli(root, "list").args(["--folder", ""]))[0]["title"],
        "Other"
    );
    for target in [&id, list[0]["path"].as_str().unwrap()] {
        let detail = json(cli(root, "show").args([target, "--notes", "--summary"]));
        assert_eq!(detail["notes"], "draft");
        assert_eq!(detail["summary"], "approved");
        assert!(detail.get("transcript").is_none());
    }
    assert!(
        !cli(root, "show")
            .arg("missing")
            .output()
            .unwrap()
            .status
            .success()
    );
    let hits = json(cli(root, "search").args(["approved", "--mode", "keyword"]));
    assert_eq!(hits[0]["meeting_id"], id);
    for name in ["tasks", "people"] {
        assert!(json(&mut cli(root, name)).is_array());
    }
}

#[test]
fn digest_dates_and_chat_scopes_are_unambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let digest = json(cli(root, "digest").args([
        "--start",
        "2026-05-01",
        "--end",
        "2026-06-01",
        "--no-llm",
    ]));
    assert_eq!(digest["period"]["end"], "2026-06-01");
    assert!(
        json(cli(root, "digest").args(["--week", "--prev", "--no-llm"]))["meetings"].is_array()
    );
    for args in [
        vec![],
        vec!["--start", "2026-05-01"],
        vec!["--week", "--end", "2026-06-01"],
        vec!["--prev"],
    ] {
        assert_eq!(
            cli(root, "digest")
                .args(args)
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    assert_eq!(
        cli(root, "chat")
            .args(["why", "--meeting", "a", "--folder", "b"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_optional_config_warns_without_leaking_input() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let config = root.join(".config/notetaker");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "invalid sensitive-text").unwrap();
    let output = cli(root, "search")
        .args(["abc", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        serde_json::json!([])
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("invalid LLM config.toml"));
    assert!(!stderr.contains("sensitive-text"));
}

#[cfg(target_os = "linux")]
#[test]
fn chat_returns_citations_and_rejects_cloud_for_local_meetings() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let library = Library::open(root).unwrap();
    let mut meta = MeetingMeta::new("Budget", chrono::Utc::now());
    meta.mode = notetaker_core::Mode::Hybrid;
    let id = meta.id.to_string();
    let meeting = library.create_meeting(meta).unwrap();
    meeting.write_notes("approved").unwrap();
    let config = root.join(".config/notetaker");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[defaults]\nlocal='cli'\nhybrid='cli'\n[[providers]]\nid='cli'\nkind='claude-cli'\n",
    )
    .unwrap();
    let mock = root.join("claude");
    fs::write(
        &mock,
        r#"#!/bin/sh
/bin/cat >/dev/null
printf '%s' '{"result":"Approved [1]"}'
"#,
    )
    .unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    let mut chat = cli(root, "chat");
    chat.args(["Status?", "--meeting", &id]).env("PATH", root);
    let answer = json(&mut chat);
    assert_eq!(answer["answer"], "Approved [1]");
    assert_eq!(answer["citations"][0]["title"], "Budget");
    meeting
        .update_meta(|m| m.mode = notetaker_core::Mode::Local)
        .unwrap();
    let rejected = chat.output().unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Local"));
}
