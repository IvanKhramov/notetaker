use std::{
    collections::HashSet,
    fs,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use chrono::Utc;
use notetaker_core::{
    Channel, Library, Meeting, MeetingMeta, Mode, Segment, Source, SpeakerId, Transcript,
};
use notetaker_llm::{
    CompletionRequest, Provider, ProviderConfig, ProviderKind, Template, destination_fingerprint,
    enhance_meeting, enhance_meeting_verified, read_summary_verification,
    verify::{
        accepts_verification, contains_meta_commentary, deduplicate_twins, local_window_text,
        respell_latin, transcript_windows, ungrounded_tokens, without_invented_reason,
    },
};
use uuid::Uuid;

fn segment(start: u64, end: u64, text: &str) -> Segment {
    Segment {
        id: Uuid::now_v7(),
        speaker: SpeakerId("s1".into()),
        channel: Channel::System,
        start_ms: start * 1000,
        end_ms: end * 1000,
        text: text.into(),
        source: Source::Final,
        edited: false,
        lang: None,
    }
}

fn transcript(segments: Vec<Segment>) -> Transcript {
    let mut t = Transcript {
        segments,
        ..Default::default()
    };
    t.rename_speaker("s1", "Alice");
    t
}

#[test]
fn minute_slices_use_absolute_time_and_only_the_final_minute_overlaps() {
    let words = (0..42).map(|i| format!("слово{i}")).collect::<Vec<_>>();
    let mut t = transcript(vec![segment(0, 1260, &words.join(" "))]);
    let windows = transcript_windows(&t);
    assert_eq!(windows.len(), 2);
    assert_eq!((windows[0].start_ms, windows[0].end_ms), (0, 1_200_000));
    assert_eq!(
        (windows[1].start_ms, windows[1].end_ms),
        (1_140_000, 1_260_000)
    );
    assert_eq!(windows[0].text.lines().count(), 20);
    assert_eq!(windows[1].text.lines().count(), 2);
    assert_eq!(
        windows[0].text.lines().last(),
        windows[1].text.lines().next()
    );
    assert!(
        windows[1]
            .text
            .contains("[00:20:00] Alice: слово40 слово41")
    );
    t.segments = vec![segment(3613, 3733, "сначала потом")];
    let windows = transcript_windows(&t);
    assert!(
        windows[0]
            .text
            .contains("[01:00:13] Alice: сначала\n[01:01:13] Alice: потом")
    );
    assert_eq!(
        transcript_windows(&transcript(vec![segment(1140, 1200, "текст")])).len(),
        1
    );
}

#[test]
fn only_adjacent_boundary_twins_within_ninety_seconds_are_removed() {
    let merged = deduplicate_twins(&[
        "[00:18:30] Выпуск версии 3 назначен на пятницу.".into(),
        "[00:20:00] Выпуск версии 3 назначен на пятницу!\n[00:20:01] Выпуск версии 3 назначен на пятницу.\n[00:19:45] Выпуск версии 4 назначен на пятницу.".into()
    ]);
    assert_eq!(merged.lines().count(), 3);
    assert!(!merged.contains("[00:20:00]"));
    assert!(merged.contains("версии 4"));
    assert!(merged.contains("[00:20:01]"));
}

#[test]
fn local_evidence_excludes_far_facts_and_respects_notes_speakers_and_markdown() {
    let t = transcript(vec![
        segment(0, 1, "Distant 2026-10-23"),
        segment(460, 461, "Two"),
        segment(490, 491, "One"),
        segment(500, 501, "Local 1.4.7 33"),
        segment(680, 681, "Minimum"),
        segment(750, 751, "Extended"),
        segment(781, 782, "Late v9.1"),
    ]);
    let p = "[00:08:20] Alice, Local Two One 1.4.7 33 Minimum Extended Late Distant v9.1 2026-10-23 42. Notes. `Code 300` [текст](https://private.test/11).";
    assert_eq!(
        ungrounded_tokens(p, &t, "Notes 42", Some(750_000)),
        ["Late", "Distant", "v9.1", "2026-10-23"]
    );
    let local = local_window_text(&t, 500_000, None);
    assert!(local.contains("Minimum"));
    assert!(!local.contains("Extended"));
    assert_eq!(
        ungrounded_tokens("1. First 45,7 23.09.2026 12/05/2024", &t, "First", None),
        ["45,7", "23.09.2026", "12/05/2024"]
    );
}

#[test]
fn phonetic_match_threshold_and_allowlist() {
    let (result, changes) = respell_latin(
        "Docker, FLANT, Jira, Tele, Unknown. `Docker`",
        "Установили докер, флант, jira и теле. Dockerfile",
        &HashSet::from(["Flant".to_owned()]),
    );
    assert_eq!(result, "«докер», FLANT, Jira, «теле», Unknown. `Docker`");
    assert_eq!(changes.len(), 2);
    let (fixed, changes) = respell_latin("Test Tanto", "тест тант", &HashSet::new());
    assert_eq!(fixed, "«тест» «тант»");
    assert_eq!(changes[0].similarity, 1.);
    let (fixed, changes) = respell_latin("Test", "тесты тост", &HashSet::new());
    assert_eq!(fixed, "«тесты»");
    assert_eq!(changes[0].similarity, 0.8);
    assert_eq!(
        respell_latin("Test", "тост", &HashSet::new()).1[0].similarity,
        0.75
    );
    assert_eq!(respell_latin("Test", "пост", &HashSet::new()).0, "Test");
}

#[test]
fn rejects_meta_commentary_and_changed_missing_or_added_stamps() {
    for text in [
        "В расшифровке не упоминается",
        "В транскрипте нет информации",
        "Не удалось подтвердить по записи",
    ] {
        assert!(contains_meta_commentary(text));
        assert!(!accepts_verification("Текст", text));
    }
    let original = "[00:10:04] Релиз.";
    assert!(accepts_verification(original, "[00:10:04] Выпуск."));
    for candidate in [
        "Релиз.",
        "[00:10:05] Релиз.",
        "[00:10:04] Релиз. [00:10:05]",
    ] {
        assert!(!accepts_verification(original, candidate));
    }
}

#[test]
fn brief_reasons_require_the_actual_source_clause() {
    for suffix in [
        ", чтобы ускорить сборку",
        " из-за тестов",
        ", потому что спешили",
        ", так как устали",
    ] {
        let brief = format!("Выпуск перенесли{suffix}.");
        assert_eq!(
            without_invented_reason(&brief, "Выпуск перенесли, чтобы обновить код."),
            "Выпуск перенесли."
        );
        assert_eq!(without_invented_reason(&brief, &brief), brief);
    }
}

fn config() -> ProviderConfig {
    ProviderConfig {
        id: "test".into(),
        kind: ProviderKind::Openai,
        base_url: "https://cloud.invalid/v1".into(),
        model: "model".into(),
        api_key_env: None,
        key_source: Default::default(),
        context_tokens: 16_384,
    }
}

#[test]
fn fingerprint_normalizes_origin_but_includes_kind_port_id_and_model() {
    let a = config();
    let hash = destination_fingerprint(&a);
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
    let mut b = a.clone();
    b.base_url = "https://CLOUD.invalid:443/other/".into();
    b.api_key_env = Some("TEST_KEY".into());
    assert_eq!(hash, destination_fingerprint(&b));
    for b in [
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            ..a.clone()
        },
        ProviderConfig {
            base_url: "https://cloud.invalid:444".into(),
            ..a.clone()
        },
        ProviderConfig {
            model: "other".into(),
            ..a.clone()
        },
        ProviderConfig {
            id: "other".into(),
            ..a.clone()
        },
    ] {
        assert_ne!(hash, destination_fingerprint(&b));
    }
}

