use anyhow::Result;
use notetaker_asr_proto::{AudioInput, Diarization, Segment, SpeakerTurn, Word};
use notetaker_capture::Channel;
use notetaker_core::{Library, Mode, Vocabulary};
use notetaker_pipeline::{Asr, AsrConfig, RecordingConfig, RecordingSession, cascade::*};

fn words(text: &str) -> Vec<RawWord> {
    text.split_whitespace()
        .enumerate()
        .map(|(i, w)| RawWord {
            w: w.into(),
            t0_ms: i as u64 * 300,
            t1_ms: i as u64 * 300 + 250,
            conf: Some(0.9),
            speaker: Some("s1".into()),
        })
        .collect()
}

fn text(words: &[RawWord]) -> String {
    words
        .iter()
        .map(|w| w.w.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn shift(words: &mut [RawWord], delta: u64) {
    for w in words {
        w.t0_ms += delta;
        w.t1_ms += delta;
    }
}

#[test]
fn mixed_conversation_uses_only_real_english_and_is_deterministic() {
    let base = words("обсудим ви вил деплой зе релиз ту прод тудей завтра");
    let donor = words("обсудим We will deploy the release to prod today завтра");
    let out = merge_cascade(&base, &donor, &[]);
    assert_eq!(out, merge_cascade(&base, &donor, &[]));
    assert_eq!(
        text(&out.words),
        "обсудим We will deploy the release to prod today завтра"
    );
    assert_eq!(
        out.english_ranges,
        [EnglishRange {
            t0_ms: 300,
            t1_ms: 2650,
            strong: true
        }]
    );
    assert!(out.replacements.is_empty());
    assert_eq!(base[1].w, "ви");
    let short = merge_cascade(&base[..4], &words("we can start now"), &[]);
    assert_eq!(short.english_ranges.len(), 1);
    assert!(!short.english_ranges[0].strong);
}

#[test]
fn rejects_translit_repetition_short_spans_and_low_latin_ratio() {
    let base = words("пусть останется исходный русский текст в этой фразе");
    for phrase in [
        "privet we are ready spasibo",
        "horosho we will proverit zavtra",
        "the the the the the",
        "we can start",
        "we can aяяя bяяя",
        "build release test deploy",
    ] {
        let out = merge_cascade(&base, &words(phrase), &[]);
        assert_eq!(out.words, base, "{phrase}");
        assert!(out.english_ranges.is_empty());
    }
}

#[test]
fn phonetics_require_explicit_terms_and_preserve_canonical_spelling() {
    let base = words("проду интим кубернетес декхаус");
    let donor = words("Produ Intim kubernetes DECKHOUSE");
    let unchanged = merge_cascade(&base, &donor, &[]);
    assert!(unchanged.replacements.is_empty());
    assert_eq!(unchanged.words, base);
    let out = merge_cascade(&base, &donor, &["Kubernetes".into(), "Deckhouse".into()]);
    assert_eq!(text(&out.words), "проду интим Kubernetes Deckhouse");
    assert_eq!(out.replacements.len(), 2);
    assert!(out.replacements.iter().all(|r| r.similarity >= 0.6));
    assert_eq!(out.replacements[0].from, "кубернетес");
    assert_eq!(out.replacements[1].to, "Deckhouse");
    assert_eq!(out.words[2].t0_ms, base[2].t0_ms);
    assert_eq!(out.words[2].speaker, base[2].speaker);
}

#[test]
fn rejects_ambiguity_digit_changes_and_distant_candidates() {
    for (ru, en) in [
        ("клауд", "Cloud"),
        ("клод", "Claude"),
        ("версия3", "Versiya4"),
        ("релиз152", "Reliz153"),
        ("к8с 1.30", "k8s 1.31"),
        ("релиз", "Kubernetes"),
    ] {
        let out = merge_cascade(&words(ru), &words(en), &[en.into()]);
        assert!(out.replacements.is_empty(), "{en}");
        assert_eq!(text(&out.words), ru);
    }
    let base = words("декхаус должен остаться");
    let mut donor = words("Deckhouse");
    shift(&mut donor, 351);
    assert_eq!(
        merge_cascade(&base, &donor, &["Deckhouse".into()]).words,
        base
    );
}

#[test]
fn anchor_corrects_local_offset_without_mutating_hypotheses() {
    let base = words("обсудим декхаус завтра");
    let mut donor = words("обсудим Deckhouse завтра");
    shift(&mut donor, 900);
    let out = merge_cascade(&base, &donor, &["Deckhouse".into()]);
    assert_eq!(text(&out.words), "обсудим Deckhouse завтра");
    assert_eq!(donor[1].t0_ms, 1200);
    shift(&mut donor, 1101);
    assert_eq!(
        merge_cascade(&base, &donor, &["Deckhouse".into()]).words,
        base
    );
}

#[test]
fn two_word_matches_stop_at_pauses_and_speaker_changes() {
    let base = words("дек хаус");
    let donor = words("Deck House");
    let terms = ["Deck House".into()];
    assert_eq!(
        text(&merge_cascade(&base, &donor, &terms).words),
        "Deck House"
    );
    for is_pause in [true, false] {
        for change_base in [true, false] {
            let mut b = base.clone();
            let mut d = donor.clone();
            let side = if change_base { &mut b } else { &mut d };
            if is_pause {
                shift(&mut side[1..], 751);
            } else {
                side[1].speaker = Some("s2".into());
            }
            assert!(merge_cascade(&b, &d, &terms).replacements.is_empty());
        }
    }
    let mut single = words("Deckhouse");
    single[0].t1_ms = base[1].t1_ms;
    assert_eq!(
        text(&merge_cascade(&base, &single, &["Deckhouse".into()]).words),
        "Deckhouse"
    );
}

#[test]
fn donor_cannot_bridge_silence_or_speakers() {
    let mut base = words("мы можем начать сейчас потом решим");
    let mut donor = words("We can start now потом решим");
    shift(&mut base[4..], 3000);
    shift(&mut donor[4..], 3000);
    donor[3].t1_ms = 4000;
    let out = merge_cascade(&base, &donor, &[]);
    assert_eq!(out.words[3].t1_ms, base[3].t1_ms);
    assert_eq!(out.english_ranges[0].t1_ms, base[3].t1_ms);
    assert_eq!(donor[3].t1_ms, 4000);
    for w in &mut base[2..] {
        w.speaker = Some("s2".into());
    }
    assert_eq!(merge_cascade(&base, &donor, &[]).words, base);
    let mut base = words("раз два три четыре");
    shift(&mut base[2..], 1000);
    let mut donor = words("we are ready now");
    shift(&mut donor[2..], 1000);
    assert_eq!(merge_cascade(&base, &donor, &[]).words, base);
}

#[test]
fn raw_round_trip_is_atomic_and_invalid_files_are_not_absence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("asr-raw.json");
    assert_eq!(read_asr_raw(root.path())?, None);
    let mut doc = AsrRawDocument {
        version: 1,
        engine: "auto".into(),
        wav_start_ms: Some(1_800_000_000_000),
        tracks: vec![RawTrackHypotheses {
            channel: "system".into(),
            base_engine: "gigaam-v3".into(),
            donor_engine: Some("parakeet-v3".into()),
            donor_status: DonorStatus::Ok,
            base_words: words("привет"),
            donor_words: words("privet"),
            english_ranges: vec![],
            replacements: vec![],
        }],
    };
    write_asr_raw(root.path(), &doc)?;
    assert_eq!(read_asr_raw(root.path())?, Some(doc.clone()));
    #[cfg(unix)]
    let old = std::fs::File::open(&path)?;
    doc.tracks[0].donor_status = DonorStatus::Failed;
    write_asr_raw(root.path(), &doc)?;
    #[cfg(unix)]
    assert_eq!(
        serde_json::from_reader::<_, AsrRawDocument>(old)?.tracks[0].donor_status,
        DonorStatus::Ok
    );
    assert_eq!(read_asr_raw(root.path())?, Some(doc.clone()));
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    doc.version += 1;
    assert!(write_asr_raw(root.path(), &doc).is_err());
    assert_eq!(read_asr_raw(root.path())?.unwrap().version, 1);
    std::fs::write(&path, serde_json::to_vec(&doc)?)?;
    assert!(read_asr_raw(root.path()).is_err());
    std::fs::write(&path, "{")?;
    assert!(read_asr_raw(root.path()).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn reader_rejects_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::os::unix::fs::symlink(
        root.path().join("missing"),
        root.path().join("asr-raw.json"),
    )?;
    assert!(read_asr_raw(root.path()).is_err());
    Ok(())
}

struct Dual;

fn timed(phrase: &str) -> Vec<Word> {
    words(phrase)
        .into_iter()
        .map(|w| Word {
            w: w.w,
            t0_ms: w.t0_ms,
            t1_ms: w.t1_ms,
            conf: w.conf,
        })
        .collect()
}

impl Asr for Dual {
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn live_embedding_config(&self) -> Option<AsrConfig> {
        let mut config = AsrConfig::new("auto").unwrap();
        config.vocabulary = Vocabulary::parse("Deckhouse\nKubernetes = кубер\nDeck House");
        Some(config)
    }
    fn transcribe(&mut self, _: AudioInput, _: Channel, _: u64) -> Result<Vec<Segment>> {
        Ok(vec![Segment {
            start_ms: 0,
            end_ms: 1500,
            text: "декхаус мы можем начать сейчас".into(),
            lang: Some("ru".into()),
            words: timed("декхаус мы можем начать сейчас"),
            donor_words: timed("Deckhouse we can start now"),
            cascade: Some(DonorStatus::Ok),
        }])
    }
    fn diarize(&mut self, _: &std::path::Path, _: Option<u32>, _: bool) -> Result<Diarization> {
        Ok(Diarization {
            turns: vec![
                SpeakerTurn {
                    start_ms: 0,
                    end_ms: 300,
                    speaker: "s1".into(),
                },
                SpeakerTurn {
                    start_ms: 300,
                    end_ms: 1500,
                    speaker: "s2".into(),
                },
            ],
            ..Default::default()
        })
    }
}

#[test]
fn final_pass_uses_asr_whitelist_instead_of_all_glossary_entries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let meeting = Library::open(root.path())?
        .create_meeting(notetaker_core::MeetingMeta::new("Test", chrono::Utc::now()))?;
    let segment = Segment {
        start_ms: 0,
        end_ms: 1200,
        text: "декхаус кубернетес дек хаус".into(),
        words: timed("декхаус кубернетес дек хаус"),
        donor_words: timed("deckhouse kubernetes Deck House"),
        cascade: Some(DonorStatus::Ok),
        ..Default::default()
    };
    Dual.finish_final_pass(&meeting, vec![(Channel::Mic, vec![segment])], &[])?;
    let doc = read_asr_raw(meeting.path())?.unwrap();
    let terms: Vec<_> = doc.tracks[0]
        .replacements
        .iter()
        .map(|r| r.to.as_str())
        .collect();
    assert_eq!(terms, ["Deckhouse", "Kubernetes"]);
    Ok(())
}

#[test]
fn final_import_saves_original_words_and_only_renders_corrections_in_transcript_v1() -> Result<()> {
    let root = tempfile::tempdir()?;
    let input = root.path().join("input.wav");
    let mut wav = hound::WavWriter::create(
        &input,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for _ in 0..24000 {
        wav.write_sample(0i16)?;
    }
    wav.finalize()?;
    let meeting = RecordingSession::import_with_asr(
        Library::open(root.path().join("library"))?,
        &input,
        Mode::Local,
        Dual,
        RecordingConfig::default(),
    )?
    .wait()?;
    let raw = read_asr_raw(meeting.path())?.unwrap();
    assert_eq!(raw.engine, "auto");
    assert_eq!(
        raw.wav_start_ms,
        Some(meeting.read_meta()?.started_at.timestamp_millis() as u64)
    );
    let track = &raw.tracks[0];
    assert_eq!(track.channel, "system");
    assert_eq!(track.base_words[0].t0_ms, 0);
    assert_ne!(track.base_words[0].speaker, track.base_words[1].speaker);
    assert_eq!(track.base_words[0].w, "декхаус");
    assert_eq!(track.donor_words[0].w, "Deckhouse");
    assert_eq!(track.replacements.len(), 1);
    assert_eq!(track.english_ranges.len(), 1);
    let transcript = meeting.read_transcript()?;
    assert_eq!(transcript.version, 1);
    assert_eq!(transcript.segments[0].text, "Deckhouse we can start now");
    let json = std::fs::read_to_string(meeting.path().join("transcript.json"))?;
    assert!(!json.contains("donor_words"));
    assert!(!json.contains("cascade"));

    // The same speaker boundaries and English spans must survive a vocabulary
    // change, even when the original term is removed and later reintroduced.
    let raw_path = meeting.path().join("asr-raw.json");
    let before = std::fs::read(&raw_path)?;
    notetaker_core::replay_meeting(&meeting, &Vocabulary::default(), false)?;
    assert_eq!(
        meeting.read_transcript()?.segments[0].text,
        "декхаус we can start now"
    );
    let vocab = Vocabulary::parse("Deckhouse = альтернативное имя");
    notetaker_core::replay_meeting(&meeting, &vocab, false)?;
    assert_eq!(meeting.read_transcript()?, transcript);
    assert_eq!(std::fs::read(raw_path)?, before);
    Ok(())
}

#[test]
fn finalized_tracks_keep_raw_failures_and_manual_edits_separate() -> Result<()> {
    use notetaker_core::{MeetingMeta, Source, SpeakerId};
    let root = tempfile::tempdir()?;
    let meeting =
        Library::open(root.path())?.create_meeting(MeetingMeta::new("Test", chrono::Utc::now()))?;
    Dual.finish_final_pass(&meeting, vec![], &[])?;
    assert!(read_asr_raw(meeting.path())?.is_none());
    let mut original = meeting.read_transcript()?;
    original.segments.push(notetaker_core::Segment {
        id: uuid::Uuid::now_v7(),
        channel: notetaker_core::Channel::System,
        start_ms: 0,
        end_ms: 500,
        text: "декхаус".into(),
        edited: true,
        source: Source::Final,
        speaker: SpeakerId("guest".into()),
        lang: Some("ru".into()),
    });
    meeting.write_transcript(&original)?;
    let base = Segment {
        start_ms: 0,
        end_ms: 500,
        text: "декхаус".into(),
        lang: Some("ru".into()),
        words: timed("декхаус"),
        cascade: Some(DonorStatus::Failed),
        ..Default::default()
    };
    let dual = Segment {
        donor_words: timed("Deckhouse"),
        cascade: Some(DonorStatus::Ok),
        ..base.clone()
    };
    Dual.finish_final_pass(
        &meeting,
        vec![(Channel::Mic, vec![base]), (Channel::System, vec![dual])],
        &[],
    )?;
    let doc = read_asr_raw(meeting.path())?.unwrap();
    assert_eq!(doc.tracks.len(), 2);
    assert_eq!(doc.tracks[0].donor_status, DonorStatus::Failed);
    assert!(doc.tracks[0].donor_words.is_empty());
    assert_eq!(doc.tracks[1].replacements.len(), 1);
    assert_eq!(meeting.read_transcript()?, original);
    Ok(())
}

#[test]
fn time_tolerance_is_inclusive_and_versions_protect_the_product_name() {
    let base = words("декхаус");
    let mut donor = words("Deckhouse");
    shift(&mut donor, 350);
    let terms = ["Deckhouse".into()];
    assert_eq!(merge_cascade(&base, &donor, &terms).replacements.len(), 1);
    shift(&mut donor, 1);
    assert_eq!(merge_cascade(&base, &donor, &terms).words, base);
    let base = words("декхаус 1.30");
    let donor = words("Deckhouse 1.31");
    assert_eq!(merge_cascade(&base, &donor, &terms).words, base);
}

#[test]
fn a_different_speaker_inside_donor_cannot_be_silently_removed_to_join_a_span() {
    let base = words("мы можем уже начать сейчас");
    let mut donor = words("we can yes start now");
    donor[2].speaker = Some("s2".into());
    assert_eq!(merge_cascade(&base, &donor, &[]).words, base);
}

#[test]
fn partial_recovery_without_words_invalidates_only_replaced_tracks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let meeting = Library::open(root.path())?
        .create_meeting(notetaker_core::MeetingMeta::new("Test", chrono::Utc::now()))?;
    let old = Segment {
        words: timed("старое"),
        ..Default::default()
    };
    Dual.finish_final_pass(
        &meeting,
        vec![
            (Channel::Mic, vec![old.clone()]),
            (Channel::System, vec![old]),
        ],
        &[],
    )?;
    let previous = read_asr_raw(meeting.path())?.unwrap();
    Dual.finish_final_pass(
        &meeting,
        vec![(
            Channel::Mic,
            vec![Segment {
                text: "новое".into(),
                ..Default::default()
            }],
        )],
        &[],
    )?;
    assert_eq!(
        read_asr_raw(meeting.path())?.unwrap().tracks,
        previous.tracks[1..]
    );
    Dual.finish_final_pass(&meeting, vec![(Channel::System, vec![])], &[])?;
    assert!(read_asr_raw(meeting.path())?.is_none());
    Ok(())
}
