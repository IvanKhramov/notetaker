use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use chrono::Utc;
use clap::Args as ClapArgs;
use notetaker_capture::{
    AudioSource, Channel, FileSource, LiveOptions, PlaybackPace, inventory, live_sources,
};
use notetaker_core::{Library, MeetingMeta, Mode, Vocabulary, app_config::AppSettings};
use notetaker_pipeline::{AsrConfig, PipelineEvent, RecordingConfig, RecordingSession};

#[derive(ClapArgs)]
pub struct Args {
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    title: String,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long, value_parser = ["auto", "gigaam-v3", "parakeet-v3"])]
    model: Option<String>,
    #[arg(long, value_parser = ["local", "hybrid"])]
    mode: Option<String>,
    #[arg(long)]
    no_summary: bool,
    #[arg(long, conflicts_with = "app", value_parser = clap::value_parser!(u32).range(1..))]
    pid: Option<u32>,
    /// Exact executable name, case insensitive (Windows).
    #[arg(long, conflicts_with = "pid")]
    app: Option<String>,
    /// Replay microphone and system WAVs at accelerated speed; stop at EOF.
    #[arg(long, num_args = 2, value_names = ["MIC.wav", "SYSTEM.wav"], conflicts_with_all = ["pid", "app"])]
    from_files: Vec<PathBuf>,
    /// Days from stop; zero deletes audio after the final pass.
    #[arg(long)]
    retention_days: Option<u32>,
    /// Stop after both tracks stay quiet this many seconds; zero disables it.
    #[arg(long)]
    auto_stop_silence_seconds: Option<u64>,
}

fn recording_metadata(
    library: &Library,
    args: &Args,
    default_mode: Mode,
) -> Result<(MeetingMeta, Option<notetaker_core::folders::FolderSettings>)> {
    let mut meta = MeetingMeta::new(&args.title, Utc::now());
    meta.mode = default_mode;
    meta.app = args.app.clone();
    let defaults = library.inherit_folder(&mut meta, args.folder.as_deref())?;
    // Live capture persists metadata directly. Only import applies mode_override.
    if let Some(mode) = &args.mode {
        meta.mode = if mode == "hybrid" {
            Mode::Hybrid
        } else {
            Mode::Local
        };
    }
    Ok((meta, defaults))
}

