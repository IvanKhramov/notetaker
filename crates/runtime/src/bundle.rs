//! Offline model bundles. SHA-256 checks integrity; distribute the manifest
//! through a trusted channel, especially for custom models and executables.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::{NamedTempFile, TempPath};

pub const MANIFEST_FILE: &str = "models-manifest.json";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    pub schema_version: u32,
    /// Unix timestamp in seconds.
    pub created_at: String,
    pub files: Vec<BundleEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    pub rel_path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Default, Serialize)]
pub struct VerificationReport {
    pub verified: Vec<String>,
    pub mismatched: Vec<String>,
    pub missing: Vec<String>,
    /// With no manifest these files have no built-in reference digest.
    pub unexpected: Vec<String>,
    pub total_bytes: u64,
}

impl VerificationReport {
    pub fn ensure_valid(&self) -> Result<()> {
        let mut errors = Vec::new();
        for (label, paths) in [
            ("не совпадает SHA-256 или размер", &self.mismatched),
            ("отсутствуют", &self.missing),
            ("нет в списке проверки", &self.unexpected),
        ] {
            if !paths.is_empty() {
                errors.push(format!("{label}: {}", paths.join(", ")));
            }
        }
        ensure!(
            errors.is_empty(),
            "Проверка моделей не пройдена: {}",
            errors.join("; ")
        );
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct ImportReport {
    pub imported: usize,
    pub total_bytes: u64,
}

// The downloaders depend on runtime, so we cannot import their catalogs here.
// Keep these in sync with asr-worker/src/models.rs and core/src/embedding.rs.
const PINS: &[(&str, &str)] = &[
    (
        "gigaam-v3/encoder.int8.onnx",
        "369f35a71bf288d3b8e0391fabd8dba5f2314088d440bca474056b7b4b6e66bf",
    ),
    (
        "gigaam-v3/decoder.onnx",
        "38fc7475443ea2a26f63211ca350f73ac50fff824ab7a3876ee2bd610c53bbc4",
    ),
    (
        "gigaam-v3/joiner.onnx",
        "602ff7017a93311aad34df1437c8d7f49911353c13d6eae7a6ee7b041339465c",
    ),
    (
        "gigaam-v3/tokens.txt",
        "39abae20e692998290c574e606f11a9edef2902a1995463fcff63d1490cf22b7",
    ),
    (
        "parakeet-v3/encoder.int8.onnx",
        "acfc2b4456377e15d04f0243af540b7fe7c992f8d898d751cf134c3a55fd2247",
    ),
    (
        "parakeet-v3/decoder.int8.onnx",
        "179e50c43d1a9de79c8a24149a2f9bac6eb5981823f2a2ed88d655b24248db4e",
    ),
    (
        "parakeet-v3/joiner.int8.onnx",
        "3164c13fc2821009440d20fcb5fdc78bff28b4db2f8d0f0b329101719c0948b3",
    ),
    (
        "parakeet-v3/tokens.txt",
        "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    ),
    (
        "silero-vad/silero_vad.onnx",
        "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    ),
    (
        "whisper-tiny/tiny-encoder.int8.onnx",
        "d24fb083ae3b1041fc24e97971d60e280c9342201fbb67b0ab428a8b4a51a434",
    ),
    (
        "whisper-tiny/tiny-decoder.int8.onnx",
        "d2fece8dd42771f1df975c6c0445770d0c292bf7547c2cae04a6c0cc57540925",
    ),
    (
        "pyannote-3.0/model.int8.onnx",
        "d582f4b4c6b48205de7e0643c57df0df5615a3c176189be3fc461e9d18827b5d",
    ),
    (
        "pyannote-3.0/LICENSE",
        "14d7016ad68e7394d6e6b78d96cc2ae431c905287b89674cfdf021e79e62b8ba",
    ),
    (
        "eres2net-base/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
        "1a331345f04805badbb495c775a6ddffcdd1a732567d5ec8b3d5749e3c7a5e4b",
    ),
    (
        "llama-server/llama-b12292-bin-macos-arm64.tar.gz",
        "94b860a529a64aecfe20c4b9ccb9ca6fb4cf9126b019f3380ee02d7951ca11ef",
    ),
    (
        "llama-server/llama-b12292-bin-win-cpu-x64.zip",
        "12017843d67f560ce1bacf771dccdb189ff651a2dde684cbb49634c29df5b751",
    ),
    (
        "llama-server/llama-b12292-bin-ubuntu-x64.tar.gz",
        "ffaf53f17a4601493e6ffb5869c9f0c7d400bb7e124fe0096eee3b65a5862568",
    ),
    (
        "qwen3.5-4b/Qwen3.5-4B-Q4_K_M.gguf",
        "00fe7986ff5f6b463e62455821146049db6f9313603938a70800d1fb69ef11a4",
    ),
    (
        "multilingual-e5-small/model.onnx",
        "f80102d3f2a1229f387d3c81909990d8945513e347b0eab049f7de3c6f98c193",
    ),
    (
        "multilingual-e5-small/tokenizer.json",
        "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
    ),
];

fn pinned_sha256(path: &str) -> Option<&'static str> {
    PINS.iter()
        .find_map(|(name, hash)| name.eq_ignore_ascii_case(path).then_some(*hash))
}

// Infer only installed sets. The llama.cpp archives are platform alternatives.
fn missing_pins(paths: &BTreeSet<String>) -> BTreeSet<String> {
    let present: BTreeSet<_> = paths.iter().map(|p| p.to_ascii_lowercase()).collect();
    let installed: BTreeSet<_> = PINS
        .iter()
        .filter(|(path, _)| present.contains(&path.to_ascii_lowercase()))
        .filter_map(|(path, _)| path.split_once('/').map(|(dir, _)| dir))
        .collect();
    let mut missing = BTreeSet::new();
    for &(path, _) in PINS {
        let (model, _) = path.split_once('/').expect("model/file pin");
        if model != crate::local_llm::SERVER_ID
            && installed.contains(model)
            && !present.contains(&path.to_ascii_lowercase())
        {
            missing.insert(path.to_owned());
        }
    }
    missing
}

fn transient(name: &str) -> bool {
    name.starts_with('.')
        && [".part", ".staging", ".lock"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn validate_path(path: &str) -> Result<()> {
    // Use the same slash-separated format on every OS, including Windows.
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
                && !part.chars().any(char::is_control)
                && !matches!(stem.as_str(), "NUL" | "CON" | "AUX" | "PRN")
                && !matches!(
                    stem.as_bytes(),
                    [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
                ),
            "Недопустимый путь в комплекте: {path:?}"
        );
    }
    let first = path.split('/').next().unwrap_or_default();
    ensure!(
        !first.eq_ignore_ascii_case(MANIFEST_FILE) && !transient(first),
        "Зарезервированный путь: {path}"
    );
    Ok(())
}

impl BundleManifest {
    pub fn read(path: &Path) -> Result<Self> {
        let file = open_regular(path)
            .with_context(|| format!("Не удалось открыть манифест {}", path.display()))?;
        let manifest: Self = serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("Некорректный манифест {}", path.display()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == SCHEMA_VERSION,
            "Неизвестная версия манифеста: {}",
            self.schema_version
        );
        ensure!(!self.files.is_empty(), "В манифесте нет моделей");
        let mut seen = BTreeSet::new();
        for entry in &self.files {
            let path = &entry.rel_path;
            validate_path(path)?;
            ensure!(
                seen.insert(path.to_lowercase()),
                "Повтор пути в манифесте: {path}"
            );
            ensure!(
                entry.sha256.len() == 64 && entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "Некорректный SHA-256: {path}"
            );
        }
        for path in &seen {
            for (i, _) in path.match_indices('/') {
                ensure!(
                    !seen.contains(&path[..i]),
                    "Файл указан как каталог: {path}"
                );
            }
        }
        Ok(())
    }
}

fn metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT (includes junctions)
    };
    #[cfg(not(windows))]
    let is_link = meta.is_symlink();
    if is_link {
        return Err(io::Error::other(format!(
            "Ссылки запрещены: {}",
            path.display()
        )));
    }
    Ok(meta)
}

fn open_regular(path: &Path) -> Result<File> {
    ensure!(
        metadata(path)?.is_file(),
        "Ожидался обычный файл: {}",
        path.display()
    );
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Файл изменился: {}",
        path.display()
    );
    Ok(file)
}

fn files(root: &Path, allow_download_state: bool) -> Result<BTreeSet<String>> {
    ensure!(
        metadata(root)?.is_dir(),
        "Ожидался каталог: {}",
        root.display()
    );
    let mut result = BTreeSet::new();
    let mut pending = vec![String::new()];
    while let Some(prefix) = pending.pop() {
        for child in fs::read_dir(root.join(&prefix))? {
            let child = child?;
            let meta = metadata(&child.path())?;
            let name = child
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Имя файла не в UTF-8"))?;
            if prefix.is_empty()
                && ((allow_download_state && transient(&name))
                    || (name == MANIFEST_FILE && meta.is_file()))
            {
                continue;
            }
            let path = format!("{prefix}{name}");
            validate_path(&path)?;
            if meta.is_dir() {
                pending.push(format!("{path}/"));
            } else {
                ensure!(meta.is_file(), "Ожидался обычный файл: {path}");
                result.insert(path);
            }
        }
    }
    Ok(result)
}

fn digest(root: &Path, path: &str, mut output: impl Write) -> Result<BundleEntry> {
    check_path(root, path, true)?;
    let mut file =
        open_regular(&root.join(path)).with_context(|| format!("Не удалось открыть {path}"))?;
    let mut hash = Sha256::new();
    let mut size_bytes = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
        size_bytes += n as u64;
    }
    Ok(BundleEntry {
        rel_path: path.into(),
        size_bytes,
        sha256: format!("{:x}", hash.finalize()),
    })
}

