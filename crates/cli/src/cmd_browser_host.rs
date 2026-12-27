//! Per-user Native Messaging registration and the stdio entry point.
use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use directories::BaseDirs;
use notetaker_pipeline::browser_ingest::{
    pending_browser_recordings, serve_native_messaging, validate_extension_id,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const HOST: &str = "com.notetaker.browser_bridge";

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
        #[arg(long, value_enum, default_value = "chrome")]
        browser: Browser,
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
}

#[derive(Clone, Copy, ValueEnum)]
enum Browser {
    Chrome,
    Edge,
    Chromium,
    All,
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
        } => install(&extension_id, browser, print),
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
    }
}

fn manifest(id: &str, exe: &Path) -> Result<String> {
    validate_extension_id(id)?;
    let exe = exe.to_str().context("host path is not UTF-8")?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "name": HOST, "description": "Notetaker browser recording bridge",
        "type": "stdio", "path": exe,
        "allowed_origins": [format!("chrome-extension://{id}/")]
    }))?)
}

fn destination(base: &BaseDirs, browser: Browser) -> PathBuf {
    let directory = match browser {
        Browser::Chrome if cfg!(target_os = "macos") => "Google/Chrome",
        Browser::Edge if cfg!(target_os = "macos") => "Microsoft Edge",
        Browser::Chromium if cfg!(target_os = "macos") => "Chromium",
        Browser::Chrome => "google-chrome",
        Browser::Edge => "microsoft-edge",
        Browser::Chromium => "chromium",
        Browser::All => unreachable!(),
    };
    let root = if cfg!(windows) {
        base.data_local_dir().join("Notetaker")
    } else {
        base.config_dir().to_owned()
    };
    root.join(directory)
        .join("NativeMessagingHosts")
        .join(format!("{HOST}.json"))
}

#[cfg(windows)]
fn register(browser: Browser, path: &Path, print: bool) -> Result<()> {
    let vendor = match browser {
        Browser::Chrome => r"Google\Chrome",
        Browser::Edge => r"Microsoft\Edge",
        Browser::Chromium => "Chromium",
        Browser::All => unreachable!(),
    };
    let key = format!(r"HKCU\Software\{vendor}\NativeMessagingHosts\{HOST}");
    if print {
        eprintln!(
            r#"reg.exe add "{key}" /ve /t REG_SZ /d "{}" /f"#,
            path.display()
        );
    } else {
        let status = std::process::Command::new("reg.exe")
            .args(["add", &key, "/ve", "/t", "REG_SZ", "/d"])
            .arg(path)
            .arg("/f")
            .status()?;
        anyhow::ensure!(status.success(), "reg.exe failed with {status}");
    }
    Ok(())
}

fn install(id: &str, browser: Browser, print: bool) -> Result<()> {
    let json = manifest(id, &std::env::current_exe()?)?;
    let base = BaseDirs::new().context("cannot locate user configuration directory")?;
    if print {
        println!("{json}");
    }
    let targets = match browser {
        Browser::All => &[Browser::Chrome, Browser::Edge, Browser::Chromium][..],
        _ => std::slice::from_ref(&browser),
    };
    for &browser in targets {
        let path = destination(&base, browser);
        if !print {
            fs::create_dir_all(path.parent().unwrap())?;
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            let mut file = fs::File::create_new(&temp)?;
            io::Write::write_all(&mut file, json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(temp, &path)?;
        }
        eprintln!("{}", path.display());
        #[cfg(windows)]
        register(browser, &path, print)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn native_manifest_and_browser_arguments() {
        let id = "abcdefghijklmnopabcdefghijklmnop";
        let exe = std::env::current_exe().unwrap();
        let doc: serde_json::Value = serde_json::from_str(&manifest(id, &exe).unwrap()).unwrap();
        assert_eq!(doc["name"], HOST);
        assert_eq!(doc["path"], exe.to_str().unwrap());
        assert_eq!(
            doc["allowed_origins"],
            serde_json::json!([format!("chrome-extension://{id}/")])
        );
        assert!(manifest("invalid", &exe).is_err());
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
