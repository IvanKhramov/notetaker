//! Recording diagnostics and local, revision-checked vocabulary replay.
use super::*;
use notetaker_core::folders::matches_folder;
use notetaker_runtime::{
    invariants::{InvariantSnapshot, evaluate_invariants},
    process::{Kind, max_worker_rss_bytes},
    recording::available_space,
};
use std::{fs, io::ErrorKind};

#[tauri::command]
pub(crate) async fn runtime_invariants(state: State<'_, Shared>) -> Reply<Value> {
    let shared = state.inner().clone();
    blocking(move || {
        let (library, status) = {
            let mut backend = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Сервис недоступен"))?;
            (backend.library.clone(), backend.poll_meeting())
        };
        runtime_report(&library, &status)
    })
    .await
}

fn runtime_report(library: &Library, status: &RecordingStateDto) -> Result<Value> {
    const MIB: u64 = 1024 * 1024;
    let mut snapshot = InvariantSnapshot {
        recording_active: status.phase == RecordingPhase::Recording,
        recording_elapsed_secs: status.elapsed_ms / 1000,
        mic_level: status.mic_level,
        system_level: status.system_level,
        free_disk_mb: available_space(library.root()).ok().map(|v| v / MIB),
        asr_rss_mb: max_worker_rss_bytes(Kind::Asr).map(|v| v / MIB),
        // The browser queue is owned by the extension, outside this process.
        ..Default::default()
    };
    if snapshot.recording_active
        && let Some(id) = status.meeting_id
    {
        let meeting = lookup(library, id)?;
        // The capture worker writes mono 16-bit PCM WAVs. Opus files already
        // have headers before the first frame, and WAV lengths finalize on close.
        let work = meeting.path().join("audio/.work");
        for name in ["mic.wav", "system.wav"] {
            let metadata = match fs::metadata(work.join(name)) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            snapshot.pcm_bytes_written += metadata.len().saturating_sub(44);
            // The newest capture write is the available liveness signal. Windows
            // can defer file timestamps until close, so do not infer age there.
            #[cfg(unix)]
            if let Ok(modified) = metadata.modified()
                && let Ok(age) = modified.elapsed()
            {
                let secs = age.as_secs();
                snapshot.last_heartbeat_age_secs = Some(
                    snapshot
                        .last_heartbeat_age_secs
                        .map_or(secs, |prev| prev.min(secs)),
                );
            }
        }
        if snapshot.recording_elapsed_secs > 30 {
            snapshot.has_speaker_names = meeting.read_meta()?.calendar_event.is_some_and(|event| {
                event
                    .attendees
                    .iter()
                    .any(|participant| !participant.label().trim().is_empty())
            }) || meeting
                .read_transcript()?
                .speaker_identities()
                .any(|(_, speaker)| !speaker.name.trim().is_empty());
        }
    }
    Ok(serde_json::to_value(evaluate_invariants(&snapshot))?)
}

#[tauri::command]
pub(crate) async fn summary_verification(state: State<'_, Shared>, id: Uuid) -> Reply<Value> {
    let lib = library(&state)?;
    blocking(move || read_verification(&lookup(&lib, id)?)).await
}

fn read_verification(meeting: &Meeting) -> Result<Value> {
    let path = meeting.path().join("summary-verification.json");
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        resolved.starts_with(meeting.path().canonicalize()?) && resolved.is_file(),
        "Недопустимый путь к результату проверки саммари"
    );
    Ok(serde_json::from_slice(&fs::read(resolved)?)?)
}

#[tauri::command]
pub(crate) async fn replay_meeting_vocabulary(state: State<'_, Shared>, id: Uuid) -> Reply<Value> {
    let (library, settings) = snapshot(&state)?;
    blocking(move || {
        let meeting = lookup(&library, id)?;
        let meta = meeting.read_meta()?;
        replay(&library, &settings, [(meeting, meta)])
    })
    .await
}

#[tauri::command]
pub(crate) async fn replay_library_vocabulary(
    state: State<'_, Shared>,
    folder: Option<String>,
) -> Reply<Value> {
    let (library, settings) = snapshot(&state)?;
    blocking(move || replay_library(&library, &settings, folder.as_deref())).await
}

