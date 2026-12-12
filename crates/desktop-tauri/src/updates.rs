//! Desktop self-updater: verified Inno Setup handoff on Windows, DMG link on macOS.
use anyhow::Result;
use notetaker_runtime::diagnostics;
use serde::Serialize;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Serialize)]
pub struct UpdateAvailable {
    pub version: String,
    pub tag: String,
    pub highlights: Vec<String>,
    pub notes_url: String,
    pub can_auto_install: bool,
    pub download_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateCheck {
    pub current_version: String,
    pub available: Option<UpdateAvailable>,
}

#[allow(dead_code)]
pub enum InstallOutcome {
    RelaunchAfterExit(String),
    OpenedManual(String),
}

pub fn current_version() -> &'static str {
    CURRENT_VERSION
}

pub fn previous_update_failure() -> Option<String> {
    let logs = diagnostics::directory()?;
    let flag = logs.join("update-failed.flag");
    if !flag.is_file() {
        return None;
    }
    let failure = std::fs::read_to_string(&flag).unwrap_or_default();
    let code = failure
        .trim()
        .strip_prefix("code=")
        .and_then(|c| c.parse::<i32>().ok());
    let reason = match code {
        Some(7) => {
            "Не удалось закрыть работающее приложение. Завершите запись и обработку, закройте приложение и повторите установку."
        }
        Some(2 | 5) => "Установка отменена. Повторите установку вручную со страницы релиза.",
        _ if failure.starts_with("spawn_error=") => {
            "Не удалось запустить установщик. Повторите установку вручную со страницы релиза."
        }
        _ => "Повторите установку вручную со страницы релиза.",
    };
    let code = code
        .map(|c| format!(" Код установщика: {c}."))
        .unwrap_or_default();
    let _ = std::fs::remove_file(flag);
    Some(format!(
        "Не удалось установить обновление.{code} {reason} Лог: {}",
        logs.join("installer-update.log").display()
    ))
}