pub fn verify_models_dir(
    models_dir: &Path,
    manifest: Option<&BundleManifest>,
) -> Result<VerificationReport> {
    verify_files(models_dir, manifest, files(models_dir, true)?)
}

fn verify_files(
    models_dir: &Path,
    manifest: Option<&BundleManifest>,
    paths: BTreeSet<String>,
) -> Result<VerificationReport> {
    let mut expected = BTreeMap::new();
    if let Some(manifest) = manifest {
        manifest.validate()?;
        for entry in &manifest.files {
            expected.insert(entry.rel_path.as_str(), entry);
        }
    }
    let mut report = VerificationReport::default();
    let mut missing = missing_pins(&paths);
    for path in paths {
        let actual = digest(models_dir, &path, io::sink())?;
        report.total_bytes += actual.size_bytes;
        let reference = expected.remove(path.as_str());
        let pin = pinned_sha256(&path);
        if pin.is_some_and(|hash| hash != actual.sha256)
            || reference.is_some_and(|entry| {
                entry.size_bytes != actual.size_bytes
                    || !entry.sha256.eq_ignore_ascii_case(&actual.sha256)
            })
        {
            report.mismatched.push(path);
        } else if reference.is_none() && (manifest.is_some() || pin.is_none()) {
            report.unexpected.push(path);
        } else {
            report.verified.push(path);
        }
    }
    missing.extend(expected.into_keys().map(String::from));
    report.missing = missing.into_iter().collect();
    Ok(report)
}

