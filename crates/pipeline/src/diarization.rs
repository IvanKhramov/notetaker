use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    time::Duration,
};

use anyhow::{Context, Result};
use notetaker_asr_proto::{AsrClient, Diarization, TimeRange};
use notetaker_core::{Channel, Library, Meeting, Transcript};

use crate::{Asr, PipelineEvent};

#[derive(Clone, Debug)]
pub struct DiarizationConfig {
    pub enabled: bool,
    pub speakers: Option<u32>,
    pub voice_library: bool,
    pub automatic_voice_names: bool,
}
impl Default for DiarizationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            speakers: None,
            voice_library: false,
            automatic_voice_names: true,
        }
    }
}

fn assign(transcript: &mut Transcript, result: &Diarization) {
    for segment in &mut transcript.segments {
        if segment.channel != Channel::System {
            continue;
        }
        let mut overlap = BTreeMap::<&str, u64>::new();
        for turn in &result.turns {
            let ms = segment
                .end_ms
                .min(turn.end_ms)
                .saturating_sub(segment.start_ms.max(turn.start_ms));
            *overlap.entry(&turn.speaker).or_default() += ms;
        }
        if let Some((speaker, _)) = overlap
            .into_iter()
            .filter(|(_, ms)| *ms > 0)
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        {
            segment.speaker.0 = speaker.into();
        }
    }
}

/// Repeat speaker assignment from retained system audio, without running ASR.
/// Returns the exact transcript backup created before replacing speaker identities.
pub fn rediarize(
    meeting: &Meeting,
    client: &mut AsrClient,
    speakers: Option<u32>,
) -> Result<PathBuf> {
    let work = crate::work::AudioWork::create(meeting)?;
    let wav = work.path().join("system.wav");
    let count = crate::decode::decode(&meeting.system_audio_path(), &wav, |_| Ok(()))?;
    client.set_timeout(
        Duration::from_secs(300)
            .saturating_add(Duration::from_millis(count / 16).saturating_mul(4)),
    );
    let result = client.diarize(&wav, "system", speakers, false)?;
    apply_rediarization(meeting, &result)
}

fn apply_rediarization(meeting: &Meeting, result: &Diarization) -> Result<PathBuf> {
    // Load after the expensive pass so text edits made during analysis survive.
    // A later concurrent write is rejected by save_transcript's revision check.
    let loaded = meeting.load_transcript()?;
    let backup = meeting.path().join(format!(
        "transcript.before-diarization-{}.json",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ")
    ));
    {
        // Close both handles before save_transcript replaces transcript.json:
        // Windows refuses to rename over a file that is still open.
        let mut source = std::fs::File::open(meeting.path().join("transcript.json"))?;
        let mut destination = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)?;
        std::io::copy(&mut source, &mut destination)?;
        destination.sync_all()?;
    }
    let mut transcript = loaded.value;
    let mut result = result.clone();
    renumber_system(&transcript, &mut result);
    reset_system_speakers(&mut transcript);
    assign(&mut transcript, &result);
    // Old sN embeddings refer to the previous clustering. Never reuse them for
    // enrollment after IDs have changed. No new biometric data is collected.
    let library = Library::open(meeting.path().parent().context("meeting has no library")?)?;
    meeting.save_transcript(&transcript, loaded.revision)?;
    library.write_meeting_voices(meeting, BTreeMap::new())?;
    library.reindex_incremental()?;
    Ok(backup)
}

fn renumber_system(transcript: &Transcript, result: &mut Diarization) {
    let mic_ids = microphone_ids(transcript);
    let mut names = BTreeMap::new();
    let mut next = 1;
    for turn in &mut result.turns {
        turn.speaker = names
            .entry(turn.speaker.clone())
            .or_insert_with(|| {
                while mic_ids.contains(&format!("s{next}")) {
                    next += 1;
                }
                let id = format!("s{next}");
                next += 1;
                id
            })
            .clone();
    }
    result.embeddings = std::mem::take(&mut result.embeddings)
        .into_iter()
        .filter_map(|(id, embedding)| Some((names.get(&id)?.clone(), embedding)))
        .collect();
}

