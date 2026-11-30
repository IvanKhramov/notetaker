use crate::{
    AudioInput, PROTOCOL_VERSION, Provider, Request, Response, Segment, read_message, write_message,
};
use notetaker_runtime::process::{Child, Kind};
use std::{
    io::{self, BufReader},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("ASR worker I/O: {0}")]
    Io(#[from] io::Error),
    #[error("ASR worker exited or closed stdout (status: {0})")]
    Exited(String),
    #[error("ASR worker response timed out")]
    Timeout,
    #[error("ASR protocol: {0}")]
    Protocol(String),
    #[error("ASR worker: {0}")]
    Worker(String),
}

/// Cancels an in-flight request; the owning client kills/reaps the worker.
#[derive(Clone, Default)]
pub struct CancellationHandle(Arc<AtomicBool>);
impl CancellationHandle {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Owns and reaps a worker. Dropping the client also terminates a stuck worker.
/// One deadline covers serialization, stdin writes and all responses (including
/// progress). stderr is drained into privacy-filtered diagnostics, never JSON.
/// No ML dependency is linked into the caller.
pub struct AsrClient {
    child: Child,
    requests: Option<Sender<Request>>,
    written: Receiver<io::Result<()>>,
    writer: Option<JoinHandle<()>>,
    deadline: Option<Instant>,
    cancel: CancellationHandle,
    responses: Receiver<io::Result<Option<Response>>>,
    timeout: Duration,
}

impl AsrClient {
    pub fn spawn(binary: impl AsRef<Path>) -> Result<Self, ClientError> {
        Self::spawn_command(Command::new(binary.as_ref()), Duration::from_secs(300))
    }