pub fn run(args: Args) -> Result<()> {
    #[cfg(target_os = "macos")]
    anyhow::ensure!(
        args.app.is_none() && args.pid.is_none(),
        "--pid and --app are Windows-only. macOS captures all system audio."
    );
    let settings = AppSettings::load()?;
    let library = Library::open(args.library.as_ref().unwrap_or(&settings.library))?;
    let (meta, defaults) = recording_metadata(&library, &args, settings.mode)?;
    let sources: [Box<dyn AudioSource + Send>; 2] = if args.from_files.is_empty() {
        let process_id = match &args.app {
            Some(app) => Some(crate::cmd_probe::select_app(&inventory()?, app)?),
            None => args.pid,
        };
        let [mic, system] = live_sources(LiveOptions {
            process_id,
            ..LiveOptions::default()
        })?;
        [Box::new(mic), Box::new(system)]
    } else {
        [
            Box::new(FileSource::new(
                &args.from_files[0],
                Channel::Mic,
                PlaybackPace::Accelerated,
            )),
            Box::new(FileSource::new(
                &args.from_files[1],
                Channel::System,
                PlaybackPace::Accelerated,
            )),
        ]
    };
    let retention = args
        .retention_days
        .or(settings.retention_days)
        .map(|days| Duration::from_secs(u64::from(days) * 86400));
    let silence = args
        .auto_stop_silence_seconds
        .unwrap_or(u64::from(settings.auto_stop_minutes) * 60);
    let mut asr = AsrConfig::new(args.model.unwrap_or(settings.model))?;
    asr.provider = settings.asr_acceleration;
    asr.num_threads = settings.asr_threads;
    asr.vocabulary = Vocabulary::with_library(&settings.vocabulary, library.root())?;
    if let Some(defaults) = &defaults {
        asr.vocabulary.merge(&defaults.vocabulary);
    }
    let session = RecordingSession::start(
        library.clone(),
        meta,
        sources,
        asr,
        RecordingConfig {
            folder: args.folder,
            diarization: notetaker_pipeline::DiarizationConfig {
                enabled: settings.diarize,
                speakers: defaults.and_then(|d| d.speaker_hint).or(settings.speakers),
                voice_library: settings.voice_library,
                automatic_voice_names: settings.automatic_voice_names,
            },
            retention,
            auto_stop_after_silence: (silence != 0).then(|| Duration::from_secs(silence)),
            ..RecordingConfig::default()
        },
    )?;
    let stop = session.stop_handle();
    // The first Ctrl+C ends capture normally. A later one cancels the summary.
    let cancel = notetaker_llm::Cancellation::default();
    let signal = cancel.clone();
    let finishing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopping = finishing.clone();
    ctrlc::set_handler(move || {
        if stopping.swap(true, std::sync::atomic::Ordering::AcqRel) {
            signal.cancel();
        }
        stop.stop();
    })
    .context("install Ctrl+C handler")?;
    eprintln!(
        "Recording: {} (Ctrl+C to stop)",
        session.meeting().path().display()
    );
    for event in session.events() {
        match event {
            PipelineEvent::LiveSegments(segments) => {
                for segment in segments {
                    println!(
                        "[{} - {}] {}: {}",
                        timestamp(segment.start_ms),
                        timestamp(segment.end_ms),
                        segment.speaker.0,
                        segment.text
                    );
                }
            }
            PipelineEvent::LiveDisabled => eprintln!(
                "Live transcription disabled; recording continues, full transcription follows at stop."
            ),
            PipelineEvent::AutoStopped => {
                eprintln!("Recording stopped after prolonged silence; final transcription follows.")
            }
            PipelineEvent::Warning(message) => eprintln!("Warning: {message}"),
            PipelineEvent::Error(error) => eprintln!("Error: {error}"),
            PipelineEvent::CaptureEvent(event) => eprintln!("Capture: {event:?}"),
            PipelineEvent::CaptureIssue(issue) => eprintln!("Incomplete capture: {issue:?}"),
            PipelineEvent::FinalPassProgress { completed, total } => {
                eprintln!("Final pass: {completed}/{total}")
            }
            PipelineEvent::Finished { .. } => break,
            PipelineEvent::Lag { .. }
            | PipelineEvent::Levels { .. }
            | PipelineEvent::LiveSpeakers(_) => {}
        }
    }
    let meeting = session.wait()?;
    finishing.store(true, std::sync::atomic::Ordering::Release);
    if settings.auto_summary && !args.no_summary && !cancel.is_cancelled() {
        use notetaker_llm::{
            Config, Template, create_summary_provider, enhance_meeting_if_unedited,
        };
        let summary = (|| -> Result<()> {
            let meta = meeting.read_meta()?;
            let mode = meta.mode;
            let template_id = meta.template.as_deref().unwrap_or("general");
            let template = Template::load(library.root(), template_id)?;
            let config = Config::load()?;
            let provider = create_summary_provider(
                config.select_scenario(mode, notetaker_llm::Scenario::Summary, None)?,
                mode,
                cancel,
                None,
            )?;
            let result = enhance_meeting_if_unedited(
                &meeting,
                template_id,
                &template,
                provider.as_ref(),
                &mut |_| {},
            )?;
            for warning in result.warnings {
                eprintln!("{warning}");
            }
            Ok(())
        })();
        if let Err(error) = summary {
            eprintln!("Запись сохранена, конспект не создан: {error:#}");
        }
    }
    library.reindex_incremental()?;
    let transcript = meeting.read_transcript()?;
    println!(
        "Finished: {} ({} segments)",
        meeting.path().display(),
        transcript.segments.len()
    );
    for segment in transcript.segments {
        println!(
            "[{} - {}] {}: {}",
            timestamp(segment.start_ms),
            timestamp(segment.end_ms),
            segment.speaker.0,
            segment.text
        );
    }
    Ok(())
}

pub fn timestamp(ms: u64) -> String {
    format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn explicit_local_overrides_hybrid_folder_and_app() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let mut folders = library.load_folders().unwrap();
        folders.value.insert(
            "team".into(),
            notetaker_core::folders::FolderSettings {
                mode: Some(Mode::Hybrid),
                ..Default::default()
            },
        );
        library
            .save_folders(&folders.value, folders.revision)
            .unwrap();
        let args = Cli::try_parse_from([
            "record",
            "--title",
            "Test",
            "--folder",
            "team",
            "--mode",
            "local",
            "--no-summary",
        ])
        .unwrap()
        .args;
        assert!(args.library.is_none() && args.no_summary);
        assert_eq!(
            recording_metadata(&library, &args, Mode::Hybrid)
                .unwrap()
                .0
                .mode,
            Mode::Local
        );
    }

    #[test]
    fn validates_record_arguments() {
        let base = ["record", "--library", "library", "--title", "Test"];
        assert!(Cli::try_parse_from(base).is_ok());
        assert!(
            Cli::try_parse_from(base.into_iter().chain([
                "--from-files",
                "mic.wav",
                "system.wav",
                "--retention-days",
                "0"
            ]))
            .is_ok()
        );
        for extra in [
            vec!["--pid", "1", "--app", "zoom.exe"],
            vec!["--from-files", "one.wav"],
            vec!["--from-files", "a.wav", "b.wav", "--pid", "1"],
            vec!["--model", "unknown"],
            vec!["--mode", "unknown"],
            vec!["--retention-days", "-1"],
        ] {
            assert!(Cli::try_parse_from(base.into_iter().chain(extra)).is_err());
        }
    }
}
