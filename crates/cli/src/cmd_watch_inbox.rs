use anyhow::{Context, Result};
use notetaker_core::{Library, Meeting, Mode, Vocabulary, app_config::AppSettings};
use notetaker_llm::{
    Cancellation, Config, Scenario, Template, create_summary_provider, enhance_meeting_if_unedited,
};
use notetaker_pipeline::{
    AsrConfig, ImportOptions, ImportSource, RecordingConfig, StopHandle, import_batch,
    watch_inbox::{WatchInboxConfig, run_watch, scan_once_cancellable},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    dir: PathBuf,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long,default_value="local",value_parser=["local","hybrid"])]
    mode: String,
    #[arg(long)]
    once: bool,
    #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(1..))]
    poll_secs: u64,
    #[arg(long)]
    template: Option<String>,
    #[arg(long)]
    no_summary: bool,
    #[arg(long, default_value_t = 1500)]
    stability_ms: u64,
}

pub(super) struct Importer {
    options: ImportOptions,
    pub stop: StopHandle,
    pub cancel: Cancellation,
    pub auto_summary: bool,
}
impl Importer {
    pub fn new(folder: Option<String>, mode: &str) -> Result<Self> {
        let mut settings = AppSettings::load()?;
        notetaker_core::policy::ManagedPolicy::load()?.apply_to(&mut settings);
        let mode = if mode == "hybrid" && settings.managed_policy.force_local_mode != Some(true) {
            Mode::Hybrid
        } else {
            Mode::Local
        };
        let library = Library::open(settings.library)?;
        let mut asr = AsrConfig::new(settings.model)?;
        asr.provider = settings.asr_acceleration;
        asr.num_threads = settings.asr_threads;
        asr.vocabulary = Vocabulary::load(library.root())?;
        let folders = library.load_folders()?;
        let defaults = folder.as_ref().and_then(|name| folders.value.get(name));
        if let Some(d) = defaults {
            asr.vocabulary.merge(&d.vocabulary);
        }
        let recording = RecordingConfig {
            folder,
            mode_override: Some(mode),
            retention: settings
                .retention_days
                .map(|d| Duration::from_secs(u64::from(d) * 86400)),
            diarization: notetaker_pipeline::DiarizationConfig {
                enabled: settings.diarize,
                speakers: defaults.and_then(|d| d.speaker_hint).or(settings.speakers),
                voice_library: settings.voice_library,
                automatic_voice_names: settings.automatic_voice_names,
            },
            ..Default::default()
        };
        let options = ImportOptions {
            library,
            mode,
            asr,
            recording,
            download: Default::default(),
        };
        let stop = StopHandle::default();
        let cancel = Cancellation::default();
        let (interrupt, signal) = (stop.clone(), cancel.clone());
        ctrlc::set_handler(move || {
            interrupt.stop();
            signal.cancel();
        })?;
        Ok(Self {
            options,
            stop,
            cancel,
            auto_summary: settings.auto_summary,
        })
    }
    pub fn import(
        &self,
        source: ImportSource,
        template: Option<&str>,
        summary: bool,
    ) -> Result<Meeting> {
        let meeting = import_batch(&self.options, [source], &self.stop, |_, _| {})
            .pop()
            .context("Import cancelled")??;
        // Once saved, failures in optional enrichment must not trigger another import.
        let enrich = || -> Result<()> {
            if let Some(id) = template {
                meeting.update_meta(|m| m.template = Some(id.to_owned()))?;
            }
            if summary && !self.cancel.is_cancelled() {
                let meta = meeting.read_meta()?;
                let mode = self.options.mode;
                anyhow::ensure!(meta.mode == mode, "Unexpected meeting mode");
                let id = meta.template.as_deref().unwrap_or("general");
                let template = Template::load(self.options.library.root(), id)?;
                let config = Config::load()?.select_scenario(mode, Scenario::Summary, None)?;
                let provider = create_summary_provider(config, mode, self.cancel.clone(), None)?;
                enhance_meeting_if_unedited(
                    &meeting,
                    id,
                    &template,
                    provider.as_ref(),
                    &mut |_| {},
                )?;
            }
            Ok(())
        };
        if let Err(e) = enrich() {
            eprintln!("Imported without enrichment: {e:#}");
        }
        if let Err(e) = self.options.library.reindex_incremental() {
            eprintln!("Index update failed: {e}");
        }
        Ok(meeting)
    }
}

pub fn run(args: Args) -> Result<()> {
    let importer = Importer::new(args.folder.clone(), &args.mode)?;
    let config = WatchInboxConfig {
        watch_dir: args.dir,
        processed_dir: None,
        folder: args.folder,
        mode: importer.options.mode,
        template: args.template,
        auto_summary: importer.auto_summary && !args.no_summary,
        stability_ms: args.stability_ms,
    };
    let state = importer.options.library.local_state_dir();
    let import = |path: &Path, c: &WatchInboxConfig| {
        let meeting = importer.import(
            ImportSource::File(path.into()),
            c.template.as_deref(),
            c.auto_summary,
        )?;
        println!("{}", meeting.path().display());
        Ok(())
    };
    if args.once {
        scan_once_cancellable(&config, &state, &importer.stop, import)?;
    } else {
        run_watch(
            &config,
            &state,
            Duration::from_secs(args.poll_secs),
            &importer.stop,
            import,
        )?;
    }
    Ok(())
}
