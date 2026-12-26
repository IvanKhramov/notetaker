use std::fs;

use chrono::{Duration, Local, TimeZone, Utc};
use notetaker_core::{
    Channel, Meeting, MeetingMeta, Segment, Source, SpeakerId, Transcript,
    app_config::{RecordingOptions, RecordingSource},
    calendar::{Attendee, EventLink},
    folders::{CalendarRule, FolderSettings},
};
use notetaker_service::*;
use tempfile::TempDir;
use uuid::Uuid;

fn setup() -> (TempDir, Library, NotetakerService) {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let settings = AppSettings {
        library: root.path().to_owned(),
        user_name: "Иван".into(),
        user_aliases: "Ваня; И. П.".into(),
        ..Default::default()
    };
    (
        root,
        library.clone(),
        NotetakerService::new(library, settings),
    )
}

fn create(lib: &Library, title: &str) -> (Uuid, Meeting) {
    let mut meta = MeetingMeta::new(title, Utc.with_ymd_and_hms(2026, 6, 5, 12, 0, 0).unwrap());
    meta.ended_at = Some(meta.started_at + Duration::seconds(95));
    (meta.id, lib.create_meeting(meta).unwrap())
}

fn speech(id: &str, ms: u64, text: &str) -> Segment {
    Segment {
        id: Uuid::now_v7(),
        speaker: SpeakerId(id.into()),
        channel: Channel::System,
        start_ms: ms,
        end_ms: ms + 500,
        text: text.into(),
        source: Source::Final,
        edited: false,
        lang: None,
    }
}

fn link(uid: &str, title: &str) -> EventLink {
    EventLink {
        uid: uid.into(),
        title: title.into(),
        attendees: vec![Attendee {
            name: "Анна".into(),
            email: "anna@example.org".into(),
        }],
        call_url: None,
    }
}

#[test]
fn detail_and_library_entries_preserve_bookmarks_and_exact_end_times() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "План");
    let mut transcript = Transcript::default();
    transcript.segments.push(speech("s1", 1234, "План"));
    transcript.bookmarks.push(notetaker_core::Bookmark {
        id: Uuid::now_v7(),
        at_ms: 1678,
        label: Some("Старт".into()),
    });
    meeting.write_transcript(&transcript).unwrap();
    for value in [
        serde_json::to_value(service.get_meeting(id).unwrap()).unwrap(),
        serde_json::to_value(&service.list_meeting_entries().unwrap()[0]).unwrap(),
    ] {
        assert_eq!(
            value["grouped_transcript"][0]["segments"][0]["end_ms"],
            1734
        );
        assert_eq!(value["bookmarks"][0]["timestamp_ms"], 1678);
        assert_eq!(value["bookmarks"][0]["label"], "Старт");
    }
}

