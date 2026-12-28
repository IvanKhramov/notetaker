//! Per-user Native Messaging registration and the stdio entry point.
use anyhow::Result;
use clap::Subcommand;
use notetaker_pipeline::browser_ingest::{
    HOST_BROWSERS, install_native_host_manifests, native_host_manifest, native_host_targets,
    pending_browser_recordings, serve_native_messaging,
};
use std::{io, path::PathBuf};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read Native Messaging v2 frames until stdin closes.
    Serve {
        #[arg(long)]
        library: Option<PathBuf>,
        #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true)]
        browser_args: Vec<std::ffi::OsString>,
    },
    /// Register this executable for one extension under the current user.
    Install {
        #[arg(long)]
        extension_id: String,
        #[arg(long, value_parser = HOST_BROWSERS, default_value = "chrome")]
        browser: String,
        /// Print the manifest and destinations without installing anything.
        #[arg(long)]
        print: bool,
    },
    /// Summarize retained browser packets for the selected library.
    Status {
        #[arg(long)]
        library: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Extract the bundled Chrome/Edge MV3 extension folder or ZIP archive.
    Extract {
        /// Target folder (or ZIP path when --zip is set). Defaults to the
        /// per-user chrome-extension folder.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Save a shareable ZIP archive instead of an unpacked folder.
        #[arg(long)]
        zip: bool,
    },
}

fn library_path(path: Option<PathBuf>) -> Result<PathBuf> {
    match path {
        Some(path) => Ok(path),
        None => Ok(notetaker_core::app_config::AppSettings::load()?.library),
    }
}

pub fn serve(library: Option<PathBuf>) -> Result<()> {
    serve_native_messaging(
        &library_path(library)?,
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

pub fn run(args: Args) -> Result<()> {
    match args.command {
        Command::Serve { library, .. } => serve(library),
        Command::Install {
            extension_id,
            browser,
            print,
        } => install(&extension_id, &browser, print),
        Command::Status { library, json } => {
            let state = pending_browser_recordings(&library_path(library)?)?;
            if json {
                println!("{}", serde_json::to_string(&state)?);
            } else {
                println!(
                    "Active recordings: {}\nPending packets: {}\nRetained bytes: {}",
                    state.active_recordings, state.pending_packets, state.total_bytes
                );
            }
            Ok(())
        }
        Command::Extract { out, zip } => extract(out, zip),
    }
}

fn extract(out: Option<PathBuf>, zip: bool) -> Result<()> {
    use notetaker_runtime::browser_extension::{
        default_extension_dir, extract_extension_to, write_extension_zip,
        write_extension_zip_in_dir,
    };
    if zip {
        let report = match out {
            Some(path)
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("zip")) =>
            {
                write_extension_zip(&path)?
            }
            Some(dir) => write_extension_zip_in_dir(&dir)?,
            None => write_extension_zip_in_dir(&std::env::current_dir()?)?,
        };
        println!("{}", report.path.display());
    } else {
        let dir = match out {
            Some(path) => path,
            None => default_extension_dir()?,
        };
        let report = extract_extension_to(&dir)?;
        println!("{}", report.path.display());
    }
    Ok(())
}

fn install(id: &str, browser: &str, print: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    if print {
        println!("{}", native_host_manifest(id, &exe)?);
        for target in native_host_targets(browser)? {
            eprintln!("{}", target.path.display());
            #[cfg(windows)]
            eprintln!(
                r#"reg.exe add "{}" /ve /t REG_SZ /d "{}" /f"#,
                target.registry_key,
                target.path.display()
            );
        }
    } else {
        for path in install_native_host_manifests(id, browser, &exe)? {
            eprintln!("{}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use notetaker_pipeline::browser_ingest::NATIVE_HOST_NAME;
    use std::path::Path;

    #[test]
    fn native_manifest_and_browser_arguments() {
        let id = "abcdefghijklmnopabcdefghijklmnop";
        let exe = std::env::current_exe().unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&native_host_manifest(id, &exe).unwrap()).unwrap();
        assert_eq!(doc["name"], NATIVE_HOST_NAME);
        assert_eq!(doc["path"], exe.to_str().unwrap());
        assert_eq!(
            doc["allowed_origins"],
            serde_json::json!([format!("chrome-extension://{id}/")])
        );
        assert!(native_host_manifest("invalid", &exe).is_err());
        for args in [
            vec!["chrome-extension://example/", "--parent-window=123"],
            vec!["--parent-window=0"],
        ] {
            let cli = crate::Args::try_parse_from(
                ["notetaker", "browser-host", "serve", "--library", "dir"]
                    .into_iter()
                    .chain(args),
            )
            .unwrap();
            assert!(matches!(cli.command, crate::Command::BrowserHost(Args {
                command: Command::Serve { library: Some(path), .. }
            }) if path == Path::new("dir")));
        }
    }
}