fn fixture(segments: Vec<Segment>) -> (tempfile::TempDir, Meeting) {
    let root = tempfile::tempdir().unwrap();
    let mut meta = MeetingMeta::new("Test", Utc::now());
    meta.mode = Mode::Hybrid;
    let meeting = Library::open(root.path())
        .unwrap()
        .create_meeting(meta)
        .unwrap();
    meeting.write_transcript(&transcript(segments)).unwrap();
    (root, meeting)
}

struct Mock<'a> {
    initial: ProviderConfig,
    changed: ProviderConfig,
    switched: AtomicBool,
    live_switched: AtomicBool,
    requests: Mutex<Vec<String>>,
    reply: Box<dyn Fn(usize) -> String + Send + Sync + 'a>,
}

impl<'a> Mock<'a> {
    fn new(reply: impl Fn(usize) -> String + Send + Sync + 'a) -> Self {
        Self {
            initial: config(),
            changed: ProviderConfig {
                model: "new".into(),
                ..config()
            },
            switched: AtomicBool::new(false),
            live_switched: AtomicBool::new(false),
            requests: Mutex::default(),
            reply: Box::new(reply),
        }
    }
}

impl Provider for Mock<'_> {
    fn config(&self) -> &ProviderConfig {
        if self.switched.load(Ordering::SeqCst) {
            &self.changed
        } else {
            &self.initial
        }
    }
    fn live_summary_config(
        &self,
        _: Mode,
        _: &notetaker_core::policy::ManagedPolicy,
    ) -> Result<Option<ProviderConfig>> {
        Ok(self
            .live_switched
            .load(Ordering::SeqCst)
            .then(|| self.changed.clone()))
    }
    fn complete(&self, request: &CompletionRequest, _: &mut dyn FnMut(&str)) -> Result<String> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request.user.clone());
        let result = (self.reply)(requests.len());
        if result == "switch live config" {
            self.live_switched.store(true, Ordering::SeqCst);
        }
        if result == "switch destination" {
            self.switched.store(true, Ordering::SeqCst);
        }
        Ok(result)
    }
}

