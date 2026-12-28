//! Embedded Chrome/Edge MV3 companion extension extractor and ZIP exporter.
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};
use tempfile::NamedTempFile;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Runtime files of the optional Chrome/Edge MV3 companion extension.
/// Excludes development tests, README and package metadata.
pub const BUNDLED_EXTENSION_FILES: &[(&str, &[u8])] = &[
    (
        "manifest.json",
        include_bytes!("../../../extensions/chrome-mv3/manifest.json"),
    ),
    (
        "src/attribution.js",
        include_bytes!("../../../extensions/chrome-mv3/src/attribution.js"),
    ),
    (
        "src/background.js",
        include_bytes!("../../../extensions/chrome-mv3/src/background.js"),
    ),
    (
        "src/content.js",
        include_bytes!("../../../extensions/chrome-mv3/src/content.js"),
    ),
    (
        "src/dsp.js",
        include_bytes!("../../../extensions/chrome-mv3/src/dsp.js"),
    ),
    (
        "src/offscreen.html",
        include_bytes!("../../../extensions/chrome-mv3/src/offscreen.html"),
    ),
    (
        "src/offscreen.js",
        include_bytes!("../../../extensions/chrome-mv3/src/offscreen.js"),
    ),
    (
        "src/outbox.js",
        include_bytes!("../../../extensions/chrome-mv3/src/outbox.js"),
    ),
    (
        "src/page-hook.js",
        include_bytes!("../../../extensions/chrome-mv3/src/page-hook.js"),
    ),
    (
        "src/popup.css",
        include_bytes!("../../../extensions/chrome-mv3/src/popup.css"),
    ),
    (
        "src/popup.html",
        include_bytes!("../../../extensions/chrome-mv3/src/popup.html"),
    ),
    (
        "src/popup.js",
        include_bytes!("../../../extensions/chrome-mv3/src/popup.js"),
    ),
    (
        "src/privacy-gate.js",
        include_bytes!("../../../extensions/chrome-mv3/src/privacy-gate.js"),
    ),
    (
        "src/tab-worklet.js",
        include_bytes!("../../../extensions/chrome-mv3/src/tab-worklet.js"),
    ),
];

const ZIP_ROOT_DIR: &str = "notetaker-chrome-extension";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionStatus {
    pub bundled_version: String,
    pub dir: PathBuf,
    pub extracted: bool,
    pub installed_version: Option<String>,
    pub up_to_date: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractReport {
    pub path: PathBuf,
    pub version: String,
    pub files_written: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZipExportReport {
    pub path: PathBuf,
    pub version: String,
    pub files_packed: usize,
    pub bytes_written: u64,
}

/// Version string declared in the bundled `manifest.json`.
pub fn bundled_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            parse_manifest_version(BUNDLED_EXTENSION_FILES[0].1)
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
        })
        .as_str()
}

/// Permanent per-user directory for the unpacked Chrome/Edge extension so its
/// path-derived Chromium extension ID remains stable across app updates.
pub fn default_extension_dir() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "notetaker")
        .context("Не удалось определить каталог данных приложения")?;
    Ok(dirs.data_local_dir().join("chrome-extension"))
}

