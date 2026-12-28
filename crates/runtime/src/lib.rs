//! Desktop distribution utilities, shared by GUI and CLI without UI/ML dependencies.
#[cfg(feature = "distribution")]
pub mod browser_extension;
#[cfg(feature = "distribution")]
pub mod bundle;
pub mod diagnostics;
pub mod file_lock;
pub mod gpu_addon;
pub mod invariants;
pub mod local_llm;
pub mod paths;
pub mod process;
#[cfg(feature = "distribution")]
pub mod report;
#[cfg(feature = "distribution")]
pub mod update;
#[cfg(windows)]
pub mod windows;

#[cfg(unix)]
pub mod unix;
#[cfg(unix)]
pub use unix as platform;
#[cfg(windows)]
pub use windows as platform;

pub mod recording;

fn validate_url(url: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        ["https://", "http://", "mailto:"].iter().any(|scheme| url
            .strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty()))
            && !url.chars().any(char::is_control),
        "Недопустимая ссылка"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_links_and_system_settings_are_separate() {
        for url in [
            "http://localhost",
            "https://example.com",
            "mailto:a@example.com",
        ] {
            validate_url(url).unwrap();
            assert!(platform::open_os_settings(url).is_err());
        }
        for url in [
            "file:///tmp/foo",
            "javascript:alert(1)",
            "--help",
            "https://",
            "https://a\0b",
            "ms-settings:sound",
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        ] {
            assert!(platform::open_url(url).is_err());
        }
        for uri in [
            "ms-settings:sound?other",
            "ms-settings:other",
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Other",
        ] {
            assert!(platform::open_os_settings(uri).is_err());
        }
    }
}