#[test]
fn short_meeting_checks_locally_with_one_call_and_persists_report() {
    let (_root, meeting) = fixture(vec![
        segment(0, 5, "установили докер"),
        segment(1199, 1200, "Other"),
    ]);
    assert!(read_summary_verification(&meeting).unwrap().is_none());
    let mock = Mock::new(|n| {
        assert_eq!(n, 1);
        "## Итоги\n[00:00:00] Docker 404\n".into()
    });
    let result = enhance_meeting(
        &meeting,
        "general",
        &Template::builtin("general").unwrap(),
        &mock,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(result.text, "## Итоги\n[00:00:00] «докер» 404\n");
    let report = read_summary_verification(&meeting).unwrap().unwrap();
    assert_eq!(report.version, 1);
    assert_eq!(report.pipeline, "deterministic");
    assert_eq!(
        report.destination_fingerprint,
        destination_fingerprint(&config())
    );
    assert_eq!(report.respelled_terms.len(), 1);
    assert_eq!(report.ungrounded_tokens, ["404"]);
    assert_eq!((report.total_paragraphs, report.flagged_paragraphs), (1, 1));
}

#[test]
fn long_meeting_maps_merges_verifies_then_guards_the_brief() {
    let (_root, meeting) = fixture(vec![
        segment(0, 5, "Distant"),
        segment(1150, 1154, "выпуск 12"),
        segment(1200, 1201, "решили"),
    ]);
    let mock = Mock::new(|n| match n {
        1 => "[00:19:10] Решили выпустить 12".into(),
        2 => "[00:19:12] Решили выпустить 12".into(),
        3 => concat!(
            "## Кратко\n[00:19:10] Выпуск перенесли, чтобы успеть.\n",
            "## Обсуждение\n[00:19:10] Выпуск перенесли на 13."
        )
        .into(),
        4 => "[00:19:10] Выпуск перенесли на 12.".into(),
        _ => panic!("unexpected request"),
    });
    let mut shown = String::new();
    let result = enhance_meeting(
        &meeting,
        "general",
        &Template::builtin("general").unwrap(),
        &mock,
        &mut |s| shown.push_str(s),
    )
    .unwrap();
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].contains("[00:19:10] Alice: выпуск"));
    assert!(requests[1].contains("[00:19:10] Alice: выпуск"));
    assert_eq!(requests[2].matches("Решили выпустить").count(), 1);
    assert!(requests[3].starts_with("Проверь: 13\n"));
    assert_eq!(shown, result.text);
    assert_eq!(meeting.read_enhanced().unwrap(), shown);
    assert!(shown.ends_with("на 12."));
    assert!(!shown.contains("чтобы"));
    let report = read_summary_verification(&meeting).unwrap().unwrap();
    assert_eq!(report.pipeline, "verified");
    assert_eq!(
        (report.verified_paragraphs, report.flagged_paragraphs),
        (2, 0)
    );
}

