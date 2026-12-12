use anyhow::{Context, Result, ensure};
use notetaker_core::{Library, Meeting};
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    id_or_path: String,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    notes: bool,
    #[arg(long)]
    summary: bool,
    #[arg(long)]
    transcript: bool,
    #[arg(long)]
    json: bool,
}

pub fn resolve(root: Option<PathBuf>, target: &str) -> Result<(Library, Meeting)> {
    let path = Path::new(target);
    let directory = if path.is_dir() {
        Some(path.canonicalize()?)
    } else {
        None
    };
    let library =
        crate::open_library(root.or_else(|| directory.as_deref()?.parent().map(Path::to_owned)))?;
    let mut matches = library
        .list_meetings_with_meta()?
        .into_iter()
        .filter(|(meeting, meta)| {
            directory.as_ref().map_or_else(
                || meta.id.to_string().eq_ignore_ascii_case(target),
                |path| meeting.path() == path,
            )
        });
    let (meeting, _) = matches.next().context("meeting not found in library")?;
    ensure!(
        matches.next().is_none(),
        "ambiguous meeting ID, use a directory"
    );
    Ok((library, meeting))
}

pub fn run(args: Args) -> Result<()> {
    let (_, meeting) = resolve(args.library, &args.id_or_path)?;
    let row = crate::cmd_list::Row::new(&meeting, meeting.read_meta()?);
    let notes = args.notes.then(|| meeting.read_notes()).transpose()?;
    let summary = args.summary.then(|| meeting.read_enhanced()).transpose()?;
    let transcript = args
        .transcript
        .then(|| meeting.read_transcript())
        .transpose()?;
    if args.json {
        let mut output = json!(row);
        if let Some(text) = notes {
            output["notes"] = json!(text);
        }
        if let Some(text) = summary {
            output["summary"] = json!(text);
        }
        if let Some(data) = transcript {
            output["transcript"] = json!(data);
        }
        println!("{output}");
    } else {
        row.print();
        if let Some(text) = notes {
            println!("\nNotes\n{text}");
        }
        if let Some(text) = summary {
            println!("\nSummary\n{text}");
        }
        if let Some(data) = transcript {
            println!("\nTranscript");
            for segment in &data.segments {
                println!(
                    "[{}] {}: {}",
                    crate::cmd_record::timestamp(segment.start_ms),
                    data.speaker_name(&segment.speaker.0),
                    segment.text
                );
            }
        }
    }
    Ok(())
}
