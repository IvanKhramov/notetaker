use std::{fs, time::SystemTime};

use notetaker_core::{
    Channel, Library, Meeting, MeetingMeta, ReplayStats, Segment, Source, SpeakerId, Transcript,
    Vocabulary, folders::FolderSettings, replay_library, replay_meeting,
};
use serde_json::json;
use uuid::Uuid;

fn segment(text: &str, start_ms: u64, edited: bool) -> Segment {
    Segment {
        id: Uuid::now_v7(),
        speaker: SpeakerId("speaker".into()),
        channel: Channel::System,
        start_ms,
        end_ms: start_ms + 1000,
        text: text.into(),
        source: Source::Final,
        edited,
        lang: Some("ru".into()),
    }
}

fn create(lib: &Library, folder: Option<&str>, segments: Vec<Segment>) -> Meeting {
    let mut meta = MeetingMeta::new("test", chrono::Utc::now());
    meta.folder = folder.map(String::from);
    let meeting = lib.create_meeting(meta).unwrap();
    let mut transcript = Transcript {
        segments,
        ..Default::default()
    };
    transcript
        .speaker_names
        .insert("speaker".into(), "Иван".into());
    meeting.write_transcript(&transcript).unwrap();
    meeting
}

#[test]
fn legacy_replay_skips_edits_and_does_not_touch_unchanged_files() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let meeting = create(
        &lib,
        None,
        vec![
            segment("декхауса 5 процентов", 0, false),
            segment("декхауса 5 процентов", 1000, true),
        ],
    );
    let mut expected = meeting.read_transcript().unwrap();
    let vocab = Vocabulary::parse("Deckhouse <= [декхаус*]");
    let stats = replay_meeting(&meeting, &vocab, false).unwrap();
    assert_eq!(
        stats,
        ReplayStats {
            meetings_scanned: 1,
            meetings_updated: 1,
            segments_updated: 1,
            edited_segments_preserved: 1,
            reindexed: false,
        }
    );
    expected.segments[0].text = "Deckhouse 5 процентов".into();
    assert_eq!(meeting.read_transcript().unwrap(), expected);
    replay_meeting(&meeting, &vocab, true).unwrap();
    expected.segments[0].text = "Deckhouse 5%".into();
    assert_eq!(meeting.read_transcript().unwrap(), expected);

    let path = meeting.path().join("transcript.json");
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
    let before = file.metadata().unwrap().modified().unwrap();
    drop(file);
    let revision = meeting.load_transcript().unwrap().revision;
    let again = replay_meeting(&meeting, &vocab, true).unwrap();
    assert_eq!(
        again,
        ReplayStats {
            meetings_scanned: 1,
            edited_segments_preserved: 1,
            ..Default::default()
        }
    );
    assert_eq!(meeting.load_transcript().unwrap().revision, revision);
    assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), before);
    assert!(!lib.index_path().exists());
}

#[test]
fn raw_base_words_use_channel_and_relative_time_and_can_revert_a_projection() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let mut mic = segment("old mic", 0, false);
    mic.channel = Channel::Mic;
    let meeting = create(
        &lib,
        None,
        vec![
            segment("old", 0, false),
            mic,
            segment("ручная правка", 1000, true),
            segment("декхаус", 2000, false),
        ],
    );
    let raw = json!({
        "version": 1, "engine": "test", "wav_start_ms": 1777182000000_u64,
        "tracks": [
            {"channel":"system", "base_engine":"test", "donor_engine":"donor", "donor_status":"ok",
             "base_words":[
                {"w":"!", "t0_ms":850, "t1_ms":880},
                {"w":"декхауса", "t0_ms":50, "t1_ms":450, "speaker":"one", "conf":0.8},
                {"w":"другая", "t0_ms":950, "t1_ms":1050}],
             "donor_words":[{"w":"ignored","t0_ms":50,"t1_ms":450}],
             "english_ranges":[], "replacements":[]},
            {"channel":"mic", "base_engine":"test", "donor_status":"skipped",
             "base_words":[{"w":"Привет","t0_ms":0,"t1_ms":500}],
             "donor_words":[], "english_ranges":[], "replacements":[]}
        ]
    });
    let path = meeting.path().join("asr-raw.json");
    fs::write(&path, raw.to_string()).unwrap();
    let vocab = Vocabulary::parse("Deckhouse <= [декхаус*]");
    let stats = replay_meeting(&meeting, &vocab, false).unwrap();
    assert_eq!(stats.edited_segments_preserved, 1);
    assert_eq!(stats.segments_updated, 3);
    let texts = || {
        meeting
            .read_transcript()
            .unwrap()
            .segments
            .into_iter()
            .map(|s| s.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts(),
        ["Deckhouse!", "Привет", "ручная правка", "Deckhouse"]
    );
    assert_eq!(
        replay_meeting(&meeting, &vocab, false)
            .unwrap()
            .meetings_updated,
        0
    );
    replay_meeting(&meeting, &Vocabulary::default(), false).unwrap();
    assert_eq!(
        texts(),
        ["декхауса!", "Привет", "ручная правка", "Deckhouse"]
    );
    assert_eq!(fs::read_to_string(path).unwrap(), raw.to_string());
}