/// Inspect an unpacked extension directory without following symlinks.
pub fn inspect_extension_dir(dir: &Path) -> ExtensionStatus {
    let bundled = bundled_version().to_string();
    let mut status = ExtensionStatus {
        bundled_version: bundled,
        dir: dir.to_path_buf(),
        extracted: false,
        installed_version: None,
        up_to_date: false,
    };

    let Ok(root_meta) = fs::symlink_metadata(dir) else {
        return status;
    };
    if !root_meta.file_type().is_dir() {
        return status;
    }
    if let Ok(src_meta) = fs::symlink_metadata(dir.join("src"))
        && !src_meta.file_type().is_dir()
    {
        return status;
    }

    let manifest_path = dir.join("manifest.json");
    if let Ok(meta) = fs::symlink_metadata(&manifest_path)
        && meta.file_type().is_file()
        && meta.len() <= MAX_MANIFEST_BYTES
        && let Ok(raw) = fs::read(&manifest_path)
    {
        status.installed_version = parse_manifest_version(&raw);
    }

    let mut all_present = true;
    let mut all_match = true;
    for &(rel, expected) in BUNDLED_EXTENSION_FILES {
        let target = dir.join(rel);
        let Ok(meta) = fs::symlink_metadata(&target) else {
            all_present = false;
            all_match = false;
            break;
        };
        if !meta.file_type().is_file() {
            all_present = false;
            all_match = false;
            break;
        }
        if meta.len() != expected.len() as u64 {
            all_match = false;
            continue;
        }
        if fs::read(&target).ok().as_deref() != Some(expected) {
            all_match = false;
        }
    }

    status.extracted = all_present;
    status.up_to_date = all_present && all_match;
    status
}

/// Extract the bundled MV3 extension into `dir`, atomically replacing its files
/// while refusing to traverse symlinks.
pub fn extract_extension_to(dir: &Path) -> Result<ExtractReport> {
    ensure_real_dir(dir)?;
    let src_dir = dir.join("src");
    ensure_real_dir(&src_dir)?;

    for &(rel, bytes) in BUNDLED_EXTENSION_FILES {
        validate_relative_path(rel)?;
        let target = dir.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            ensure!(
                meta.file_type().is_file(),
                "Нельзя перезаписать не-файл: {}",
                target.display()
            );
        }
        let parent = target
            .parent()
            .context("Некорректный путь файла расширения")?;
        ensure_real_dir(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&target)
            .map_err(|err| err.error)
            .with_context(|| format!("Не удалось записать {}", target.display()))?;
    }

    Ok(ExtractReport {
        path: dir.to_path_buf(),
        version: bundled_version().to_string(),
        files_written: BUNDLED_EXTENSION_FILES.len(),
    })
}

/// Write a ready-to-share ZIP archive containing `notetaker-chrome-extension/`
/// to `path`, refusing to overwrite an existing file.
pub fn write_extension_zip(path: &Path) -> Result<ZipExportReport> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("Укажите корректный путь для ZIP-архива")?;
    ensure_real_dir(parent)?;

    let mut temp = NamedTempFile::new_in(parent)?;
    {
        let mut zip = ZipWriter::new(temp.as_file_mut());
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o644);
        for &(rel, bytes) in BUNDLED_EXTENSION_FILES {
            validate_relative_path(rel)?;
            let entry = format!("{ZIP_ROOT_DIR}/{rel}");
            zip.start_file(entry, options)?;
            zip.write_all(bytes)?;
        }
        zip.finish()?;
    }
    temp.as_file().sync_all()?;
    let bytes_written = temp.as_file().metadata()?.len();
    temp.persist_noclobber(path).map_err(|err| err.error)?;

    Ok(ZipExportReport {
        path: path.to_path_buf(),
        version: bundled_version().to_string(),
        files_packed: BUNDLED_EXTENSION_FILES.len(),
        bytes_written,
    })
}

