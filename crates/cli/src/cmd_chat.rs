use anyhow::Result;
use notetaker_llm::{ChatScope, Config, ask, ask_and_save};
use serde_json::json;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    question: String,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long, conflicts_with = "folder", value_name = "ID_OR_PATH")]
    meeting: Option<String>,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    no_save: bool,
    #[arg(long)]
    json: bool,
}

pub fn run(args: Args) -> Result<()> {
    let cancel = crate::cancellation()?;
    let (library, meeting) = if let Some(target) = args.meeting {
        let (library, meeting) = crate::cmd_show::resolve(args.library, &target)?;
        (library, Some(meeting))
    } else {
        (crate::open_library(args.library)?, None)
    };
    let scope = if let Some(ref meeting) = meeting {
        ChatScope::Meeting(meeting)
    } else if let Some(ref folder) = args.folder {
        ChatScope::Folder(folder)
    } else {
        ChatScope::All
    };
    let config = Config::load()?;
    let result = if args.no_save {
        ask(
            &library,
            scope,
            &args.question,
            &[],
            &config,
            cancel,
            &mut |_| {},
        )?
    } else {
        ask_and_save(
            &library,
            scope,
            &args.question,
            &config,
            cancel,
            &mut |_| {},
        )?
        .0
    };
    if args.json {
        let citations: Vec<_> = result.citations.iter().map(|c| json!({
            "number": c.number, "title": c.title, "date": c.date, "path": c.meeting.path(), "anchor": c.anchor
        })).collect();
        println!(
            "{}",
            json!({"answer":result.turn.answer, "mode":result.turn.mode, "citations":citations})
        );
    } else {
        println!("{}", result.turn.answer);
        for c in result.citations {
            println!(
                "[{}] {}  {}  {}  {}",
                c.number,
                c.date,
                c.title,
                notetaker_core::display_path(c.meeting.path()),
                crate::cmd_search::anchor(c.anchor.as_ref())
            );
        }
    }
    Ok(())
}
