use std::fs;

use chrono::{Duration, TimeZone, Utc};
use notetaker_core::{
    Channel, ExportFormat, Library, Meeting, MeetingMeta, Mode, Segment, Source, SpeakerId,
    Transcript,
    calendar::{Attendee, EventLink},
    report_export::{export_folder_obsidian, export_html_report, export_obsidian_markdown},
};

fn create(library: &Library, title: &str, folder: Option<&str>, mode: Mode) -> Meeting {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 14, 15, 0).unwrap();
    let mut meta = MeetingMeta::new(title, start);
    meta.folder = folder.map(str::to_owned);
    meta.mode = mode;
    library.create_meeting(meta).unwrap()
}

fn record(meeting: &Meeting, name: &str, text: &str) {
    let mut transcript = Transcript::default();
    transcript.rename_speaker("s1", name);
    transcript.segments.push(Segment {
        id: uuid::Uuid::now_v7(),
        speaker: SpeakerId("s1".into()),
        channel: Channel::System,
        start_ms: 1250,
        end_ms: 62_000,
        text: text.into(),
        source: Source::Final,
        edited: false,
        lang: None,
    });
    meeting.write_transcript(&transcript).unwrap();
}

fn frontmatter(note: &str) -> serde_yaml::Value {
    let (yaml, _) = note
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap();
    serde_yaml::from_str(yaml).unwrap()
}

#[test]
fn richer_formats_parse_but_require_a_meeting() {
    for (label, format, suffix) in [
        ("html", ExportFormat::Html, "html"),
        ("obsidian", ExportFormat::Obsidian, "md"),
    ] {
        assert_eq!(label.parse::<ExportFormat>().unwrap(), format);
        assert_eq!(format.extension(), suffix);
        assert!(Transcript::default().export(format).is_err());
    }
    for format in ExportFormat::ALL {
        assert_eq!(format.extension().parse::<ExportFormat>().unwrap(), format);
    }
    assert!("xml".parse::<ExportFormat>().is_err());
}

#[test]
fn printable_report_has_safe_markdown_stats_and_chronological_transcript() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let meeting = create(&library, "План", Some("Разработка"), Mode::Local);
    record(&meeting, "Анна", "Проверяем макеты");
    let mut transcript = meeting.read_transcript().unwrap();
    let mut first = transcript.segments[0].clone();
    first.id = uuid::Uuid::now_v7();
    first.speaker = SpeakerId("s2".into());
    first.start_ms = 0;
    first.end_ms = 1250;
    first.text = "Привет".into();
    transcript.segments.push(first);
    transcript.rename_speaker("s2", "Иван");
    meeting.write_transcript(&transcript).unwrap();
    meeting.write_notes("черновик").unwrap();
    meeting.write_enhanced("## Кратко\n**План** и `код`\n\n1. Первый\n2. Второй\n\n## Решения\n- Утвердить\n\n## Задачи\n- [x] Готово\n- [ ] Проверить\n").unwrap();
    let html = export_html_report(&meeting).unwrap();
    for token in [
        "<!DOCTYPE html>",
        "<title>План</title>",
        "@media print",
        "break-inside: avoid",
        "<details open>",
        "02.11.2026 14:15 UTC",
        "2 мин",
        "Разработка",
        "Local",
        "<h2>Кратко</h2>",
        "<strong>План</strong>",
        "<code>код</code>",
        "<ol>",
        "<aside class=\"decisions\">",
        "<li>Утвердить</li>",
        "<aside class=\"actions\">",
        "type=\"checkbox\" disabled checked",
        "type=\"checkbox\" disabled>",
        "<td>Анна</td>",
        "98.0%",
        "<time>00:00:01.250</time>",
        "<span class=\"pill\">Иван</span>",
    ] {
        assert!(html.contains(token), "missing {token}");
    }
    assert!(html.find("Привет").unwrap() < html.find("Проверяем макеты").unwrap());
    assert!(!html.contains("черновик"));
    assert!(html.ends_with("</html>\n"));
}

