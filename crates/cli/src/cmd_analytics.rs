use std::path::PathBuf;

use anyhow::{Result, ensure};
use notetaker_core::{Mode, analyze_meeting, app_config::AppSettings, policy::ManagedPolicy};
use notetaker_llm::{
    Config, FollowUpKind, ProviderConfig, Scenario, create_provider, format_offline_action_digest,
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

fn followup_provider(
    mut settings: AppSettings,
    policy: &ManagedPolicy,
    mut config: Config,
) -> Result<(ProviderConfig, Mode)> {
    policy.apply_to(&mut settings);
    // Match desktop policy_config before resolving scenario overrides and defaults.
    config.providers.retain(|provider| {
        let local = provider.validate(Mode::Local).is_ok();
        (policy.force_local_mode != Some(true) || local)
            && policy
                .allowed_llm_providers
                .as_ref()
                .is_none_or(|ids| ids.contains(&provider.id))
            && (local
                || policy
                    .org_llm_url
                    .as_ref()
                    .is_none_or(|url| url == &provider.base_url))
    });
    let selected = config.select_scenario(settings.mode, Scenario::Summary, None)?;
    Ok((selected, settings.mode))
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
        let settings = AppSettings {
            mode: meeting.read_meta()?.mode,
            ..AppSettings::load()?
        };
        let (selected, mode) =
            followup_provider(settings, &ManagedPolicy::load()?, Config::load()?)?;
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
    fn followup_restricts_hybrid_scenarios_before_provider_creation() -> Result<()> {
        let config = Config::parse(
            r#"
            [defaults]
            local = "local"
            hybrid = "remote"
            [scenarios.summary]
            provider = "remote"
            [[providers]]
            id = "local"
            kind = "builtin"
            [[providers]]
            id = "remote"
            kind = "openai"
            base_url = "https://example.org/v1"
            model = "test"
        "#,
        )?;
        let select = |policy| {
            followup_provider(
                AppSettings {
                    mode: Mode::Hybrid,
                    ..Default::default()
                },
                &policy,
                config.clone(),
            )
        };
        assert_eq!(select(ManagedPolicy::default())?.0.id, "remote");
        assert!(
            select(ManagedPolicy {
                allowed_llm_providers: Some(vec!["local".into()]),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            select(ManagedPolicy {
                org_llm_url: Some("https://other.example.org/v1".into()),
                ..Default::default()
            })
            .is_err()
        );
        let (provider, mode) = select(ManagedPolicy {
            force_local_mode: Some(true),
            ..Default::default()
        })?;
        assert_eq!(mode, Mode::Local);
        assert_eq!(provider.id, "local");
        Ok(())
    }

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
