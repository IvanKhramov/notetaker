use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use notetaker_core::{
    AudioChannel, ExportFormat, Library,
    policy::ManagedPolicy,
    report_export::{
        export_folder_obsidian, export_html_report, export_obsidian_markdown, write_new_export,
    },
    sharing::likely_synced,
};

#[derive(Parser)]
#[command(
    after_help = "Examples:\n  notetaker export MEETING --format html --out report.html\n  notetaker export --batch-folder Team --out-dir vault --format obsidian\nBatch exports omit Local meetings unless --include-local is set."
)]
pub struct Args {
    /// Meeting directory.
    #[arg(
        required_unless_present = "batch_folder",
        conflicts_with_all = ["batch_folder", "out_dir", "library", "include_local"]
    )]
    pub meeting: Option<PathBuf>,
    /// md, txt, srt, vtt, csv, json, html or obsidian.
    #[arg(long, required_unless_present_any = ["audio", "batch_folder"], conflicts_with = "audio")]
    pub format: Option<ExportFormat>,
    /// Export PCM WAV using ffmpeg.
    #[arg(long, value_parser = ["wav"], conflicts_with = "batch_folder")]
    pub audio: Option<String>,
    #[arg(long, requires = "audio", conflicts_with = "format", value_parser = ["all", "system", "mic"])]
    pub channel: Option<String>,
    /// Write a new file instead of stdout.
    #[arg(long, value_name = "FILE", conflicts_with = "batch_folder")]
    pub out: Option<PathBuf>,
    /// Export this virtual folder and its descendants as Obsidian notes.
    #[arg(long, value_name = "FOLDER", requires = "out_dir")]
    pub batch_folder: Option<String>,
    /// Destination for notes and INDEX.md. Existing files are never overwritten.
    #[arg(long, value_name = "DIR", requires = "batch_folder")]
    pub out_dir: Option<PathBuf>,
    /// Batch source library (defaults to the configured library).
    #[arg(long, requires = "batch_folder")]
    pub library: Option<PathBuf>,
    /// Explicitly include Local meetings in a batch.
    #[arg(long, requires = "batch_folder")]
    pub include_local: bool,
}

fn check_destination(policy: &ManagedPolicy, path: &Path) -> Result<()> {
    if policy.disable_cloud_sync == Some(true) || policy.force_local_mode == Some(true) {
        // A new destination may live underneath a symlink to a sync folder.
        let absolute = std::path::absolute(path)?;
        let mut ancestor = absolute.as_path();
        while !ancestor.try_exists()? {
            ancestor = ancestor.parent().context("missing export directory")?;
        }
        ensure!(
            !likely_synced(&absolute) && !likely_synced(&ancestor.canonicalize()?),
            "Экспорт в синхронизируемую папку запрещён политикой организации."
        );
    }
    Ok(())
}

