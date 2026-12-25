//! Shared app.toml schema and defaults.
pub use notetaker_asr_proto::Provider;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
pub struct DictationSnippet {
    pub trigger: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordingSource {
    System,
    Process {
        pid: u32,
        started_at: u64,
        exe: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordingOptions {
    pub model: String,
    pub mode: crate::Mode,
    pub source: RecordingSource,
    pub microphone_id: String,
    pub output_id: String,
}
pub fn default_speech_model(language: &str) -> &'static str {
    if language.to_ascii_lowercase().starts_with("ru") {
        "gigaam-v3"
    } else {
        "parakeet-v3"
    }
}

pub fn system_language() -> &'static str {
    static LANGUAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LANGUAGE.get_or_init(read_system_language)
}

fn read_system_language() -> String {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key)
            && !value.is_empty()
            && value != "C"
            && value != "C.UTF-8"
        {
            return value;
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(output) =
        notetaker_runtime::process::output(std::process::Command::new("defaults").args([
            "read",
            "-g",
            "AppleLocale",
        ]))
    {
        return String::from_utf8_lossy(&output.stdout).trim().into();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(output) = notetaker_runtime::process::output(
            std::process::Command::new("powershell.exe")
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .args([
                    "-NoProfile",
                    "-Command",
                    "[System.Globalization.CultureInfo]::CurrentUICulture.Name",
                ]),
        ) {
            return String::from_utf8_lossy(&output.stdout).trim().into();
        }
    }
    // The app's UI is Russian, unless the OS explicitly reports another language.
    "ru".into()
}

/// Keep the persisted schema and defaults in one place while allowing the GUI
/// to use its existing Theme, DocumentAction and calendar types without a core
/// dependency on egui or the LLM layer. Non-GUI readers keep those values opaque.
#[macro_export]
macro_rules! app_settings_schema {
    ($name:ident, $theme:ty, $theme_default:expr, $calendar:ty, $action:ty, $pinned:expr) => {
        #[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            pub user_name: String,
            pub digest_reminder: bool,
            /// Aliases separated by commas, semicolons or newlines.
            pub user_aliases: String,
            pub theme: $theme,
            pub ui_zoom: f32,
            /// None identifies a legacy config, whose user has already set up the app.
            pub onboarding_complete: Option<bool>,
            pub models_folder: Option<std::path::PathBuf>,
            pub library: std::path::PathBuf,
            pub model: String,
            pub asr_acceleration: $crate::app_config::Provider,
            /// Zero means min(physical cores, 8).
            pub asr_threads: u32,
            pub mode: $crate::Mode,
            /// None means forever, zero means after the successful final pass.
            #[serde(default)]
            pub retention_days: Option<u32>,
            pub hotkey: String,
            pub recap_hotkey: String,
            pub bookmark_hotkey: String,
            pub live_summary: bool,
            pub live_summary_minutes: u32,
            pub recap_minutes: u32,
            pub detect_calls: bool,
            pub detect_browsers: bool,
            pub detect_any_microphone: bool,
            /// Executable names, one per line.
            pub call_apps: String,
            /// Zero disables the silence timeout.
            pub auto_stop_minutes: u32,
            pub stop_on_call_end: bool,
            pub last_recording: Option<$crate::app_config::RecordingOptions>,
            pub auto_summary: bool,
            pub vocabulary: String,
            pub vocabulary_presets: Vec<String>,
            #[serde(skip)]
            pub managed_policy: $crate::policy::ManagedPolicy,
            pub enable_itn: bool,
            pub auto_record_apps: Vec<String>,
            pub mic_mute_hotkey: String,
            pub dictation_enabled: bool,
            pub dictation_hotkey: String,
            pub dictation_snippets: Vec<$crate::app_config::DictationSnippet>,
            pub diarize: bool,
            pub semantic_search: bool,
            pub speakers: Option<u32>,
            pub folder: Option<String>,
            pub folder_mode_override: Option<$crate::Mode>,
            pub voice_library: bool,
            pub automatic_voice_names: bool,
            /// Only credential IDs and display names, never subscription URLs.
            pub calendars: Vec<$calendar>,
            pub calendar_timezone: String,
            /// Substring patterns (case-insensitive) of calendar event titles to never record or show.
            pub calendar_ignored: Vec<String>,
            pub mcp_exclude_local: bool,
            pub check_updates: bool,
            /// Meeting actions shown as buttons in the header, in menu order.
            pub pinned_actions: Vec<$action>,
            // Retired preferences remain readable but are no longer written or used.
            #[serde(skip_serializing, rename = "hide_quickstart")]
            pub _hide_quickstart: bool,
            #[serde(skip_serializing, rename = "auto_download_models")]
            pub _auto_download_models: bool,
            #[serde(skip_serializing, rename = "auto_diarization_attempted")]
            pub _auto_diarization_attempted: bool,
        }

        impl Default for $name {
            fn default() -> Self {
                let home = directories::UserDirs::new();
                let documents = home
                    .as_ref()
                    .map(|dirs| dirs.document_dir().unwrap_or(dirs.home_dir()).to_owned())
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                Self {
                    user_name: String::new(),
                    digest_reminder: false,
                    user_aliases: String::new(),
                    theme: $theme_default,
                    ui_zoom: 1.0,
                    onboarding_complete: None,
                    models_folder: None,
                    library: documents.join("notetaker"),
                    model: $crate::app_config::default_speech_model(
                        $crate::app_config::system_language(),
                    )
                    .into(),
                    asr_acceleration: $crate::app_config::Provider::Auto,
                    asr_threads: 0,
                    mode: $crate::Mode::Local,
                    retention_days: Some(7),
                    hotkey: if cfg!(target_os = "macos") {
                        "Super+Alt+Shift+R"
                    } else {
                        "Ctrl+Alt+R"
                    }
                    .into(),
                    recap_hotkey: if cfg!(target_os = "macos") {
                        "Super+Alt+Shift+M"
                    } else {
                        "Ctrl+Alt+M"
                    }
                    .into(),
                    bookmark_hotkey: if cfg!(target_os = "macos") {
                        "Super+Alt+Shift+B"
                    } else {
                        "Ctrl+Alt+B"
                    }
                    .into(),
                    live_summary: true,
                    live_summary_minutes: 3,
                    recap_minutes: 5,
                    detect_calls: true,
                    detect_browsers: true,
                    detect_any_microphone: true,
                    call_apps: String::new(),
                    auto_stop_minutes: 15,
                    stop_on_call_end: true,
                    last_recording: None,
                    auto_summary: true,
                    vocabulary: String::new(),
                    vocabulary_presets: Vec::new(),
                    managed_policy: Default::default(),
                    enable_itn: false,
                    auto_record_apps: Vec::new(),
                    mic_mute_hotkey: String::new(),
                    dictation_enabled: false,
                    dictation_hotkey: String::new(),
                    dictation_snippets: Vec::new(),
                    diarize: true,
                    semantic_search: false,
                    speakers: None,
                    folder: None,
                    folder_mode_override: None,
                    voice_library: false,
                    automatic_voice_names: true,
                    calendars: Vec::new(),
                    calendar_timezone: "Europe/Moscow".into(),
                    calendar_ignored: Vec::new(),
                    mcp_exclude_local: true,
                    check_updates: true,
                    pinned_actions: vec![$pinned],
                    _hide_quickstart: false,
                    _auto_download_models: true,
                    _auto_diarization_attempted: false,
                }
            }
        }

        impl $name {
            pub fn models_path(&self) -> std::path::PathBuf {
                self.models_folder.clone().unwrap_or_else(|| {
                    std::env::var_os("NOTETAKER_MODELS_DIR")
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|| {
                            directories::ProjectDirs::from("", "", "notetaker")
                                .expect("app data directory")
                                .data_local_dir()
                                .join("models")
                        })
                })
            }
        }
    };
}
app_settings_schema!(
    AppSettings,
    toml::Value,
    toml::Value::String("light".into()),
    toml::Value,
    toml::Value,
    toml::Value::String("copy_all".into())
);
impl AppSettings {
    pub fn config_path() -> std::io::Result<std::path::PathBuf> {
        let dirs = directories::ProjectDirs::from("", "", "notetaker")
            .ok_or_else(|| std::io::Error::other("Нет каталога настроек"))?;
        Ok(dirs.config_dir().join("app.toml"))
    }
    pub fn load() -> std::io::Result<Self> {
        match std::fs::read_to_string(Self::config_path()?) {
            Ok(text) => toml::from_str(&text)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self) -> crate::Result<()> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        crate::storage::atomic_write(&path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_0231_config_keeps_paths_and_preferences() {
        let text = include_str!("../tests/fixtures/app-0.23.1.toml");
        let settings: AppSettings = toml::from_str(text).unwrap();
        assert_eq!(
            settings.models_path(),
            std::path::Path::new("/custom/models")
        );
        assert_eq!(settings.model, "parakeet-v3");
        assert_eq!(settings.asr_threads, 4);
        assert_eq!(settings.calendars.len(), 1);
        let saved = toml::to_string(&settings).unwrap();
        let roundtrip: AppSettings = toml::from_str(&saved).unwrap();
        assert_eq!(roundtrip.models_path(), settings.models_path());
        assert!(!saved.contains("auto_download_models"));
    }
    #[test]
    fn legacy_omissions_keep_defaults_and_forever_retention() {
        let settings: AppSettings = toml::from_str("model = 'gigaam-v3'").unwrap();
        assert!(settings.diarize);
        assert!(settings.auto_summary);
        assert_eq!(settings.retention_days, None);
        assert_eq!(AppSettings::default().retention_days, Some(7));
    }
}

#[cfg(test)]
mod recording_option_tests {
    #[test]
    fn older_configs_get_call_end_default_and_no_saved_recording() {
        let settings: super::AppSettings = toml::from_str("auto_stop_minutes = 9").unwrap();
        assert!(settings.stop_on_call_end);
        assert!(settings.last_recording.is_none());
        assert_eq!(settings.auto_stop_minutes, 9);
    }
}

#[cfg(test)]
mod feature_settings_tests {
    use super::*;

    #[test]
    fn optional_features_are_off_by_default_and_round_trip() {
        let mut settings: AppSettings = toml::from_str("").unwrap();
        assert!(!settings.enable_itn && !settings.dictation_enabled);
        assert!(settings.vocabulary_presets.is_empty() && settings.auto_record_apps.is_empty());
        assert!(settings.mic_mute_hotkey.is_empty() && settings.dictation_hotkey.is_empty());
        assert!(settings.dictation_snippets.is_empty());
        settings.vocabulary_presets.push("ru-vcs".into());
        settings.dictation_snippets.push(DictationSnippet {
            trigger: "адрес".into(),
            text: "Москва".into(),
        });
        let loaded: AppSettings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(loaded.dictation_snippets, settings.dictation_snippets);
        assert_eq!(loaded.vocabulary_presets, settings.vocabulary_presets);
    }
}
