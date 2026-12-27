use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use sha2::{Digest, Sha256};

use anyhow::{Context, Result, ensure};
use notetaker_asr_proto::{AsrClient, AudioInput, CancellationHandle, Provider, Segment};
use notetaker_capture::Channel;

use crate::AsrCalibration;

/// `start` must dispose of any old worker before starting its replacement.
/// Results already include `offset_ms`, just like the wire protocol.
pub trait Asr: Send + 'static {
    fn live_embedding_config(&self) -> Option<AsrConfig> {
        None
    }
    /// Run once after the transcript and any speaker turns are available.
    /// A replaced channel without timed words invalidates its old hypotheses.
    fn finish_final_pass(
        &self,
        meeting: &notetaker_core::Meeting,
        tracks: Vec<(Channel, Vec<Segment>)>,
        turns: &[notetaker_asr_proto::SpeakerTurn],
    ) -> Result<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        crate::cascade::finish(meeting, self.live_embedding_config(), tracks, turns)
    }
    fn start(&mut self) -> Result<()>;
    fn set_timeout(&mut self, _timeout: Duration) {}
    fn take_notice(&mut self) -> Option<String> {
        None
    }
    /// Bind before startup so even a worker blocked before Ready can be cancelled.
    fn set_cancellation_handle(&mut self, _cancel: CancellationHandle) {}
    fn cancellation_handle(&self) -> Option<notetaker_asr_proto::CancellationHandle> {
        None
    }
    fn diarize(
        &mut self,
        _wav: &std::path::Path,
        _speakers: Option<u32>,
        _embeddings: bool,
    ) -> Result<notetaker_asr_proto::Diarization> {
        anyhow::bail!("диаризация недоступна")
    }
    fn embed(
        &mut self,
        _wav: &std::path::Path,
        _ranges: Vec<notetaker_asr_proto::TimeRange>,
    ) -> Result<Vec<f32>> {
        anyhow::bail!("извлечение голоса недоступно")
    }
    fn transcribe(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset_ms: u64,
    ) -> Result<Vec<Segment>>;
    fn transcribe_with_progress(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset_ms: u64,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Vec<Segment>> {
        let result = self.transcribe(input, channel, offset_ms)?;
        progress(1.0);
        Ok(result)
    }
}

/// Keep the worker hypotheses for the pass without cloning token arrays into
/// the transcript, which retains its v1 segment shape.
pub(crate) fn convert_final(
    tracks: &mut Vec<(Channel, Vec<Segment>)>,
    mut segments: Vec<Segment>,
    channel: Channel,
) -> Vec<notetaker_core::Segment> {
    let mut raw = Vec::new();
    for s in &mut segments {
        if !s.words.is_empty() || !s.donor_words.is_empty() {
            raw.push(Segment {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                text: s.text.clone(),
                lang: s.lang.clone(),
                words: std::mem::take(&mut s.words),
                donor_words: std::mem::take(&mut s.donor_words),
                cascade: s.cascade,
            });
        }
    }
    // An empty track still identifies the channel replaced by this pass.
    tracks.push((channel, raw));
    crate::session::convert(segments, channel, notetaker_core::Source::Final)
}

#[test]
fn unworded_recovery_still_marks_the_replaced_channel() {
    let mut tracks = Vec::new();
    convert_final(
        &mut tracks,
        vec![Segment {
            text: "new".into(),
            ..Default::default()
        }],
        Channel::Mic,
    );
    assert!(matches!(tracks.as_slice(), [(Channel::Mic, words)] if words.is_empty()));
}

#[derive(Clone, Debug)]
pub struct AsrConfig {
    pub binary: PathBuf,
    pub model: String,
    pub provider: Provider,
    /// Zero selects min(physical cores, 8).
    pub num_threads: u32,
    pub timeout: Duration,
    pub vocabulary: notetaker_core::Vocabulary,
}