#[test]
fn listing_filters_ranks_and_opens_exact_evidence() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "План");
    let (other, _) = create(&lib, "Вторая встреча");
    service.rename_meeting(id, "  Запуск  ").unwrap();
    service
        .bulk_move_folder(&[id], Some("Проект/Команда"))
        .unwrap();
    assert!(
        service
            .bulk_move_folder(&[other, Uuid::nil()], Some("Проект"))
            .is_err()
    );
    service.save_notes(id, "Спросить про бюджет").unwrap();
    service
        .save_summary(id, "## Решения\n- Запускаем пилот")
        .unwrap();
    let mut transcript = Transcript::default();
    transcript.rename_speaker("s1", "Анна");
    transcript.segments = vec![
        speech("s1", 0, "Начнём"),
        speech("s1", 13000, "Уточним договор"),
        speech("s2", 51000, "Запускаем пилот"),
        speech("s1", 56000, "Согласна"),
    ];
    meeting.write_transcript(&transcript).unwrap();
    fs::write(meeting.system_audio_path(), b"opus").unwrap();
    let list = service
        .list_meetings("", Some("Проект"), Some(Mode::Local))
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "Запуск");
    assert_eq!(list[0].status, MeetingStatus::Ready);
    assert_eq!(list[0].participants_count, 2);
    assert_eq!(list[0].duration_secs, 95);
    assert!(
        service
            .list_meetings("", None, Some(Mode::Hybrid))
            .unwrap()
            .is_empty()
    );
    for (q, kind, time) in [
        ("бюдж", AnchorKind::Notes, None),
        ("решения", AnchorKind::Summary, None),
        ("договор", AnchorKind::Transcript, Some(13000)),
    ] {
        let hits = service.list_meetings(q, None, None).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].anchor_kind, Some(kind));
        assert_eq!(hits[0].anchor_time_ms, time);
        assert!(hits[0].snippet.to_lowercase().contains(q));
    }
    let detail = service.get_meeting(id).unwrap();
    assert_eq!(detail.grouped_transcript.len(), 3);
    assert_eq!(detail.grouped_transcript[0].segments.len(), 2);
    assert_eq!(
        detail.grouped_transcript[0].color_index,
        detail.grouped_transcript[2].color_index
    );
    assert_eq!(detail.unresolved_speakers[0].first_ms, 51000);
    assert_eq!(detail.audio_status, AudioStatus::Available);
    assert_eq!(detail.audio_paths.system, Some(meeting.system_audio_path()));
    let anchor = detail
        .merged_blocks
        .iter()
        .find_map(|b| b.evidence.as_ref())
        .unwrap();
    assert_eq!(anchor.segment_id, transcript.segments[2].id);
    meeting.update_meta(|m| m.ended_at = None).unwrap();
    assert_eq!(
        service.list_meetings("Запуск", None, None).unwrap()[0].status,
        MeetingStatus::Unfinished
    );
}

#[test]
fn stale_save_produces_real_conflict_without_clobbering_disk() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "Правки");
    service.get_meeting(id).unwrap();
    meeting.write_notes("Один\nДва\nТри").unwrap();
    assert!(service.save_notes(id, "Один\nПлюс\nДва\nТри").is_err());
    assert_eq!(meeting.read_notes().unwrap(), "Один\nДва\nТри");
    assert_eq!(
        service.list_meetings("", None, None).unwrap()[0].status,
        MeetingStatus::Conflict
    );
    let conflicts = service.diff_sync_conflict(id).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(
        conflicts[0].diff_hunks[0].lines[1],
        DiffLine::Added("Плюс".into())
    );
    assert_eq!(
        service.get_meeting(id).unwrap().sync_conflicts[0].diff_hunks,
        conflicts[0].diff_hunks
    );
    let candidate = SummaryCandidate::new(
        "general".into(),
        conflicts[0].mine.clone(),
        conflicts[0].theirs.clone(),
    );
    assert_eq!(candidate.diff_hunks, conflicts[0].diff_hunks);
}

#[test]
fn trash_restore_preserves_sources_and_refuses_collisions_and_foreign_paths() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "Хранение");
    service.save_notes(id, "Мои заметки").unwrap();
    fs::write(meeting.mic_audio_path(), b"opus").unwrap();
    let receipt = service.trash_meeting(id).unwrap();
    assert_eq!(receipt.meeting_id, id);
    assert!(
        service
            .list_meetings("заметки", None, None)
            .unwrap()
            .is_empty()
    );
    let (_other, _, foreign) = setup();
    assert!(
        foreign
            .restore_trashed_meeting(&receipt.trash_path)
            .is_err()
    );
    fs::create_dir(meeting.path()).unwrap();
    assert!(
        service
            .restore_trashed_meeting(&receipt.trash_path)
            .is_err()
    );
    fs::remove_dir(meeting.path()).unwrap();
    assert_eq!(
        service
            .restore_trashed_meeting(&receipt.trash_path)
            .unwrap(),
        id
    );
    assert_eq!(service.get_meeting(id).unwrap().notes, "Мои заметки");
    assert_eq!(fs::read(meeting.mic_audio_path()).unwrap(), b"opus");
    assert_eq!(
        service.list_meetings("заметки", None, None).unwrap().len(),
        1
    );
    assert!(service.restore_trashed_meeting(meeting.path()).is_err());
}

