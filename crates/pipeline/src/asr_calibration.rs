use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use notetaker_asr_proto::{
    AsrClient, AsrTiming, CALIBRATION_ORT_VERSION, CancellationHandle, Provider,
};
use serde::{Deserialize, Serialize};

use crate::AsrConfig;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Key {
    app_version: String,
    model_id: String,
    candidate: Provider,
    ort_version: String,
}

#[derive(Serialize, Deserialize)]
struct Measurement {
    key: Key,
    cpu: Option<AsrTiming>,
    gpu: Option<AsrTiming>,
}

pub struct AsrCalibration {
    pub(crate) binary: PathBuf,
    pub(crate) provider: Provider,
    cache: PathBuf,
    key: Key,
}

impl AsrCalibration {
    pub(crate) fn new(root: &Path, model: &str, binary: PathBuf, provider: Provider) -> Self {
        let key = Key {
            app_version: env!("CARGO_PKG_VERSION").into(),
            model_id: model.into(),
            candidate: provider,
            ort_version: CALIBRATION_ORT_VERSION.into(),
        };
        let cache = root.join(format!(
            "{}-{}-{}-{}.json",
            key.app_version,
            key.model_id,
            if provider == Provider::Cuda {
                "cuda"
            } else {
                "coreml"
            },
            key.ort_version
        ));
        Self {
            binary,
            provider,
            cache,
            key,
        }
    }

    pub(crate) fn cached(&self) -> Option<bool> {
        let result: Measurement = serde_json::from_slice(&fs::read(&self.cache).ok()?).ok()?;
        let cpu = result.cpu?;
        (result.key == self.key).then(|| gpu_wins(cpu, result.gpu))
    }