#[test]
fn donor_replay_uses_current_terms_and_aliases_without_crossing_edits() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let edited = segment("ручная правка", 1000, true);
    let meeting = create(&lib, None, vec![segment("old", 0, false), edited.clone()]);
    let raw = json!({
        "version": 1,
        "tracks": [{
            "channel": "system",
            "base_words": [
                {"w":"декхаус","t0_ms":0,"t1_ms":200},
                {"w":"кубернетес","t0_ms":250,"t1_ms":450},
                {"w":"верф","t0_ms":500,"t1_ms":700},
                {"w":"декхаус","t0_ms":800,"t1_ms":990},
                {"w":"декхаус","t0_ms":1000,"t1_ms":1200}
            ],
            "donor_words": [
                {"w":"DECKHOUSE","t0_ms":0,"t1_ms":200},
                {"w":"kubernetes","t0_ms":250,"t1_ms":450},
                {"w":"Deckhouse","t0_ms":1000,"t1_ms":1200}
            ]
        }]
    })
    .to_string();
    let path = meeting.path().join("asr-raw.json");
    fs::write(&path, &raw).unwrap();
    let vocab = Vocabulary::parse("Deckhouse\nKubernetes = кубер\nwerf = верф");
    let run = |vocab| {
        let stats = replay_meeting(&meeting, vocab, false).unwrap();
        assert_eq!(stats.edited_segments_preserved, 1);
        let transcript = meeting.read_transcript().unwrap();
        assert_eq!(transcript.segments[1], edited);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        (stats.segments_updated, transcript.segments[0].text.clone())
    };
    assert_eq!(run(&vocab), (1, "Deckhouse Kubernetes werf декхаус".into()));
    assert_eq!(run(&vocab).0, 0);
    assert_eq!(
        run(&Vocabulary::default()),
        (1, "декхаус кубернетес верф декхаус".into())
    );
}

#[test]
fn scoped_replay_resolves_each_folder_and_refreshes_fts_only_on_change() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let mut folders = lib.load_folders().unwrap();
    folders.value.insert(
        "Team/A".into(),
        FolderSettings {
            vocabulary: "FolderTerm = термин".into(),
            ..Default::default()
        },
    );
    lib.save_folders(&folders.value, folders.revision).unwrap();
    let create_in = |folder| {
        create(
            &lib,
            Some(folder),
            vec![
                segment("термин докер", 0, false),
                segment("докер", 1000, true),
            ],
        )
    };
    let parent = create_in("Team");
    let child = create_in("Team/A");
    let other = create_in("Team2");
    lib.reindex_incremental().unwrap();
    assert!(lib.search("FolderTerm", 5).unwrap().is_empty());
    let run = || {
        replay_library(
            &lib,
            Some("Team"),
            "BaseTerm = термин",
            &["it-devops".into()],
            false,
        )
        .unwrap()
    };
    assert_eq!(
        run(),
        ReplayStats {
            meetings_scanned: 2,
            meetings_updated: 2,
            segments_updated: 2,
            edited_segments_preserved: 2,
            reindexed: true,
        }
    );
    assert_eq!(
        parent.read_transcript().unwrap().segments[0].text,
        "BaseTerm Docker"
    );
    assert_eq!(
        child.read_transcript().unwrap().segments[0].text,
        "FolderTerm Docker"
    );
    assert_eq!(
        other.read_transcript().unwrap().segments[0].text,
        "термин докер"
    );
    assert_eq!(lib.search("FolderTerm", 5).unwrap().len(), 1);
    assert_eq!(
        run(),
        ReplayStats {
            meetings_scanned: 2,
            edited_segments_preserved: 2,
            ..Default::default()
        }
    );
}

#[test]
fn unsupported_or_invalid_raw_never_overwrites_the_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let meeting = create(&lib, None, vec![segment("докер", 0, false)]);
    let revision = meeting.load_transcript().unwrap().revision;
    for data in [
        "{",
        r#"{"version":2,"tracks":[]}"#,
        r#"{"version":1,"tracks":[{"channel":"system","base_words":[],"donor_words":[{"w":"bad","t0_ms":9,"t1_ms":1}]}]}"#,
    ] {
        fs::write(meeting.path().join("asr-raw.json"), data).unwrap();
        assert!(replay_meeting(&meeting, &Vocabulary::parse("Docker = докер"), false).is_err());
        assert_eq!(meeting.load_transcript().unwrap().revision, revision);
    }
}

#[test]
fn legacy_chained_aliases_stabilize_in_one_replay() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path()).unwrap();
    let meeting = create(&lib, None, vec![segment("старт", 0, false)]);
    let vocab = Vocabulary::parse("Alpha = старт\nBeta = Alpha\nGamma = Beta");
    replay_meeting(&meeting, &vocab, false).unwrap();
    assert_eq!(meeting.read_transcript().unwrap().segments[0].text, "Gamma");
    assert_eq!(
        replay_meeting(&meeting, &vocab, false)
            .unwrap()
            .segments_updated,
        0
    );
}

#[test]
fn replay_rejects_oversized_and_linked_raw_sidecars() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let meeting = create(&library, None, vec![segment("исходное", 0, false)]);
    let path = meeting.path().join("asr-raw.json");
    fs::File::create(&path)
        .unwrap()
        .set_len(notetaker_core::cascade::MAX_RAW_BYTES + 1)
        .unwrap();
    assert!(replay_meeting(&meeting, &Vocabulary::default(), false).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&path).unwrap();
        let other = root.path().join("other.json");
        fs::write(&other, r#"{"version":1,"tracks":[]}"#).unwrap();
        std::os::unix::fs::symlink(other, &path).unwrap();
        assert!(replay_meeting(&meeting, &Vocabulary::default(), false).is_err());
    }
    assert_eq!(
        meeting.read_transcript().unwrap().segments[0].text,
        "исходное"
    );
}