#[cfg(unix)]
#[test]
fn paths_cannot_escape_through_symlinks() {
    use std::os::unix::fs::symlink;
    let (_dir, lib, service) = setup();
    let external = tempfile::tempdir().unwrap();
    let (id, meeting) = create(&lib, "Защита");
    let file = external.path().join("mic.opus");
    fs::write(&file, b"other").unwrap();
    symlink(&file, meeting.mic_audio_path()).unwrap();
    assert!(service.get_meeting(id).unwrap().audio_paths.mic.is_none());
    symlink(external.path(), lib.root().join(".trash")).unwrap();
    assert!(service.trash_meeting(id).is_err());
    assert!(meeting.path().is_dir());
}

#[test]
fn preflight_applies_rules_history_selection_and_manual_override() {
    let (_dir, lib, mut service) = setup();
    let mut folders = lib.load_folders().unwrap();
    folders.value.insert(
        "Клиенты".into(),
        FolderSettings {
            template: Some("client-call".into()),
            mode: Some(Mode::Hybrid),
            rules: vec![CalendarRule {
                attendee_domain: "example.org".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    lib.save_folders(&folders.value, folders.revision).unwrap();
    let (_, previous) = create(&lib, "Вчера");
    previous
        .update_meta(|meta| {
            meta.folder = Some("Серия".into());
            meta.calendar_event = Some(link("daily", "План"));
        })
        .unwrap();
    let plain = service
        .preflight_recording("Zoom - План", None, None)
        .unwrap();
    assert_eq!(plain.detected_service.as_deref(), Some("Zoom"));
    assert_eq!(plain.inheritance_reason, InheritanceReason::Default);
    let history = service
        .preflight_recording("План", None, Some("daily"))
        .unwrap();
    assert_eq!(history.folder.as_deref(), Some("Серия"));
    assert_eq!(history.inheritance_reason, InheritanceReason::SeriesHistory);
    service.set_calendar_events([link("daily", "План")]);
    let rule = service
        .preflight_recording("План", None, Some("daily"))
        .unwrap();
    assert_eq!(rule.inheritance_reason, InheritanceReason::CalendarRule);
    assert_eq!(rule.effective_mode, Mode::Hybrid);
    assert_eq!(rule.template.as_deref(), Some("client-call"));
    assert!(rule.warnings.iter().any(|w| w.contains("внешний ИИ")));
    let manual = service
        .preflight_recording("План", Some("Отдел"), Some("daily"))
        .unwrap();
    assert_eq!(manual.inheritance_reason, InheritanceReason::Manual);
    assert_eq!(manual.effective_mode, Mode::Local);
    assert_eq!(manual.folder.as_deref(), Some("Отдел"));
    let settings = AppSettings {
        folder: Some("Клиенты".into()),
        last_recording: Some(RecordingOptions {
            mode: Mode::Local,
            model: "auto".into(),
            source: RecordingSource::System,
            microphone_id: "mic-1".into(),
            output_id: "out".into(),
        }),
        ..Default::default()
    };
    let selected = NotetakerService::new(lib.clone(), settings.clone())
        .preflight_recording("", None, None)
        .unwrap();
    assert_eq!(
        selected.inheritance_reason,
        InheritanceReason::FolderSetting
    );
    assert_eq!(selected.microphone_id.as_deref(), Some("mic-1"));
    let locked = NotetakerService::new(
        lib,
        AppSettings {
            folder_mode_override: Some(Mode::Local),
            ..settings
        },
    )
    .preflight_recording("", None, None)
    .unwrap();
    assert_eq!(locked.effective_mode, Mode::Local);
    assert_eq!(locked.inheritance_reason, InheritanceReason::Manual);
}

#[test]
fn all_twelve_copy_combinations_obey_scope_and_hide_internal_notes() {
    let (_dir, lib, service) = setup();
    let (id, m) = create(&lib, "Копия");
    service
        .save_notes(id, "Записал лично\n[internal] Личный секрет")
        .unwrap();
    service.save_summary(id,"## Кратко\n**Цель** проекта\n\n## Решения\n- Выпускаем в мае\n\n## Задачи\n- [ ] Передать макет - Анна - завтра\n\n## Внутреннее\nСекрет команды").unwrap();
    m.write_transcript(&Transcript {
        segments: vec![speech("s1", 842, "Дословная стенограмма")],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(CopyScope::default(), CopyScope::Summary);
    for scope in [
        CopyScope::Summary,
        CopyScope::MergedDocument,
        CopyScope::DecisionsAndTasks,
        CopyScope::Transcript,
    ] {
        for format in [
            CopyFormat::Markdown,
            CopyFormat::Plain,
            CopyFormat::Messenger,
        ] {
            let body = service.format_copy_payload(id, scope, format).unwrap();
            assert_eq!(
                body.contains("Дословная стенограмма"),
                scope == CopyScope::Transcript
            );
            assert_eq!(
                body.contains("Записал лично"),
                scope == CopyScope::MergedDocument
            );
            assert_eq!(
                body.contains("Цель"),
                matches!(scope, CopyScope::Summary | CopyScope::MergedDocument)
            );
            assert_eq!(
                body.contains("Выпускаем в мае"),
                scope != CopyScope::Transcript
            );
            assert_eq!(
                body.matches("Передать макет").count(),
                usize::from(scope != CopyScope::Transcript)
            );
            assert!(!body.to_lowercase().contains("секрет"));
            if format != CopyFormat::Markdown {
                assert!(!body.contains("##") && !body.contains("**"));
            }
            if format == CopyFormat::Messenger && scope != CopyScope::Transcript {
                assert!(body.contains("• "));
            }
        }
    }
    service.save_summary(id, "").unwrap();
    assert!(
        service
            .format_copy_payload(id, CopyScope::default(), CopyFormat::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn task_mutations_round_trip_the_markdown_and_detect_stale_lines() {
    let (_dir, lib, service) = setup();
    let (id, m) = create(&lib, "План");
    service
        .bulk_move_folder(&[id], Some("Офис/Первая"))
        .unwrap();
    service
        .save_summary(id, "## План\nОбсудили поставки.")
        .unwrap();
    let first = service
        .add_task(id, "Заказать стол", Some("Ваня"), Some("2026-07-01"))
        .unwrap();
    assert_eq!(first.line, 4);
    assert_eq!(first.due.unwrap().to_string(), "2026-07-01");
    let second = service.add_task(id, "Открыть офис", None, None).unwrap();
    assert_eq!(second.owner, "");
    assert_eq!(second.due, None);
    assert!(service.add_task(id, "Две\nстроки", None, None).is_err());
    assert_eq!(
        service.list_tasks(Some("Офис"), true, false).unwrap().len(),
        1
    );
    assert!(
        service
            .list_tasks(Some("Дом"), false, true)
            .unwrap()
            .is_empty()
    );
    assert_eq!(service.get_meeting(id).unwrap().open_tasks_count, 2);
    service.toggle_task(id, first.line, true).unwrap();
    assert!(m.read_enhanced().unwrap().contains("[x] Заказать стол"));
    assert_eq!(service.list_tasks(None, false, false).unwrap().len(), 1);
    assert_eq!(service.list_tasks(None, false, true).unwrap().len(), 2);
    service.toggle_task(id, first.line, false).unwrap();
    assert_eq!(service.list_tasks(None, false, false).unwrap().len(), 2);
    m.write_enhanced(
        &m.read_enhanced()
            .unwrap()
            .replace("Заказать стол", "Новая задача"),
    )
    .unwrap();
    assert!(service.toggle_task(id, first.line, true).is_err());
    assert!(m.read_enhanced().unwrap().contains("[ ] Новая задача"));
}

#[test]
fn brief_uses_prior_series_only_and_digest_matches_inclusive_preview() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "Первая");
    let (next, later) = create(&lib, "Следующая");
    let (_, unrelated) = create(&lib, "Вне проекта");
    unrelated.write_enhanced("## Решения\nЛишнее").unwrap();
    for (m, days) in [(&meeting, 0), (&later, 1)] {
        m.update_meta(|meta| {
            meta.started_at += Duration::days(days);
            meta.calendar_event = Some(link("plan", "План"));
            meta.folder = Some("Работа".into());
        })
        .unwrap();
    }
    service
        .save_summary(id, "## Решения\n- Начать монтаж\n\n## Задачи")
        .unwrap();
    service
        .add_task(id, "Выбрать дату", Some("Анна"), None)
        .unwrap();
    service.save_summary(next, "## Решения\n- Будущее").unwrap();
    let brief = service.prepare_meeting_brief(&next.to_string()).unwrap();
    assert_eq!(brief.source_meetings.len(), 1);
    assert_eq!(brief.source_meetings[0].id, id);
    assert_eq!(brief.open_commitments.len(), 1);
    assert_eq!(brief.attendees, ["Анна"]);
    assert!(brief.previous_decisions[0].contains("Начать монтаж"));
    let series = service.list_series(Some("Работа")).unwrap();
    assert_eq!(
        service
            .prepare_meeting_brief(&series[0].id)
            .unwrap()
            .source_meetings
            .len(),
        2
    );
    assert!(
        service
            .list_people(Some("Работа"))
            .unwrap()
            .iter()
            .any(|p| p.name == "Анна")
    );
    let start = meeting
        .read_meta()
        .unwrap()
        .started_at
        .with_timezone(&Local)
        .date_naive();
    let end = start.succ_opt().unwrap();
    for (last, expected) in [(start, 1), (end, 2)] {
        let count = service
            .preview_digest_count(start, last, Some("Работа"))
            .unwrap();
        let digest = service.build_digest(start, last, Some("Работа")).unwrap();
        assert_eq!(digest.meeting_count, expected);
        assert_eq!(count, expected);
        assert_eq!(digest.end_inclusive, last);
        assert!(!digest.markdown.contains("Лишнее"));
        assert!(digest.filter_stamp.contains(&last.to_string()));
    }
    assert!(service.preview_digest_count(end, start, None).is_err());
    assert!(service.build_digest(end, start, None).is_err());
}

#[test]
fn privacy_and_demo_are_serializable_and_never_seed_the_library() {
    let (_dir, lib, service) = setup();
    let privacy = service.privacy_summary();
    assert!(privacy.audio_storage.contains('7'));
    assert!(privacy.ai_processing.contains("локально"));
    let rows = serde_json::to_value(privacy).unwrap();
    assert_eq!(rows.as_object().unwrap().len(), 5);
    assert!(rows.as_object().unwrap().values().all(|v| {
        v.as_str()
            .unwrap()
            .chars()
            .any(|c| ('а'..='я').contains(&c))
    }));
    let hybrid = NotetakerService::new(
        lib.clone(),
        AppSettings {
            mode: Mode::Hybrid,
            retention_days: Some(0),
            ..Default::default()
        },
    )
    .privacy_summary();
    assert!(hybrid.ai_processing.contains("внешнему"));
    assert!(hybrid.audio_storage.contains("удаляется"));
    let demo = service.demo_meeting();
    let serialized = serde_json::to_string(&demo).unwrap();
    let fixture: DemoMeeting = serde_json::from_str(&serialized).unwrap();
    assert_eq!(fixture.meeting.participants.len(), 3);
    assert_eq!(fixture.meeting.open_tasks_count, 2);
    assert_eq!(fixture.tasks.len(), 3);
    for origin in [BlockOrigin::Personal, BlockOrigin::Ai] {
        assert!(
            fixture
                .meeting
                .merged_blocks
                .iter()
                .any(|b| b.origin == origin)
        );
    }
    assert!(
        fixture
            .meeting
            .merged_blocks
            .iter()
            .any(|b| b.evidence.is_some())
    );
    assert_eq!(
        serialized,
        serde_json::to_string(&service.demo_meeting()).unwrap()
    );
    assert!(lib.list_meetings().unwrap().is_empty());
}

#[test]
fn json_wire_formats_are_snake_case_and_diffs_are_tagged() {
    use serde_json::{json, to_value};
    assert_eq!(
        to_value(CopyScope::DecisionsAndTasks).unwrap(),
        "decisions_and_tasks"
    );
    assert_eq!(
        to_value(InheritanceReason::SeriesHistory).unwrap(),
        "series_history"
    );
    assert_eq!(to_value(MeetingStatus::Unfinished).unwrap(), "unfinished");
    assert_eq!(to_value(Milestone::AudioSaved).unwrap(), "audio_saved");
    assert_eq!(
        to_value(DiffLine::Removed("строка".into())).unwrap(),
        json!({"kind":"removed","text":"строка"})
    );
    let (_dir, lib, service) = setup();
    let (id, m) = create(&lib, "Детали");
    m.update_meta(|meta| meta.audio_expires_at = Some(Utc::now() - Duration::days(1)))
        .unwrap();
    m.write_notes("![Схема](attachments/plan.png)\n[Ссылка](../private.txt)")
        .unwrap();
    m.write_enhanced("[Документ](attachments/design.pdf)")
        .unwrap();
    let detail = service.get_meeting(id).unwrap();
    let wire = to_value(&detail).unwrap();
    assert_eq!(wire["audio_status"], "expired");
    assert_eq!(wire["meta"]["id"], id.to_string());
    assert_eq!(
        wire["attachments"],
        json!(["attachments/design.pdf", "attachments/plan.png"])
    );
    let decoded: MeetingDetail = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.meta, detail.meta);
}

#[test]
fn a_foreign_edit_cannot_be_overwritten_by_appending_a_task() {
    let (_dir, lib, service) = setup();
    let (id, m) = create(&lib, "Черновик");
    service.get_meeting(id).unwrap();
    m.write_enhanced("Правка коллеги").unwrap();
    assert!(service.add_task(id, "Задача", None, None).is_err());
    assert_eq!(m.read_enhanced().unwrap(), "Правка коллеги");
    service.get_meeting(id).unwrap();
    service.add_task(id, "Задача", None, None).unwrap();
    assert!(m.read_enhanced().unwrap().starts_with("Правка коллеги"));
}

#[test]
fn refreshing_tasks_does_not_authorize_a_stale_summary_save() {
    let (_dir, lib, service) = setup();
    let (id, meeting) = create(&lib, "Правки из двух окон");
    let old = service.get_meeting(id).unwrap();
    meeting
        .write_enhanced("Изменено на диске\n\n- [ ] Встреча в среду")
        .unwrap();
    let tasks = service.list_tasks(None, false, false).unwrap();
    service.toggle_task(id, tasks[0].line, true).unwrap();
    assert!(service.save_summary(id, &old.enhanced).is_err());
    assert!(
        meeting
            .read_enhanced()
            .unwrap()
            .contains("[x] Встреча в среду")
    );
}

#[test]
fn desktop_can_share_service_behind_a_mutex() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<std::sync::Mutex<NotetakerService>>();
}

#[test]
fn delete_meeting_audio_keeps_document_and_updates_retention_summary() {
    let (_dir, lib, mut service) = setup();
    let (id, meeting) = create(&lib, "Синк команды");
    fs::write(meeting.mic_audio_path(), b"OggS-mic").unwrap();
    fs::write(meeting.system_audio_path(), b"OggS-sys").unwrap();
    let before = service.get_meeting(id).unwrap();
    assert_eq!(before.audio_status, AudioStatus::Available);
    assert!(before.audio_paths.mic.is_some());
    assert!(before.audio_paths.system.is_some());

    let removed = service.delete_meeting_audio(id).unwrap();
    assert_eq!(removed, 2);
    assert!(!meeting.mic_audio_path().exists());
    assert!(!meeting.system_audio_path().exists());

    let after = service.get_meeting(id).unwrap();
    assert_eq!(after.audio_status, AudioStatus::Expired);
    assert!(after.audio_paths.mic.is_none());
    assert!(after.audio_paths.system.is_none());
    assert_eq!(after.notes, before.notes);
    assert_eq!(after.enhanced, before.enhanced);

    service.set_retention_days(Some(0)).unwrap();
    assert!(
        service
            .privacy_summary()
            .audio_storage
            .contains("удаляется после")
    );
    service.set_retention_days(None).unwrap();
    assert!(
        service
            .privacy_summary()
            .audio_storage
            .contains("без ограничения")
    );
    assert!(service.set_retention_days(Some(40_000)).is_err());
}
