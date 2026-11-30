use std::time::Instant;

use anyhow::{Result, ensure};
use notetaker_asr_proto::{AsrTiming, Provider};

use crate::{
    recognizer::{Recognizer, SAMPLE_RATE},
    tuning,
};

pub fn measure(model: &str, provider: Provider, threads: u32) -> Result<AsrTiming> {
    ensure!(
        matches!(provider, Provider::Cpu | Provider::Coreml | Provider::Cuda),
        "invalid calibration provider"
    );
    #[cfg(any(all(target_os = "macos", target_arch = "aarch64"), feature = "cuda"))]
    if provider != Provider::Cpu {
        check_ort_version()?;
    }
    let threads = tuning::num_threads(threads)?;
    let start = Instant::now();
    let recognizer = Recognizer::load(model, provider, &[], threads)?;
    let load_us = start.elapsed().as_micros() as u64;
    let size = SAMPLE_RATE as usize * if model == "auto" { 15 } else { 30 };
    // A deterministic, amplitude-modulated signal exercises the encoder with
    // nonzero features. It measures inference, without speech or audio I/O.
    let samples: Vec<_> = (0..size)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE as f32;
            let phase = std::f32::consts::TAU * t;
            (0.08 + 0.04 * (phase * 3.0).sin())
                * ((phase * 173.0).sin() + 0.4 * (phase * 467.0).sin())
        })
        .collect();
    recognizer.decode_calibration(&samples)?;
    let start = Instant::now();
    recognizer.decode_calibration(&samples)?;
    Ok(AsrTiming {
        load_us,
        run_us: start.elapsed().as_micros() as u64,
    })
}

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), feature = "cuda"))]
#[allow(unsafe_code)]
fn check_ort_version() -> Result<()> {
    use anyhow::Context;
    use std::ffi::CStr;

    // SAFETY: ORT owns its API table and a NUL-terminated version string
    // for the lifetime of the linked runtime.
    let version = unsafe {
        let api = ort_sys::OrtGetApiBase()
            .as_ref()
            .context("missing ONNX Runtime C API")?;
        CStr::from_ptr((api.GetVersionString)())
    }
    .to_str()?;
    ensure!(
        version == notetaker_asr_proto::CALIBRATION_ORT_VERSION,
        "unexpected ONNX Runtime version {version}"
    );
    Ok(())
}
