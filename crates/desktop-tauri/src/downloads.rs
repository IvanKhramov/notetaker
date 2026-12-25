use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};
use tauri::ipc::Channel;

#[derive(Default)]
pub struct Download(Mutex<Option<Cancellation>>);

struct Request {
    model: String,
    diarize: bool,
    dir: PathBuf,
}
impl Request {
    fn new(state: &Shared, model: Option<String>, diarize: Option<bool>) -> Reply<Self> {
        let b = state.lock().map_err(|_| "Сервис недоступен")?;
        Ok(Self {
            model: model.unwrap_or_else(|| b.settings.model.clone()),
            diarize: diarize.unwrap_or(b.settings.diarize),
            dir: b.settings.models_path(),
        })
    }
    fn models(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.model.as_str())
            .chain((self.diarize && self.model != "diarization").then_some("diarization"))
    }
    fn command(&self, action: &str, model: &str) -> Result<Command> {
        let mut cmd = Command::new(AsrConfig::new(model)?.binary);
        cmd.env("NOTETAKER_MODELS_DIR", &self.dir)
            .args([action, model])
            .stdin(Stdio::null());
        Ok(cmd)
    }
    fn plan(&self, cancel: &Cancellation) -> Result<Value> {
        let mut files = Vec::new();
        let (mut missing, mut total) = (0u64, 0u64);
        for model in self.models() {
            let (child, _lease) = cancel.spawn(
                self.command("download-plan", model)?
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )?;
            let out = child.wait_with_output()?;
            ensure!(
                out.status.success(),
                "Не удалось получить план загрузки: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            for line in std::str::from_utf8(&out.stdout)?.lines() {
                let parts: Vec<_> = line.split_whitespace().collect();
                let ["NOTETAKER_DOWNLOAD_PLAN", name, size, ready @ ("0" | "1")] = parts.as_slice()
                else {
                    anyhow::bail!("Неверный ответ загрузчика")
                };
                let bytes = size.parse::<u64>()?;
                let installed = *ready == "1";
                total += bytes;
                if !installed {
                    missing += bytes;
                }
                files.push(json!({"name":name,"bytes":bytes,"installed":installed}));
            }
        }
        ensure!(!files.is_empty(), "Пустой план загрузки");
        Ok(json!({"model":self.model,"files":files,"missing_bytes":missing,"total_bytes":total}))
    }
    fn run(&self, cancel: &Cancellation, progress: &Channel<Value>) -> Result<()> {
        let total = self.plan(cancel)?["missing_bytes"]
            .as_u64()
            .unwrap_or_default();
        let mut counts = HashMap::new();
        let mut downloaded = 0u64;
        let emit = |stage: &str, file: &str, bytes: u64, status: &str| {
            let percent = if status == "done" {
                100
            } else {
                bytes
                    .saturating_mul(100)
                    .checked_div(total)
                    .unwrap_or(0)
                    .min(99)
            };
            let _ = progress.send(json!({
                "stage":stage,
                "file":file,
                "downloaded_bytes":bytes,
                "total_bytes":total,
                "percent":percent,
                "status":status
            }));
        };
        emit("download", "", 0, "running");
        let result = (|| -> Result<()> {
            for model in self.models() {
                let (mut child, _lease) = cancel.spawn(
                    self.command("download", model)?
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped()),
                )?;
                let stderr = child.stderr.take().context("Нет stderr загрузчика")?;
                for line in BufReader::new(stderr).lines() {
                    let line = line?;
                    if let ["NOTETAKER_DOWNLOAD", file, n, _] =
                        line.split_whitespace().collect::<Vec<_>>().as_slice()
                        && let Ok(n) = n.parse::<u64>()
                    {
                        let previous = counts.insert((*file).to_string(), n).unwrap_or_default();
                        downloaded = downloaded.saturating_sub(previous).saturating_add(n);
                        emit("download", file, downloaded, "running");
                    }
                }
                let status = child.wait()?;
                ensure!(!cancel.is_cancelled(), "Загрузка отменена");
                ensure!(status.success(), "Не удалось загрузить {model}");
            }
            Ok(())
        })();
        if result.is_ok() {
            emit("complete", "", total, "done")
        } else {
            emit(
                "download",
                "",
                downloaded,
                if cancel.is_cancelled() {
                    "cancelled"
                } else {
                    "error"
                },
            )
        }
        result
    }
}
#[tauri::command]
pub async fn asr_download_plan(
    state: State<'_, Shared>,
    model: Option<String>,
    diarize: Option<bool>,
) -> Reply<Value> {
    let req = Request::new(&state, model, diarize)?;
    blocking(move || req.plan(&Cancellation::default())).await
}
#[tauri::command]
pub async fn asr_download_start(
    state: State<'_, Shared>,
    job: State<'_, Download>,
    model: Option<String>,
    diarize: Option<bool>,
    progress: Channel<Value>,
) -> Reply<()> {
    let req = Request::new(&state, model, diarize)?;
    let cancel = Cancellation::default();
    {
        let mut slot = job.0.lock().map_err(|_| "Загрузчик недоступен")?;
        if slot.is_some() {
            return Err("Загрузка уже идёт".into());
        }
        *slot = Some(cancel.clone());
    }
    let result = blocking(move || req.run(&cancel, &progress)).await;
    job.0.lock().map_err(|_| "Загрузчик недоступен")?.take();
    result
}
#[tauri::command]
pub fn asr_download_cancel(job: State<'_, Download>) {
    if let Ok(slot) = job.0.lock()
        && let Some(cancel) = slot.as_ref()
    {
        cancel.cancel()
    }
}
