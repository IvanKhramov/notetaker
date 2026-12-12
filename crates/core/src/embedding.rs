//! Small stdio client: the main app never links an inference runtime/tokenizer.
use crate::{Embedder, Error, Result};
use directories::ProjectDirs;
use notetaker_runtime::process::{Child, Kind};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

pub const MODEL_ID: &str = "multilingual-e5-small-int8-761b726-mean-v1";
pub const MODEL_DIRECTORY: &str = "multilingual-e5-small";
pub const MODEL_ROOT: &str = "https://huggingface.co/Xenova/multilingual-e5-small/resolve/761b726dd34fb83930e26aab4e9ac3899aa1fa78";
pub const MODEL_FILES: &[(&str, &str, u64, &str)] = &[
    (
        "onnx/model_quantized.onnx",
        "model.onnx",
        118_308_185,
        "f80102d3f2a1229f387d3c81909990d8945513e347b0eab049f7de3c6f98c193",
    ),
    (
        "tokenizer.json",
        "tokenizer.json",
        17_082_730,
        "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
    ),
];
#[derive(Serialize, Deserialize)]
pub struct EmbedRequest {
    pub text: String,
    pub query: bool,
}
#[derive(Serialize, Deserialize)]
pub struct EmbedResponse {
    #[serde(default)]
    pub vector: Vec<f32>,
    pub error: Option<String>,
}
// Desktop preference, separate from the process environment (which is unsafe to
// mutate once workers exist). Child processes receive the resolved path explicitly.
static MODELS_DIRECTORY: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

pub fn set_models_dir(path: PathBuf) {
    *MODELS_DIRECTORY.write().expect("models directory lock") = Some(path);
}

pub fn models_dir() -> Result<PathBuf> {
    if let Some(path) = MODELS_DIRECTORY
        .read()
        .expect("models directory lock")
        .clone()
    {
        return Ok(path);
    }
    if let Some(path) = std::env::var_os("NOTETAKER_MODELS_DIR") {
        return Ok(PathBuf::from(path));
    }
    ProjectDirs::from("", "", "notetaker")
        .map(|d| d.data_local_dir().join("models"))
        .ok_or_else(|| Error::Embedding("Не найден каталог моделей".into()))
}
pub fn model_dir() -> Result<PathBuf> {
    Ok(models_dir()?.join(MODEL_DIRECTORY))
}
pub fn worker_install_path() -> Result<PathBuf> {
    Ok(models_dir()?
        .join(".workers")
        .join(env!("CARGO_PKG_VERSION"))
        .join(if cfg!(windows) {
            "notetaker-embed.exe"
        } else {
            "notetaker-embed"
        }))
}
pub fn worker_path() -> PathBuf {
    if let Some(path) = std::env::var_os("NOTETAKER_EMBED_BIN") {
        return PathBuf::from(path);
    }
    let name = if cfg!(windows) {
        "notetaker-embed.exe"
    } else {
        "notetaker-embed"
    };
    std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .map(|p| p.with_file_name(name))
        .filter(|p| p.is_file())
        .or_else(|| worker_install_path().ok().filter(|p| p.is_file()))
        .unwrap_or_else(|| name.into())
}
pub fn installed() -> bool {
    model_dir().is_ok_and(|dir| installed_at(&dir))
}
/// The GUI and the worker use the same size check without loading ONNX weights.
pub fn installed_at(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|(_, name, size, _)| {
        std::fs::metadata(dir.join(name))
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *size)
    })
}
pub struct LocalEmbedder {
    child: Child,
    timeout: Duration,
    input: mpsc::Sender<EmbedRequest>,
    written: Receiver<std::io::Result<()>>,
    output: Receiver<std::io::Result<String>>,
}
/// Terminal application shutdown stops every registered search worker.
pub fn shutdown_workers() {
    notetaker_runtime::process::terminate_kind(Kind::Embedding);
}
impl LocalEmbedder {
    pub fn start() -> Result<Self> {
        if !installed() {
            return Err(Error::Embedding("Модель поиска ещё загружается".into()));
        }
        let mut command = Command::new(worker_path());
        command
            .arg("serve")
            .arg(model_dir()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if notetaker_runtime::diagnostics::enabled() {
                Stdio::piped()
            } else {
                Stdio::inherit()
            });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000 | 0x00004000); // Hidden, below normal.
        }
        let child =
            notetaker_runtime::process::spawn(&mut command, Kind::Embedding).map_err(|error| {
                Error::Embedding(format!("Не удалось запустить notetaker-embed: {error}"))
            })?;
        Ok(Self::from_child(child, Duration::from_secs(180)))
    }

    fn from_child(mut child: Child, timeout: Duration) -> Self {
        if let Some(stderr) = child.stderr.take() {
            notetaker_runtime::diagnostics::capture_stderr(stderr);
        }
        let mut stdin = child.stdin.take().expect("piped stdin");
        let (input, requests) = mpsc::channel::<EmbedRequest>();
        let (ack, written) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            for request in requests {
                let result = (|| -> std::io::Result<()> {
                    serde_json::to_writer(&mut stdin, &request)?;
                    stdin.write_all(b"\n")?;
                    stdin.flush()
                })();
                let failed = result.is_err();
                if ack.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let handle = child.handle();
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, output) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                let result = reader.by_ref().take(1_048_577).read_line(&mut line);
                let value = match result {
                    Ok(0) => break,
                    Ok(_) if line.len() > 1_048_576 => {
                        Err(std::io::Error::other("Слишком большой ответ воркера"))
                    }
                    Ok(_) if !line.ends_with('\n') => {
                        Err(std::io::Error::other("Неполный ответ воркера"))
                    }
                    Ok(_) => Ok(line),
                    Err(e) => Err(e),
                };
                let failed = value.is_err();
                if failed {
                    handle.terminate();
                }
                if tx.send(value).is_err() || failed {
                    break;
                }
            }
        });
        Self {
            child,
            timeout,
            input,
            written,
            output,
        }
    }
}
impl Embedder for LocalEmbedder {
    fn model_id(&self) -> &str {
        MODEL_ID
    }
    fn is_local(&self) -> bool {
        true
    }
    fn embed(&mut self, text: &str, query: bool) -> Result<Vec<f32>> {
        let deadline = Instant::now() + self.timeout;
        let exchange = || -> Result<EmbedResponse> {
            self.input
                .send(EmbedRequest {
                    text: text.into(),
                    query,
                })
                .map_err(|_| Error::Embedding("Воркер поиска завершился".into()))?;
            receive(&self.written, deadline)?;
            let line = receive(&self.output, deadline)?;
            Ok(serde_json::from_str(&line)?)
        };
        let response = exchange().inspect_err(|_| {
            // Never reuse a stream after a timeout, truncated frame or protocol error.
            let _ = self.child.kill();
        })?;
        if let Some(error) = response.error {
            return Err(Error::Embedding(error));
        }
        Ok(response.vector)
    }
}
fn receive<T>(channel: &Receiver<std::io::Result<T>>, deadline: Instant) -> Result<T> {
    match channel.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(value) => Ok(value?),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Embedding(
            "Превышено время ожидания ответа воркера".into(),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Embedding(
            "Воркер поиска завершился: проверьте модель в настройках".into(),
        )),
    }
}

