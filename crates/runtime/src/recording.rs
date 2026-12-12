//! Recording lifetime guards.
use std::{io, path::Path};

pub const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;

#[cfg(unix)]
pub fn available_space(path: &Path) -> io::Result<u64> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: both pointers are valid and statvfs initializes stats on success.
    #[allow(unsafe_code)]
    unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let stats = stats.assume_init();
        #[allow(clippy::unnecessary_cast)]
        Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
    }
}

#[cfg(windows)]
pub fn available_space(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::PCWSTR};
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: path is terminated and free is a valid output pointer.
    #[allow(unsafe_code)]
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free), None, None)
            .map_err(io::Error::other)?;
    }
    Ok(free)
}

/// Refuses only when the volume is known to be nearly full: a failed query
/// must not block a recording.
pub fn check_space(path: &Path) -> io::Result<()> {
    if available_space(path).is_ok_and(|free| free < MIN_FREE_BYTES) {
        return Err(io::Error::other(
            "Недостаточно места для записи. Освободите хотя бы 500 МБ в папке библиотеки.",
        ));
    }
    Ok(())
}

pub struct SleepGuard {
    #[cfg(target_os = "macos")]
    child: crate::process::Child,
    #[cfg(target_os = "linux")]
    child: Option<crate::process::Child>,
    // Windows execution state belongs to the thread that acquired it.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl SleepGuard {
    #[cfg(target_os = "linux")]
    fn inhibit(mut command: std::process::Command) -> io::Result<Option<crate::process::Child>> {
        use std::process::Stdio;
        // Own the whole process group, including the sleep child of systemd-inhibit.
        match crate::process::spawn(
            command
                .args([
                    "--what=idle:sleep",
                    "--who=notetaker",
                    "--why=Идёт запись встречи",
                    "--mode=block",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
            crate::process::Kind::Asr,
        ) {
            Ok(child) => Ok(Some(child)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn acquire() -> io::Result<Self> {
        #[cfg(windows)]
        {
            use windows::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            // SAFETY: flags have no pointer arguments and apply to this thread.
            #[allow(unsafe_code)]
            if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) }.0 == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self {
            #[cfg(target_os = "linux")]
            child: Self::inhibit(std::process::Command::new("systemd-inhibit"))?,
            #[cfg(target_os = "macos")]
            child: crate::process::spawn(
                std::process::Command::new("/usr/bin/caffeinate")
                    .args(["-i", "-w", &std::process::id().to_string()])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()),
                crate::process::Kind::Asr,
            )?,
            _thread: std::marker::PhantomData,
        })
    }
}
impl Drop for SleepGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // SAFETY: clears the current recording thread's execution requirement.
            #[allow(unsafe_code)]
            unsafe {
                windows::Win32::System::Power::SetThreadExecutionState(
                    windows::Win32::System::Power::ES_CONTINUOUS,
                );
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(target_os = "linux")]
        if let Some(child) = &mut self.child {
            let _ = child.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn missing_inhibitor_is_optional_and_drop_reaps_a_running_one() {
        use super::SleepGuard;
        use std::process::Command;
        assert!(
            SleepGuard::inhibit(Command::new("/nonexistent/notetaker/inhibit"))
                .unwrap()
                .is_none()
        );
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 60"]);
        let guard = SleepGuard {
            child: SleepGuard::inhibit(command).unwrap(),
            _thread: std::marker::PhantomData,
        };
        let pid = guard.child.as_ref().unwrap().id();
        drop(guard);
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn failed_space_query_does_not_block_recording() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::available_space(dir.path()).unwrap() > 0);
        assert!(super::available_space(&dir.path().join("missing")).is_err());
        assert!(super::check_space(&dir.path().join("missing")).is_ok());
    }
}
