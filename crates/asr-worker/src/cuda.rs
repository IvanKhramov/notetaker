//! Check CUDA registration before sherpa creates its sessions.
#![allow(unsafe_code)]

use std::{ffi::CStr, ptr};

use anyhow::{Context, Result, ensure};
use ort_sys::{OrtApi, OrtEnv, OrtGetApiBase, OrtLoggingLevel, OrtStatusPtr};

// ORT 1.28 retains the C ABI prefix described by our existing ort-sys bindings.
const ORT_API_VERSION: u32 = 28;

fn api() -> Result<&'static OrtApi> {
    // SAFETY: ORT owns both tables for the lifetime of the loaded DLL. GetApi
    // checks the requested version and returns null if it is unsupported.
    unsafe {
        let base = OrtGetApiBase()
            .as_ref()
            .context("missing ONNX Runtime C API")?;
        (base.GetApi)(ORT_API_VERSION).as_ref().with_context(|| {
            let version = CStr::from_ptr((base.GetVersionString)()).to_string_lossy();
            format!("ONNX Runtime {version} does not support C API version {ORT_API_VERSION}")
        })
    }
}

unsafe fn status(api: &OrtApi, status: OrtStatusPtr) -> Result<()> {
    if status.0.is_null() {
        return Ok(());
    }
    // SAFETY: The caller passes an owned ORT error. The message remains valid
    // until ReleaseStatus, so copy it before freeing the status.
    let message = unsafe {
        let message = CStr::from_ptr((api.GetErrorMessage)(status.0))
            .to_string_lossy()
            .into_owned();
        (api.ReleaseStatus)(status.0);
        message
    };
    anyhow::bail!("{message}")
}

pub fn check() -> Result<()> {
    let api = api()?;
    let env = create_env(api)?;
    // SAFETY: env is live until registration has finished, including error paths.
    unsafe {
        let result = check_registration(api);
        (api.ReleaseEnv)(env);
        result
    }
}

fn create_env(api: &OrtApi) -> Result<*mut OrtEnv> {
    let mut env = ptr::null_mut();
    // SAFETY: The log ID is a static C string and ORT initializes env on success.
    unsafe {
        status(
            api,
            (api.CreateEnv)(
                OrtLoggingLevel::ORT_LOGGING_LEVEL_WARNING,
                c"notetaker-cuda-check".as_ptr(),
                &mut env,
            ),
        )
        .context("cannot initialize the ONNX Runtime environment")?;
    }
    Ok(env)
}

unsafe fn check_registration(api: &OrtApi) -> Result<()> {
    // SAFETY: The out pointers are initialized by ORT on success. The provider
    // strings are borrowed until their list is released. Both options handles
    // are released even if configuration or registration fails.
    unsafe {
        let (mut providers, mut count) = (ptr::null_mut(), 0);
        status(api, (api.GetAvailableProviders)(&mut providers, &mut count))?;
        let available = (0..count)
            .any(|i| CStr::from_ptr(*providers.add(i as usize)) == c"CUDAExecutionProvider");
        status(api, (api.ReleaseAvailableProviders)(providers, count))?;
        ensure!(
            available,
            "CUDAExecutionProvider is unavailable in ONNX Runtime"
        );

        let mut session = ptr::null_mut();
        status(api, (api.CreateSessionOptions)(&mut session))?;
        let result = register(api, session).context("ONNX Runtime CUDA registration failed");
        (api.ReleaseSessionOptions)(session);
        result
    }
}

unsafe fn register(api: &OrtApi, session: *mut ort_sys::OrtSessionOptions) -> Result<()> {
    // SAFETY: The caller supplies live session options from this ORT API.
    unsafe {
        let mut options = ptr::null_mut();
        status(api, (api.CreateCUDAProviderOptions)(&mut options))?;
        // Match sherpa's device and convolution search defaults.
        let keys = [c"device_id".as_ptr(), c"cudnn_conv_algo_search".as_ptr()];
        let values = [c"0".as_ptr(), c"HEURISTIC".as_ptr()];
        let result = status(
            api,
            (api.UpdateCUDAProviderOptions)(options, keys.as_ptr(), values.as_ptr(), keys.len()),
        )
        .and_then(|()| {
            status(
                api,
                (api.SessionOptionsAppendExecutionProvider_CUDA_V2)(session, options),
            )
        });
        (api.ReleaseCUDAProviderOptions)(options);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn loads_pinned_onnxruntime_dll() {
        // SAFETY: ORT owns the API base and the null-terminated version string.
        let version = unsafe {
            let base = OrtGetApiBase()
                .as_ref()
                .expect("missing ONNX Runtime C API");
            CStr::from_ptr((base.GetVersionString)()).to_string_lossy()
        };
        assert_eq!(version, "1.28.2", "loaded an unexpected ONNX Runtime DLL");
    }

    #[test]
    fn preserves_ort_registration_error() {
        let api = api().unwrap();
        // SAFETY: CreateStatus returns an owned error that status consumes.
        let error = unsafe {
            let error = (api.CreateStatus)(
                ort_sys::OrtErrorCode::ORT_FAIL,
                c"cudnn64_9.dll could not be loaded".as_ptr(),
            );
            status(api, error).unwrap_err()
        };
        assert_eq!(error.to_string(), "cudnn64_9.dll could not be loaded");
    }

    #[test]
    fn ort_environment_can_be_shared_and_recreated() {
        let api = api().unwrap();
        let first = create_env(api).unwrap();
        let second = create_env(api).unwrap();
        // SAFETY: Each successful CreateEnv call owns one reference, even
        // when both calls return the same pointer.
        unsafe {
            (api.ReleaseEnv)(first);
            (api.ReleaseEnv)(second);
        }
        assert_eq!(first, second);
        let next = create_env(api).unwrap();
        // SAFETY: next owns a reference from CreateEnv.
        unsafe { (api.ReleaseEnv)(next) };
    }
}
