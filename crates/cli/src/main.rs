//! Command-line entry point for notetaker.

mod cmd_analytics;
mod cmd_analyze;
mod cmd_browser_host;
mod cmd_chat;
mod cmd_dictate;
mod cmd_enhance;
mod cmd_export;
mod cmd_import;
mod cmd_ktalk;
mod cmd_list;
mod cmd_mcp;
mod cmd_models;
mod cmd_people;
mod cmd_probe;
mod cmd_prosody;
mod cmd_record;
mod cmd_rediarize;
mod cmd_replay;
mod cmd_search;
mod cmd_self_update;
mod cmd_show;
mod cmd_sync;
mod cmd_tasks;
mod cmd_telegram_bridge;
mod cmd_transcribe;
mod cmd_watch;
mod cmd_watch_inbox;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "notetaker", version, about = "AI notebook for online meetings")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Receive recordings from a Chrome, Chromium or Edge extension.
    BrowserHost(cmd_browser_host::Args),
    /// Dictate privately or edit a selection by voice.
    Dictate(cmd_dictate::Args),
    /// Import completed recordings from a directory.
    WatchInbox(cmd_watch_inbox::Args),
    /// Run a self-hosted Telegram recording importer.
    TelegramBridge(cmd_telegram_bridge::Args),
    /// List meetings, newest first.
    List(cmd_list::Args),
    /// Inspect a meeting by ID or directory.
    Show(cmd_show::Args),
    /// Ask a question about meetings.
    Chat(cmd_chat::Args),
    /// Analyze meetings and chat questions with another configured LLM.
    Analyze(cmd_analyze::Args),
    /// Show offline conversation and speaker statistics.
    Stats(cmd_analytics::StatsArgs),
    /// Print a follow-up draft without sending it. Actions always run offline.
    Followup(cmd_analytics::FollowupArgs),
    /// Authorize and selectively sync meetings/questions to Yandex Disk or Google Drive.
    Sync(cmd_sync::Args),
    /// Synchronize speakers with Kontur Talk.
    Ktalk(cmd_ktalk::Args),
    /// Search meetings by meaning, keywords, or both.
    Search(cmd_search::SearchArgs),
    /// Rebuild the disposable search index.
    Reindex(cmd_search::ReindexArgs),
    /// Reapply glossary corrections without running speech recognition.
    Replay(cmd_replay::Args),
    /// List people in the library.
    People(cmd_people::PeopleArgs),
    /// Show meetings and tasks for a person.
    Person(cmd_people::PersonArgs),
    /// Generate a weekly or custom date range digest.
    Digest(cmd_people::DigestArgs),
    /// List action items across meetings.
    Tasks(cmd_tasks::Args),
    #[command(hide = true)]
    SelfUpdateApply(cmd_self_update::Args),
    /// Run a read-only MCP server over stdio.
    Mcp(cmd_mcp::Options),
    /// Verify or transfer offline model files.
    Models(cmd_models::Args),
    /// Export a transcript or speaker timing log to stdout.
    Export(cmd_export::Args),
    /// Import audio or video and create a meeting with a final transcript.
    Import(cmd_import::Args),
    /// Watch microphone usage and print call hints on Windows/macOS.
    Watch(cmd_watch::Args),
    /// Diagnose microphone and system audio capture on Windows/macOS.
    Probe(cmd_probe::Args),
    /// Expand user notes using a transcript, template and configured LLM.
    Enhance(cmd_enhance::Args),
    /// Record a meeting and transcribe both audio tracks locally.
    Record(cmd_record::Args),
    /// Transcribe a mono WAV using the isolated local ASR worker.
    Transcribe(cmd_transcribe::Args),
    /// Reassign speakers in an existing meeting from retained system audio.
    Rediarize(cmd_rediarize::Args),
    /// Recompute prosody from retained audio and show deviations.
    Prosody(cmd_prosody::Args),
}

fn main() -> anyhow::Result<()> {
    // Native Messaging manifests cannot supply CLI subcommands.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"chrome-extension://"))
    {
        return cmd_browser_host::serve(None);
    }
    let command = Args::parse().command;
    // Search and reindex resolve embedding models in-process: use the app's folder.
    if let Ok(settings) = notetaker_core::app_config::AppSettings::load()
        && let Some(folder) = settings.models_folder
    {
        notetaker_core::embedding::set_models_dir(folder);
    }
    let result = match command {
        Command::BrowserHost(args) => cmd_browser_host::run(args),
        Command::List(args) => cmd_list::run(args),
        Command::Show(args) => cmd_show::run(args),
        Command::Chat(args) => cmd_chat::run(args),
        Command::Dictate(args) => cmd_dictate::run(args),
        Command::WatchInbox(args) => cmd_watch_inbox::run(args),
        Command::TelegramBridge(args) => cmd_telegram_bridge::run(args),
        Command::Analyze(args) => cmd_analyze::run(args),
        Command::Stats(args) => cmd_analytics::stats(args),
        Command::Followup(args) => cmd_analytics::followup(args),
        Command::Sync(args) => cmd_sync::run(args),
        Command::Ktalk(args) => cmd_ktalk::run(args),
        Command::Search(args) => cmd_search::search(args),
        Command::Reindex(args) => cmd_search::reindex(args),
        Command::Replay(args) => cmd_replay::run(args),
        Command::People(args) => cmd_people::people(args),
        Command::Person(args) => cmd_people::person(args),
        Command::Digest(args) => cmd_people::digest(args),
        Command::Tasks(args) => cmd_tasks::run(args),
        Command::SelfUpdateApply(args) => cmd_self_update::run(args),
        Command::Mcp(args) => cmd_mcp::run(args),
        Command::Models(args) => cmd_models::run(args),
        Command::Export(args) => cmd_export::run(args),
        Command::Import(args) => cmd_import::run(args),
        Command::Watch(args) => cmd_watch::run(args),
        Command::Probe(args) => cmd_probe::run(args),
        Command::Enhance(args) => cmd_enhance::run(args),
        Command::Record(args) => cmd_record::run(args),
        Command::Transcribe(args) => cmd_transcribe::run(args),
        Command::Rediarize(args) => cmd_rediarize::run(args),
        Command::Prosody(args) => cmd_prosody::run(args),
    };
    // Children run in their own process group: the built-in AI server would
    // otherwise outlive the command that started it.
    notetaker_runtime::process::terminate_all();
    result
}

fn open_library(path: Option<std::path::PathBuf>) -> anyhow::Result<notetaker_core::Library> {
    Ok(notetaker_core::Library::open(match path {
        Some(path) => path,
        None => notetaker_core::app_config::AppSettings::load()?.library,
    })?)
}

fn cancellation() -> anyhow::Result<notetaker_llm::Cancellation> {
    let cancel = notetaker_llm::Cancellation::default();
    let signal = cancel.clone();
    ctrlc::set_handler(move || signal.cancel())?;
    Ok(cancel)
}

fn optional_config() -> Option<notetaker_llm::Config> {
    match notetaker_llm::Config::load() {
        Ok(config) => Some(config),
        Err(error) => {
            if !error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                eprintln!("Warning: {error:#}");
            }
            None
        }
    }
}
