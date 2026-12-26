use std::collections::HashSet;

use chrono::{TimeZone, Utc};
use notetaker_core::{
    Channel, Library, Meeting, MeetingMeta, Result, Segment, Source, SpeakerId, Transcript,
    build_topic_timeline, calendar::EventLink, find_related_meetings,
    relations::find_related_meetings_by_path_in,
};
use uuid::Uuid;

fn create(library: &Library, day: u32, title: &str, speakers: &[&str]) -> Result<Meeting> {
    let meta = MeetingMeta::new(title, Utc.with_ymd_and_hms(2026, 1, day, 12, 0, 0).unwrap());
    let meeting = library.create_meeting(meta)?;
    let mut transcript = Transcript::default();
    for (i, name) in speakers.iter().enumerate() {
        transcript.rename_speaker(&format!("s{i}"), name);
    }
    meeting.write_transcript(&transcript)?;
    Ok(meeting)
}

#[test]
fn combines_calendar_participants_folder_and_text_without_returning_self() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let target = create(&library, 1, "Релиз", &["Анна", "Иван", "Спикер 1"])?;
    target.write_notes("Kubernetes")?;
    let related = create(&library, 2, "KUBERNETES", &["иван", "АННА", "Speaker 1"])?;
    related.write_enhanced("релиз")?;
    for meeting in [&target, &related] {
        meeting.update_meta(|meta| {
            meta.folder = Some("project".into());
            meta.calendar_event = Some(EventLink {
                uid: "weekly".into(),
                title: "Weekly".into(),
                attendees: vec![],
                call_url: None,
            });
        })?;
    }
    let folder_only = create(&library, 3, "Другое", &[])?;
    folder_only.update_meta(|meta| meta.folder = Some("project".into()))?;
    create(&library, 4, "Знакомство", &["Спикер 1"])?;
    let id = target.read_meta()?.id;
    let rows = find_related_meetings(&library, id, 10, None)?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, related.read_meta()?.id);
    assert!((rows[0].score - 1.0).abs() < 1e-6);
    assert_eq!(
        rows[0].reasons,
        [
            "Та же серия",
            "Общие участники: Анна, Иван",
            "Та же папка",
            "Общие темы: kubernetes, релиз"
        ]
    );
    assert_eq!(rows[1].id, folder_only.read_meta()?.id);
    assert_eq!(rows[1].reasons, ["Та же папка"]);
    assert_eq!(find_related_meetings(&library, id, 1, None)?, rows[..1]);
    assert!(find_related_meetings(&library, id, 0, None)?.is_empty());
    Ok(())
}

#[test]
fn exact_target_path_distinguishes_copies_with_the_same_uuid() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let first = create(&library, 1, "Redis", &[])?;
    let second = create(&library, 2, "Postgres", &[])?;
    let id = first.read_meta()?.id;
    second.update_meta(|m| m.id = id)?;
    let redis = create(&library, 3, "Redis", &[])?;
    let postgres = create(&library, 4, "Postgres", &[])?;
    for (target, peer) in [(&first, &redis), (&second, &postgres)] {
        let rows =
            find_related_meetings_by_path_in(library.list_meetings_with_meta()?, target.path(), 5)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, peer.read_meta()?.id);
    }
    Ok(())
}

#[test]
fn normalized_names_drive_jaccard_and_heuristic_series_but_placeholders_do_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let target = create(&library, 1, "Meeting", &["Алёна", "Лев", "Я", "SPEAKER_00"])?;
    let series = create(&library, 2, "meeting", &["лев", "Алена"])?;
    let partial = create(&library, 3, "Для the", &["Лев", "Лев", "Макс", "Я"])?;
    create(&library, 4, "Meeting", &["Я", "SPEAKER_00", "Участник 2"])?;
    let rows = find_related_meetings(&library, target.read_meta()?.id, 10, None)?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, series.read_meta()?.id);
    assert_eq!(
        rows[0].reasons,
        ["Та же серия", "Общие участники: Алёна, Лев"]
    );
    assert_eq!(rows[1].id, partial.read_meta()?.id);
    assert!((rows[1].score - 0.25 / 3.0).abs() < 1e-6);
    assert_eq!(rows[1].reasons, ["Общие участники: Лев"]);
    Ok(())
}

