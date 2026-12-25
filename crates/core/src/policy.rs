//! Machine policy is separate from user preferences and is never written back.
use crate::{Mode, app_config::AppSettings};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ManagedPolicy {
    pub force_local_mode: Option<bool>,
    pub disable_cloud_sync: Option<bool>,
    pub disable_auto_updates: Option<bool>,
    pub allowed_llm_providers: Option<Vec<String>>,
    pub allowed_asr_modes: Option<Vec<String>>,
    pub org_llm_url: Option<String>,
    pub org_asr_url: Option<String>,
}

impl ManagedPolicy {
    pub fn load() -> io::Result<Self> {
        #[cfg(any(test, debug_assertions))]
        if let Some(path) = std::env::var_os("NOTETAKER_POLICY_PATH") {
            return Self::from_path(Path::new(&path));
        }
        Self::machine_policy()
    }

    pub fn from_path(path: &Path) -> io::Result<Self> {
        toml::from_str(&std::fs::read_to_string(path)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    #[cfg(not(windows))]
    fn machine_policy() -> io::Result<Self> {
        let path = if cfg!(target_os = "macos") {
            "/Library/Application Support/notetaker/policy.toml"
        } else {
            "/etc/notetaker/policy.toml"
        };
        match Self::from_path(Path::new(path)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            result => result,
        }
    }

    #[cfg(windows)]
    fn machine_policy() -> io::Result<Self> {
        // DWORD for flags, REG_MULTI_SZ for lists and REG_SZ for URLs.
        let script = r#"
            $ErrorActionPreference = 'Stop'
            [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
            $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('Software\Policies\Notetaker')
            $policy = @{}
            if ($key) {
                foreach ($name in $key.GetValueNames()) {
                    $value = $key.GetValue($name)
                    if ($name -in 'force_local_mode','disable_cloud_sync','disable_auto_updates') {
                        if ($value -isnot [int] -or $value -notin 0,1) { throw 'Invalid policy flag' }
                        $value = [bool]$value
                    }
                    $policy[$name] = $value
                }
            }
            ConvertTo-Json -InputObject $policy -Compress
        "#;
        let shell = Path::new(
            &std::env::var_os("SystemRoot")
                .ok_or_else(|| io::Error::other("Missing SystemRoot"))?,
        )
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let output = std::process::Command::new(shell)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other("Cannot read Notetaker registry policy"));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Apply to an effective settings copy. Provider and cloud clients consume
    /// the runtime-only policy separately from app.toml.
    pub fn apply_to(&self, settings: &mut AppSettings) {
        settings.managed_policy = self.clone();
        if self.force_local_mode == Some(true) {
            settings.mode = Mode::Local;
            settings.folder_mode_override = Some(Mode::Local);
            if let Some(recording) = &mut settings.last_recording {
                recording.mode = Mode::Local;
            }
        }
        if self.disable_auto_updates == Some(true) {
            settings.check_updates = false;
        }
    }

    pub fn locked_fields(&self) -> Vec<String> {
        [
            ("mode", self.force_local_mode == Some(true)),
            ("folder_mode_override", self.force_local_mode == Some(true)),
            ("cloud_sync", self.disable_cloud_sync == Some(true)),
            ("check_updates", self.disable_auto_updates == Some(true)),
            ("llm_provider", self.allowed_llm_providers.is_some()),
            ("asr_mode", self.allowed_asr_modes.is_some()),
            ("llm_url", self.org_llm_url.is_some()),
            ("asr_url", self.org_asr_url.is_some()),
        ]
        .into_iter()
        .filter(|(_, locked)| *locked)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_precedes_machine_policy_and_preferences() {
        // Isolate the process environment from parallel tests.
        if std::env::var_os("NOTETAKER_TEST_POLICY_CHILD").is_some() {
            let policy = ManagedPolicy::load().unwrap();
            let mut settings = AppSettings {
                mode: Mode::Hybrid,
                folder_mode_override: Some(Mode::Hybrid),
                check_updates: true,
                ..Default::default()
            };
            policy.apply_to(&mut settings);
            assert_eq!(settings.mode, Mode::Local);
            assert_eq!(settings.folder_mode_override, Some(Mode::Local));
            assert!(!settings.check_updates);
            assert_eq!(
                settings.managed_policy.allowed_asr_modes,
                Some(vec!["local".into()])
            );
            assert_eq!(policy.locked_fields().len(), 8);
            assert!(!toml::to_string(&settings).unwrap().contains("corp.example"));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.toml");
        std::fs::write(&path, "force_local_mode=true\ndisable_auto_updates=true\ndisable_cloud_sync=true\nallowed_asr_modes=['local']\nallowed_llm_providers=[]\norg_llm_url='https://corp.example/llm'\norg_asr_url='https://corp.example/asr'").unwrap();
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "policy::tests::override_precedes_machine_policy_and_preferences"
                ])
                .env("NOTETAKER_TEST_POLICY_CHILD", "1")
                .env("NOTETAKER_POLICY_PATH", path)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn invalid_policy_fails_and_disabled_flags_leave_preferences_alone() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "force_local_mode='true'").unwrap();
        assert_eq!(
            ManagedPolicy::from_path(file.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let policy = ManagedPolicy {
            force_local_mode: Some(false),
            ..Default::default()
        };
        let mut settings = AppSettings {
            mode: Mode::Hybrid,
            ..Default::default()
        };
        policy.apply_to(&mut settings);
        assert_eq!(settings.mode, Mode::Hybrid);
        assert!(policy.locked_fields().is_empty());
    }
}
