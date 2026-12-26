//! Private, microphone-only dictation. The warm worker and history live for this app run.
use super::*;
use notetaker_core::dictation::{DictationEntry, DictationSnippet};
use notetaker_pipeline::dictation::DictationEngine;
use serde::Serialize;
use std::{collections::VecDeque, io::Write, process::Command, time::Instant};
use tauri::AppHandle;

const LIMIT: Duration = Duration::from_secs(120);
// Enter the transcribing phase on the last microphone poll, before record()
// reaches its own hard deadline and stops polling the callback.
const STOP_AT: Duration = Duration::from_millis(119_950);
const HISTORY_LIMIT: usize = 200;
const EVENT: &str = "notetaker://dictation-state";

// app.toml has a strict shared schema. Keep desktop-only output preferences alongside it.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Output {
    dictation_auto_paste: bool,
    show_indicator: bool,
}

impl Output {
    fn load() -> Result<Self> {
        let path = AppSettings::config_path()?.with_file_name("dictation.toml");
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(self) -> Result<()> {
        let path = AppSettings::config_path()?.with_file_name("dictation.toml");
        let dir = path.parent().context("Нет каталога настроек")?;
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(toml::to_string(&self)?.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }
}

#[derive(Default, PartialEq, Eq, Debug, Clone, Copy)]
enum Phase {
    #[default]
    Idle,
    Starting,
    Listening,
    Transcribing,
    Cancelling,
    // Clipboard writes are irreversible. Cancellation must win before this point.
    Delivering,
}

#[derive(Default)]
struct Session {
    phase: Phase,
    last_error: Option<String>,
    history: VecDeque<DictationEntry>,
    output: Output,
}

impl Session {
    fn status(&self, s: &AppSettings) -> Value {
        let phase = match self.phase {
            Phase::Idle => "idle",
            Phase::Starting => "starting",
            Phase::Listening => "listening",
            Phase::Transcribing | Phase::Delivering => "transcribing",
            Phase::Cancelling => "cancelling",
        };
        json!({
            "phase":phase, "last_text":self.history.back().map(|e| &e.text),
            "last_error":self.last_error, "history_count":self.history.len(),
            "enabled":s.dictation_enabled, "hotkey":s.dictation_hotkey,
            "snippets":s.dictation_snippets, "auto_paste":self.output.dictation_auto_paste,
            "show_indicator":self.output.show_indicator,
        })
    }

    fn begin(&mut self, s: &AppSettings, meeting: RecordingPhase, importing: bool) -> Result<()> {
        ensure!(self.phase == Phase::Idle, "Диктовка уже запущена");
        ensure!(
            meeting == RecordingPhase::Idle && !importing,
            "Сначала завершите запись встречи или импорт"
        );
        ensure!(s.dictation_enabled, "Включите диктовку в настройках");
        // Dictation always uses the local worker, even for Hybrid profiles and
        // when force_local_mode is set. Never construct a remote ASR or LLM.
        ensure!(
            s.managed_policy
                .allowed_asr_modes
                .as_ref()
                .is_none_or(|modes| modes.iter().any(|m| m == "local")),
            "Локальное распознавание запрещено политикой"
        );
        self.last_error = None;
        self.phase = Phase::Starting;
        Ok(())
    }

    fn listen(&mut self) -> bool {
        if self.phase != Phase::Starting {
            return false;
        }
        self.phase = Phase::Listening;
        true
    }

    fn stop(&mut self) -> Reply<()> {
        if self.phase != Phase::Listening {
            return Err("Диктовка не записывается".into());
        }
        self.phase = Phase::Transcribing;
        Ok(())
    }

    fn cancel(&mut self) -> Reply<()> {
        match self.phase {
            Phase::Idle => return Err("Нет активной диктовки".into()),
            Phase::Delivering => return Err("Текст уже передаётся в буфер обмена".into()),
            _ => self.phase = Phase::Cancelling,
        }
        Ok(())
    }

    fn accept(&mut self, text: String) -> bool {
        if self.phase != Phase::Transcribing {
            return false;
        }
        self.phase = Phase::Delivering;
        if self.history.len() >= HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(DictationEntry {
            timestamp: Utc::now(),
            text,
            cancelled: false,
        });
        true
    }

    fn finish(&mut self, error: Option<String>) {
        if self.phase != Phase::Cancelling {
            self.last_error = error;
        }
        self.phase = Phase::Idle;
    }

    fn undo(&mut self) -> Reply<Value> {
        if self.phase != Phase::Idle {
            return Err("Сначала завершите диктовку".into());
        }
        let undone = self.history.pop_back().ok_or("История диктовки пуста")?;
        Ok(json!({
            "undone":undone, "previous_text":self.history.back().map(|e| &e.text),
            "history_count":self.history.len()
        }))
    }
}

fn snippets(s: &AppSettings) -> Vec<DictationSnippet> {
    s.dictation_snippets
        .iter()
        .map(|item| DictationSnippet {
            trigger: item.trigger.clone(),
            replacement: item.text.clone(),
            case_sensitive: false,
        })
        .collect()
}

struct Warm {
    config: AsrConfig,
    engine: DictationEngine,
}

fn same_worker(old: &AsrConfig, next: &AsrConfig) -> bool {
    old.model == next.model
        && old.binary == next.binary
        && old.provider == next.provider
        && old.num_threads == next.num_threads
        && old.vocabulary.prompt_context() == next.vocabulary.prompt_context()
}

#[derive(Clone, Default)]
pub(crate) struct DictationWorker {
    session: Arc<Mutex<Session>>,
    warm: Arc<Mutex<Option<Warm>>>,
}

// A detached task has no caller to restore the session if capture unwinds.
struct SessionGuard<'a, F: FnOnce(&Session)> {
    worker: &'a DictationWorker,
    on_failure: Option<F>,
}

impl<F: FnOnce(&Session)> Drop for SessionGuard<'_, F> {
    fn drop(&mut self) {
        let Some(notify) = self.on_failure.take() else {
            return;
        };
        // Never reuse an engine interrupted partway through transcription.
        self.worker
            .warm
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.worker.warm.clear_poison();
        let mut session = self.worker.lock();
        session.finish(Some("Сбой диктовки. Попробуйте ещё раз.".into()));
        // A failure in the window runtime must not cause a second panic on unwind.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notify(&session)));
    }
}