impl AsrConfig {
    /// NOTETAKER_ASR_BIN, a sibling of the executable (or its deps directory),
    /// then PATH. Models use the worker's NOTETAKER_MODELS_DIR/ProjectDirs policy.
    pub fn new(model: impl Into<String>) -> Result<Self> {
        let binary = if let Some(path) = std::env::var_os("NOTETAKER_ASR_BIN") {
            path.into()
        } else {
            let name = format!("notetaker-asr{}", std::env::consts::EXE_SUFFIX);
            let exe = notetaker_runtime::paths::executable()?;
            let sibling = exe.with_file_name(&name);
            let parent = exe.parent().and_then(|p| p.parent()).map(|p| p.join(&name));
            if sibling.is_file() {
                sibling
            } else if let Some(parent) = parent.filter(|p| p.is_file()) {
                parent
            } else {
                name.into()
            }
        };
        Ok(Self {
            binary,
            model: model.into(),
            provider: Provider::Auto,
            num_threads: 0,
            timeout: Duration::from_secs(300),
            vocabulary: notetaker_core::Vocabulary::default(),
        })
    }

    /// Optional addon workers never affect the portable CPU package. An explicit
    /// override is useful for testing a separate CUDA build.
    pub fn gpu_binary(&self) -> Option<PathBuf> {
        if !cfg!(windows) {
            return None;
        }
        resolve_gpu_binary(
            std::env::var_os("NOTETAKER_ASR_GPU_BIN").map(PathBuf::from),
            || {
                notetaker_runtime::paths::executable()
                    .ok()
                    .map(|exe| exe.with_file_name(notetaker_runtime::gpu_addon::BINARY))
            },
            notetaker_runtime::gpu_addon::directory(),
        )
    }

    /// `AsrClient` / `notetaker_runtime::process::spawn` enforces CREATE_NO_WINDOW on Windows.
    /// The GPU worker must acknowledge CUDA after model load.
    pub fn start_client(
        &self,
        command: impl FnMut(&std::path::Path) -> Command,
    ) -> Result<(AsrClient, Option<String>)> {
        self.start_client_cancellable(command, CancellationHandle::default())
    }

    pub fn start_client_cancellable(
        &self,
        command: impl FnMut(&Path) -> Command,
        cancel: CancellationHandle,
    ) -> Result<(AsrClient, Option<String>)> {
        let gpu = self.gpu_binary();
        let calibration = self.calibration_with_gpu(gpu.clone());
        self.start_client_with_gpu(gpu, calibration.as_ref(), command, cancel)
    }

    pub fn calibration(&self) -> Option<AsrCalibration> {
        self.calibration_with_gpu(self.gpu_binary())
    }