fn microphone_ids(transcript: &Transcript) -> BTreeSet<String> {
    transcript
        .segments
        .iter()
        .filter(|s| s.channel == Channel::Mic)
        .map(|s| s.speaker.0.clone())
        .collect()
}

fn microphone_ranges(transcript: &Transcript) -> Vec<TimeRange> {
    let mut ranges: Vec<_> = transcript
        .segments
        .iter()
        .filter(|s| s.channel == Channel::Mic)
        .map(|s| TimeRange {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
        })
        .collect();
    ranges.sort_by_key(|r| std::cmp::Reverse(r.end_ms.saturating_sub(r.start_ms)));
    ranges
}

fn reset_system_speakers(transcript: &mut Transcript) {
    let mic_ids = microphone_ids(transcript);
    // A user may have merged/reassigned the mic to an sN ID. Preserve its
    // identity and metadata, and reserve it when numbering remote voices.
    let mut unknown = "them".to_string();
    while mic_ids.contains(&unknown) {
        unknown.push('_');
    }
    for segment in &mut transcript.segments {
        if segment.channel == Channel::System {
            segment.speaker.0.clone_from(&unknown);
        }
    }
    transcript
        .voice_recognitions
        .retain(|id, _| mic_ids.contains(id));
    transcript
        .speaker_names
        .retain(|id, _| mic_ids.contains(id));
    transcript
        .speaker_suggestions
        .retain(|id, _| mic_ids.contains(id));
    transcript
        .speaker_voice_ids
        .retain(|id, _| mic_ids.contains(id));
    transcript.voice_rejected.retain(|id| mic_ids.contains(id));
    transcript
        .ktalk_sources
        .retain(|id, _| mic_ids.contains(id));
    if transcript
        .self_speaker
        .as_ref()
        .is_none_or(|id| !mic_ids.contains(id))
    {
        transcript.self_speaker = None;
    }
}