impl DictationWorker {
    pub(crate) fn new() -> Self {
        let worker = Self::default();
        match Output::load() {
            Ok(output) => worker.lock().output = output,
            Err(_) => diagnostics::event("Не удалось прочитать настройки вывода диктовки"),
        }
        worker
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn busy(&self) -> bool {
        self.lock().phase != Phase::Idle
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.lock().cancel();
        if let Ok(mut slot) = self.warm.try_lock() {
            slot.take();
        }
    }

    fn record(
        &self,
        app: &AppHandle,
        s: &AppSettings,
        lib: &Library,
        show_indicator: bool,
        ready: &tauri::async_runtime::Sender<Reply<Value>>,
    ) -> Result<String> {
        ensure!(self.lock().phase == Phase::Starting, "Диктовка отменена");
        let (config, _) = import_worker::options(s, lib, None, Mode::Local)?;
        let mut slot = self.warm.lock().unwrap_or_else(|e| e.into_inner());
        if !slot
            .as_ref()
            .is_some_and(|warm| same_worker(&warm.config, &config))
        {
            slot.take();
            let engine = DictationEngine::new(config.clone())
                .context("Не удалось загрузить локальную модель диктовки")?;
            *slot = Some(Warm { config, engine });
        }
        ensure!(self.lock().phase == Phase::Starting, "Диктовка отменена");
        let engine = &mut slot.as_mut().unwrap().engine;
        engine.enable_itn = s.enable_itn;
        engine.snippets = snippets(s);
        if show_indicator && tray::set_indicator(app, true).is_err() {
            let _ = app.emit(
                "notetaker://notice",
                "Не удалось открыть индикатор диктовки",
            );
        }
        let started = std::cell::OnceCell::new();
        let result = engine.record(LIMIT, || {
            // The first poll happens after the microphone starts, including on a cold model.
            let mut session = self.lock();
            if session.listen() {
                let status = session.status(s);
                let _ = app.emit(EVENT, &status);
                let _ = ready.try_send(Ok(status));
            }
            if started.get_or_init(Instant::now).elapsed() >= STOP_AT && session.stop().is_ok() {
                let _ = app.emit(EVENT, session.status(s));
            }
            session.phase != Phase::Listening
        });
        if result.is_err() {
            slot.take();
        }
        let text = result.context("Ошибка диктовки. Проверьте микрофон и локальную модель")?;
        ensure!(!text.trim().is_empty(), "Не удалось распознать речь");
        Ok(text)
    }

    fn run(
        &self,
        app: AppHandle,
        s: AppSettings,
        lib: Library,
        output: Output,
        ready: tauri::async_runtime::Sender<Reply<Value>>,
    ) {
        let mut guard = SessionGuard {
            worker: self,
            on_failure: Some(|session: &Session| {
                if output.show_indicator {
                    let _ = tray::set_indicator(&app, false);
                }
                let _ = app.emit(EVENT, session.status(&s));
            }),
        };
        let focus = output.dictation_auto_paste.then(focused_window).flatten();
        let result = self
            .record(&app, &s, &lib, output.show_indicator, &ready)
            .and_then(|text| {
                let auto_paste = {
                    let mut session = self.lock();
                    // The pipeline may also stop on its own deadline or end of stream.
                    if session.stop().is_ok() {
                        let _ = app.emit(EVENT, session.status(&s));
                    }
                    if !session.accept(text.clone()) {
                        return Ok(None);
                    }
                    output.dictation_auto_paste && session.output.dictation_auto_paste
                };
                deliver(&text, auto_paste, focus.as_deref())
            });
        if output.show_indicator {
            let _ = tray::set_indicator(&app, false);
        }
        let mut session = self.lock();
        let cancelled = session.phase == Phase::Cancelling;
        let error = result.as_ref().err().map(ToString::to_string);
        session.finish(error.clone());
        guard.on_failure = None;
        let idle = session.status(&s);
        if !cancelled {
            let mut event = idle.clone();
            event["phase"] = json!(if error.is_some() { "error" } else { "done" });
            let notice = match result {
                Ok(notice) => notice,
                Err(_) => error.as_deref(),
            };
            if let Some(message) = notice {
                event["notice"] = json!(message);
                let _ = app.emit("notetaker://notice", message);
            }
            let _ = app.emit(EVENT, event);
        }
        let _ = app.emit(EVENT, &idle);
        if cancelled {
            let _ = ready.try_send(Ok(idle));
        } else if let Some(error) = error {
            let _ = ready.try_send(Err(error));
        }
    }
}

#[tauri::command(rename = "save_dictation_config")]
pub(crate) fn save_desktop_dictation_config(
    app: AppHandle,
    state: State<'_, Shared>,
    enabled: bool,
    hotkey: String,
    snippets: Option<Vec<notetaker_core::app_config::DictationSnippet>>,
    auto_paste: Option<bool>,
    show_indicator: Option<bool>,
) -> Reply<()> {
    settings::save_dictation_config(app.clone(), state, enabled, hotkey, snippets)?;
    let dictation = app.state::<DictationWorker>();
    let mut session = dictation.lock();
    if !enabled && session.phase != Phase::Idle {
        let _ = session.cancel();
    }
    if auto_paste.is_some() || show_indicator.is_some() {
        let output = Output {
            dictation_auto_paste: auto_paste.unwrap_or(session.output.dictation_auto_paste),
            show_indicator: show_indicator.unwrap_or(session.output.show_indicator),
        };
        output.save().map_err(|e| e.to_string())?;
        session.output = output;
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn dictation_status(
    state: State<'_, Shared>,
    dictation: State<'_, DictationWorker>,
) -> Reply<Value> {
    let b = state.lock().map_err(|_| "Сервис недоступен")?;
    Ok(dictation.lock().status(&b.settings))
}

#[tauri::command]
pub(crate) async fn start_dictation(
    app: AppHandle,
    state: State<'_, Shared>,
    dictation: State<'_, DictationWorker>,
) -> Reply<Value> {
    let (s, lib, output) = {
        let mut b = state.lock().map_err(|_| "Сервис недоступен")?;
        let meeting = b.poll().phase;
        let mut session = dictation.lock();
        if let Err(error) = session.begin(&b.settings, meeting, b.import.is_some()) {
            if session.phase == Phase::Idle {
                session.last_error = Some(error.to_string());
                let mut event = session.status(&b.settings);
                event["phase"] = json!("error");
                let _ = app.emit(EVENT, event);
                let _ = app.emit(EVENT, session.status(&b.settings));
            }
            return Err(error.to_string());
        }
        (b.settings.clone(), b.library.clone(), session.output)
    };
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    let worker = dictation.inner().clone();
    tauri::async_runtime::spawn_blocking(move || worker.run(app, s, lib, output, tx));
    rx.recv().await.ok_or("Сбой запуска диктовки")?
}

#[tauri::command]
pub(crate) fn stop_dictation(
    app: AppHandle,
    state: State<'_, Shared>,
    dictation: State<'_, DictationWorker>,
) -> Reply<Value> {
    let b = state.lock().map_err(|_| "Сервис недоступен")?;
    let mut session = dictation.lock();
    if session.phase == Phase::Starting {
        session.cancel()?;
        return Ok(session.status(&b.settings));
    }
    session.stop()?;
    let status = session.status(&b.settings);
    let _ = app.emit(EVENT, &status);
    Ok(status)
}

#[tauri::command]
pub(crate) fn cancel_dictation(dictation: State<'_, DictationWorker>) -> Reply<()> {
    dictation.lock().cancel()
}

#[tauri::command]
pub(crate) async fn toggle_dictation(
    app: AppHandle,
    state: State<'_, Shared>,
    dictation: State<'_, DictationWorker>,
) -> Reply<Value> {
    if dictation.busy() {
        stop_dictation(app, state, dictation)
    } else {
        start_dictation(app, state, dictation).await
    }
}

#[tauri::command]
pub(crate) fn dictation_history(dictation: State<'_, DictationWorker>) -> Reply<Vec<Value>> {
    Ok(dictation
        .lock()
        .history
        .iter()
        .rev()
        .map(|entry| json!(entry))
        .collect())
}

#[tauri::command]
pub(crate) fn undo_last_dictation(dictation: State<'_, DictationWorker>) -> Reply<Value> {
    dictation.lock().undo()
}

// All script sources are constants. Dictated text only ever travels over stdin.
#[cfg(windows)]
fn powershell(script: &str) -> Command {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Sta", "-Command", script]);
    cmd
}

fn clipboard_command() -> Command {
    #[cfg(windows)]
    return powershell(
        r#"
        $ErrorActionPreference = 'Stop'
        Add-Type -AssemblyName System.Windows.Forms
        [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
        [Windows.Forms.Clipboard]::SetText([Console]::In.ReadToEnd())
    "#,
    );
    #[cfg(target_os = "macos")]
    return Command::new("/usr/bin/pbcopy");
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Command::new("wl-copy")
        } else {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard", "-in"]);
            cmd
        }
    }
}

fn run_helper(cmd: &mut Command, input: Option<&str>) -> Result<String> {
    use notetaker_runtime::process::{Kind, spawn};
    use std::process::Stdio;
    if input.is_some() {
        // Clipboard owners such as xclip may fork. Never leave an output pipe
        // open in the background owner.
        cmd.stdin(Stdio::piped()).stdout(Stdio::null());
    } else {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    }
    let mut child = spawn(cmd.stderr(Stdio::null()), Kind::Background)?;
    let handle = child.handle();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if matches!(
            wait.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            handle.terminate();
        }
    });
    if let Some(text) = input {
        child
            .stdin
            .take()
            .context("Нет канала ввода")?
            .write_all(text.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    drop(done);
    ensure!(out.status.success(), "Ошибка системной команды");
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn command_result(cmd: &mut Command) -> Option<String> {
    run_helper(cmd, None).ok()
}

// Check focus inside the same OS helper that sends the keystroke. If the window
// cannot be identified, leave the text on the clipboard for manual paste.
#[cfg(windows)]
fn window_or_paste(expected: Option<&str>) -> Option<String> {
    command_result(powershell(r#"
        $ErrorActionPreference = 'Stop'
        Add-Type -AssemblyName System.Windows.Forms
        Add-Type -Name Native -Namespace Dictation -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();'
        $id = [Dictation.Native]::GetForegroundWindow().ToInt64()
        if (!$id) { exit 1 }
        if ($env:NOTETAKER_EXPECTED) {
            if ($id.ToString() -ne $env:NOTETAKER_EXPECTED) { exit 1 }
            [Windows.Forms.SendKeys]::SendWait('^v')
        }
        $id
    "#).env("NOTETAKER_EXPECTED", expected.unwrap_or_default()))
}

#[cfg(target_os = "macos")]
fn window_or_paste(expected: Option<&str>) -> Option<String> {
    command_result(
        Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(
                r#"
        set target to system attribute "NOTETAKER_EXPECTED"
        tell application "System Events"
            set p to first application process whose frontmost is true
            set w to value of attribute "AXFocusedWindow" of p
            set wid to value of attribute "AXWindowNumber" of w
            if wid is missing value then error "No focused window"
            set ident to ((unix id of p) as text) & ":" & (wid as text)
            if target is not "" then
                if ident is not target then error "Focus changed"
                keystroke "v" using command down
            end if
            return ident
        end tell
    "#,
            )
            .env("NOTETAKER_EXPECTED", expected.unwrap_or_default()),
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
fn window_or_paste(expected: Option<&str>) -> Option<String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return None;
    }
    let id = command_result(Command::new("xdotool").arg("getwindowfocus"))?;
    if id.parse::<u64>().ok()? == 0 {
        return None;
    }
    if let Some(target) = expected {
        if id != target {
            return None;
        }
        command_result(Command::new("xdotool").args([
            "key",
            "--window",
            target,
            "--clearmodifiers",
            "ctrl+v",
        ]))?;
    }
    Some(id)
}

fn focused_window() -> Option<String> {
    window_or_paste(None).filter(|id| !id.is_empty())
}

fn deliver(text: &str, auto: bool, focus: Option<&str>) -> Result<Option<&'static str>> {
    run_helper(&mut clipboard_command(), Some(text))
        .context("Не удалось скопировать текст. Он сохранён в истории диктовки")?;
    Ok(paste_notice(auto, focus, |id| {
        window_or_paste(Some(id)).is_some()
    }))
}

fn paste_notice(
    auto: bool,
    focus: Option<&str>,
    paste: impl FnOnce(&str) -> bool,
) -> Option<&'static str> {
    if auto && !focus.is_some_and(paste) {
        return Some(
            "Фокус изменился или автовставка недоступна. Текст скопирован в буфер обмена.",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> AppSettings {
        AppSettings {
            dictation_enabled: true,
            dictation_hotkey: "Ctrl+Alt+D".into(),
            ..Default::default()
        }
    }

    fn listening(session: &mut Session, s: &AppSettings) {
        session.begin(s, RecordingPhase::Idle, false).unwrap();
        assert!(session.listen());
        assert_eq!(session.status(s)["phase"], "listening");
    }

    #[test]
    fn panic_releases_busy_slot_and_allows_the_next_dictation() {
        let worker = DictationWorker::default();
        let s = enabled();
        let mut hidden = false;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            listening(&mut worker.lock(), &s);
            let _guard = SessionGuard {
                worker: &worker,
                on_failure: Some(|session: &Session| {
                    hidden = session.phase == Phase::Idle;
                }),
            };
            let _engine = worker.warm.lock().unwrap();
            worker.lock().stop().unwrap();
            panic!("transcription panic");
        }));
        assert!(result.is_err());
        assert!(hidden);
        assert!(!worker.busy());
        assert!(worker.warm.try_lock().unwrap().is_none());
        let mut session = worker.lock();
        assert_eq!(
            session.last_error.as_deref(),
            Some("Сбой диктовки. Попробуйте ещё раз.")
        );
        listening(&mut session, &s);
    }

    #[test]
    fn transitions_and_commit_boundary() {
        let s = enabled();
        let mut session = Session::default();
        assert_eq!(session.status(&s)["phase"], "idle");
        assert!(session.stop().is_err());
        assert!(session.cancel().is_err());
        listening(&mut session, &s);
        assert!(session.begin(&s, RecordingPhase::Idle, false).is_err());
        assert!(!session.accept("premature".into()));
        session.stop().unwrap();
        assert_eq!(session.status(&s)["phase"], "transcribing");
        assert!(session.stop().is_err());
        assert!(session.accept("Привет".into()));
        assert!(!session.accept("duplicate".into()));
        assert!(session.cancel().is_err());
        assert!(session.undo().is_err());
        session.finish(None);
        let done = session.status(&s);
        assert_eq!(done["phase"], "idle");
        assert_eq!(done["last_text"], "Привет");
        assert_eq!(done["history_count"], 1);
        assert!(done["last_error"].is_null());
    }

    #[test]
    fn cancellation_during_warmup_capture_and_transcription_discards_results() {
        let s = enabled();
        let mut session = Session::default();
        for phase in [Phase::Starting, Phase::Listening, Phase::Transcribing] {
            session.begin(&s, RecordingPhase::Idle, false).unwrap();
            if phase != Phase::Starting {
                assert!(session.listen());
            }
            if phase == Phase::Transcribing {
                session.stop().unwrap();
            }
            session.cancel().unwrap();
            assert!(!session.listen());
            assert!(session.stop().is_err());
            assert!(!session.accept("late result".into()));
            session.finish(Some("cancelled".into()));
            assert_eq!(session.phase, Phase::Idle);
            assert!(session.history.is_empty());
            assert!(session.last_error.is_none());
        }
    }

    #[test]
    fn errors_recover_and_clipboard_failure_keeps_transcript() {
        let s = enabled();
        let mut session = Session::default();
        listening(&mut session, &s);
        session.finish(Some("Микрофон недоступен".into()));
        assert_eq!(session.status(&s)["last_error"], "Микрофон недоступен");
        assert!(session.history.is_empty());
        listening(&mut session, &s);
        assert!(session.last_error.is_none());
        session.stop().unwrap();
        assert!(session.accept("Текст".into()));
        session.finish(Some("Нет буфера обмена".into()));
        assert_eq!(session.status(&s)["last_text"], "Текст");
        assert_eq!(session.status(&s)["last_error"], "Нет буфера обмена");
    }

    #[test]
    fn excludes_all_meeting_phases_and_import() {
        let mut session = Session::default();
        let s = enabled();
        for phase in [
            RecordingPhase::Starting,
            RecordingPhase::Recording,
            RecordingPhase::Paused,
            RecordingPhase::Finalizing,
        ] {
            assert!(session.begin(&s, phase, false).is_err());
        }
        assert!(session.begin(&s, RecordingPhase::Idle, true).is_err());
        assert_eq!(session.phase, Phase::Idle);
        assert!(
            session
                .begin(&AppSettings::default(), RecordingPhase::Idle, false)
                .is_err()
        );
    }

    #[test]
    fn local_only_regardless_of_profile_or_managed_override() {
        for (mode, force) in [
            (Mode::Local, false),
            (Mode::Hybrid, true),
            (Mode::Hybrid, false),
        ] {
            let mut s = enabled();
            s.mode = mode;
            s.managed_policy.force_local_mode = Some(force);
            let mut session = Session::default();
            for modes in [vec![], vec!["remote".to_owned()]] {
                s.managed_policy.allowed_asr_modes = Some(modes);
                assert!(session.begin(&s, RecordingPhase::Idle, false).is_err());
                assert_eq!(session.phase, Phase::Idle);
            }
            s.managed_policy.allowed_asr_modes = Some(vec!["local".to_owned()]);
            listening(&mut session, &s);
        }
    }

    #[test]
    fn snippet_mapping_and_status_preserve_settings() {
        let mut s = enabled();
        s.dictation_snippets = vec![notetaker_core::app_config::DictationSnippet {
            trigger: "моя почта".into(),
            text: "me@example.org".into(),
        }];
        let session = Session::default();
        let status = session.status(&s);
        assert_eq!(
            status["snippets"],
            json!([{"trigger":"моя почта","text":"me@example.org"}])
        );
        assert_eq!(status["hotkey"], "Ctrl+Alt+D");
        assert_eq!(status["auto_paste"], false);
        assert_eq!(
            notetaker_core::dictation::apply_snippets("Моя почта.", &snippets(&s)),
            "me@example.org"
        );
    }

    #[test]
    fn reuse_depends_on_model_and_vocabulary_including_aliases() {
        let mut old = AsrConfig::new("model").unwrap();
        old.vocabulary = Vocabulary::parse("Notetaker = ноттейкер");
        let mut next = old.clone();
        assert!(same_worker(&old, &next));
        next.vocabulary = Vocabulary::parse("Notetaker = ноуттейкер");
        assert!(!same_worker(&old, &next));
        next = old.clone();
        next.model = "another".into();
        assert!(!same_worker(&old, &next));
        next = old.clone();
        next.num_threads += 1;
        assert!(!same_worker(&old, &next));
    }

    #[test]
    fn paste_requires_opt_in_and_an_identified_window() {
        assert!(paste_notice(false, Some("42"), |_| panic!("disabled")).is_none());
        assert!(paste_notice(true, None, |_| panic!("unknown window")).is_some());
        assert!(paste_notice(true, Some("42"), |id| id == "43").is_some());
        assert!(paste_notice(true, Some("42"), |id| id == "42").is_none());
    }

    #[test]
    fn cloned_worker_shares_admission_and_cancel_state() {
        let worker = DictationWorker::default();
        let backend = worker.clone();
        assert!(!backend.busy());
        listening(&mut worker.lock(), &enabled());
        assert!(backend.busy());
        worker.lock().cancel().unwrap();
        assert!(backend.busy());
        worker.lock().finish(None);
        assert!(!backend.busy());
    }

    #[test]
    fn bounded_history_undo_restores_previous_text() {
        let s = enabled();
        let mut session = Session::default();
        for i in 0..HISTORY_LIMIT + 2 {
            listening(&mut session, &s);
            session.stop().unwrap();
            assert!(session.accept(i.to_string()));
            session.finish(None);
        }
        assert_eq!(session.history.len(), HISTORY_LIMIT);
        assert_eq!(session.history.front().unwrap().text, "2");
        let undo = session.undo().unwrap();
        assert_eq!(undo["undone"]["text"], (HISTORY_LIMIT + 1).to_string());
        assert_eq!(undo["previous_text"], HISTORY_LIMIT.to_string());
        assert_eq!(undo["history_count"], HISTORY_LIMIT - 1);
        while session.history.len() > 1 {
            session.undo().unwrap();
        }
        assert!(session.undo().unwrap()["previous_text"].is_null());
        assert!(session.status(&s)["last_text"].is_null());
        assert!(session.undo().is_err());
    }
}