    pub fn spawn_command(command: Command, timeout: Duration) -> Result<Self, ClientError> {
        Self::spawn_command_cancellable(command, timeout, CancellationHandle::default())
    }
    pub fn spawn_command_cancellable(
        mut command: Command,
        timeout: Duration,
        cancel: CancellationHandle,
    ) -> Result<Self, ClientError> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(
            if notetaker_runtime::diagnostics::enabled() {
                Stdio::piped()
            } else {
                Stdio::inherit()
            },
        );
        let mut child = notetaker_runtime::process::spawn(&mut command, Kind::Asr)?;
        if let Some(stderr) = child.stderr.take() {
            notetaker_runtime::diagnostics::capture_stderr(stderr);
        }
        let mut stdin = child.stdin.take().expect("piped stdin");
        let (requests_tx, requests_rx) = mpsc::channel();
        let (written_tx, written) = mpsc::sync_channel(1);
        let writer = thread::spawn(move || {
            for request in requests_rx {
                let result = write_message(&mut stdin, &request);
                let done = result.is_err();
                if written_tx.send(result).is_err() || done {
                    break;
                }
            }
        });
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, responses) = mpsc::sync_channel(8);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let message = read_message(&mut reader);
                let done = !matches!(&message, Ok(Some(_)));
                if tx.send(message).is_err() || done {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            requests: Some(requests_tx),
            written,
            writer: Some(writer),
            deadline: None,
            cancel,
            responses,
            timeout,
        };
        match client.receive()? {
            Response::Ready { protocol_version } if protocol_version == PROTOCOL_VERSION => {
                Ok(client)
            }
            response => Err(ClientError::Protocol(format!(
                "expected ready v{PROTOCOL_VERSION}, got {response:?}"
            ))),
        }
    }

    pub fn cancellation_handle(&self) -> CancellationHandle {
        self.cancel.clone()
    }

    pub fn measure(
        &mut self,
        model_id: &str,
        provider: Provider,
        num_threads: u32,
    ) -> Result<crate::AsrTiming, ClientError> {
        self.send(&Request::Measure {
            model_id: model_id.into(),
            provider,
            num_threads,
        })?;
        match self.receive()? {
            Response::Measured { timing } => Ok(timing),
            Response::Error { message, .. } => Err(ClientError::Worker(message)),
            response => Err(ClientError::Protocol(format!(
                "expected measured, got {response:?}"
            ))),
        }
    }

    pub fn send(&mut self, request: &Request) -> Result<(), ClientError> {
        let deadline = Instant::now() + self.timeout;
        self.deadline = Some(deadline);
        if let Some(status) = self.child.try_wait()? {
            return Err(ClientError::Exited(status.to_string()));
        }
        self.requests
            .as_ref()
            .ok_or_else(|| ClientError::Protocol("stdin closed".into()))?
            .send(request.clone())
            .map_err(|_| ClientError::Exited("stdin closed".into()))?;
        let result = wait_until(&self.written, deadline, &self.cancel.0);
        match self.enforce_deadline(result)? {
            Ok(()) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn receive(&mut self) -> Result<Response, ClientError> {
        let deadline = *self
            .deadline
            .get_or_insert_with(|| Instant::now() + self.timeout);
        let result = wait_until(&self.responses, deadline, &self.cancel.0);
        match self.enforce_deadline(result)? {
            Ok(Some(response)) => Ok(response),
            Ok(None) => {
                let status = self
                    .child
                    .try_wait()?
                    .map_or_else(|| "stdout closed".into(), |s| s.to_string());
                Err(ClientError::Exited(status))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn enforce_deadline<T>(&mut self, result: Result<T, ClientError>) -> Result<T, ClientError> {
        if matches!(result, Err(ClientError::Timeout)) {
            self.terminate();
        }
        result
    }

    fn terminate(&mut self) {
        self.requests.take();
        // Closing stdin alone cannot interrupt write_all. Killing its reader
        // breaks the pipe first, then the writer can be joined safely.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }

    /// Applies to subsequent requests, including serialization and progress.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    pub fn load_model(
        &mut self,
        model_id: &str,
        provider: Provider,
    ) -> Result<Provider, ClientError> {
        self.load_model_with_hotwords(model_id, provider, &[])
    }

    pub fn load_model_with_hotwords(
        &mut self,
        model_id: &str,
        provider: Provider,
        hotwords: &[String],
    ) -> Result<Provider, ClientError> {
        self.load_model_with_options(model_id, provider, hotwords, 0)
    }

    pub fn load_model_with_options(
        &mut self,
        model_id: &str,
        provider: Provider,
        hotwords: &[String],
        num_threads: u32,
    ) -> Result<Provider, ClientError> {
        self.send(&Request::LoadModel {
            model_id: model_id.into(),
            provider,
            hotwords: hotwords.to_vec(),
            num_threads,
        })?;
        match self.receive()? {
            Response::ModelLoaded {
                model_id: loaded,
                provider,
            } if loaded == model_id => Ok(provider),
            Response::Error { message, .. } => Err(ClientError::Worker(message)),
            response => Err(ClientError::Protocol(format!(
                "expected model_loaded, got {response:?}"
            ))),
        }
    }

    pub fn transcribe(
        &mut self,
        id: &str,
        input: AudioInput,
        channel: &str,
        offset_ms: u64,
    ) -> Result<Vec<Segment>, ClientError> {
        self.transcribe_with_progress(id, input, channel, offset_ms, &mut |_| {})
    }

    pub fn transcribe_with_progress(
        &mut self,
        id: &str,
        input: AudioInput,
        channel: &str,
        offset_ms: u64,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Vec<Segment>, ClientError> {
        self.send(&Request::Transcribe {
            id: id.into(),
            input,
            channel: channel.into(),
            offset_ms,
        })?;
        loop {
            match self.receive()? {
                Response::Progress {
                    id: received,
                    fraction,
                } if received == id => progress(fraction),
                Response::Segments {
                    id: received,
                    segments,
                } if received == id => return Ok(segments),
                Response::Error {
                    id: received,
                    message,
                } if received.as_deref().is_none_or(|r| r == id) => {
                    return Err(ClientError::Worker(message));
                }
                response => {
                    return Err(ClientError::Protocol(format!(
                        "unexpected transcription response: {response:?}"
                    )));
                }
            }
        }
    }

    pub fn diarize(
        &mut self,
        wav_path: &Path,
        channel: &str,
        speakers: Option<u32>,
        embeddings: bool,
    ) -> Result<crate::Diarization, ClientError> {
        self.send(&Request::Diarize {
            id: "diarize".into(),
            wav_path: wav_path.into(),
            channel: channel.into(),
            speakers,
            embeddings,
        })?;
        match self.receive()? {
            Response::Diarized { id, result } if id == "diarize" => Ok(result),
            Response::Error { message, .. } => Err(ClientError::Worker(message)),
            response => Err(ClientError::Protocol(format!(
                "expected diarized, got {response:?}"
            ))),
        }
    }

    pub fn embed(
        &mut self,
        wav_path: &Path,
        ranges: Vec<crate::TimeRange>,
    ) -> Result<Vec<f32>, ClientError> {
        self.send(&Request::Embed {
            id: "embed".into(),
            wav_path: wav_path.into(),
            ranges,
        })?;
        match self.receive()? {
            Response::Embedded { id, embedding } if id == "embed" => Ok(embedding),
            Response::Error { message, .. } => Err(ClientError::Worker(message)),
            response => Err(ClientError::Protocol(format!(
                "expected embedded, got {response:?}"
            ))),
        }
    }

    pub fn shutdown(mut self) -> Result<(), ClientError> {
        self.send(&Request::Shutdown)?;
        self.requests.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(ClientError::Exited(status.to_string()))
                };
            }
            if self.cancel.is_cancelled() || Instant::now() >= deadline {
                return Err(ClientError::Timeout);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for AsrClient {
    fn drop(&mut self) {
        self.requests.take();
        self.terminate();
    }
}

fn wait_until<T>(
    receiver: &Receiver<T>,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<T, ClientError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancel.load(Ordering::Acquire) {
            return Err(ClientError::Timeout);
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Ok(value) => return Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ClientError::Exited("pipe closed".into()));
            }
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn forced_exit_terminates_a_hung_asr_worker_and_its_children() {
        const ROOT: &str = "NOTETAKER_FORCE_WORKER_TEST_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            let marker = std::path::PathBuf::from(root).join("survived");
            let sleeper = marker.with_extension("pid");
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "sleep 60 & printf '%s' \"$!\" > \"$2\"; (sleep 1; printf late > \"$1\") & printf '{\"type\":\"ready\",\"protocol_version\":1}\\n'; wait", "sh"]).arg(&marker).arg(&sleeper);
            let mut client = AsrClient::spawn_command(command, Duration::from_secs(10)).unwrap();
            let sleeper: u32 = std::fs::read_to_string(sleeper).unwrap().parse().unwrap();
            notetaker_runtime::process::terminate_all();
            let until = Instant::now() + Duration::from_secs(3);
            while client.child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(10));
            }
            loop {
                let status = Command::new("ps")
                    .args(["-o", "stat=", "-p", &sleeper.to_string()])
                    .output()
                    .unwrap();
                let state = String::from_utf8(status.stdout).unwrap();
                if state.trim().is_empty() || state.trim().starts_with('Z') {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "worker child is still running: {state}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                notetaker_runtime::process::spawn(
                    &mut Command::new("/bin/sh"),
                    notetaker_runtime::process::Kind::Background
                )
                .is_err()
            );
            thread::sleep(Duration::from_millis(1100));
            assert!(!marker.exists(), "a worker descendant survived forced exit");
            return;
        }
        // Shutdown is process-wide, so isolate it from other concurrent protocol tests.
        let root = std::env::temp_dir().join(format!(
            "notetaker-force-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "client::tests::forced_exit_terminates_a_hung_asr_worker_and_its_children",
                "--nocapture",
            ])
            .env(ROOT, &root)
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                panic!("forced worker exit did not finish");
            }
            thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    // Fake workers are shell/PowerShell processes; on small CI runners several
    // cold PowerShell starts at once blow any startup timeout, so run one at a time.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn fake_command(script: &str) -> Command {
        #[cfg(unix)]
        {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        }
        #[cfg(windows)]
        {
            let mut command = Command::new("powershell.exe");
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script.replace("read -r request", "$null = [Console]::ReadLine()"),
            ]);
            command
        }
    }
    fn fake(script: &str) -> Result<AsrClient, ClientError> {
        // Cold PowerShell start on CI runners can exceed several seconds.
        AsrClient::spawn_command(fake_command(script), Duration::from_secs(30))
    }
    #[test]
    fn fake_worker_lifecycle() {
        let _serial = serial();
        let mut c = fake(r#"
            echo '{"type":"ready","protocol_version":1}'
            read -r request
            echo '{"type":"model_loaded","model_id":"gigaam-v3","provider":"cpu"}'
            read -r request
            echo '{"type":"progress","id":"1","fraction":0.5}'
            echo '{"type":"segments","id":"1","segments":[{"start_ms":5,"end_ms":10,"text":"hello"}]}'
            read -r request
        "#).unwrap();
        assert_eq!(
            c.load_model("gigaam-v3", Provider::Cpu).unwrap(),
            Provider::Cpu
        );
        assert_eq!(
            c.transcribe("1", AudioInput::pcm(&[]), "mic", 5).unwrap()[0].text,
            "hello"
        );
        c.shutdown().unwrap();
    }
    #[test]
    fn death_and_invalid_protocol() {
        let _serial = serial();
        assert!(fake("exit 7").is_err());
        assert!(fake("echo nonsense").is_err());
        assert!(fake(r#"echo '{"type":"ready","protocol_version":999}'"#).is_err());
        let mut c =
            fake(r#"echo '{"type":"ready","protocol_version":1}'; read -r request; exit 9"#)
                .unwrap();
        assert!(c.load_model("gigaam-v3", Provider::Cpu).is_err());
    }
    #[test]
    fn worker_errors_and_mismatched_ids() {
        let _serial = serial();
        let mut c = fake(r#"echo '{"type":"ready","protocol_version":1}'; read -r request; echo '{"type":"error","message":"missing model"}'; read -r request"#).unwrap();
        assert!(
            matches!(c.load_model("absent", Provider::Cpu), Err(ClientError::Worker(message)) if message == "missing model")
        );
        c.shutdown().unwrap();
        let mut c = fake(r#"echo '{"type":"ready","protocol_version":1}'; read -r request; echo '{"type":"segments","id":"wrong","segments":[]}'"#).unwrap();
        assert!(matches!(
            c.transcribe("expected", AudioInput::pcm(&[]), "mic", 0),
            Err(ClientError::Protocol(_))
        ));
    }

    #[test]
    fn timeout_and_drop_reap_worker() {
        let _serial = serial();
        let command = fake_command("read -r request");
        assert!(matches!(
            AsrClient::spawn_command(command, Duration::from_millis(30)),
            Err(ClientError::Timeout)
        ));
        let mut c =
            fake(r#"echo '{"type":"ready","protocol_version":1}'; read -r request"#).unwrap();
        #[cfg(target_os = "linux")]
        let pid = c.child.id();
        c.child.kill().unwrap();
        assert!(c.receive().is_err());
        drop(c);
        #[cfg(target_os = "linux")]
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }
    #[test]
    fn unread_stdin_times_out_for_large_requests_and_reaps_worker() {
        let _serial = serial();
        #[cfg(unix)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; exec sleep 2"#;
        #[cfg(windows)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; Start-Sleep -Seconds 5"#;
        let mut client = fake(script).unwrap();
        client.timeout = Duration::from_millis(200);
        let input = AudioInput::pcm(&vec![0.1; 1_000_000]);
        let start = Instant::now();
        let result = client.transcribe("blocked", input, "mic", 0);
        assert!(matches!(result, Err(ClientError::Timeout)), "{result:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(client.child.try_wait().unwrap().is_some());
    }

    #[test]
    fn cancellation_interrupts_blocked_stdin_and_joins_writer() {
        let _serial = serial();
        #[cfg(unix)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; exec sleep 5"#;
        #[cfg(windows)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; Start-Sleep -Seconds 5"#;
        let mut client = fake(script).unwrap();
        let cancel = client.cancellation_handle();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        let start = Instant::now();
        assert!(matches!(
            client.transcribe("blocked", AudioInput::pcm(&vec![0.1; 1_000_000]), "mic", 0),
            Err(ClientError::Timeout)
        ));
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(client.writer.is_none());
        assert!(client.child.try_wait().unwrap().is_some());
    }
    #[test]
    fn cancellation_interrupts_worker_startup_before_ready() {
        let _serial = serial();
        #[cfg(unix)]
        let command = fake_command("exec sleep 5");
        #[cfg(windows)]
        let command = fake_command("Start-Sleep -Seconds 5");
        let cancel = CancellationHandle::default();
        let other = cancel.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            other.cancel();
        });
        let start = Instant::now();
        let result = AsrClient::spawn_command_cancellable(command, Duration::from_secs(30), cancel);
        thread.join().unwrap();
        assert!(matches!(result, Err(ClientError::Timeout)));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn progress_cannot_extend_request_deadline() {
        let _serial = serial();
        #[cfg(unix)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; read -r request; while true; do echo '{"type":"progress","id":"p","fraction":0.5}'; sleep 0.02; done"#;
        #[cfg(windows)]
        let script = r#"echo '{"type":"ready","protocol_version":1}'; read -r request; while ($true) { echo '{"type":"progress","id":"p","fraction":0.5}'; Start-Sleep -Milliseconds 20 }"#;
        let mut client = fake(script).unwrap();
        client.timeout = Duration::from_millis(200);
        let start = Instant::now();
        assert!(matches!(
            client.transcribe("p", AudioInput::pcm(&[]), "mic", 0),
            Err(ClientError::Timeout)
        ));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(client.child.try_wait().unwrap().is_some());
    }
}