#[test]
fn rare_terms_rank_higher_and_hidden_documents_never_affect_idf_or_excerpts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let target = create(&library, 1, "Деплой Redis", &[])?.read_meta()?.id;
    let rare = create(&library, 2, "REDIS", &[])?.read_meta()?.id;
    let common = create(&library, 3, "деплой", &[])?.read_meta()?.id;
    let newer = create(&library, 4, "Деплой", &[])?.read_meta()?.id;
    let baseline = find_related_meetings(&library, target, 10, None)?;
    assert_eq!(
        baseline.iter().map(|r| r.id).collect::<Vec<_>>(),
        [rare, newer, common]
    );
    assert!(baseline[0].score > baseline[1].score);
    assert_eq!(baseline[1].score, baseline[2].score);
    let hidden = create(&library, 5, "Redis", &[])?;
    let allowed = HashSet::from([target, rare, common, newer]);
    assert_ne!(
        find_related_meetings(&library, target, 10, None)?[0].score,
        baseline[0].score
    );
    // Reading excluded sources would now fail the entire query.
    std::fs::write(hidden.path().join("transcript.json"), "{")?;
    assert_eq!(
        find_related_meetings(&library, target, 10, Some(&allowed))?,
        baseline
    );
    assert!(
        find_related_meetings(&library, hidden.read_meta()?.id, 10, Some(&allowed))?.is_empty()
    );
    let timeline = build_topic_timeline(&library, "redis", 10, Some(&allowed))?;
    assert_eq!(
        timeline.iter().map(|r| r.meeting_id).collect::<Vec<_>>(),
        [target, rare]
    );
    assert!(build_topic_timeline(&library, "redis", 10, Some(&HashSet::new()))?.is_empty());
    Ok(())
}

#[test]
fn timeline_counts_fields_and_utterances_and_limits_after_sorting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let last = create(&library, 5, "Позже", &[])?;
    last.update_transcript(|t| {
        t.segments.push(Segment {
            id: Uuid::now_v7(),
            speaker: SpeakerId("s1".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 1000,
            text: "Отменили первый релиз".into(),
            source: Source::Final,
            edited: false,
            lang: None,
        });
    })?;
    let first = create(&library, 1, "Первый релиз", &[])?;
    first.write_notes("Первый релиз, первый релиз!")?;
    first.write_enhanced("Планируем ПЕРВЫЙ РЕЛИЗ в мае")?;
    create(&library, 2, "Релиз первый", &[])?;
    let middle = create(&library, 3, "Перенесли первый релиз", &[])?;
    middle.update_meta(|m| m.folder = Some("work".into()))?;
    let rows = build_topic_timeline(&library, " ПЕРВЫЙ релиз ", 10, None)?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].meeting_id, first.read_meta()?.id);
    assert_eq!(rows[0].match_count, 4);
    assert_eq!(rows[0].excerpt, "Планируем ПЕРВЫЙ РЕЛИЗ в мае");
    assert_eq!(rows[1].folder.as_deref(), Some("work"));
    assert_eq!(rows[1].excerpt, "Перенесли первый релиз");
    assert_eq!(rows[2].excerpt, "Отменили первый релиз");
    assert_eq!(rows[2].match_count, 1);
    assert_eq!(
        build_topic_timeline(&library, "первый релиз", 2, None)?,
        rows[..2]
    );
    assert!(build_topic_timeline(&library, "  ", 2, None)?.is_empty());
    assert!(build_topic_timeline(&library, "релиз", 0, None)?.is_empty());
    Ok(())
}

#[test]
fn excerpt_tracks_original_unicode_after_expanding_lowercase() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = Library::open(root.path())?;
    let meeting = create(&library, 1, "Запись", &[])?;
    meeting.write_notes(&format!(
        "{}\n🚀 РЕШЕНИЕ\tпринято {}",
        "İ".repeat(300),
        "🦀".repeat(250)
    ))?;
    let rows = build_topic_timeline(&library, "решение", 1, None)?;
    let text = &rows[0].excerpt;
    assert!(text.starts_with('…') && text.ends_with('…'));
    assert!(text.contains("🚀 РЕШЕНИЕ принято"));
    assert!(text.chars().count() <= 194);
    Ok(())
}