fn replay_library(
    library: &Library,
    settings: &AppSettings,
    folder: Option<&str>,
) -> Result<Value> {
    let meetings = library
        .list_meetings_with_meta()?
        .into_iter()
        .filter(|(_, meta)| matches_folder(meta, folder));
    replay(library, settings, meetings)
}

#[derive(Default, serde::Serialize)]
struct ReplayReport {
    meetings_scanned: usize,
    meetings_updated: usize,
    segments_updated: usize,
    edited_segments_preserved: usize,
    reindexed: bool,
}

fn replay(
    library: &Library,
    settings: &AppSettings,
    meetings: impl IntoIterator<Item = (Meeting, MeetingMeta)>,
) -> Result<Value> {
    let mut report = ReplayReport::default();
    let mut vocabularies = HashMap::new();
    let result = meetings
        .into_iter()
        .try_for_each(|(meeting, meta)| -> Result<()> {
            meeting.validate_source_paths()?;
            let vocabulary = match vocabularies.entry(meta.folder) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let vocabulary = Vocabulary::load_for_folder(
                        &settings.vocabulary,
                        library.root(),
                        entry.key().as_deref(),
                        &settings.vocabulary_presets,
                    )?;
                    entry.insert(vocabulary)
                }
            };
            let (updated, preserved) = replay_meeting(&meeting, vocabulary)?;
            report.meetings_scanned += 1;
            report.meetings_updated += usize::from(updated > 0);
            report.segments_updated += updated;
            report.edited_segments_preserved += preserved;
            Ok(())
        });
    // A later failure must not leave earlier successful writes out of search.
    if report.meetings_updated > 0 {
        library.reindex_incremental()?;
        report.reindexed = true;
    }
    result?;
    Ok(serde_json::to_value(report)?)
}

