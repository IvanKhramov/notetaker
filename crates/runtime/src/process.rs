//! Owned worker processes. External applications launched by the shell are not workers.
use std::{
    collections::HashSet,
    io::{self, Read},
    process::{
        Child as SystemChild, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output,
    },
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Asr,
    Embedding,
    Background,
}

/// Call once per failed start, then reset after the worker recovers.
#[derive(Debug, Default)]
pub struct RestartBackoff {
    exponent: u8,
}

impl RestartBackoff {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_delay(&mut self) -> Duration {
        let delay = Duration::from_secs(1 << self.exponent);
        self.exponent = (self.exponent + 1).min(5);
        delay
    }

    pub fn reset(&mut self) {
        self.exponent = 0;
    }
}

/// Resident bytes, or None if the process exited or RSS is unavailable.
#[cfg(target_os = "linux")]
pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    rss.trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(target_os = "linux"))]
pub fn process_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

/// Largest current resident set among live workers of this kind.
pub fn max_worker_rss_bytes(kind: Kind) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let workers: Vec<_> = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .children
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|worker| worker.kind == kind)
        .collect();
    workers
        .iter()
        .filter_map(|worker| {
            // Never block a status poll on shutdown. Keep the PID owned until sampled.
            let mut state = worker.state.try_lock().ok()?;
            if state.child.try_wait().ok()?.is_some() {
                return None;
            }
            process_rss_bytes(state.child.id())
        })
        .max()
}

/// Prevents Windows from opening a console/terminal window for a background child.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Configures `command` so it never spawns a console window on Windows.
pub fn hide_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
#[derive(Default)]
struct Registry {
    stopped: bool,
    stopped_kinds: HashSet<Kind>,
    children: Vec<Weak<Inner>>,
    next: u64,
}
fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}
struct State {
    child: SystemChild,
}
struct Inner {
    state: Mutex<State>,
    kind: Kind,
    id: u64,
    #[cfg(windows)]
    _job: Option<Job>,
}
impl State {
    fn terminate_with(&mut self, signal: impl FnOnce(u32) -> io::Result<()>) -> io::Result<()> {
        // Keep the child unreaped between the liveness check and the signal.
        // Even if it exits in this interval, its PID cannot be reused yet.
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        #[cfg(unix)]
        signal(self.child.id())?;
        #[cfg(windows)]
        let killed = signal(self.child.id()).or_else(|_| self.child.kill());
        self.child.wait()?;
        #[cfg(windows)]
        killed?;
        Ok(())
    }
}
impl Inner {
    fn kill(&self) -> io::Result<()> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminate_with(terminate_tree)
    }
    fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .child
            .try_wait()
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .terminate_with(terminate_tree);
    }
}
/// A cancellation token keeps a weak reference, never a reusable PID.
#[derive(Clone)]
pub struct Handle {
    inner: Weak<Inner>,
    id: u64,
}
impl Handle {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn terminate(&self) {
        if let Some(inner) = self.inner.upgrade() {
            let _ = inner.kill();
        }
    }
}
pub struct Child {
    inner: Arc<Inner>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
}
impl Child {
    pub fn id(&self) -> u32 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .child
            .id()
    }
    pub fn handle(&self) -> Handle {
        Handle {
            inner: Arc::downgrade(&self.inner),
            id: self.inner.id,
        }
    }
    pub fn kill(&mut self) -> io::Result<()> {
        self.inner.kill()
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.inner.try_wait()
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.stdin.take();
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        fn read(stream: Option<impl Read>) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                stream.read_to_end(&mut bytes)?;
            }
            Ok(bytes)
        }
        let stdout = self.stdout.take();
        let stderr = self.stderr.take();
        let out = std::thread::spawn(move || read(stdout));
        let err = std::thread::spawn(move || read(stderr));
        let status = self.wait()?;
        Ok(Output {
            status,
            stdout: out
                .join()
                .map_err(|_| io::Error::other("worker stdout reader stopped"))??,
            stderr: err
                .join()
                .map_err(|_| io::Error::other("worker stderr reader stopped"))??,
        })
    }
}
pub fn spawn(command: &mut Command, kind: Kind) -> io::Result<Child> {
    let mut registry = registry().lock().unwrap_or_else(|e| e.into_inner());
    if registry.stopped || registry.stopped_kinds.contains(&kind) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Приложение завершает работу",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let flags = match kind {
            Kind::Embedding => CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS,
            Kind::Asr | Kind::Background => CREATE_NO_WINDOW,
        };
        command.creation_flags(flags);
    }
    let mut child = command.spawn()?;
    #[cfg(windows)]
    // A job is only a crash backstop: a grandchild started before assignment can
    // escape it; explicit taskkill /T /F covers that process tree on shutdown.
    let job = Job::new(&child).ok();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    registry.next += 1;
    let inner = Arc::new(Inner {
        state: Mutex::new(State { child }),
        kind,
        id: registry.next,
        #[cfg(windows)]
        _job: job,
    });
    registry.children.retain(|child| child.strong_count() > 0);
    registry.children.push(Arc::downgrade(&inner));
    Ok(Child {
        inner,
        stdin,
        stdout,
        stderr,
    })
}
pub fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    spawn(command, Kind::Background)?.wait_with_output()
}
/// Signal every process tree before returning, without waiting for a blocked read.
/// Owners reap their children; an immediate nonblocking reap also handles idle clients.
fn terminate(kind: Option<Kind>) {
    let children = {
        let mut registry = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kind) = kind {
            registry.stopped_kinds.insert(kind);
        } else {
            registry.stopped = true;
        }
        registry
            .children
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|child| kind.is_none_or(|kind| child.kind == kind))
            .collect::<Vec<_>>()
    };
    for child in &children {
        let _ = child.kill();
    }
    for child in &children {
        let _ = child.try_wait();
    }
}
pub fn terminate_all() {
    terminate(None);
}
pub fn terminate_kind(kind: Kind) {
    terminate(Some(kind));
}

