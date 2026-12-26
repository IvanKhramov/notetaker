use std::path::PathBuf;

use anyhow::{Result, ensure};
use clap::Subcommand;
use notetaker_runtime::bundle::{
    BundleManifest, export_model_bundle, import_model_bundle, verify_models_dir,
};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
    /// Print a machine-readable report.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Check installed files against built-in SHA-256 pins and an optional manifest.
    Verify {
        #[arg(long, value_name = "PATH")]
        manifest: Option<PathBuf>,
    },
    /// Copy models to a portable directory with models-manifest.json.
    Export {
        out_dir: PathBuf,
        #[arg(long)]
        overwrite: bool,
    },
    /// Verify a bundle before installing its files.
    Import {
        bundle_dir: PathBuf,
        #[arg(long)]
        overwrite: bool,
    },
}

pub fn run(args: Args) -> Result<()> {
    let root = notetaker_core::embedding::models_dir()?;
    ensure!(!root.as_os_str().is_empty(), "Пустой путь к моделям");
    match args.command {
        Command::Verify { manifest } => {
            let manifest = manifest.as_deref().map(BundleManifest::read).transpose()?;
            let report = verify_models_dir(&root, manifest.as_ref())?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Проверено файлов: {}. Прочитано байт: {}",
                    report.verified.len(),
                    report.total_bytes
                );
            }
            if manifest.is_none() && !report.unexpected.is_empty() {
                eprintln!("Для файлов без встроенного SHA-256 укажите --manifest <путь>.");
            }
            report.ensure_valid()?;
            ensure!(!report.verified.is_empty(), "В каталоге нет файлов моделей");
        }
        Command::Export { out_dir, overwrite } => {
            let manifest = export_model_bundle(&root, &out_dir, overwrite)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                println!(
                    "Экспортировано файлов: {} в {}",
                    manifest.files.len(),
                    out_dir.display()
                );
            }
        }
        Command::Import {
            bundle_dir,
            overwrite,
        } => {
            let report = import_model_bundle(&bundle_dir, &root, overwrite)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Импортировано файлов: {} ({} байт) в {}",
                    report.imported,
                    report.total_bytes,
                    root.display()
                );
            }
        }
    }
    Ok(())
}