/// Save a non-overwriting ZIP archive of the extension into `dir` (typically Downloads).
pub fn write_extension_zip_in_dir(dir: &Path) -> Result<ZipExportReport> {
    ensure_real_dir(dir)?;
    let version = bundled_version();
    for attempt in 1..=99u32 {
        let filename = if attempt == 1 {
            format!("notetaker-chrome-extension-v{version}.zip")
        } else {
            format!("notetaker-chrome-extension-v{version}-{attempt}.zip")
        };
        let candidate = dir.join(filename);
        match write_extension_zip(&candidate) {
            Ok(report) => return Ok(report),
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == ErrorKind::AlreadyExists) =>
            {
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    bail!("Не удалось подобрать свободное имя для ZIP-архива расширения")
}

fn parse_manifest_version(bytes: &[u8]) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let version = doc.get("version")?.as_str()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

fn validate_relative_path(rel: &str) -> Result<()> {
    let path = Path::new(rel);
    ensure!(!path.is_absolute(), "Абсолютный путь недопустим: {rel}");
    for component in path.components() {
        ensure!(
            matches!(component, Component::Normal(_)),
            "Небезопасный путь внутри пакета расширения: {rel}"
        );
    }
    Ok(())
}

fn ensure_real_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_dir(),
                "Путь существует и не является обычной папкой: {}",
                dir.display()
            );
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .with_context(|| format!("Не удалось создать папку {}", dir.display()))?;
            let meta = fs::symlink_metadata(dir)?;
            ensure!(
                meta.file_type().is_dir(),
                "Не удалось проверить папку {}",
                dir.display()
            );
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use zip::ZipArchive;

    fn repo_extension_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/chrome-mv3")
    }

    #[test]
    fn bundled_files_match_repository_manifest_and_src_exactly() {
        let root = repo_extension_root();
        let mut disk_files = BTreeSet::new();
        disk_files.insert("manifest.json".to_string());
        for entry in fs::read_dir(root.join("src")).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            disk_files.insert(format!("src/{}", entry.file_name().to_string_lossy()));
        }

        let bundled_names: BTreeSet<String> = BUNDLED_EXTENSION_FILES
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect();
        assert_eq!(
            bundled_names, disk_files,
            "BUNDLED_EXTENSION_FILES must stay in sync with extensions/chrome-mv3/src"
        );
        for &(rel, bytes) in BUNDLED_EXTENSION_FILES {
            assert_eq!(bytes, fs::read(root.join(rel)).unwrap().as_slice(), "{rel}");
        }
        assert_eq!(bundled_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn extract_inspect_and_detect_outdated_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("chrome-extension");

        let before = inspect_extension_dir(&dir);
        assert!(!before.extracted);
        assert!(!before.up_to_date);
        assert!(before.installed_version.is_none());

        let report = extract_extension_to(&dir).unwrap();
        assert_eq!(report.files_written, BUNDLED_EXTENSION_FILES.len());
        assert_eq!(report.version, bundled_version());

        let after = inspect_extension_dir(&dir);
        assert!(after.extracted);
        assert!(after.up_to_date);
        assert_eq!(after.installed_version.as_deref(), Some(bundled_version()));

        // Modify one script to simulate an older extracted version.
        fs::write(dir.join("src/popup.js"), b"// old").unwrap();
        let stale = inspect_extension_dir(&dir);
        assert!(stale.extracted);
        assert!(!stale.up_to_date);

        // Re-extracting heals the folder in place.
        extract_extension_to(&dir).unwrap();
        assert!(inspect_extension_dir(&dir).up_to_date);
    }

    #[test]
    fn write_extension_zip_packs_clean_root_and_avoids_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let first = write_extension_zip_in_dir(tmp.path()).unwrap();
        let second = write_extension_zip_in_dir(tmp.path()).unwrap();
        assert_ne!(first.path, second.path);
        assert!(
            first
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".zip")
        );
        assert!(
            second
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("-2.zip")
        );
        assert_eq!(first.files_packed, BUNDLED_EXTENSION_FILES.len());
        assert!(first.bytes_written > 0);

        let file = fs::File::open(&first.path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), BUNDLED_EXTENSION_FILES.len());
        let mut manifest = String::new();
        std::io::Read::read_to_string(
            &mut archive
                .by_name("notetaker-chrome-extension/manifest.json")
                .unwrap(),
            &mut manifest,
        )
        .unwrap();
        assert!(manifest.contains(bundled_version()));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(extract_extension_to(&link).is_err());
        assert!(!inspect_extension_dir(&link).extracted);
    }
}