impl Drop for LocalEmbedder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(all(test, unix))]
mod shutdown_tests {
    use super::*;
    #[test]
    fn blocked_input_and_oversized_output_terminate_the_worker() {
        let spawn = |script, timeout| {
            let child = notetaker_runtime::process::spawn(
                Command::new("/bin/sh")
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                Kind::Background,
            )
            .unwrap();
            LocalEmbedder::from_child(child, timeout)
        };
        let mut stalled = spawn("exec sleep 60", Duration::from_millis(150));
        let error = stalled.embed(&"x".repeat(900_000), false).unwrap_err();
        assert!(error.to_string().contains("время ожидания"));
        assert!(stalled.child.try_wait().unwrap().is_some());

        let mut oversized = spawn(
            "read line; head -c 1048577 /dev/zero; echo; exec sleep 60",
            Duration::from_secs(10),
        );
        let error = oversized.embed("hello", false).unwrap_err();
        assert!(error.to_string().contains("Слишком большой"));
        assert!(oversized.child.try_wait().unwrap().is_some());
        assert!(oversized.output.recv().is_err());
    }

    #[test]
    fn shutdown_reaps_all_registered_local_search_workers() {
        let mut asr = notetaker_runtime::process::spawn(
            Command::new("/bin/sh").args(["-c", "exec sleep 60"]),
            Kind::Asr,
        )
        .unwrap();
        let mut child = notetaker_runtime::process::spawn(
            Command::new("/bin/sh").args(["-c", "exec sleep 60"]),
            Kind::Embedding,
        )
        .unwrap();
        shutdown_workers();
        assert!(
            asr.try_wait().unwrap().is_none(),
            "normal exit must allow the final ASR pass to finish"
        );
        asr.kill().unwrap();
        assert!(!asr.wait().unwrap().success());
        assert!(!child.wait().unwrap().success());
        assert!(
            notetaker_runtime::process::spawn(&mut Command::new("/bin/sh"), Kind::Embedding)
                .is_err()
        );
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    #[test]
    fn installed_embedding_model_rejects_truncated_missing_or_non_file_entries() {
        let root = tempfile::tempdir().unwrap();
        for (_, name, size, _) in MODEL_FILES {
            std::fs::File::create(root.path().join(name))
                .unwrap()
                .set_len(*size)
                .unwrap();
        }
        assert!(installed_at(root.path()));
        for (_, name, size, _) in MODEL_FILES {
            std::fs::OpenOptions::new()
                .write(true)
                .open(root.path().join(name))
                .unwrap()
                .set_len(size - 1)
                .unwrap();
            assert!(!installed_at(root.path()), "truncated {name}");
            std::fs::remove_file(root.path().join(name)).unwrap();
            assert!(!installed_at(root.path()), "missing {name}");
            std::fs::create_dir(root.path().join(name)).unwrap();
            assert!(!installed_at(root.path()), "directory {name}");
            std::fs::remove_dir(root.path().join(name)).unwrap();
            std::fs::File::create(root.path().join(name))
                .unwrap()
                .set_len(*size)
                .unwrap();
            assert!(installed_at(root.path()));
        }
    }
}