// Resolve existing ancestors first, without creating a nested target during preflight.
fn destination(source: &Path, target: &Path) -> Result<PathBuf> {
    ensure!(!target.as_os_str().is_empty(), "Пустой путь назначения");
    let source = source.canonicalize()?;
    let absolute = std::path::absolute(target)?;
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        match metadata(ancestor) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "Ожидался каталог: {}", ancestor.display());
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tail.push(
                    ancestor
                        .file_name()
                        .context("Некорректный путь назначения")?,
                );
                ancestor = ancestor.parent().context("Нет родительского каталога")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut resolved = ancestor.canonicalize()?;
    resolved.extend(tail.into_iter().rev());
    ensure!(
        !resolved.starts_with(&source) && !source.starts_with(&resolved),
        "Каталоги моделей и комплекта не должны совпадать или быть вложенными"
    );
    Ok(resolved)
}

// Check the entire path, including intermediate directories and dangling links.
// Missing components are fine during destination preflight.
fn check_path(root: &Path, path: &str, overwrite: bool) -> Result<()> {
    match metadata(root) {
        Ok(meta) => ensure!(meta.is_dir(), "Ожидался каталог: {}", root.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let mut current = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        match metadata(&current) {
            Ok(meta) if parts.peek().is_some() => {
                ensure!(meta.is_dir(), "Ожидался каталог: {}", current.display());
            }
            Ok(meta) => {
                ensure!(meta.is_file(), "Ожидался обычный файл: {path}");
                ensure!(
                    overwrite,
                    "Файл уже существует: {path}. Для замены укажите --overwrite"
                );
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn stage(source: &Path, target: &Path, path: &str) -> Result<(TempPath, BundleEntry)> {
    check_path(target, path, true)?;
    let dest = target.join(path);
    let parent = dest.parent().context("Нет родительского каталога")?;
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    let entry = digest(source, path, &mut temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Preserve executability for the local AI server, never setuid/setgid.
        if metadata(&source.join(path))?.permissions().mode() & 0o111 != 0 {
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    temp.as_file().sync_all()?;
    Ok((temp.into_temp_path(), entry))
}

fn publish(temp: TempPath, root: &Path, path: &str, overwrite: bool) -> Result<()> {
    check_path(root, path, overwrite)?;
    let dest = root.join(path);
    if overwrite {
        temp.persist(&dest)
    } else {
        temp.persist_noclobber(&dest)
    }
    .with_context(|| format!("Не удалось сохранить {}", dest.display()))?;
    Ok(())
}

pub fn export_model_bundle(
    models_dir: &Path,
    out_dir: &Path,
    overwrite: bool,
) -> Result<BundleManifest> {
    let target = destination(models_dir, out_dir)?;
    let paths = files(models_dir, true)?;
    ensure!(!paths.is_empty(), "В каталоге нет файлов моделей");
    let missing = missing_pins(&paths);
    ensure!(
        missing.is_empty(),
        "Отсутствуют файлы моделей: {}",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    );
    if target.try_exists()? {
        let existing = files(&target, false)?;
        if let Some(extra) = existing.difference(&paths).next() {
            bail!("В каталоге экспорта есть посторонний файл: {extra}. Выберите пустой каталог");
        }
    }
    check_path(&target, MANIFEST_FILE, overwrite)?;
    for path in &paths {
        check_path(&target, path, overwrite)?;
    }
    let mut manifest = BundleManifest {
        schema_version: SCHEMA_VERSION,
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_string(),
        files: Vec::new(),
    };
    let mut staged = Vec::new();
    for path in paths {
        let (temp, entry) = stage(models_dir, &target, &path)?;
        ensure!(
            pinned_sha256(&path).is_none_or(|hash| hash == entry.sha256),
            "Не совпадает SHA-256: {path}"
        );
        staged.push(temp);
        manifest.files.push(entry);
    }
    manifest.validate()?;
    let mut json = NamedTempFile::new_in(&target)?;
    serde_json::to_writer_pretty(&mut json, &manifest)?;
    json.as_file().sync_all()?;
    for (temp, entry) in staged.into_iter().zip(&manifest.files) {
        publish(temp, &target, &entry.rel_path, overwrite)?;
    }
    publish(json.into_temp_path(), &target, MANIFEST_FILE, overwrite)?;
    Ok(manifest)
}

pub fn import_model_bundle(
    bundle_dir: &Path,
    models_dir: &Path,
    overwrite: bool,
) -> Result<ImportReport> {
    ensure!(metadata(bundle_dir)?.is_dir(), "Ожидался каталог комплекта");
    let manifest = BundleManifest::read(&bundle_dir.join(MANIFEST_FILE))?;
    let report = verify_files(bundle_dir, Some(&manifest), files(bundle_dir, false)?)?;
    report.ensure_valid()?;

    let target = destination(bundle_dir, models_dir)?;
    for entry in &manifest.files {
        check_path(&target, &entry.rel_path, overwrite)?;
    }
    // Rehash bytes during the copy in case the removable source changed
    // between verification and staging. Publish only after all files match.
    let mut staged = Vec::new();
    for entry in &manifest.files {
        let (temp, copied) = stage(bundle_dir, &target, &entry.rel_path)?;
        ensure!(
            entry.size_bytes == copied.size_bytes
                && entry.sha256.eq_ignore_ascii_case(&copied.sha256),
            "Файл изменился при копировании: {}",
            entry.rel_path
        );
        staged.push(temp);
    }
    for (temp, entry) in staged.into_iter().zip(&manifest.files) {
        publish(temp, &target, &entry.rel_path, overwrite)?;
    }
    Ok(ImportReport {
        imported: manifest.files.len(),
        total_bytes: report.total_bytes,
    })
}

#[test]
fn pins_match_downloader_catalogs() {
    let catalogs = [
        include_str!("../../asr-worker/src/models.rs"),
        include_str!("../../core/src/embedding.rs"),
    ];
    let hashes: BTreeSet<_> = catalogs
        .iter()
        .map(|s| s.split("#[cfg(test)]").next().unwrap())
        .flat_map(|s| s.split('"'))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    assert_eq!(hashes, PINS.iter().map(|(_, hash)| *hash).collect());
}