/// ASR is already durable. A missing model, crash, timeout or local voice I/O
/// must never turn a successfully transcribed recording into a failed one.
pub(crate) fn final_pass(
    meeting: &Meeting,
    asr: &mut impl Asr,
    system: &Path,
    mic: Option<&Path>,
    config: &DiarizationConfig,
    events: &Sender<PipelineEvent>,
    live: Option<(&crate::live_speakers::Clusters, &Transcript)>,
) -> Option<Diarization> {
    let warning = |error: anyhow::Error| {
        let _ = events.send(PipelineEvent::Warning(format!(
            "Разделение собеседников: {error:#}"
        )));
    };
    if let Err(error) = meeting.update_transcript(crate::live_speakers::clear_identities) {
        warning(error.into());
        return None;
    }
    if !config.enabled {
        return None;
    }
    let mut result = match asr.diarize(
        system,
        config.speakers,
        config.voice_library || live.is_some_and(|(clusters, t)| clusters.has_named(t)),
    ) {
        Ok(result) => result,
        Err(error) => {
            warning(error);
            return None;
        }
    };
    // Recovered clusters have no connection to the old cluster numbers.
    // Reserve IDs belonging to a retained or manually reassigned microphone.
    if live.is_none() {
        match meeting.read_transcript() {
            Ok(transcript) => renumber_system(&transcript, &mut result),
            Err(error) => {
                warning(error.into());
                return None;
            }
        }
    }
    let mut suggestions = BTreeMap::<String, String>::new();
    let mut recognition_bank = None;
    let mut voice_ids = BTreeMap::<String, String>::new();
    if config.voice_library {
        let local = (|| -> Result<()> {
            let library =
                Library::open(meeting.path().parent().context("meeting has no library")?)?;
            let voices = library.prepare_voices()?;
            if let Some(mic) = mic {
                let transcript = meeting.read_transcript()?;
                let ranges = microphone_ranges(&transcript);
                match asr.embed(mic, ranges) {
                    Ok(embedding) => {
                        if let Some((voice, _)) = voices.suggest(&embedding)
                            && !transcript.speaker_names.contains_key("me")
                        {
                            if let Some(voice_id) = &voice.id {
                                voice_ids.insert("me".into(), voice_id.clone());
                            }
                            suggestions.insert("me".into(), voice.name.clone());
                        }
                        result.embeddings.insert("me".into(), embedding);
                    }
                    Err(error) => warning(error),
                }
            }
            recognition_bank = Some(voices);
            Ok(())
        })();
        if let Err(error) = local {
            warning(error);
        }
    }
    if let Err(error) = meeting.update_transcript(|transcript| {
        if live.is_none() {
            reset_system_speakers(transcript);
        }
        assign(transcript, &result);
        if let Some((clusters, before)) = live {
            for id in clusters.rejected_matches(before, &result.embeddings) {
                transcript.voice_rejected.insert(id.clone());
                transcript.voice_recognitions.remove(&id);
            }
        }
        for (id, name) in &suggestions {
            if !transcript.speaker_names.contains_key(id) {
                transcript
                    .speaker_suggestions
                    .insert(id.clone(), name.clone());
            }
        }
        for (id, voice) in &voice_ids {
            if !transcript.speaker_names.contains_key(id) {
                transcript
                    .speaker_voice_ids
                    .insert(id.clone(), voice.clone());
            }
        }
        if let Some(bank) = &recognition_bank {
            bank.recognize(transcript, &result.embeddings, config.automatic_voice_names);
        }
    }) {
        warning(error.into());
        return None;
    }
    let save_voices = (|| -> Result<()> {
        let library = Library::open(meeting.path().parent().context("meeting has no library")?)?;
        if recognition_bank.is_some() {
            library.write_meeting_voices(meeting, result.embeddings.clone())?;
        } else if live.is_none()
            && library
                .private_state_dir()
                .join("speaker-embeddings")
                .is_dir()
        {
            library.write_meeting_voices(meeting, BTreeMap::new())?;
        }
        Ok(())
    })();
    if let Err(error) = save_voices {
        warning(error);
    }
    if let Some((clusters, before)) = live {
        let transfer = (|| -> Result<()> {
            let library = Library::open(meeting.path().parent().context("Нет библиотеки")?)?;
            for edit in clusters.transfer(before, &result.embeddings) {
                let expected = meeting.read_transcript()?;
                // A final cluster may own no segment; it must not block the others.
                let notetaker_core::SpeakerEdit::Rename { speaker, .. } = &edit else {
                    continue;
                };
                if !expected.segments.iter().any(|s| &s.speaker.0 == speaker) {
                    continue;
                }
                match library.edit_speakers_owned(
                    meeting,
                    &expected,
                    edit,
                    config.voice_library,
                    false,
                    None,
                ) {
                    Ok(outcome) if !outcome.voice_status.is_empty() => {
                        let _ = events.send(PipelineEvent::Warning(outcome.voice_status));
                    }
                    Ok(_) => {}
                    Err(error) => warning(error.into()),
                }
            }
            Ok(())
        })();
        if let Err(error) = transfer {
            warning(error);
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_asr_proto::SpeakerTurn;
    use notetaker_core::{Segment, Source, SpeakerId};
    #[test]
    fn embedding_prefers_long_mic_ranges_and_renumbering_reserves_the_mic() {
        let mut transcript = Transcript::default();
        for (channel, start_ms, end_ms) in [
            (Channel::Mic, 0, 200),
            (Channel::System, 200, 6000),
            (Channel::Mic, 6000, 7600),
        ] {
            transcript.segments.push(Segment {
                id: uuid::Uuid::now_v7(),
                speaker: SpeakerId("s1".into()),
                channel,
                start_ms,
                end_ms,
                text: "Evidence".into(),
                source: Source::Final,
                edited: false,
                lang: None,
            });
        }
        let ranges = microphone_ranges(&transcript);
        assert_eq!(
            ranges.iter().map(|r| r.start_ms).collect::<Vec<_>>(),
            [6000, 0]
        );
        let mut regenerated = Diarization {
            turns: vec![SpeakerTurn {
                start_ms: 0,
                end_ms: 1000,
                speaker: "s1".into(),
            }],
            embeddings: BTreeMap::from([("s1".into(), vec![1., 0.])]),
        };
        renumber_system(&transcript, &mut regenerated);
        assert_eq!(regenerated.turns[0].speaker, "s2");
        assert_eq!(regenerated.embeddings["s2"], [1., 0.]);
    }

    #[test]
    fn repeat_assignment_keeps_exact_backups_edits_mic_and_other_meeting_files() {
        for mic_id in ["me", "s1", "them"] {
            let dir = tempfile::tempdir().unwrap();
            let library = Library::open(dir.path()).unwrap();
            let meeting = library
                .create_meeting(notetaker_core::MeetingMeta::new(
                    "Repeat",
                    chrono::Utc::now(),
                ))
                .unwrap();
            let mut original = Transcript::default();
            for (id, channel) in [("old", Channel::System), (mic_id, Channel::Mic)] {
                original.segments.push(Segment {
                    id: uuid::Uuid::now_v7(),
                    speaker: SpeakerId(id.into()),
                    channel,
                    start_ms: 100,
                    end_ms: 2000,
                    text: "Исправленный текст".into(),
                    source: Source::Final,
                    edited: true,
                    lang: Some("ru".into()),
                });
                original.speaker_names.insert(id.into(), id.into());
                original
                    .speaker_voice_ids
                    .insert(id.into(), format!("voice-{id}"));
                original
                    .speaker_suggestions
                    .insert(id.into(), format!("name-{id}"));
            }
            original.self_speaker = Some(mic_id.into());
            original.bookmarks.push(notetaker_core::Bookmark {
                id: uuid::Uuid::now_v7(),
                at_ms: 500,
                label: Some("Решение".into()),
            });
            meeting.write_transcript(&original).unwrap();
            meeting.write_notes("Личные заметки").unwrap();
            meeting.write_enhanced("Конспект").unwrap();
            let other_files = ["notes.md", "enhanced.md", "meta.yaml"]
                .map(|file| std::fs::read(meeting.path().join(file)).unwrap());
            let original_bytes = std::fs::read(meeting.path().join("transcript.json")).unwrap();
            let result = Diarization {
                turns: vec![SpeakerTurn {
                    start_ms: 0,
                    end_ms: 3000,
                    speaker: "s1".into(),
                }],
                ..Default::default()
            };
            let backup = apply_rediarization(&meeting, &result).unwrap();
            assert_eq!(std::fs::read(&backup).unwrap(), original_bytes);
            let mut expected = original;
            expected.segments[0].speaker.0 = if mic_id == "s1" { "s2" } else { "s1" }.into();
            expected.speaker_names.remove("old");
            expected.speaker_voice_ids.remove("old");
            expected.speaker_suggestions.remove("old");
            assert_eq!(meeting.read_transcript().unwrap(), expected);
            for (file, bytes) in ["notes.md", "enhanced.md", "meta.yaml"]
                .iter()
                .zip(other_files)
            {
                assert_eq!(std::fs::read(meeting.path().join(file)).unwrap(), bytes);
            }
            let next = apply_rediarization(&meeting, &result).unwrap();
            assert_ne!(backup, next);
            assert_eq!(std::fs::read(&backup).unwrap(), original_bytes);
        }
    }

    #[test]
    fn overlap_sums_turns_and_preserves_uncovered_and_mic() {
        let mut transcript = Transcript::default();
        for (channel, start, end) in [
            (Channel::System, 0, 1000),
            (Channel::Mic, 0, 1000),
            (Channel::System, 2000, 3000),
        ] {
            transcript.segments.push(Segment {
                id: uuid::Uuid::now_v7(),
                speaker: SpeakerId(
                    if channel == Channel::Mic {
                        "me"
                    } else {
                        "them"
                    }
                    .into(),
                ),
                channel,
                start_ms: start,
                end_ms: end,
                text: "text".into(),
                source: Source::Final,
                edited: false,
                lang: Some("ru".into()),
            });
        }
        assign(
            &mut transcript,
            &Diarization {
                turns: vec![
                    SpeakerTurn {
                        start_ms: 0,
                        end_ms: 300,
                        speaker: "s1".into(),
                    },
                    SpeakerTurn {
                        start_ms: 300,
                        end_ms: 700,
                        speaker: "s2".into(),
                    },
                    SpeakerTurn {
                        start_ms: 700,
                        end_ms: 1000,
                        speaker: "s1".into(),
                    },
                ],
                ..Default::default()
            },
        );
        assert!(
            transcript
                .segments
                .iter()
                .all(|s| s.lang.as_deref() == Some("ru"))
        );
        assert_eq!(
            transcript
                .segments
                .iter()
                .map(|s| s.speaker.0.as_str())
                .collect::<Vec<_>>(),
            ["s1", "me", "them"]
        );
        let original = transcript.segments.clone();
        transcript.speaker_names = BTreeMap::from([
            ("s1".into(), "Remote".into()),
            ("me".into(), "Owner".into()),
        ]);
        transcript
            .speaker_suggestions
            .insert("s2".into(), "Old".into());
        transcript
            .speaker_voice_ids
            .insert("s1".into(), "old-voice".into());
        transcript.self_speaker = Some("s1".into());
        reset_system_speakers(&mut transcript);
        assert_eq!(
            transcript.speaker_names,
            BTreeMap::from([("me".into(), "Owner".into())])
        );
        assert!(transcript.speaker_suggestions.is_empty());
        assert!(transcript.speaker_voice_ids.is_empty());
        assert!(transcript.self_speaker.is_none());
        for (old, new) in original.iter().zip(&transcript.segments) {
            let mut expected = old.clone();
            if expected.channel == Channel::System {
                expected.speaker.0 = "them".into();
            }
            assert_eq!(&expected, new);
        }
    }
    struct Fake {
        fail: bool,
    }
    impl Asr for Fake {
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn transcribe(
            &mut self,
            _: notetaker_asr_proto::AudioInput,
            _: notetaker_capture::Channel,
            _: u64,
        ) -> Result<Vec<notetaker_asr_proto::Segment>> {
            Ok(Vec::new())
        }
        fn diarize(&mut self, _: &Path, _: Option<u32>, embeddings: bool) -> Result<Diarization> {
            if self.fail {
                anyhow::bail!("missing model or crashed worker");
            }
            Ok(Diarization {
                turns: vec![SpeakerTurn {
                    start_ms: 0,
                    end_ms: 2000,
                    speaker: "s1".into(),
                }],
                embeddings: if embeddings {
                    BTreeMap::from([("s1".into(), vec![1.0, 0.0])])
                } else {
                    BTreeMap::new()
                },
            })
        }
    }
    #[test]
    fn final_diarization_always_removes_session_identities() {
        use crate::live_speakers::tests::{assert_no_live_identities, named_live_transcript};
        struct Refusing(&'static str);
        impl Asr for Refusing {
            fn start(&mut self) -> Result<()> {
                Ok(())
            }
            fn transcribe(
                &mut self,
                _: notetaker_asr_proto::AudioInput,
                _: notetaker_capture::Channel,
                _: u64,
            ) -> Result<Vec<notetaker_asr_proto::Segment>> {
                unreachable!()
            }
            fn diarize(&mut self, _: &Path, _: Option<u32>, _: bool) -> Result<Diarization> {
                anyhow::bail!(self.0);
            }
        }
        for outcome in ["success", "failure", "timeout", "cancelled", "disabled"] {
            let root = tempfile::tempdir().unwrap();
            let library = Library::open(root.path()).unwrap();
            let meeting = library
                .create_meeting(notetaker_core::MeetingMeta::new(
                    "Синтетическая встреча",
                    chrono::Utc::now(),
                ))
                .unwrap();
            let mut transcript = named_live_transcript();
            // Final ASR replaced one utterance; an edited live utterance survived.
            transcript.segments[0].speaker.0 = "them".into();
            transcript.segments[1].edited = true;
            meeting.write_transcript(&transcript).unwrap();
            let (events, _) = std::sync::mpsc::channel();
            let config = DiarizationConfig {
                enabled: outcome != "disabled",
                ..Default::default()
            };
            if outcome == "success" {
                final_pass(
                    &meeting,
                    &mut Fake { fail: false },
                    Path::new("unused"),
                    None,
                    &config,
                    &events,
                    None,
                );
            } else {
                final_pass(
                    &meeting,
                    &mut Refusing(outcome),
                    Path::new("unused"),
                    None,
                    &config,
                    &events,
                    None,
                );
            }
            let after = meeting.read_transcript().unwrap();
            assert_no_live_identities(&after);
            assert_eq!(after.segments.len(), transcript.segments.len());
            assert_eq!(after.segments[1].text, transcript.segments[1].text);
            assert!(after.segments[1].edited);
        }
    }

    #[test]
    fn final_pass_preserves_asr_on_failure_and_keeps_biometrics_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new(
                "Fallback",
                chrono::Utc::now(),
            ))
            .unwrap();
        let mut transcript = Transcript::default();
        transcript.segments.push(Segment {
            id: uuid::Uuid::now_v7(),
            speaker: SpeakerId("them".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 1000,
            text: "Evidence".into(),
            source: Source::Final,
            edited: true,
            lang: None,
        });
        meeting.write_transcript(&transcript).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        final_pass(
            &meeting,
            &mut Fake { fail: true },
            Path::new("unused"),
            None,
            &DiarizationConfig::default(),
            &tx,
            None,
        );
        assert_eq!(meeting.read_transcript().unwrap(), transcript);
        assert!(matches!(rx.try_recv().unwrap(), PipelineEvent::Warning(_)));
        meeting
            .update_transcript(|transcript| {
                transcript.rename_speaker("s1", "Old name");
                transcript
                    .speaker_voice_ids
                    .insert("s1".into(), "old".into());
                transcript.voice_recognitions.insert(
                    "s2".into(),
                    notetaker_core::VoiceRecognition {
                        name: "Old voice".into(),
                        voice_id: "old".into(),
                        similarity_milli: 900,
                    },
                );
            })
            .unwrap();
        final_pass(
            &meeting,
            &mut Fake { fail: false },
            Path::new("unused"),
            None,
            &DiarizationConfig::default(),
            &tx,
            None,
        );
        assert_eq!(
            meeting.read_transcript().unwrap().segments[0].speaker.0,
            "s1"
        );
        let regenerated = meeting.read_transcript().unwrap();
        assert!(regenerated.speaker_names.is_empty());
        assert!(regenerated.speaker_voice_ids.is_empty());
        assert!(regenerated.voice_recognitions.is_empty());
        assert!(!dir.path().join(".notetaker").exists());
    }
    #[test]
    fn imported_self_is_recognized_from_local_voice_library() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new(
                "Import",
                chrono::Utc::now(),
            ))
            .unwrap();
        let mut transcript = Transcript::default();
        transcript.segments.push(Segment {
            id: uuid::Uuid::now_v7(),
            speaker: SpeakerId("them".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 1000,
            text: "Evidence".into(),
            source: Source::Final,
            edited: false,
            lang: None,
        });
        meeting.write_transcript(&transcript).unwrap();
        library
            .write_meeting_voices(&meeting, BTreeMap::from([("me".into(), vec![1.0, 0.0])]))
            .unwrap();
        let mut enrollment = Transcript::default();
        let mut own_turn = transcript.segments[0].clone();
        own_turn.speaker = SpeakerId("me".into());
        own_turn.channel = Channel::Mic;
        enrollment.segments.push(own_turn);
        enrollment.rename_speaker("me", "Иван");
        library
            .remember_speakers_owned(&meeting, &enrollment, true)
            .unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        final_pass(
            &meeting,
            &mut Fake { fail: false },
            Path::new("unused"),
            None,
            &DiarizationConfig {
                voice_library: true,
                ..Default::default()
            },
            &tx,
            None,
        );
        let loaded = meeting.read_transcript().unwrap();
        assert_eq!(loaded.segments[0].speaker.0, "s1");
        assert_eq!(loaded.speaker_name("s1"), "Иван");
        assert_eq!(
            loaded
                .speaker_identity("s1")
                .and_then(|identity| identity.voice_id),
            library.read_voices().unwrap().voices[0].id.as_deref()
        );
    }
}
