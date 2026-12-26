use std::path::PathBuf;

use anyhow::{Result, ensure};
use notetaker_core::analyze_meeting;
use notetaker_llm::{
    Config, FollowUpKind, Scenario, create_provider, format_offline_action_digest,
    generate_followup,
};

#[derive(clap::Args)]
pub struct StatsArgs {
    id: String,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
pub struct FollowupArgs {
    id: String,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long, value_name = "email|messenger|actions|brief")]
    kind: FollowUpKind,
    /// Require the deterministic actions format without a model.
    #[arg(long)]
    offline: bool,
}

pub fn stats(args: StatsArgs) -> Result<()> {
    let (_, meeting) = crate::cmd_show::resolve(args.library, &args.id)?;
    let stats = analyze_meeting(&meeting)?;
    if args.json {
        println!("{}", stats.to_json()?);
    } else {
        print!("{}", stats.to_markdown());
    }
    Ok(())
}

pub fn followup(args: FollowupArgs) -> Result<()> {
    ensure!(
        !args.offline || args.kind == FollowUpKind::ActionDigest,
        "Без модели доступен только формат --kind actions"
    );
    let (_, meeting) = crate::cmd_show::resolve(args.library, &args.id)?;
    let draft = if args.kind == FollowUpKind::ActionDigest {
        format_offline_action_digest(&meeting)?
    } else {
        let mode = meeting.read_meta()?.mode;
        let selected = Config::load()?.select_scenario(mode, Scenario::Summary, None)?;
        let provider = create_provider(selected, mode, crate::cancellation()?)?;
        generate_followup(&meeting, args.kind, provider.as_ref())?
    };
    println!("{}", draft.trim_end());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use notetaker_core::{Library, MeetingMeta};

    #[test]
    fn both_commands_work_without_a_model() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meta = MeetingMeta::new("Test", chrono::Utc::now());
        let id = meta.id.to_string();
        library.create_meeting(meta).unwrap();
        let path = root.path().to_str().unwrap();
        let parse = |command, flags: &[&str]| {
            crate::Args::try_parse_from(
                ["notetaker", command, &id, "--library", path]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
            .unwrap()
            .command
        };
        let crate::Command::Stats(args) = parse("stats", &["--json"]) else {
            panic!()
        };
        stats(args).unwrap();
        let crate::Command::Followup(args) = parse("followup", &["--kind", "actions", "--offline"])
        else {
            panic!()
        };
        followup(args).unwrap();
        let crate::Command::Followup(args) = parse("followup", &["--kind", "email", "--offline"])
        else {
            panic!()
        };
        assert!(
            followup(args)
                .unwrap_err()
                .to_string()
                .contains("--kind actions")
        );
    }
}