// Same process-group termination as CLI sign-in, shared by every worker.
#[cfg(unix)]
fn terminate_tree(pid: u32) -> io::Result<()> {
    // SAFETY: managed children start in their own process group and are unreaped.
    #[allow(unsafe_code)]
    if unsafe { libc::kill(-(pid as i32), libc::SIGKILL) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(windows)]
fn terminate_tree(pid: u32) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let status = Command::new("taskkill.exe")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("taskkill failed: {status}")));
    }
    Ok(())
}

#[cfg(windows)]
struct Job {
    _handle: std::os::windows::io::OwnedHandle,
}
#[cfg(windows)]
impl Job {
    // https://learn.microsoft.com/windows/win32/procthread/job-objects
    #[allow(unsafe_code)]
    fn new(child: &SystemChild) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows::{
            Win32::{Foundation::HANDLE, System::JobObjects::*},
            core::PCWSTR,
        };
        // SAFETY: unnamed job, owned handle, initialized limits and a live process handle.
        unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null()).map_err(io::Error::other)?;
            let job = Self {
                _handle: std::os::windows::io::OwnedHandle::from_raw_handle(handle.0),
            };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .map_err(io::Error::other)?;
            AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle()))
                .map_err(io::Error::other)?;
            Ok(job)
        }
    }
}

#[cfg(test)]
#[test]
fn restart_delays_saturate_and_reset() {
    let mut backoff = RestartBackoff::new();
    for seconds in [1, 2, 4, 8, 16, 32, 32, 32] {
        assert_eq!(backoff.next_delay(), Duration::from_secs(seconds));
    }
    backoff.reset();
    assert_eq!(backoff.next_delay(), Duration::from_secs(1));
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn rss_is_measured_in_bytes_for_a_live_process() {
    let rss = process_rss_bytes(std::process::id()).unwrap();
    assert!(rss > 0 && rss.is_multiple_of(1024));
    assert_eq!(process_rss_bytes(u32::MAX), None);
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn sampling_a_worker_leaves_its_owner_in_control() {
    let mut command = Command::new("/bin/cat");
    command.stdin(std::process::Stdio::piped());
    let mut child = spawn(&mut command, Kind::Asr).unwrap();
    assert!(max_worker_rss_bytes(Kind::Asr).is_some());
    assert!(child.try_wait().unwrap().is_none());
    assert!(child.wait().unwrap().success());
}

#[cfg(all(test, windows))]
#[test]
fn failed_taskkill_falls_back_to_child_and_reaps_it() {
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/D", "/C", "set /p input="])
        .stdin(std::process::Stdio::piped());
    hide_window(&mut cmd);
    let mut state = State {
        child: cmd.spawn().unwrap(),
    };
    let mut attempted = false;
    state
        .terminate_with(|_| {
            attempted = true;
            Err(io::Error::other("taskkill unavailable"))
        })
        .unwrap();
    assert!(attempted);
    assert!(state.child.try_wait().unwrap().is_some());
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn terminating_an_already_finished_child_never_signals_its_pid() {
        let mut state = State {
            child: Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .spawn()
                .unwrap(),
        };
        assert!(state.child.wait().unwrap().success());
        let mut signals = 0;
        state
            .terminate_with(|_| {
                signals += 1;
                Ok(())
            })
            .unwrap();
        state
            .terminate_with(|_| {
                signals += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(signals, 0);
    }
    #[test]
    fn terminating_a_running_child_signals_once_and_reaps_before_returning() {
        use std::os::unix::process::CommandExt;
        let mut state = State {
            child: Command::new("/bin/sh")
                .args(["-c", "exec sleep 60"])
                .process_group(0)
                .spawn()
                .unwrap(),
        };
        let mut signals = 0;
        state
            .terminate_with(|pid| {
                signals += 1;
                terminate_tree(pid)
            })
            .unwrap();
        assert!(state.child.try_wait().unwrap().is_some());
        state
            .terminate_with(|_| {
                signals += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(signals, 1);
    }
}
