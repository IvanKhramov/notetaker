use super::{model_download, verify};
use anyhow::{Context, Result, ensure};
use notetaker_runtime::gpu_addon::is_installed;
#[cfg(all(windows, feature = "addon-download"))]
use notetaker_runtime::gpu_addon::{ID, VERSION};
use std::{
    fs::{self, File, OpenOptions},
    path::Path,
};

#[cfg(all(windows, feature = "addon-download"))]
const ARCHIVE: &str = "notetaker-gpu-addon-windows-x64-cuda13-v1.zip";
#[cfg(all(windows, feature = "addon-download"))]
const URL: &str = concat!(
    "https://github.com/IvanKhramov/notetaker/releases/download/gpu-addon-cuda13-v1/",
    "notetaker-gpu-addon-windows-x64-cuda13-v1.zip"
);
#[cfg(all(windows, feature = "addon-download"))]
const SIZE: u64 = 1_188_485_164;
#[cfg(all(windows, feature = "addon-download"))]
const SHA256: &str = "a6a042d0346b4da9e8133be9ff8577e4b9874a9005f5c353a6ebca70cd5d57f0";

#[cfg(all(windows, feature = "addon-download"))]
pub fn plan() -> Result<()> {
    let target = notetaker_runtime::gpu_addon::directory().context("Нет папки данных Notetaker")?;
    let ready = u8::from(is_installed(&target));
    println!("NOTETAKER_DOWNLOAD_PLAN {ID}/{ARCHIVE} {SIZE} {ready}");
    Ok(())
}

#[cfg(all(windows, feature = "addon-download"))]
pub fn download() -> Result<()> {
    let target = notetaker_runtime::gpu_addon::directory().context("Нет папки данных Notetaker")?;
    let root = target.parent().context("Нет папки для CUDA-дополнения")?;
    fs::create_dir_all(root)?;
    let _lock = model_download::lock(root, VERSION)?;
    if is_installed(&target) {
        return Ok(());
    }
    let partial = root.join(format!(".{VERSION}.zip.partial"));
    model_download::download(
        URL,
        &partial,
        SIZE,
        &format!("{ID}/{ARCHIVE}"),
        std::time::Duration::from_secs(30),
    )?;
    install(&partial, &target, VERSION, SIZE, SHA256)?;
    fs::remove_file(partial)?;
    eprintln!("NOTETAKER_MODEL_INSTALLED {ID}");
    Ok(())
}

fn install(archive: &Path, target: &Path, id: &str, size: u64, sha256: &str) -> Result<()> {
    let mut file = File::open(archive)?;
    if let Err(error) = verify(&mut file, size, sha256, "CUDA addon") {
        drop(file);
        model_download::discard_corrupt(archive)?;
        return Err(error);
    }
    let root = target.parent().context("Нет папки для CUDA-дополнения")?;
    let staging = model_download::staging(root, id)?;
    let mut zip = zip::ZipArchive::new(file)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let name = entry
            .enclosed_name()
            .context("Небезопасный путь в CUDA ZIP")?;
        ensure!(
            entry.is_file()
                && !entry.is_symlink()
                && name.components().count() == 1
                && !name
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "Недопустимая запись в CUDA ZIP"
        );
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staging.join(name))?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
    }
    ensure!(is_installed(&staging), "В CUDA ZIP неполный рантайм");
    model_download::install(&staging, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_runtime::gpu_addon::MANIFEST;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    #[test]
    fn only_installs_a_zip_matching_the_pinned_sha() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("addon.zip");
        let target = root.path().join("test");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        for name in [MANIFEST, "onnxruntime.dll", "sherpa-onnx-c-api.dll"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"test runtime").unwrap();
        }
        zip.finish().unwrap();
        let bytes = fs::read(&archive).unwrap();
        assert!(install(&archive, &target, "test", bytes.len() as u64, "wrong").is_err());
        assert!(!target.exists());
        assert!(!archive.exists());
        fs::write(&archive, &bytes).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        install(&archive, &target, "test", bytes.len() as u64, &sha256).unwrap();
        assert_eq!(fs::read(target.join(MANIFEST)).unwrap(), b"test runtime");
    }
}
