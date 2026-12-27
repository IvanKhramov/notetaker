use std::path::PathBuf;

use anyhow::Result;
use notetaker_core::{Vocabulary, app_config::AppSettings, replay_library, replay_meeting};

#[derive(clap::Args)]
pub struct Args {
    /// ID or path of one meeting.
    #[arg(required_unless_present_any = ["all", "folder"], conflicts_with_all = ["all", "folder"])]
    meeting_id: Option<String>,
    /// Process all meetings, optionally limited to a folder.
    #[arg(long)]
    all: bool,
    /// Process a virtual folder and its descendants.
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    library: Option<PathBuf>,
    /// Normalize Russian percentages, measurements and dates.
    #[arg(long)]
    itn: bool,
    #[arg(long)]
    json: bool,
}

pub fn run(args: Args) -> Result<()> {
    let settings = AppSettings::load()?;
    let stats = if let Some(id) = args.meeting_id {
        let (library, meeting) = crate::cmd_show::resolve(args.library, &id)?;
        let vocab = Vocabulary::load_for_folder(
            &settings.vocabulary,
            library.root(),
            meeting.read_meta()?.folder.as_deref(),
            &settings.vocabulary_presets,
        )?;
        let mut stats = replay_meeting(&meeting, &vocab, args.itn)?;
        if stats.meetings_updated > 0 {
            library.reindex_incremental()?;
            stats.reindexed = true;
        }
        stats
    } else {
        let library = crate::open_library(args.library)?;
        replay_library(
            &library,
            args.folder.as_deref(),
            &settings.vocabulary,
            &settings.vocabulary_presets,
            args.itn,
        )?
    };
    if args.json {
        println!("{}", serde_json::to_string(&stats)?);
    } else {
        println!(
            "Проверено встреч: {}, обновлено: {}, изменено реплик: {}, сохранено ручных правок: {}",
            stats.meetings_scanned,
            stats.meetings_updated,
            stats.segments_updated,
            stats.edited_segments_preserved
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn require_explicit_scope_and_prevent_ambiguous_targets() {
        let parse = |args: &[&str]| {
            crate::Args::try_parse_from(
                ["notetaker", "replay"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert!(parse(&[]).is_err());
        assert!(parse(&["meeting", "--all"]).is_err());
        assert!(parse(&["meeting", "--folder", "Team"]).is_err());
        assert!(parse(&["meeting", "--itn", "--json"]).is_ok());
        assert!(parse(&["--all"]).is_ok());
        assert!(parse(&["--folder", "Team"]).is_ok());
        assert!(parse(&["--all", "--folder", "Team"]).is_ok());
    }
}
