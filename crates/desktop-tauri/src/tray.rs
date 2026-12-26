use super::*;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::cell::RefCell;
use tauri::{
    AppHandle, WebviewUrl, WebviewWindowBuilder, menu::MenuBuilder, tray::TrayIconBuilder,
};

fn open(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
fn action(app: &AppHandle, key: &str) {
    let app = app.clone();
    let key = key.to_owned();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = dispatch(&app, &key).await {
            open(&app);
            let _ = app.emit("notetaker://notice", e);
        }
    });
}
async fn dispatch(app: &AppHandle, key: &str) -> Reply<()> {
    let state = app.state::<Shared>();
    if key == "dictate" {
        dictation_worker::toggle_dictation(app.clone(), state, app.state()).await?;
        return Ok(());
    }
    let (status, busy) = {
        let mut b = state.lock().map_err(|_| "Сервис недоступен")?;
        if b.dictation.busy() && key != "open" {
            return Err("Сначала завершите диктовку".into());
        }
        (b.poll(), b.import.is_some())
    };
    match key {
        "quit" if busy || status.phase != RecordingPhase::Idle => {
            return Err("Сначала завершите запись или обработку".into());
        }
        "quit" => app.exit(0),
        "record" | "toggle" if status.phase == RecordingPhase::Idle => {
            open(app);
            start_recording(
                state,
                "Встреча".into(),
                None,
                "Обычный".into(),
                None,
                "Система".into(),
                None,
                None,
            )
            .await?;
            toggle_indicator(app.clone(), true).await?;
            let _ = app.emit(
                "notetaker://notice",
                "Запись началась. Предупредите участников.",
            );
        }
        "stop" | "toggle" => stop_recording(state).await?,
        "pause" if status.phase == RecordingPhase::Paused => resume_recording(state).await?,
        "pause" => pause_recording(state).await?,
        "bookmark" => add_bookmark(state).await?,
        "recap" => {
            open(app);
            let id = status.meeting_id.ok_or("Нет активной записи")?;
            let record = documents::run_quick_view(state, app.state(), id, "brief".into()).await?;
            let _ = app.emit("notetaker://notice", record.content);
        }
        _ => open(app),
    }
    Ok(())
}
#[tauri::command]
pub async fn toggle_indicator(app: AppHandle, show: bool) -> Reply<()> {
    set_indicator(&app, show)
}
pub(crate) fn set_indicator(app: &AppHandle, show: bool) -> Reply<()> {
    if let Some(w) = app.get_webview_window("indicator") {
        return (if show { w.show() } else { w.hide() }).map_err(|e| e.to_string());
    }
    if show {
        WebviewWindowBuilder::new(
            app,
            "indicator",
            WebviewUrl::App("index.html?window=indicator".into()),
        )
        .title("Запись")
        .inner_size(360., 72.)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .build()
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// Windows and macOS bind registrations to the event-loop thread.
thread_local! {
    static KEYS:RefCell<Option<(GlobalHotKeyManager,Vec<HotKey>)>>=const{RefCell::new(None)};
}
pub(crate) fn register_from_settings(app: &AppHandle, s: &AppSettings) -> Result<()> {
    let dictate = if s.dictation_enabled {
        s.dictation_hotkey.as_str()
    } else {
        ""
    };
    register(
        app,
        [&s.hotkey, &s.recap_hotkey, &s.bookmark_hotkey, dictate],
    )
}
fn register(app: &AppHandle, values: [&str; 4]) -> Result<()> {
    let mut keys = Vec::new();
    let mut actions = HashMap::new();
    for (value, action) in values
        .into_iter()
        .zip(["toggle", "recap", "bookmark", "dictate"])
    {
        if value.trim().is_empty() {
            continue;
        }
        let key = value.trim().parse::<HotKey>()?;
        ensure!(
            actions.insert(key.id(), action).is_none(),
            "Сочетания должны отличаться"
        );
        keys.push(key);
    }
    KEYS.with_borrow_mut(|slot| -> Result<()> {
        if slot.is_none() {
            *slot = Some((GlobalHotKeyManager::new()?, vec![]))
        }
        let (manager, old) = slot.as_mut().unwrap();
        let mut added = vec![];
        for key in keys.iter().filter(|k| !old.contains(k)) {
            if let Err(e) = manager.register(*key) {
                let _ = manager.unregister_all(&added);
                return Err(e.into());
            }
            added.push(*key);
        }
        for key in old.iter().filter(|k| !keys.contains(k)) {
            manager.unregister(*key)?;
        }
        *old = keys;
        Ok(())
    })?;
    let app = app.clone();
    // global-hotkey's handler is write-once, so replace the dispatch table instead.
    app.state::<Bindings>()
        .0
        .lock()
        .unwrap()
        .clone_from(&actions);
    Ok(())
}
#[derive(Default)]
struct Bindings(Mutex<HashMap<u32, &'static str>>);
command!(pub(crate) hotkey_status()->Value,|b|{
    let s=&b.settings;
    Ok(json!({
        "hotkey":s.hotkey,
        "recap_hotkey":s.recap_hotkey,
        "bookmark_hotkey":s.bookmark_hotkey,
        "dictation_hotkey":s.dictation_hotkey,
        "registered":b.hotkey_error.is_none() && ([&s.hotkey,&s.recap_hotkey,&s.bookmark_hotkey].iter().any(|k|!k.is_empty()) || (s.dictation_enabled && !s.dictation_hotkey.is_empty())),
        "error":b.hotkey_error
    }))
});
#[tauri::command]
pub fn save_hotkeys(
    app: AppHandle,
    state: State<'_, Shared>,
    hotkey: String,
    recap_hotkey: String,
    bookmark_hotkey: String,
) -> Reply<()> {
    let mut b = state.lock().map_err(|_| "Сервис недоступен")?;
    let dictate = if b.settings.dictation_enabled {
        b.settings.dictation_hotkey.clone()
    } else {
        String::new()
    };
    register(&app, [&hotkey, &recap_hotkey, &bookmark_hotkey, &dictate])
        .map_err(|e| e.to_string())?;
    if let Err(e) = b.configure(|s| {
        s.hotkey = hotkey;
        s.recap_hotkey = recap_hotkey;
        s.bookmark_hotkey = bookmark_hotkey
    }) {
        let s = &b.settings;
        let _ = register_from_settings(&app, s);
        return Err(e.to_string());
    }
    b.hotkey_error = None;
    Ok(())
}
pub fn setup(app: &mut tauri::App) -> Result<()> {
    let menu = MenuBuilder::new(app)
        .text("record", "Записать")
        .text("pause", "Пауза / продолжить")
        .text("stop", "Остановить")
        .text("dictate", "Диктовка: начать / завершить")
        .separator()
        .text("open", "Открыть")
        .text("quit", "Выйти")
        .build()?;
    let icon =
        tauri::image::Image::from_bytes(include_bytes!("../../app/assets/notetaker-256.png"))?;
    let tray = TrayIconBuilder::new()
        .icon(icon)
        .tooltip("notetaker")
        .menu(&menu)
        .on_menu_event(|app, event| action(app, event.id().as_ref()))
        .build(app);
    let enabled = tray.is_ok();
    if let Err(e) = tray {
        diagnostics::event(&format!("tray: {e}"));
    }
    let main = app
        .get_webview_window("main")
        .context("Нет главного окна")?;
    let w = main.clone();
    main.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let busy = w.state::<Shared>().try_lock().map_or(true, |mut b| {
                b.import.is_some() || b.phase() != RecordingPhase::Idle
            });
            if enabled || busy {
                api.prevent_close();
                if enabled {
                    let _ = w.hide();
                }
            }
        }
    });
    app.manage(Bindings::default());
    let handle = app.handle().clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.state() == HotKeyState::Pressed
            && let Some(key) = handle
                .state::<Bindings>()
                .0
                .lock()
                .unwrap()
                .get(&event.id())
                .copied()
        {
            action(&handle, key)
        }
    }));
    let state = app.state::<Shared>();
    let mut b = state.lock().unwrap();
    let err = register_from_settings(app.handle(), &b.settings)
        .err()
        .map(|e| e.to_string());
    b.hotkey_error = err;
    Ok(())
}