#[test]
fn forced_pipeline_falls_back_on_meta_or_timestamp_drift() {
    for bad in [
        "[00:00:00] В транскрипте нет информации.",
        "[00:00:01] 50.",
        "[00:00:00] 777.",
        "[00:00:00] Новое решение принято.",
    ] {
        let (_root, meeting) = fixture(vec![segment(0, 5, "50")]);
        let mock = Mock::new(|n| {
            if n == 3 {
                bad.into()
            } else {
                "[00:00:00] 60.".into()
            }
        });
        let result = enhance_meeting_verified(
            &meeting,
            "general",
            &Template::builtin("general").unwrap(),
            &mock,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(mock.requests.lock().unwrap().len(), 3);
        assert_eq!(result.text, "[00:00:00] 60.");
        let report = read_summary_verification(&meeting).unwrap().unwrap();
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(report.ungrounded_tokens, ["60"]);
    }
}

#[test]
fn forced_verifier_only_receives_local_evidence_and_can_correct_multiple_facts() {
    let (_root, meeting) = fixture(vec![
        segment(0, 5, "Distant 400"),
        segment(200, 210, "первая"),
        segment(220, 230, "вторая"),
        segment(300, 310, "Release 50"),
    ]);
    meeting.write_notes("Feature").unwrap();
    let mock = Mock::new(|n| match n {
        1 | 2 => "[00:05:00] Alice Feature Distant 400.".into(),
        3 => "[00:05:00] Alice Feature Release 50.".into(),
        _ => panic!("unexpected request"),
    });
    let result = enhance_meeting_verified(
        &meeting,
        "general",
        &Template::builtin("general").unwrap(),
        &mock,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(result.text, "[00:05:00] Alice Feature Release 50.");
    let requests = mock.requests.lock().unwrap();
    assert!(requests[2].starts_with("Проверь: Distant, 400\n"));
    let evidence = requests[2]
        .split_once("Фрагмент:\n")
        .unwrap()
        .1
        .split_once("\n\nАбзац:")
        .unwrap()
        .0;
    assert_eq!(evidence, "первая\nвторая\nRelease 50");
}

#[test]
fn no_more_calls_or_writes_after_trash_local_or_destination_change() {
    for action in ["trash", "local", "destination", "replace", "live"] {
        let (root, meeting) = fixture(vec![segment(0, 5, "текст"), segment(1200, 1201, "далее")]);
        let mock = Mock::new(|n| {
            assert_eq!(n, 1);
            match action {
                "live" => return "switch live config".into(),
                "replace" => meeting.update_meta(|m| m.id = Uuid::now_v7()).unwrap(),
                "trash" => fs::rename(meeting.path(), root.path().join("trashed")).unwrap(),
                "local" => {
                    meeting.update_meta(|m| m.mode = Mode::Local).unwrap();
                }
                _ => return "switch destination".into(),
            }
            "ответ".into()
        });
        let error = enhance_meeting(
            &meeting,
            "general",
            &Template::builtin("general").unwrap(),
            &mock,
            &mut |_| panic!("untrusted output"),
        )
        .unwrap_err();
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
        assert!(!meeting.path().join("summary-verification.json").exists());
        if action == "trash" {
            assert!(!meeting.path().exists());
        } else {
            assert!(meeting.read_enhanced().unwrap().is_empty());
        }
        assert!(error.to_string().contains(match action {
            "local" => "Local",
            "trash" => "удалена",
            "replace" => "заменена",
            _ => "модель",
        }));
    }
}

#[test]
fn unsupported_reasons_preserve_timestamps_and_markdown() {
    for (brief, expected) in [
        (
            "Выпуск перенесли, чтобы успеть. [00:10:15]",
            "Выпуск перенесли. [00:10:15]",
        ),
        (
            "**Выпуск перенесли, чтобы успеть** [00:10:15].",
            "**Выпуск перенесли** [00:10:15].",
        ),
        ("`Выпуск перенесли, чтобы успеть`.", "`Выпуск перенесли`."),
        (
            "[Выпуск перенесли, чтобы успеть](https://example.org/a(b)).",
            "[Выпуск перенесли](https://example.org/a(b)).",
        ),
        (
            "Выпуск перенесли, чтобы успеть [запись](file.mp3).",
            "Выпуск перенесли [запись](file.mp3).",
        ),
        ("Выпуск перенесли, **чтобы успеть**.", "Выпуск перенесли."),
    ] {
        assert_eq!(
            without_invented_reason(brief, "Выпуск перенесли."),
            expected
        );
        assert_eq!(
            without_invented_reason(brief, "Выпуск перенесли, чтобы успеть."),
            brief
        );
    }
}

#[test]
fn preview_is_verified_but_never_published() {
    let (_root, meeting) = fixture(vec![segment(0, 5, "установили докер")]);
    meeting.write_enhanced("ручной текст").unwrap();
    let id = meeting.read_meta().unwrap().id;
    let mock = Mock::new(|_| "Docker".into());
    let preview = notetaker_llm::summary_candidate(
        &meeting,
        id,
        "general",
        &Template::builtin("general").unwrap(),
        &mock,
    )
    .unwrap();
    assert_eq!(preview, "«докер»");
    assert_eq!(meeting.read_enhanced().unwrap(), "ручной текст");
    assert!(meeting.read_meta().unwrap().summary.is_none());
    assert!(!meeting.path().join("summary-verification.json").exists());
    assert!(
        notetaker_llm::summary_candidate(
            &meeting,
            Uuid::now_v7(),
            "general",
            &Template::builtin("general").unwrap(),
            &mock
        )
        .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}

#[test]
fn verification_is_bound_to_the_final_markdown_and_rejects_invalid_sidecars() {
    let (_root, meeting) = fixture(vec![segment(0, 5, "текст")]);
    let mock = Mock::new(|_| "текст".into());
    enhance_meeting(
        &meeting,
        "general",
        &Template::builtin("general").unwrap(),
        &mock,
        &mut |_| {},
    )
    .unwrap();
    let mut report = read_summary_verification(&meeting).unwrap().unwrap();
    assert!(report.summary_hash.is_some());
    meeting.write_enhanced("правка").unwrap();
    assert!(read_summary_verification(&meeting).unwrap().is_none());
    report.summary_hash = None;
    notetaker_llm::write_summary_verification(&meeting, &report).unwrap();
    assert!(read_summary_verification(&meeting).unwrap().is_none());
    report.version = 2;
    notetaker_llm::write_summary_verification(&meeting, &report).unwrap();
    assert!(read_summary_verification(&meeting).is_err());
    let path = meeting.path().join("summary-verification.json");
    fs::File::create(path)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    assert!(read_summary_verification(&meeting).is_err());
}

#[cfg(debug_assertions)]
#[test]
fn active_policy_switch_aborts_preview_without_publishing() {
    if let Some(policy) = std::env::var_os("NOTETAKER_TEST_PREVIEW_POLICY") {
        let (_root, meeting) = fixture(vec![segment(0, 5, "текст")]);
        meeting.write_enhanced("ручной текст").unwrap();
        let mock = Mock::new(|n| {
            assert_eq!(n, 1);
            fs::write(&policy, "force_local_mode=true").unwrap();
            "результат".into()
        });
        let error = notetaker_llm::summary_candidate(
            &meeting,
            meeting.read_meta().unwrap().id,
            "general",
            &Template::builtin("general").unwrap(),
            &mock,
        )
        .unwrap_err();
        assert!(error.to_string().contains("политикой"));
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
        assert_eq!(meeting.read_enhanced().unwrap(), "ручной текст");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("policy.toml");
    fs::write(&path, "").unwrap();
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "active_policy_switch_aborts_preview_without_publishing"
            ])
            .env("NOTETAKER_TEST_PREVIEW_POLICY", &path)
            .env("NOTETAKER_POLICY_PATH", &path)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "force_local_mode=true");
}
