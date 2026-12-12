#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::var_os("NOTETAKER_SMOKE").is_some_and(|v| v == "1") {
        std::process::exit(match notetaker_desktop::smoke_check() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("smoke check failed: {error:#}");
                3
            }
        });
    }
    #[cfg(any(windows, unix))]
    if std::env::args_os().skip(1).any(|arg| arg == "--quit") {
        std::process::exit(
            if notetaker_runtime::platform::Instance::request_quit().is_ok() {
                0
            } else {
                2
            },
        );
    }
    #[cfg(any(windows, unix))]
    let _instance = match notetaker_runtime::platform::Instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(error) => {
            eprintln!("Не удалось получить блокировку экземпляра: {error:#}");
            std::process::exit(1);
        }
    };
    let _ = notetaker_runtime::diagnostics::init();
    #[cfg(any(windows, unix))]
    let _ = notetaker_runtime::platform::capture_app_stderr();

    let result = notetaker_desktop::run();
    notetaker_runtime::process::terminate_all();
    notetaker_runtime::diagnostics::event(if result.is_ok() {
        "app exit"
    } else {
        "app exit error"
    });
    if let Err(error) = result {
        eprintln!("Не удалось запустить notetaker: {error:#}");
        std::process::exit(1);
    }
}