#[cfg(any(windows, target_os = "macos"))]
fn http_client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(concat!("notetaker/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()?)
}

#[cfg(any(windows, target_os = "macos"))]
fn fetch_latest_release() -> Result<notetaker_runtime::update::Release> {
    use std::io::Read;
    let response = http_client()?
        .get("https://api.github.com/repos/IvanKhramov/notetaker/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(20))
        .send()?
        .error_for_status()?;
    let mut text = String::new();
    response.take(1024 * 1024).read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

#[cfg(windows)]
pub fn check() -> Result<UpdateCheck> {
    let release = fetch_latest_release()?;
    let available = if release.newer_than(CURRENT_VERSION)? && release.assets().is_ok() {
        Some(UpdateAvailable {
            version: release.tag_name.trim_start_matches('v').to_owned(),
            tag: release.tag_name.clone(),
            highlights: release.highlights(),
            notes_url: release.notes_url(),
            can_auto_install: true,
            download_url: None,
        })
    } else {
        None
    };
    Ok(UpdateCheck {
        current_version: CURRENT_VERSION.into(),
        available,
    })
}

#[cfg(target_os = "macos")]
pub fn check() -> Result<UpdateCheck> {
    let release = fetch_latest_release()?;
    let available = if release.newer_than(CURRENT_VERSION)?
        && let Ok(dmg) = release.dmg()
    {
        Some(UpdateAvailable {
            version: release.tag_name.trim_start_matches('v').to_owned(),
            tag: release.tag_name.clone(),
            highlights: release.highlights(),
            notes_url: release.notes_url(),
            can_auto_install: false,
            download_url: Some(dmg.browser_download_url.clone()),
        })
    } else {
        None
    };
    Ok(UpdateCheck {
        current_version: CURRENT_VERSION.into(),
        available,
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn check() -> Result<UpdateCheck> {
    Ok(UpdateCheck {
        current_version: CURRENT_VERSION.into(),
        available: None,
    })
}

#[cfg(windows)]
pub fn cleanup_finished() {
    std::thread::spawn(|| {
        let Ok(root) = update_directory() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir())
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("notetaker-update-")
                && entry.path().join("finished").is_file()
            {
                for _ in 0..5 {
                    if std::fs::remove_dir_all(entry.path()).is_ok() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            }
        }
    });
}

#[cfg(not(windows))]
pub fn cleanup_finished() {}

#[cfg(windows)]
fn update_directory() -> Result<std::path::PathBuf> {
    use anyhow::Context;
    diagnostics::directory()
        .and_then(|p| p.parent().map(|p| p.join("updates")))
        .context("Нет каталога обновлений")
}

#[cfg(windows)]
pub fn install_and_prepare() -> Result<InstallOutcome> {
    use anyhow::{Context, ensure};
    use notetaker_runtime::{paths, update};
    use std::{
        fs::{self, File},
        io::Read,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    const MAX_INSTALLER: u64 = 1024 * 1024 * 1024;
    let started = Instant::now();
    let release = fetch_latest_release()?;
    ensure!(
        release.newer_than(CURRENT_VERSION)?,
        "Установлена последняя версия {CURRENT_VERSION}."
    );
    let executable = paths::executable()?;
    let install = executable
        .parent()
        .context("Нет каталога установки")?
        .to_owned();
    let root = update_directory()?;
    fs::create_dir_all(&root)?;
    let directory = tempfile::Builder::new()
        .prefix("notetaker-update-")
        .tempdir_in(root)?;
    // Copy the installed CLI helper, never an unverified downloaded executable.
    fs::copy(
        install.join("notetaker.exe"),
        directory.path().join("notetaker-updater.exe"),
    )?;
    let (installer, checksum) = release.assets()?;
    let client = http_client()?;
    let mut checksum_text = String::new();
    client
        .get(&checksum.browser_download_url)
        .send()?
        .error_for_status()?
        .take(4096)
        .read_to_string(&mut checksum_text)?;
    if let Some(key) = update::SIGNING_KEY {
        let mut signature = String::new();
        client
            .get(&release.signature(checksum)?.browser_download_url)
            .send()?
            .error_for_status()?
            .take(1024)
            .read_to_string(&mut signature)?;
        update::verify_signature(key, checksum_text.as_bytes(), &signature)?;
    }
    let mut response = client
        .get(&installer.browser_download_url)
        .send()?
        .error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|n| n <= MAX_INSTALLER),
        "Слишком большой установщик"
    );
    let setup_path = directory.path().join("setup.exe");
    let mut setup = File::create(&setup_path)?;
    let bytes = std::io::copy(&mut (&mut response).take(MAX_INSTALLER + 1), &mut setup)?;
    ensure!(bytes <= MAX_INSTALLER, "Слишком большой установщик");
    drop(setup);
    update::verify_sha256(&setup_path, &checksum_text, &installer.name)?;
    diagnostics::event(&format!(
        "update prepared duration_ms={}",
        started.elapsed().as_millis()
    ));

    let ready_file = directory.path().join("ready");
    let mut command = Command::new(directory.path().join("notetaker-updater.exe"));
    command
        .arg("self-update-apply")
        .arg("--parent-pid")
        .arg(std::process::id().to_string())
        .arg("--install")
        .arg(&install)
        .arg("--ready-file")
        .arg(&ready_file)
        .arg("--installer")
        .arg(&setup_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command.spawn()?;
    if let Some(stderr) = child.stderr.take() {
        diagnostics::capture_stderr(stderr);
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let running = matches!(child.try_wait(), Ok(None));
        if !running {
            let _ = child.wait();
            anyhow::bail!("Обновление не запустилось. Повторите позже.");
        }
        if ready_file.is_file() {
            let _ = directory.keep();
            return Ok(InstallOutcome::RelaunchAfterExit(
                "Обновление подготовлено. Приложение перезапустится.".into(),
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Обновление не ответило вовремя. Повторите позже.");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(target_os = "macos")]
pub fn install_and_prepare() -> Result<InstallOutcome> {
    let release = fetch_latest_release()?;
    anyhow::ensure!(
        release.newer_than(CURRENT_VERSION)?,
        "Установлена последняя версия {CURRENT_VERSION}."
    );
    let dmg = release.dmg()?;
    notetaker_runtime::unix::open_url(&dmg.browser_download_url)?;
    Ok(InstallOutcome::OpenedManual(
        "Открыта загрузка DMG. Закройте notetaker (⌘Q) и перетащите новую версию в Applications."
            .into(),
    ))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn install_and_prepare() -> Result<InstallOutcome> {
    anyhow::bail!("Автообновление доступно только в Windows и macOS.")
}
