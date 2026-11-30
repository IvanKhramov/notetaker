//! Shared location of the independently versioned Windows CUDA worker.

use std::path::{Path, PathBuf};

pub const ID: &str = "gpu-addon";
pub const VERSION: &str = "cuda13-v1";
pub const BINARY: &str = "notetaker-asr-gpu.exe";
pub const MANIFEST: &str = "manifest.json";

pub fn directory() -> Option<PathBuf> {
    Some(
        directories::ProjectDirs::from("", "", "notetaker")?
            .data_local_dir()
            .join(ID)
            .join(VERSION),
    )
}

pub fn is_installed(path: &Path) -> bool {
    path.join(MANIFEST).is_file()
        && ["onnxruntime.dll", "sherpa-onnx-c-api.dll"]
            .into_iter()
            .all(|name| path.join(name).is_file())
}

#[cfg(any(windows, test))]
fn compatible_driver(vendor: u16, driver: &str) -> bool {
    // CUDA 13.x minor-version compatibility starts with the R580 family.
    vendor == 0x10de
        && driver.split_once('.').is_some_and(|(major, minor)| {
            major.parse::<u16>().is_ok_and(|major| major >= 580) && minor.parse::<u16>().is_ok()
        })
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn eligible() -> bool {
    use std::{
        ffi::{CStr, OsString, c_char},
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    use windows::{
        Win32::{
            Foundation::FreeLibrary,
            System::{
                Com::CoTaskMemFree,
                LibraryLoader::{
                    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
                    LoadLibraryExW,
                },
            },
            UI::Shell::{FOLDERID_ProgramFilesX64, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
        },
        core::{PCWSTR, s, w},
    };

    // SAFETY: NVML is loaded only from the documented DCH and standard
    // driver directories, without consulting PATH or the working directory.
    // The entry points use NVIDIA's declared C signatures. They are used only
    // while the library is loaded and the driver query uses a sized buffer.
    unsafe {
        let module =
            LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).or_else(|_| {
                let folder =
                    SHGetKnownFolderPath(&FOLDERID_ProgramFilesX64, KF_FLAG_DEFAULT, None)?;
                let path = PathBuf::from(OsString::from_wide(folder.as_wide()))
                    .join(r"NVIDIA Corporation\NVSMI\nvml.dll");
                CoTaskMemFree(Some(folder.0.cast()));
                let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
                LoadLibraryExW(
                    PCWSTR(path.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            });
        let Ok(module) = module else {
            return false;
        };
        let result = (|| {
            let init: unsafe extern "C" fn() -> i32 =
                std::mem::transmute(GetProcAddress(module, s!("nvmlInit_v2"))?);
            let shutdown: unsafe extern "C" fn() -> i32 =
                std::mem::transmute(GetProcAddress(module, s!("nvmlShutdown"))?);
            let count: unsafe extern "C" fn(*mut u32) -> i32 =
                std::mem::transmute(GetProcAddress(module, s!("nvmlDeviceGetCount_v2"))?);
            let driver: unsafe extern "C" fn(*mut c_char, u32) -> i32 =
                std::mem::transmute(GetProcAddress(module, s!("nvmlSystemGetDriverVersion"))?);
            if init() != 0 {
                return None;
            }
            let mut devices = 0;
            let mut version = [0_u8; 80];
            let found = count(&mut devices) == 0
                && devices > 0
                && driver(version.as_mut_ptr().cast(), 80) == 0;
            shutdown();
            Some(
                found
                    && CStr::from_bytes_until_nul(&version)
                        .ok()
                        .and_then(|text| text.to_str().ok())
                        .is_some_and(|text| compatible_driver(0x10de, text)),
            )
        })();
        let _ = FreeLibrary(module);
        result.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_nvidia_and_a_cuda_13_driver() {
        assert!(compatible_driver(0x10de, "580.00"));
        assert!(compatible_driver(0x10de, "590.23"));
        assert!(!compatible_driver(0x10de, "579.99"));
        assert!(!compatible_driver(0x1002, "590.23"));
        assert!(!compatible_driver(0x10de, "580.invalid"));
        assert!(!compatible_driver(0x10de, ""));
    }
}