    fn calibration_with_gpu(&self, gpu: Option<PathBuf>) -> Option<AsrCalibration> {
        if self.provider != Provider::Auto
            || !matches!(self.model.as_str(), "auto" | "gigaam-v3" | "parakeet-v3")
        {
            return None;
        }
        let (binary, provider) = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            (self.binary.clone(), Provider::Coreml)
        } else {
            (gpu?, Provider::Cuda)
        };
        let dirs = directories::ProjectDirs::from("", "", "notetaker")?;
        Some(AsrCalibration::new(
            &dirs.data_local_dir().join("asr-calibration"),
            &self.model,
            binary,
            provider,
        ))
    }

    fn start_client_with_gpu(
        &self,
        gpu: Option<PathBuf>,
        calibration: Option<&AsrCalibration>,
        mut command: impl FnMut(&std::path::Path) -> Command,
        cancel: CancellationHandle,
    ) -> Result<(AsrClient, Option<String>)> {
        let load = |path: &std::path::Path,
                    provider,
                    command: &mut dyn FnMut(&std::path::Path) -> Command|
         -> Result<AsrClient> {
            ensure!(!cancel.is_cancelled(), "Распознавание отменено");
            let mut process = command(path);
            process.env(
                "NOTETAKER_MODELS_DIR",
                notetaker_core::app_config::AppSettings::load()?.models_path(),
            );
            let mut client =
                AsrClient::spawn_command_cancellable(process, self.timeout, cancel.clone())
                    .with_context(|| format!("launch {}", path.display()))?;
            let actual = client.load_model_with_options(
                &self.model,
                provider,
                &self.vocabulary.hotwords(),
                self.num_threads,
            )?;
            ensure!(
                actual == provider,
                "worker did not initialize requested provider {provider:?}"
            );
            Ok(client)
        };
        let mut notice = None;
        if self.provider == Provider::Cuda {
            let gpu = gpu.context("GPU (CUDA): не найден notetaker-asr-gpu.exe")?;
            return Ok((load(&gpu, Provider::Cuda, &mut command)?, None));
        }
        if self.provider == Provider::Auto
            && let Some(calibration) = calibration.filter(|result| result.cached() == Some(true))
        {
            match load(&calibration.binary, calibration.provider, &mut command) {
                Ok(client) => return Ok((client, None)),
                Err(_) => notice = Some("GPU недоступен. Распознавание продолжится на CPU.".into()),
            }
        }
        let provider = if self.provider == Provider::Auto {
            Provider::Cpu
        } else {
            self.provider
        };
        Ok((load(&self.binary, provider, &mut command)?, notice))
    }
}

fn resolve_gpu_binary(
    override_path: Option<PathBuf>,
    bundled: impl FnOnce() -> Option<PathBuf>,
    addon: Option<PathBuf>,
) -> Option<PathBuf> {
    override_path.or_else(|| {
        let addon = addon.filter(|path| notetaker_runtime::gpu_addon::is_installed(path))?;
        sync_gpu_binary(&bundled()?, &addon).ok()
    })
}

fn sync_gpu_binary(source: &Path, addon: &Path) -> Result<PathBuf> {
    let target = addon.join(notetaker_runtime::gpu_addon::BINARY);
    let _lock = notetaker_runtime::file_lock::exclusive(
        &addon.join(".worker.lock"),
        Duration::from_secs(5),
    )?;
    fn checksum(path: &Path) -> std::io::Result<sha2::digest::Output<Sha256>> {
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(path)?, &mut hash)?;
        Ok(hash.finalize())
    }
    let expected = checksum(source)?;
    match checksum(&target) {
        Ok(installed) if installed == expected => return Ok(target),
        Ok(_) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                // A mapped executable denies a write handle. Persist also
                // refuses to replace it if a worker starts after this check.
                std::fs::OpenOptions::new()
                    .write(true)
                    .share_mode(0)
                    .open(&target)?;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut staged = tempfile::NamedTempFile::new_in(addon)?;
    std::io::copy(&mut File::open(source)?, &mut staged)?;
    staged.as_file().sync_all()?;
    ensure!(
        checksum(staged.path())? == expected,
        "bundled CUDA worker changed during synchronization"
    );
    staged.persist(&target).map_err(|error| error.error)?;
    Ok(target)
}

#[cfg(test)]
#[test]
fn gpu_binary_uses_override_or_synchronizes_the_bundled_worker() {
    use notetaker_runtime::gpu_addon::{BINARY, MANIFEST};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join(BINARY);
    let addon = root.path().join("addon");
    let target = addon.join(BINARY);
    let override_path = root.path().join("custom.exe");
    std::fs::write(&source, b"first").unwrap();
    assert_eq!(
        resolve_gpu_binary(None, || Some(source.clone()), Some(addon.clone())),
        None
    );
    assert_eq!(
        resolve_gpu_binary(Some(override_path.clone()), || unreachable!(), None),
        Some(override_path)
    );
    std::fs::create_dir(&addon).unwrap();
    for name in [MANIFEST, "onnxruntime.dll", "sherpa-onnx-c-api.dll"] {
        std::fs::write(addon.join(name), []).unwrap();
    }
    let resolve = || resolve_gpu_binary(None, || Some(source.clone()), Some(addon.clone()));
    assert_eq!(resolve(), Some(target.clone()));
    assert_eq!(std::fs::read(&target).unwrap(), b"first");
    let modified = target.metadata().unwrap().modified().unwrap();
    assert_eq!(resolve(), Some(target.clone()));
    assert_eq!(target.metadata().unwrap().modified().unwrap(), modified);
    std::fs::write(&source, b"later").unwrap();
    assert_eq!(resolve(), Some(target.clone()));
    assert_eq!(std::fs::read(target).unwrap(), b"later");
}

