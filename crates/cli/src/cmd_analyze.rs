use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::ValueEnum;
use notetaker_core::ExportSelection;
use notetaker_llm::{AnalysisPreset, AnalysisRequest, AnalysisScope, Config, run_analysis};

#[derive(Clone, Copy, ValueEnum)]
pub enum PresetArg {
    Questions,
    Risks,
    Patterns,
    Prep,
    Custom,
}

impl From<PresetArg> for AnalysisPreset {
    fn from(value: PresetArg) -> Self {
        match value {
            PresetArg::Questions => Self::QuestionsAndGaps,
            PresetArg::Risks => Self::RisksAndDecisions,
            PresetArg::Patterns => Self::CrossMeetingPatterns,
            PresetArg::Prep => Self::NextMeetingPrep,
            PresetArg::Custom => Self::Custom,
        }
    }
}

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long, conflicts_with = "folder", value_name = "ID_OR_PATH")]
    meeting: Option<String>,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long, value_enum, default_value = "questions")]
    preset: PresetArg,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    title: Option<String>,
    /// Comma-separated list: all, summary, transcript, notes, chat, tasks, bookmarks, analyses.
    #[arg(long, value_delimiter = ',')]
    include: Vec<String>,
    #[arg(long)]
    no_save: bool,
    #[arg(long)]
    json: bool,
}

fn parse_selection(items: &[String]) -> Result<ExportSelection> {
    if items.is_empty() {
        return Ok(ExportSelection::default());
    }
    let mut sel = ExportSelection {
        all: false,
        summary: false,
        transcript: false,
        notes: false,
        chat: false,
        tasks: false,
        bookmarks: false,
        analyses: false,
        attachments: false,
        audio: false,
        ai_bundle: false,
    };
    for raw in items {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "все" => sel.all = true,
            "summary" | "конспект" => sel.summary = true,
            "transcript" | "транскрипт" => sel.transcript = true,
            "notes" | "заметки" => sel.notes = true,
            "chat" | "questions" | "вопросы" => sel.chat = true,
            "tasks" | "задачи" => sel.tasks = true,
            "bookmarks" | "закладки" => sel.bookmarks = true,
            "analyses" | "анализы" => sel.analyses = true,
            other => bail!(
                "Неизвестный раздел '{other}'. Доступны: all, summary, transcript, notes, chat, tasks, bookmarks, analyses"
            ),
        }
    }
    Ok(sel)
}

pub fn run(args: Args) -> Result<()> {
    let cancel = crate::cancellation()?;
    let (library, scope) = if let Some(ref target) = args.meeting {
        let (lib, meeting) = crate::cmd_show::resolve(args.library, target)?;
        (
            lib,
            AnalysisScope::Meeting {
                id: meeting.read_meta()?.id,
            },
        )
    } else if let Some(folder) = args.folder {
        (
            crate::open_library(args.library)?,
            AnalysisScope::Folder { name: folder },
        )
    } else {
        (crate::open_library(args.library)?, AnalysisScope::All)
    };

    let request = AnalysisRequest {
        scope,
        selection: parse_selection(&args.include)?,
        preset: Some(args.preset.into()),
        prompt: args.prompt.unwrap_or_default(),
        title: args.title,
        provider_override: args.provider,
        model_override: args.model,
        save: !args.no_save,
    };
    let config = Config::load()?;
    let record = run_analysis(&library, &request, &config, cancel, &mut |_| {})?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        println!("{}", record.to_markdown());
    }
    Ok(())
}
