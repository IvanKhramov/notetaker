use anyhow::Result;
use notetaker_core::{Meeting, MeetingMeta, Mode, folders::matches_folder};
use serde::Serialize;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long)]
    json: bool,
}

#[derive(Serialize)]
pub struct Row {
    id: String,
    date: chrono::DateTime<chrono::Utc>,
    title: String,
    folder: Option<String>,
    mode: Mode,
    duration_seconds: Option<i64>,
    path: PathBuf,
}

impl Row {
    pub fn new(meeting: &Meeting, meta: MeetingMeta) -> Self {
        Self {
            id: meta.id.to_string(),
            date: meta.started_at,
            title: meta.title,
            folder: meta.folder,
            mode: meta.mode,
            duration_seconds: meta
                .ended_at
                .map(|end| (end - meta.started_at).num_seconds()),
            path: meeting.path().to_owned(),
        }
    }

    pub fn print(&self) {
        println!(
            "{}  {}  {}  {}  {}  {}  {}",
            self.id,
            self.date.to_rfc3339(),
            self.title,
            self.folder.as_deref().unwrap_or("-"),
            match self.mode {
                Mode::Local => "local",
                Mode::Hybrid => "hybrid",
            },
            self.duration_seconds
                .map_or_else(|| "-".into(), |s| format!("{s}s")),
            notetaker_core::display_path(&self.path)
        );
    }
}

pub fn run(args: Args) -> Result<()> {
    let mut meetings = crate::open_library(args.library)?.list_meetings_with_meta()?;
    meetings.retain(|(_, meta)| matches_folder(meta, args.folder.as_deref()));
    meetings.sort_by_key(|(_, meta)| std::cmp::Reverse(meta.started_at));
    let rows: Vec<_> = meetings
        .into_iter()
        .take(args.limit.unwrap_or(usize::MAX))
        .map(|(meeting, meta)| Row::new(&meeting, meta))
        .collect();
    if args.json {
        println!("{}", serde_json::to_string(&rows)?);
    } else {
        for row in rows {
            row.print();
        }
    }
    Ok(())
}