pub struct WorkerAsr {
    config: AsrConfig,
    client: Option<AsrClient>,
    cancel: CancellationHandle,
    request: u64,
    notice: Option<String>,
}

impl WorkerAsr {
    pub fn new(config: AsrConfig) -> Self {
        Self {
            config,
            client: None,
            cancel: CancellationHandle::default(),
            request: 0,
            notice: None,
        }
    }
}

impl Asr for WorkerAsr {
    fn live_embedding_config(&self) -> Option<AsrConfig> {
        Some(self.config.clone())
    }
    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
    fn set_timeout(&mut self, timeout: Duration) {
        self.config.timeout = self.config.timeout.max(timeout);
        if let Some(client) = &mut self.client {
            client.set_timeout(self.config.timeout);
        }
    }
    fn set_cancellation_handle(&mut self, cancel: CancellationHandle) {
        self.cancel = cancel;
    }
    fn cancellation_handle(&self) -> Option<notetaker_asr_proto::CancellationHandle> {
        self.client.as_ref().map(AsrClient::cancellation_handle)
    }
    fn start(&mut self) -> Result<()> {
        self.client.take(); // Reap the old process before spawning another.
        let (client, notice) = self.config.start_client_cancellable(
            |path| {
                let mut command = Command::new(path);
                notetaker_runtime::process::hide_window(&mut command);
                command
            },
            self.cancel.clone(),
        )?;
        self.notice = notice;
        self.client = Some(client);
        Ok(())
    }

    fn diarize(
        &mut self,
        wav: &std::path::Path,
        speakers: Option<u32>,
        embeddings: bool,
    ) -> Result<notetaker_asr_proto::Diarization> {
        Ok(self
            .client
            .as_mut()
            .context("ASR is not started")?
            .diarize(wav, "system", speakers, embeddings)?)
    }
    fn embed(
        &mut self,
        wav: &std::path::Path,
        ranges: Vec<notetaker_asr_proto::TimeRange>,
    ) -> Result<Vec<f32>> {
        Ok(self
            .client
            .as_mut()
            .context("ASR is not started")?
            .embed(wav, ranges)?)
    }
    fn transcribe(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset_ms: u64,
    ) -> Result<Vec<Segment>> {
        self.transcribe_with_progress(input, channel, offset_ms, &mut |_| {})
    }
    fn transcribe_with_progress(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset_ms: u64,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Vec<Segment>> {
        self.request += 1;
        let channel = match channel {
            Channel::Mic => "mic",
            Channel::System => "system",
        };
        let mut segments = self
            .client
            .as_mut()
            .context("ASR is not started")?
            .transcribe_with_progress(
                &self.request.to_string(),
                input,
                channel,
                offset_ms,
                progress,
            )?;
        for segment in &mut segments {
            segment.text = self.config.vocabulary.correct(&segment.text);
        }
        Ok(segments)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;

    fn worker(path: &Path, requested: &str, actual: &str) {
        std::fs::write(
            path,
            format!(
                r#"echo '{{"type":"ready","protocol_version":1}}'
read -r request
case "$request" in
    *'"provider":"{requested}"'*) ;;
    *) exit 1 ;;
esac
echo '{{"type":"model_loaded","model_id":"auto","provider":"{actual}"}}'
while read -r request; do :; done
"#
            ),
        )
        .unwrap();
    }