    pub fn needs_measurement(&self) -> bool {
        self.cached().is_none()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn seed(&self, gpu: Option<AsrTiming>) {
        let value = Measurement {
            key: self.key.clone(),
            cpu: Some(AsrTiming {
                load_us: 100,
                run_us: 100,
            }),
            gpu,
        };
        fs::write(&self.cache, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    pub fn run(
        self,
        config: &AsrConfig,
        models: &Path,
        cancel: &CancellationHandle,
        command: impl Fn(&Path) -> Command,
    ) -> Result<()> {
        if cancel.is_cancelled() || !self.needs_measurement() {
            return Ok(());
        }
        let measure = |binary: &Path, provider| -> Result<AsrTiming> {
            let mut process = command(binary);
            process.env("NOTETAKER_MODELS_DIR", models);
            let mut worker =
                AsrClient::spawn_command_cancellable(process, config.timeout, cancel.clone())?;
            let timing = worker.measure(&config.model, provider, config.num_threads)?;
            worker.shutdown()?;
            Ok(timing)
        };
        let cpu = measure(&config.binary, Provider::Cpu);
        if cancel.is_cancelled() {
            return Ok(());
        }
        let cpu = cpu.context("CPU calibration failed")?;
        let gpu = measure(&self.binary, self.provider).ok();
        if cancel.is_cancelled() {
            return Ok(());
        }
        let winner = if gpu_wins(cpu, gpu) { "gpu" } else { "cpu" };
        let format_times = |label, timing: Option<AsrTiming>| {
            timing.map_or_else(
                || format!("{label}_load_us=unavailable {label}_run_us=unavailable"),
                |t| format!("{label}_load_us={} {label}_run_us={}", t.load_us, t.run_us),
            )
        };
        let dir = self
            .cache
            .parent()
            .context("missing ASR calibration directory")?;
        fs::create_dir_all(dir)?;
        let log = format!(
            "ASR calibration model={} candidate={:?} ort={} {} {} winner={winner}",
            self.key.model_id,
            self.provider,
            self.key.ort_version,
            format_times("cpu", Some(cpu)),
            format_times("gpu", gpu),
        );
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec(&Measurement {
            key: self.key,
            cpu: Some(cpu),
            gpu,
        })?)?;
        file.as_file().sync_all()?;
        file.persist(&self.cache)?;
        notetaker_runtime::diagnostics::event(&log);
        Ok(())
    }
}

fn gpu_wins(cpu: AsrTiming, gpu: Option<AsrTiming>) -> bool {
    gpu.is_some_and(|gpu| {
        cpu.run_us > 0
            && gpu.run_us > 0
            && u128::from(gpu.run_us) * 100 <= u128::from(cpu.run_us) * 85
            && u128::from(gpu.load_us) <= u128::from(cpu.load_us) * 3
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(load_us: u64, run_us: u64) -> AsrTiming {
        AsrTiming { load_us, run_us }
    }

    #[test]
    fn gpu_must_meet_both_thresholds() {
        let cpu = timing(100, 100);
        assert!(gpu_wins(cpu, Some(timing(300, 85))));
        assert!(!gpu_wins(cpu, Some(timing(301, 85))));
        assert!(!gpu_wins(cpu, Some(timing(300, 86))));
        assert!(!gpu_wins(cpu, None));
    }

    #[cfg(unix)]
    #[test]
    fn failed_gpu_measurement_is_cached() {
        let root = tempfile::tempdir().unwrap();
        let mut config = AsrConfig::new("gigaam-v3").unwrap();
        config.binary = root.path().join("cpu");
        let gpu = root.path().join("gpu");
        let calibration =
            || AsrCalibration::new(root.path(), &config.model, gpu.clone(), Provider::Cuda);
        let launches = std::cell::Cell::new(0);
        let command = |binary: &Path| {
            launches.set(launches.get() + 1);
            let mut command = Command::new("sh");
            command.args([
                "-c",
                if binary == gpu {
                    "exit 1"
                } else {
                    r#"echo '{"type":"ready","protocol_version":1}'
read -r request
case "$request" in
    *'"type":"measure"'*'"provider":"cpu"'*) ;;
    *) exit 1 ;;
esac
echo '{"type":"measured","timing":{"load_us":100,"run_us":100}}'
read -r shutdown"#
                },
            ]);
            command
        };
        let cancel = CancellationHandle::default();
        for _ in 0..2 {
            calibration()
                .run(&config, root.path(), &cancel, command)
                .unwrap();
        }
        assert_eq!(launches.get(), 2);
        assert_eq!(calibration().cached(), Some(false));
    }

    #[test]
    fn cpu_failure_is_not_cached_and_legacy_failures_are_retried() {
        let root = tempfile::tempdir().unwrap();
        let config = AsrConfig::new("auto").unwrap();
        let calibration = || AsrCalibration::new(root.path(), "auto", "gpu".into(), Provider::Cuda);
        let cancel = CancellationHandle::default();
        assert!(
            calibration()
                .run(&config, root.path(), &cancel, |_| Command::new(
                    root.path().join("missing")
                ))
                .is_err()
        );
        let c = calibration();
        assert!(!c.cache.exists());
        let failure = Measurement {
            key: c.key.clone(),
            cpu: None,
            gpu: None,
        };
        fs::write(&c.cache, serde_json::to_vec(&failure).unwrap()).unwrap();
        assert!(c.needs_measurement());
    }

    #[test]
    fn cache_requires_a_matching_key_and_remembers_unavailable_gpu() {
        let root = tempfile::tempdir().unwrap();
        let c = AsrCalibration::new(root.path(), "auto", "worker".into(), Provider::Coreml);
        assert!(c.needs_measurement());
        let mut result = Measurement {
            key: c.key.clone(),
            cpu: Some(timing(100, 100)),
            gpu: None,
        };
        let write = |result: &Measurement| {
            fs::write(&c.cache, serde_json::to_vec(result).unwrap()).unwrap();
        };
        write(&result);
        assert_eq!(c.cached(), Some(false));
        result.gpu = Some(timing(100, 80));
        write(&result);
        assert_eq!(c.cached(), Some(true));
        result.key.app_version = "old".into();
        write(&result);
        assert!(c.needs_measurement());
        result.key.app_version = c.key.app_version.clone();
        result.key.ort_version = "old".into();
        write(&result);
        assert!(c.needs_measurement());
        assert!(
            AsrCalibration::new(root.path(), "gigaam-v3", "worker".into(), Provider::Coreml)
                .needs_measurement()
        );
        assert!(
            AsrCalibration::new(root.path(), "auto", "worker".into(), Provider::Cuda)
                .needs_measurement()
        );
    }
}
