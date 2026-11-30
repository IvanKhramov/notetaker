use anyhow::{Context, Result, ensure};
use ort::{
    AsPointer,
    execution_providers::{CoreMLExecutionProvider, ExecutionProvider},
    session::Session,
    sys,
};

#[allow(unsafe_code)]
pub fn check() -> Result<()> {
    unsafe extern "C" {
        fn OrtSessionOptionsAppendExecutionProvider_CoreML(
            options: *mut sys::OrtSessionOptions,
            flags: u32,
        ) -> sys::OrtStatusPtr;
    }

    // The CoreML registration function logs through ORT's global environment.
    // Sherpa's Ort::Env takes another reference to the same native environment.
    ort::environment::get_environment().context("cannot initialize ONNX Runtime environment")?;
    let mut builder = Session::builder().context("cannot create ONNX Runtime session options")?;
    ensure!(
        CoreMLExecutionProvider::default()
            .is_available()
            .context("cannot list ONNX Runtime execution providers")?,
        "CoreMLExecutionProvider is not available in the linked ONNX Runtime"
    );
    // Sherpa ignores the result of the legacy CoreML registration call.
    // Check the same entry point and flags before handing it a model.
    // SAFETY: The builder owns the options and lends them exclusively for this
    // call. status_to_result accepts null and releases a non-null ORT status.
    unsafe {
        ort::error::status_to_result(OrtSessionOptionsAppendExecutionProvider_CoreML(
            builder.ptr_mut(),
            0,
        ))
    }
    .context("cannot register the CoreML execution provider")
}