pub fn run(args: Args) -> Result<()> {
    let policy = ManagedPolicy::load()?;
    if let Some(out) = args.out.as_deref().or(args.out_dir.as_deref()) {
        check_destination(&policy, out)?;
    }
    if let Some(folder) = args.batch_folder {
        ensure!(
            matches!(args.format, None | Some(ExportFormat::Obsidian)),
            "--batch-folder requires Obsidian format"
        );
        let library = crate::open_library(args.library)?;
        let report = export_folder_obsidian(
            &library,
            Some(&folder),
            args.out_dir.as_deref().context("missing --out-dir")?,
            args.include_local,
        )?;
        eprintln!(
            "Экспортировано встреч: {}. Пропущено Local: {}. {}",
            report.notes.len(),
            report.skipped_local,
            report.index.display()
        );
        return Ok(());
    }
    let path = args
        .meeting
        .context("missing meeting directory")?
        .canonicalize()
        .context("cannot open meeting directory")?;
    let library = Library::open(path.parent().context("meeting must be inside a library")?)?;
    let meeting = library
        .list_meetings()?
        .into_iter()
        .find(|m| m.path() == path)
        .context("meeting directory has no valid meta.yaml")?;
    let write = |output: &mut dyn Write| -> notetaker_core::Result<()> {
        if args.audio.is_some() {
            let channel = match args.channel.as_deref() {
                Some("mic") => AudioChannel::Mic,
                Some("system") => AudioChannel::System,
                _ => AudioChannel::All,
            };
            return meeting.export_wav(channel, output);
        }
        let text = match args
            .format
            .expect("clap requires --format for text exports")
        {
            ExportFormat::Html => export_html_report(&meeting)?,
            ExportFormat::Obsidian => export_obsidian_markdown(&meeting)?,
            format => {
                let mut transcript = meeting.read_transcript()?;
                transcript.default_self_name(&notetaker_core::configured_user_name()?);
                transcript.export(format)?
            }
        };
        Ok(output.write_all(text.as_bytes())?)
    };
    if let Some(path) = args.out {
        write_new_export(&path, |file| write(file))
            .with_context(|| format!("cannot export to {}", path.display()))?;
    } else {
        write(&mut std::io::stdout().lock())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_report_and_batch_have_distinct_arguments() {
        for args in [
            vec!["export", "--format", "html"],
            vec!["export", "dir", "--format", "html", "--out-dir", "vault"],
            vec!["export", "--batch-folder", "team"],
            vec![
                "export",
                "--batch-folder",
                "team",
                "--out-dir",
                "vault",
                "--audio",
                "wav",
            ],
            vec![
                "export",
                "dir",
                "--batch-folder",
                "team",
                "--out-dir",
                "vault",
            ],
            vec![
                "export",
                "--batch-folder",
                "team",
                "--out-dir",
                "vault",
                "--out",
                "file",
            ],
            vec!["export", "dir", "--format", "obsidian", "--include-local"],
        ] {
            assert!(Args::try_parse_from(&args).is_err(), "{args:?}");
        }
        let args = Args::try_parse_from([
            "export",
            "--batch-folder",
            "team",
            "--out-dir",
            "vault",
            "--format",
            "html",
        ])
        .unwrap();
        assert!(run(args).is_err());
    }

    #[test]
    fn writes_reports_to_new_files_and_filters_local_batches() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path().join("library")).unwrap();
        let mut meta = notetaker_core::MeetingMeta::new("Demo", chrono::Utc::now());
        meta.folder = Some("Team".into());
        let meeting = library.create_meeting(meta).unwrap();
        for (format, expected) in [
            ("html", export_html_report(&meeting).unwrap()),
            ("obsidian", export_obsidian_markdown(&meeting).unwrap()),
        ] {
            let out = root.path().join(format);
            let args = [
                "export",
                meeting.path().to_str().unwrap(),
                "--format",
                format,
                "--out",
                out.to_str().unwrap(),
            ];
            run(Args::try_parse_from(args).unwrap()).unwrap();
            assert_eq!(std::fs::read_to_string(&out).unwrap(), expected);
            assert!(run(Args::try_parse_from(args).unwrap()).is_err());
        }
        for include in [false, true] {
            let vault = root.path().join(format!("vault-{include}"));
            let mut args = vec![
                "export",
                "--library",
                library.root().to_str().unwrap(),
                "--batch-folder",
                "Team",
                "--out-dir",
                vault.to_str().unwrap(),
            ];
            if include {
                args.extend(["--include-local", "--format", "obsidian"]);
            }
            run(Args::try_parse_from(args).unwrap()).unwrap();
            let index = std::fs::read_to_string(vault.join("INDEX.md")).unwrap();
            assert_eq!(index.contains("Demo"), include);
        }
    }

    #[test]
    fn managed_policy_blocks_known_sync_locations() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("OneDrive/reports/note.md");
        check_destination(&ManagedPolicy::default(), &destination).unwrap();
        for policy in [
            ManagedPolicy {
                force_local_mode: Some(true),
                ..Default::default()
            },
            ManagedPolicy {
                disable_cloud_sync: Some(true),
                ..Default::default()
            },
        ] {
            assert!(check_destination(&policy, &destination).is_err());
            check_destination(&policy, &root.path().join("local/report.html")).unwrap();
        }
    }

    #[test]
    fn requires_one_export_type_and_valid_audio_channel() {
        for args in [
            vec!["export", "dir"],
            vec!["export", "dir", "--format", "txt", "--audio", "wav"],
            vec!["export", "dir", "--format", "txt", "--channel", "mic"],
            vec!["export", "dir", "--audio", "mp3"],
            vec!["export", "dir", "--audio", "wav", "--channel", "other"],
        ] {
            assert!(Args::try_parse_from(&args).is_err(), "{args:?}");
        }
        for channel in ["all", "system", "mic"] {
            let args =
                Args::try_parse_from(["export", "dir", "--audio", "wav", "--channel", channel])
                    .unwrap();
            assert_eq!(args.channel.as_deref(), Some(channel));
        }
    }
}