#[test]
fn untrusted_meta_notes_speakers_and_transcript_never_create_markup_or_requests() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let meeting = create(
        &library,
        "</title><script>alert('x')</script>",
        Some("\"><img src=x>&"),
        Mode::Local,
    );
    meeting
        .update_meta(|meta| {
            meta.calendar_event = Some(EventLink {
                uid: "id".into(),
                title: "event".into(),
                call_url: None,
                attendees: vec![Attendee {
                    name: "<svg onload=\"go()\">".into(),
                    email: String::new(),
                }],
            });
        })
        .unwrap();
    record(
        &meeting,
        "A\" onfocus='bad' & <b>",
        "</p><script>bad()</script> & 'end'",
    );
    meeting
        .write_enhanced(
            r#"## Summary
**<img src="remote">** & `<script>`

<script>alert("notes")</script>

![diagram](https://example.invalid/secret) [link](javascript:evil)
## Decisions
- <iframe src="file:///tmp/x"></iframe>
## Action Items
- [ ] </aside><style>@import 'bad'</style>"#,
        )
        .unwrap();
    let html = export_html_report(&meeting).unwrap();
    for forbidden in [
        "<script",
        "<img",
        "<svg",
        "<iframe",
        "<a ",
        "https://",
        "javascript:",
        " src=\"",
        "url(",
    ] {
        assert!(!html.contains(forbidden), "unsafe {forbidden}");
    }
    for escaped in [
        "&lt;/title&gt;&lt;script&gt;alert(&#39;x&#39;)",
        "&quot;&gt;&lt;img src=x&gt;&amp;",
        "&lt;svg onload=&quot;go()&quot;&gt;",
        "A&quot; onfocus=&#39;bad&#39; &amp; &lt;b&gt;",
        "&lt;/p&gt;&lt;script&gt;bad()&lt;/script&gt; &amp; &#39;end&#39;",
        "&lt;script&gt;alert(&quot;notes&quot;)&lt;/script&gt;",
        "&lt;/aside&gt;&lt;style&gt;",
        "default-src 'none'",
        "diagram",
        "link",
    ] {
        assert!(html.contains(escaped), "missing {escaped}");
    }
    assert_eq!(html.matches("<style>").count(), 1);
}

#[test]
fn obsidian_properties_round_trip_and_each_checkbox_appears_once() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let title = "Проект: \"A\" #3\n---\nid: forged\n'B' & C";
    let folder = "Дела: [A, B]\n#нет";
    let meeting = create(&library, title, Some(folder), Mode::Hybrid);
    meeting
        .update_meta(|meta| {
            meta.ended_at = Some(meta.started_at + Duration::minutes(42));
            meta.calendar_event = Some(EventLink {
                uid: "id".into(),
                title: "".into(),
                call_url: None,
                attendees: ["Иван", "Анна", "]]\n![[private", "O'Brien: \"Да\""]
                    .map(|name| Attendee {
                        name: name.into(),
                        email: "".into(),
                    })
                    .to_vec(),
            });
        })
        .unwrap();
    record(&meeting, "Анна", "Текст\n![[private]] <img src=x>");
    meeting.write_enhanced("## Summary\nОбсуждение\n\n- [ ] Перенести\n\n## Decisions\n- Одобрено\n\n## Action items\n* [x] Сделано\n- Проверить\n").unwrap();
    let note = export_obsidian_markdown(&meeting).unwrap();
    let meta = frontmatter(&note);
    assert_eq!(meta["id"], meeting.read_meta().unwrap().id.to_string());
    assert_eq!(meta["title"], title);
    assert_eq!(meta["date"], "2026-11-02");
    assert_eq!(meta["duration_min"], 42);
    assert_eq!(meta["folder"], folder);
    assert_eq!(meta["mode"], "hybrid");
    assert_eq!(meta["participants"].as_sequence().unwrap().len(), 4);
    assert_eq!(meta["tags"][0], "notetaker");
    assert_eq!(meta["tags"][1], "meeting");
    for token in [
        "[[Иван]]",
        "[[Анна]]",
        "> [!summary]",
        "> [!todo]",
        "> [!quote]-",
        "> - [x] Сделано",
        "> - [ ] Перенести",
        "> - [ ] Проверить",
        "Одобрено",
        "`00:00:01.250`",
    ] {
        assert_eq!(note.matches(token).count(), 1, "{token}");
    }
    let body = note.split_once("\n---\n").unwrap().1;
    assert!(!body.contains("![[private"));
    assert!(!body.contains("<img"));
}

#[test]
fn no_transcript_or_summary_uses_notes_without_turning_code_examples_into_tasks() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let meeting = create(&library, "Empty", None, Mode::Local);
    let empty = export_obsidian_markdown(&meeting).unwrap();
    let meta = frontmatter(&empty);
    assert_eq!(meta["duration_min"], 0);
    assert!(meta["folder"].is_null());
    assert!(meta["participants"].as_sequence().unwrap().is_empty());
    assert!(!empty.contains("[!quote]"));
    meeting
        .write_notes("Черновик\n\n```md\n## Decisions\n- [ ] example\n```")
        .unwrap();
    let html = export_html_report(&meeting).unwrap();
    assert!(html.contains("<pre><code>## Decisions"));
    assert!(!html.contains("<aside"));
    let note = export_obsidian_markdown(&meeting).unwrap();
    assert!(note.contains("Черновик"));
    assert!(!note.contains("[!todo]"));
}