    fn shell(path: &Path) -> Command {
        let mut command = Command::new("sh");
        command.arg(path);
        command
    }

    fn calibrated_gpu(root: &Path, path: &Path) -> AsrCalibration {
        let result = AsrCalibration::new(root, "auto", path.into(), Provider::Cuda);
        result.seed(Some(notetaker_asr_proto::AsrTiming {
            load_us: 90,
            run_us: 80,
        }));
        result
    }

    #[test]
    fn auto_falls_back_after_gpu_load_failure_or_cpu_acknowledgement() {
        let directory = tempfile::tempdir().unwrap();
        let cpu = directory.path().join("cpu.sh");
        let gpu = directory.path().join("gpu.sh");
        worker(&cpu, "cpu", "cpu");
        let mut config = AsrConfig::new("auto").unwrap();
        config.binary = cpu;
        config.timeout = Duration::from_secs(5);
        let calibration = calibrated_gpu(directory.path(), &gpu);
        // Missing/unloadable addon, then a worker silently using CPU.
        for silently_cpu in [false, true] {
            if silently_cpu {
                worker(&gpu, "cuda", "cpu");
            }
            let (client, notice) = config
                .start_client_with_gpu(
                    Some(gpu.clone()),
                    Some(&calibration),
                    shell,
                    CancellationHandle::default(),
                )
                .unwrap();
            assert!(notice.unwrap().contains("CPU"));
            drop(client);
        }
        let (client, notice) = config
            .start_client_with_gpu(None, None, shell, CancellationHandle::default())
            .unwrap();
        assert!(notice.is_none());
        drop(client);
        config.provider = Provider::Cuda;
        assert!(
            config
                .start_client_with_gpu(Some(gpu), None, shell, CancellationHandle::default())
                .is_err()
        );
        assert!(
            config
                .start_client_with_gpu(None, None, shell, CancellationHandle::default())
                .is_err()
        );
    }

    #[test]
    fn cpu_selection_skips_gpu_and_auto_uses_acknowledged_gpu() {
        let directory = tempfile::tempdir().unwrap();
        let gpu = directory.path().join("gpu.sh");
        let mut config = AsrConfig::new("auto").unwrap();
        let cpu = directory.path().join("cpu.sh");
        worker(&cpu, "cpu", "cpu");
        config.binary = cpu;
        let no_result = AsrCalibration::new(directory.path(), "auto", gpu.clone(), Provider::Cuda);
        assert!(
            config
                .start_client_with_gpu(
                    Some(gpu.clone()),
                    Some(&no_result),
                    shell,
                    CancellationHandle::default()
                )
                .unwrap()
                .1
                .is_none()
        );
        no_result.seed(None);
        assert!(
            config
                .start_client_with_gpu(
                    Some(gpu.clone()),
                    Some(&no_result),
                    shell,
                    CancellationHandle::default()
                )
                .unwrap()
                .1
                .is_none()
        );
        config.binary = directory.path().join("missing-cpu.sh");
        worker(&gpu, "cuda", "cuda");
        let calibration = calibrated_gpu(directory.path(), &gpu);
        let (client, notice) = config
            .start_client_with_gpu(
                Some(gpu.clone()),
                Some(&calibration),
                shell,
                CancellationHandle::default(),
            )
            .unwrap();
        assert!(notice.is_none());
        drop(client);
        config.provider = Provider::Cuda;
        let (client, notice) = config
            .start_client_with_gpu(
                Some(gpu.clone()),
                None,
                shell,
                CancellationHandle::default(),
            )
            .unwrap();
        assert!(notice.is_none());
        drop(client);
        config.provider = Provider::Cpu;
        assert!(
            config
                .start_client_with_gpu(
                    Some(gpu),
                    Some(&calibration),
                    shell,
                    CancellationHandle::default()
                )
                .is_err()
        );
    }
}