fn replay_meeting(meeting: &Meeting, vocabulary: &Vocabulary) -> Result<(usize, usize)> {
    let mut counts = (0, 0);
    // Storage skips unchanged writes and retries revision conflicts. Count only
    // the final attempt, including any manual edits made during the retry.
    meeting.update_transcript(|transcript| {
        counts = (0, 0);
        for segment in &mut transcript.segments {
            if segment.edited {
                counts.1 += 1;
                continue;
            }
            let corrected = vocabulary.correct(&segment.text);
            if corrected != segment.text {
                segment.text = corrected;
                counts.0 += 1;
            }
        }
    })?;
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_core::{Channel, Segment, Source, SpeakerId, folders::FolderSettings};

    #[test]
    fn verification_is_optional_and_returns_the_original_json() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = lib.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        assert_eq!(read_verification(&meeting)?, Value::Null);
        let path = meeting.path().join("summary-verification.json");
        let verification = json!({"claims":[{"supported":true,"sources":[1,2]}]});
        fs::write(&path, serde_json::to_vec(&verification)?)?;
        assert_eq!(read_verification(&meeting)?, verification);
        fs::write(path, b"{")?;
        assert!(read_verification(&meeting).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn verification_cannot_read_another_meetings_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = lib.create_meeting(MeetingMeta::new("План", Utc::now()))?;
        let other = lib.create_meeting(MeetingMeta::new("Итоги", Utc::now()))?;
        std::os::unix::fs::symlink(
            other.path().join("transcript.json"),
            meeting.path().join("summary-verification.json"),
        )?;
        assert!(read_verification(&meeting).is_err());
        Ok(())
    }

    #[test]
    fn runtime_report_serializes_live_pcm_and_speaker_checks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meta = MeetingMeta::new("Запись", Utc::now());
        let status = RecordingStateDto {
            phase: RecordingPhase::Recording,
            meeting_id: Some(meta.id),
            elapsed_ms: 31_000,
            system_level: 0.5,
            ..Default::default()
        };
        let meeting = lib.create_meeting(meta)?;
        let work = meeting.path().join("audio/.work");
        fs::create_dir(&work)?;
        fs::write(work.join("mic.wav"), [0; 44])?;
        #[cfg(unix)]
        fs::File::open(work.join("mic.wav"))?
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(20))?;
        let report = runtime_report(&lib, &status)?;
        assert_eq!(report["healthy"], false);
        assert!(report["summary"].is_string());
        let issues = report["issues"].as_array().unwrap();
        assert_eq!(issues[0]["code"], "silent_recording_with_active_level");
        assert_eq!(issues[0]["severity"], "error");
        assert!(issues[0]["action_hint"].is_string());
        assert_eq!(issues[1]["code"], "missing_speaker_names");
        #[cfg(unix)]
        assert_eq!(issues[2]["code"], "stale_status_heartbeat");
        fs::write(work.join("system.wav"), [0; 46])?;
        meeting.update_transcript(|transcript| {
            transcript.rename_speaker("S1", "Анна");
        })?;
        let report = runtime_report(&lib, &status)?;
        assert!(
            report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .all(
                    |issue| issue["code"] != "silent_recording_with_active_level"
                        && issue["code"] != "missing_speaker_names"
                        && issue["code"] != "stale_status_heartbeat"
                )
        );
        Ok(())
    }

    fn create_meeting(lib: &Library, folder: &str) -> Result<Meeting> {
        let mut meta = MeetingMeta::new("План", Utc::now());
        meta.folder = Some(folder.into());
        let meeting = lib.create_meeting(meta)?;
        meeting.update_transcript(|transcript| {
            for edited in [false, true] {
                transcript.segments.push(Segment {
                    id: Uuid::new_v4(),
                    speaker: SpeakerId("S1".into()),
                    channel: Channel::Mic,
                    start_ms: 0,
                    end_ms: 100,
                    text: "кубер".into(),
                    source: Source::Final,
                    edited,
                    lang: None,
                });
            }
        })?;
        Ok(meeting)
    }

    #[test]
    fn replay_preserves_manual_edits_and_only_reindexes_changes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let meeting = create_meeting(&lib, "Команда")?;
        let meta = meeting.read_meta()?;
        let before = meeting.read_transcript()?;
        let settings = AppSettings {
            vocabulary: "Kubernetes = кубер".into(),
            ..Default::default()
        };
        lib.reindex_incremental()?;
        assert!(lib.search("Kubernetes", 10)?.is_empty());
        let run = || replay(&lib, &settings, [(meeting.clone(), meta.clone())]);
        assert_eq!(
            run()?,
            json!({
                "meetings_scanned":1, "meetings_updated":1, "segments_updated":1,
                "edited_segments_preserved":1, "reindexed":true
            })
        );
        let after = meeting.read_transcript()?;
        assert_eq!(after.segments[0].text, "Kubernetes");
        assert!(!after.segments[0].edited);
        assert_eq!(after.segments[1], before.segments[1]);
        assert_eq!(lib.search("Kubernetes", 10)?[0].meeting_id, meta.id);
        assert_eq!(
            run()?,
            json!({
                "meetings_scanned":1, "meetings_updated":0, "segments_updated":0,
                "edited_segments_preserved":1, "reindexed":false
            })
        );
        Ok(())
    }

    #[test]
    fn library_replay_respects_subtree_and_effective_folder_vocabulary() -> Result<()> {
        let root = tempfile::tempdir()?;
        let lib = Library::open(root.path())?;
        let team = create_meeting(&lib, "Team")?;
        let child = create_meeting(&lib, "Team/A")?;
        let other = create_meeting(&lib, "Teamwork")?;
        let mut folders = lib.load_folders()?;
        folders.value.insert(
            "Team/A".into(),
            FolderSettings {
                vocabulary: "Kubernetes = кубер".into(),
                ..Default::default()
            },
        );
        lib.save_folders(&folders.value, folders.revision)?;
        let settings = AppSettings {
            vocabulary: "K8s = кубер".into(),
            ..Default::default()
        };
        let report = replay_library(&lib, &settings, Some("Team"))?;
        assert_eq!(report["meetings_scanned"], 2);
        assert_eq!(report["meetings_updated"], 2);
        assert_eq!(report["edited_segments_preserved"], 2);
        assert_eq!(team.read_transcript()?.segments[0].text, "K8s");
        assert_eq!(child.read_transcript()?.segments[0].text, "Kubernetes");
        assert_eq!(other.read_transcript()?.segments[0].text, "кубер");
        let all = replay_library(&lib, &settings, None)?;
        assert_eq!(all["meetings_scanned"], 3);
        assert_eq!(all["meetings_updated"], 1);
        assert_eq!(other.read_transcript()?.segments[0].text, "K8s");
        Ok(())
    }
}