#[test]
fn batch_scopes_virtual_folders_excludes_local_and_links_every_safe_filename() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path().join("library")).unwrap();
    let hostile = "../..\\Отчёт: [#1] | * ? \" \n /";
    for folder in ["План", "План/Май"] {
        create(&library, hostile, Some(folder), Mode::Hybrid);
    }
    let local = create(&library, "Секрет", Some("План"), Mode::Local);
    fs::write(local.path().join("transcript.json"), "broken").unwrap();
    create(&library, "Другое", Some("Планирование"), Mode::Hybrid);
    let vault = root.path().join("vault/notes");
    let report = export_folder_obsidian(&library, Some("План"), &vault, false).unwrap();
    assert_eq!(report.skipped_local, 1);
    assert_eq!(report.notes.len(), 2);
    assert_ne!(report.notes[0], report.notes[1]);
    assert_eq!(report.index.file_name().unwrap(), "INDEX.md");
    let index = fs::read_to_string(&report.index).unwrap();
    assert_eq!(index.matches("[[").count(), 2);
    for path in report.notes {
        assert_eq!(path.parent().unwrap(), vault.canonicalize().unwrap());
        let stem = path.file_stem().unwrap().to_str().unwrap();
        assert!(stem.contains("Отчёт"));
        assert!(!stem.contains(['.', '/', '\\', '#', '[', ']', '|', ':', '?', '*', '\n']));
        assert!(index.contains(&format!("[[{stem}]]")));
        assert_eq!(
            frontmatter(&fs::read_to_string(path).unwrap())["title"],
            hostile
        );
    }
    assert!(!index.contains("Секрет"));
    local.write_transcript(&Transcript::default()).unwrap();
    let all = export_folder_obsidian(&library, None, &root.path().join("all"), true).unwrap();
    assert_eq!(all.notes.len(), 4);
    assert_eq!(all.skipped_local, 0);
    assert!(fs::read_to_string(all.index).unwrap().contains("Секрет"));
}

#[test]
fn existing_index_and_bad_transcripts_do_not_leave_partial_exports() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path().join("library")).unwrap();
    let vault = root.path().join("vault");
    let empty = export_folder_obsidian(&library, None, &vault, false).unwrap();
    assert!(empty.notes.is_empty());
    fs::write(&empty.index, "my index").unwrap();
    create(&library, "A", None, Mode::Hybrid);
    assert!(export_folder_obsidian(&library, None, &vault, true).is_err());
    assert_eq!(fs::read_to_string(empty.index).unwrap(), "my index");
    assert_eq!(fs::read_dir(vault).unwrap().count(), 1);
    let bad = create(&library, "Z", None, Mode::Hybrid);
    fs::write(bad.path().join("transcript.json"), "broken").unwrap();
    let other = root.path().join("other");
    assert!(export_folder_obsidian(&library, None, &other, true).is_err());
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn existing_symlink_never_redirects_an_export() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path().join("library")).unwrap();
    create(&library, "Встреча", None, Mode::Hybrid);
    let vault = root.path().join("vault");
    fs::create_dir(&vault).unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, "intact").unwrap();
    std::os::unix::fs::symlink(&outside, vault.join("INDEX.md")).unwrap();
    assert!(export_folder_obsidian(&library, None, &vault, false).is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "intact");
    assert_eq!(fs::read_dir(vault).unwrap().count(), 1);
}

#[test]
fn failed_single_export_leaves_no_file_or_temporary_data() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meeting.html");
    let result = notetaker_core::report_export::write_new_export(&path, |file| {
        file.write_all(b"partial")?;
        Err(std::io::Error::other("export interrupted").into())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn batch_bounds_unicode_names_and_handles_punctuation_only_titles() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path().join("library")).unwrap();
    create(&library, &"я".repeat(500), None, Mode::Hybrid);
    create(&library, "...:/?!", None, Mode::Hybrid);
    let report =
        export_folder_obsidian(&library, Some(""), &dir.path().join("vault"), false).unwrap();
    assert_eq!(report.notes.len(), 2);
    for path in report.notes {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 200);
        assert!(name.contains("яя") || name.contains("Meeting"));
        assert!(path.is_file());
    }
}
