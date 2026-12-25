#[cfg(not(any(windows, target_os = "macos")))]
pub fn start(_: tauri::AppHandle) {}

#[cfg(any(windows, target_os = "macos"))]
pub fn start(app: tauri::AppHandle) {
    use super::*;
    use notetaker_detect::{CallDetector, DetectConfig, DetectEvent, KNOWN_APPS};
    std::thread::spawn(move || {
        #[cfg(windows)]
        let provider = notetaker_detect::WindowsSnapshot;
        #[cfg(target_os = "macos")]
        let provider = notetaker_detect::MacosSnapshot;
        let mut detector = CallDetector::new(provider, DetectConfig::default());
        let origin = std::time::Instant::now();
        let state = app.state::<Shared>();
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let Ok(mut b) = state.try_lock() else {
                continue;
            };
            if !b.settings.detect_calls || b.import.is_some() || b.phase() != RecordingPhase::Idle {
                continue;
            }
            let s = b.settings.clone();
            drop(b);
            let opted = |name: &str| {
                s.auto_record_apps
                    .iter()
                    .any(|a| a.trim().eq_ignore_ascii_case(name))
            };
            detector.set_detect_browsers(
                s.detect_browsers
                    || KNOWN_APPS
                        .iter()
                        .any(|(exe, name, browser)| *browser && (opted(name) || opted(exe))),
            );
            detector.configure_apps(
                s.detect_any_microphone,
                &s.call_apps.lines().map(str::to_owned).collect::<Vec<_>>(),
            );
            for event in detector.poll(origin.elapsed()) {
                let DetectEvent::CallStarted { app: name, pid, .. } = event else {
                    continue;
                };
                let known = KNOWN_APPS
                    .iter()
                    .find(|(_, label, _)| label.eq_ignore_ascii_case(&name));
                let browser = known.is_some_and(|(_, _, browser)| *browser);
                let auto = opted(&name) || known.is_some_and(|(exe, _, _)| opted(exe));
                if browser && !s.detect_browsers && !auto {
                    continue;
                }
                let Ok(mut current) = state.try_lock() else {
                    continue;
                };
                if !current.settings.detect_calls
                    || current.settings.auto_record_apps != s.auto_record_apps
                    || current.import.is_some()
                    || current.phase() != RecordingPhase::Idle
                {
                    break;
                }
                drop(current);
                let payload = json!({"app":name,"pid":pid,"is_browser":browser,"auto_record":auto});
                let _ = app.emit_to("main", "notetaker://call-detected", &payload);
                if auto {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.unminimize();
                    }
                    let _ = app.emit_to(
                        "main",
                        "notetaker://notice",
                        "Автозапись звонка. Предупредите участников.",
                    );
                    let _ = app.emit_to("main", "notetaker://call-auto-record", &payload);
                    break;
                }
            }
        }
    });
}
