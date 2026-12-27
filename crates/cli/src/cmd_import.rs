use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use clap::Args as ClapArgs;
use notetaker_core::{Library, Mode, Vocabulary};
use notetaker_llm::{
    Cancellation, Config, Template, create_summary_provider, enhance_meeting_if_unedited,
};
use notetaker_pipeline::{
    AsrConfig, ImportOptions, ImportProgress, ImportSource, PipelineEvent, RecordingConfig,
    StopHandle, import_batch,
};

#[derive(ClapArgs)]
pub struct Args {
    #[arg(value_name = "FILES", required_unless_present = "url")]
    pub files: Vec<PathBuf>,
    #[arg(long, value_name = "URL")]
    pub url: Vec<String>,
    #[arg(long)]
    pub library: Option<PathBuf>,
    #[arg(long, value_parser = ["auto", "gigaam-v3", "parakeet-v3"])]
    pub model: Option<String>,
    #[arg(long, value_parser = ["local", "hybrid"])]
    pub mode: Option<String>,
    #[arg(long)]
    pub no_summary: bool,
    #[arg(long)]
    pub folder: Option<String>,
}

pub fn run(args: Args) -> Result<()> {
    let mut settings = notetaker_core::app_config::AppSettings::load()?;
    let policy = notetaker_core::policy::ManagedPolicy::load()?;
    policy.apply_to(&mut settings);
    if policy.force_local_mode == Some(true) && args.mode.as_deref() == Some("hybrid") {
        anyhow::bail!("Режим Hybrid запрещён политикой организации.");
    }
    let library = Library::open(args.library.unwrap_or(settings.library))?;
    let folder_defaults = args
        .folder
        .as_ref()
        .and_then(|name| library.load_folders().ok()?.value.get(name).cloned());
    let mut asr = AsrConfig::new(args.model.unwrap_or(settings.model))?;
    asr.provider = settings.asr_acceleration;
    asr.num_threads = settings.asr_threads;
    asr.vocabulary = Vocabulary::load(library.root())?;
    if let Some(defaults) = &folder_defaults {
        asr.vocabulary.merge(&defaults.vocabulary);
    }
    let mode = match args.mode.as_deref() {
        Some("hybrid") => Mode::Hybrid,
        Some("local") => Mode::Local,
        _ => settings.mode,
    };
    let sources: Vec<_> = args
        .files
        .into_iter()
        .map(ImportSource::File)
        .chain(args.url.into_iter().map(ImportSource::Url))
        .collect();
    let options = ImportOptions {
        library: library.clone(),
        mode,
        asr,
        download: Default::default(),
        recording: RecordingConfig {
            folder: args.folder,
            mode_override: args.mode.as_ref().map(|_| mode),
            diarization: notetaker_pipeline::DiarizationConfig {
                enabled: settings.diarize,
                speakers: folder_defaults
                    .and_then(|d| d.speaker_hint)
                    .or(settings.speakers),
                voice_library: settings.voice_library,
                automatic_voice_names: settings.automatic_voice_names,
            },
            retention: settings
                .retention_days
                .map(|days| Duration::from_secs(u64::from(days) * 86400)),
            ..RecordingConfig::default()
        },
    };
    let stop = StopHandle::default();
    let interrupt = stop.clone();
    let cancel = Cancellation::default();
    let signal = cancel.clone();
    ctrlc::set_handler(move || {
        signal.cancel();
        interrupt.stop();
    })
    .context("install Ctrl+C handler")?;
    let total_items = sources.len();
    let results = import_batch(&options, sources, &stop, |index, event| {
        let item = index + 1;
        match event {
            ImportProgress::Downloaded(bytes) => {
                eprintln!("[{item}/{total_items}] Загружено {bytes} байт")
            }
            ImportProgress::Pipeline(PipelineEvent::FinalPassProgress { completed, total }) => {
                eprintln!(
                    "[{item}/{total_items}] Импорт: {}%",
                    completed * 100 / (*total).max(1)
                )
            }
            ImportProgress::Pipeline(PipelineEvent::Warning(message)) => {
                eprintln!("[{item}/{total_items}] {message}")
            }
            _ => {}
        }
    });
    let mut failed = 0;
    for (index, result) in results.into_iter().enumerate() {
        let meeting = match result {
            Ok(meeting) => meeting,
            Err(error) => {
                failed += 1;
                eprintln!("[{}/{total_items}] Ошибка: {error:#}", index + 1);
                continue;
            }
        };
        println!("{}", meeting.path().display());
        if settings.auto_summary && !args.no_summary && !cancel.is_cancelled() {
            let summary = (|| -> Result<()> {
                let meta = meeting.read_meta()?;
                let mode = meta.mode;
                let template_id = meta.template.as_deref().unwrap_or("general");
                let template = Template::load(library.root(), template_id)?;
                let config = Config::load()?;
                let provider = create_summary_provider(
                    config.select_scenario(mode, notetaker_llm::Scenario::Summary, None)?,
                    mode,
                    cancel.clone(),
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
                eprintln!("Запись импортирована, конспект не создан: {error:#}");
            }
        }
    }
    library.reindex_incremental()?;
    anyhow::ensure!(!cancel.is_cancelled(), "Импорт отменён");
    anyhow::ensure!(
        failed == 0,
        "Не удалось импортировать {failed} из {total_items}"
    );
    Ok(())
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
    fn accepts_file_without_required_flags_and_validates_model() {
        assert!(Cli::try_parse_from(["import"]).is_err());
        assert!(Cli::try_parse_from(["import", "--url", "https://example.org/a"]).is_ok());
        let args = Cli::try_parse_from([
            "import",
            "one.wav",
            "two.wav",
            "--url",
            "https://example.org/a",
            "--url",
            "https://example.org/b",
        ])
        .unwrap()
        .args;
        assert_eq!((args.files.len(), args.url.len()), (2, 2));
        assert!(Cli::try_parse_from(["import", "Встреча.mp4"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "import",
                "file.opus",
                "--library",
                "notes",
                "--no-summary",
                "--mode",
                "local"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["import", "file.wav", "--model", "unknown"]).is_err());
    }
}
