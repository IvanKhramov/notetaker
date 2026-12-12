use anyhow::{Context, Result};
#[cfg(any(target_os = "macos", test))]
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

use crate::{KeySource, ProviderConfig};

pub trait CredentialStore {
    fn read(&self, id: &str) -> Result<String>;
    fn write(&self, id: &str, key: &str) -> Result<()>;
    fn write_many(&self, entries: &[(&str, &str)]) -> Result<()> {
        for &(id, key) in entries {
            self.write(id, key)?;
        }
        Ok(())
    }
    fn delete(&self, _id: &str) -> Result<()> {
        anyhow::bail!("Удаление учётных данных недоступно")
    }
    /// Attempts every deletion and returns an error if any deletion fails.
    fn delete_many(&self, ids: &[&str]) -> Result<()> {
        let mut result = Ok(());
        for id in ids {
            result = result.and(self.delete(id));
        }
        result
    }
}

pub struct OsCredentialStore;

/// Only a confirmed absent item may enter a legacy binding flow.
#[derive(Debug)]
pub struct CredentialNotFound;
impl std::fmt::Display for CredentialNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ключ не найден в хранилище учётных данных")
    }
}
impl std::error::Error for CredentialNotFound {}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
pub(crate) struct KeychainAccessDenied;

#[cfg(any(target_os = "macos", test))]
impl std::fmt::Display for KeychainAccessDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Доступ к Keychain запрещён")
    }
}

#[cfg(any(target_os = "macos", test))]
impl std::error::Error for KeychainAccessDenied {}

pub fn resolve_key(config: &ProviderConfig, store: &dyn CredentialStore) -> Result<Option<String>> {
    match config.key_source {
        KeySource::Credential => store.read(&config.id).map(Some),
        KeySource::Env => config
            .api_key_env
            .as_ref()
            .map(|name| std::env::var(name).context("Не найдена переменная окружения с ключом LLM"))
            .transpose(),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod secret_service {
    use super::*;
    use std::{
        io::Write,
        process::{Command, Output, Stdio},
    };

    const UNAVAILABLE: &str = "Не удалось обратиться к Secret Service. Проверьте secret-tool и сеанс D-Bus или используйте api_key_env";

    fn command(action: &str, id: &str) -> Command {
        let mut cmd = Command::new("secret-tool");
        cmd.arg(action);
        if action == "store" {
            cmd.arg("--label=notetaker");
        }
        cmd.args(["service", "notetaker", "account", id]);
        cmd
    }

    // Diagnostics may contain sensitive data. Never include tool output in errors.
    fn classify(output: Output) -> Result<Option<Vec<u8>>> {
        if output.status.success() {
            Ok(Some(output.stdout))
        } else if output.status.code() == Some(1)
            && output.stdout.is_empty()
            && output.stderr.is_empty()
        {
            Ok(None)
        } else {
            anyhow::bail!(UNAVAILABLE)
        }
    }

    fn run(mut cmd: Command, key: Option<&str>) -> Result<Option<Vec<u8>>> {
        let mut child = cmd
            .stdin(if key.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context(UNAVAILABLE)?;
        // Close stdin to finish the secret, and reap even on a broken pipe.
        let written = key.map(|value| {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(value.as_bytes())
        });
        let output = child.wait_with_output().context(UNAVAILABLE)?;
        written.transpose().context(UNAVAILABLE)?;
        classify(output)
    }

    impl CredentialStore for OsCredentialStore {
        fn read(&self, id: &str) -> Result<String> {
            let bytes = run(command("lookup", id), None)?.ok_or(CredentialNotFound)?;
            let key = String::from_utf8(bytes).context("Некорректный ключ в Secret Service")?;
            anyhow::ensure!(!key.trim().is_empty(), "Пустой ключ в Secret Service");
            Ok(key)
        }

        fn write(&self, id: &str, key: &str) -> Result<()> {
            anyhow::ensure!(
                !key.trim().is_empty() && key.len() <= 2560,
                "Пустой или слишком длинный ключ"
            );
            run(command("store", id), Some(key))?.context(UNAVAILABLE)?;
            Ok(())
        }

        fn delete(&self, id: &str) -> Result<()> {
            run(command("clear", id), None)?;
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn arguments_address_one_account_and_store_uses_stdin() {
            for action in ["lookup", "store", "clear"] {
                let cmd = command(action, "calendar/a b");
                assert_eq!(cmd.get_program(), "secret-tool");
                let mut expected = vec![action];
                if action == "store" {
                    expected.push("--label=notetaker");
                }
                expected.extend(["service", "notetaker", "account", "calendar/a b"]);
                assert!(cmd.get_args().eq(expected));
            }
            let bytes = run(Command::new("cat"), Some("test value"))
                .unwrap()
                .unwrap();
            assert_eq!(bytes, b"test value");
        }

        #[test]
        fn only_silent_exit_one_means_absent() {
            let execute = |script: &str| {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", script]);
                run(cmd, None)
            };
            assert_eq!(execute("exit 1").unwrap(), None);
            assert_eq!(execute("exit 0").unwrap(), Some(vec![]));
            for failure in [
                execute("echo 'D-Bus unavailable' >&2; exit 1"),
                execute("echo sensitive; exit 1"),
                execute("exit 2"),
                run(Command::new("/nonexistent/notetaker/secret-tool"), None),
            ] {
                let error = failure.unwrap_err();
                assert!(!error.is::<CredentialNotFound>());
                assert!(error.to_string().contains("secret-tool"));
                assert!(!format!("{error:#}").contains("sensitive"));
            }
        }

        #[test]
        fn invalid_keys_are_rejected_before_starting_secret_tool() {
            for key in [" ", &"x".repeat(2561)] {
                let error = OsCredentialStore.write("test", key).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("Пустой или слишком длинный ключ")
                );
            }
        }
    }
}

#[cfg(windows)]
impl CredentialStore for OsCredentialStore {
    #[allow(unsafe_code)]
    fn read(&self, id: &str) -> Result<String> {
        use windows::{Win32::Security::Credentials::*, core::PCWSTR};
        let target: Vec<u16> = format!("notetaker/llm/{id}\0").encode_utf16().collect();
        let mut credential = std::ptr::null_mut();
        // CredRead owns the allocated blob until CredFree, including on decode errors.
        unsafe {
            CredReadW(
                PCWSTR(target.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &mut credential,
            )
            .map_err(|error| {
                if error.code() == windows::core::HRESULT::from_win32(1168) {
                    // ERROR_NOT_FOUND
                    anyhow::Error::from(CredentialNotFound)
                } else {
                    anyhow::anyhow!("Не удалось прочитать ключ в Credential Manager")
                }
            })?;
            let result = if (*credential).CredentialBlobSize == 0
                || (*credential).CredentialBlob.is_null()
            {
                Err(anyhow::anyhow!("Пустой ключ в Credential Manager"))
            } else {
                let bytes = std::slice::from_raw_parts(
                    (*credential).CredentialBlob,
                    (*credential).CredentialBlobSize as usize,
                );
                String::from_utf8(bytes.to_vec()).context("Некорректный ключ в Credential Manager")
            };
            CredFree(credential.cast());
            result
        }
    }
    #[allow(unsafe_code)]
    fn delete(&self, id: &str) -> Result<()> {
        use windows::{Win32::Security::Credentials::*, core::PCWSTR};
        let target: Vec<u16> = format!("notetaker/llm/{id}\0").encode_utf16().collect();
        unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) }
            .map_err(|_| anyhow::anyhow!("Не удалось удалить учётные данные"))
    }
    #[allow(unsafe_code)]
    fn write(&self, id: &str, key: &str) -> Result<()> {
        use windows::{Win32::Security::Credentials::*, core::PWSTR};
        anyhow::ensure!(
            !key.trim().is_empty() && key.len() <= 2560,
            "Пустой или слишком длинный ключ"
        );
        let mut target: Vec<u16> = format!("notetaker/llm/{id}\0").encode_utf16().collect();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: key.len() as u32,
            CredentialBlob: key.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&credential, 0) }
            .map_err(|_| anyhow::anyhow!("Не удалось сохранить ключ в Credential Manager"))
    }
}

/// Raw generic-password items, addressed by service and account.
#[cfg(any(target_os = "macos", test))]
trait RawItems {
    fn lock_bundle(&self) -> Result<Option<std::fs::File>>;
    fn get(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>>;
    fn set(&self, service: &str, account: &str, data: &[u8]) -> Result<()>;
    /// Succeeds when the item is already absent.
    fn remove(&self, service: &str, account: &str) -> Result<()>;
}

/// All secrets live in one Keychain item. The ad-hoc signature changes with
/// every build, and macOS asks for the login password once per item it
/// protects, so one item means one prompt after an update instead of one per
/// secret. The map is cached per process, so a plain "Allow" covers the run.
#[cfg(any(target_os = "macos", test))]
struct Bundled<R> {
    raw: R,
    cache: Mutex<Cache>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
enum BundleState {
    #[default]
    Unloaded,
    Loaded(BTreeMap<String, String>),
    Denied,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct Cache {
    bundle: BundleState,
    denied_legacy: BTreeSet<String>,
    missing_legacy: BTreeSet<String>,
}

#[cfg(any(target_os = "macos", test))]
impl<R: RawItems> Bundled<R> {
    const SERVICE: &str = "notetaker";
    const ACCOUNT: &str = "secrets";
    /// One item per secret, written by versions up to 0.37.0.
    const LEGACY: &str = "notetaker/llm";

    fn reload_map<'a>(
        &self,
        state: &'a mut BundleState,
    ) -> Result<&'a mut BTreeMap<String, String>> {
        *state = BundleState::Unloaded;
        let map = match self.raw.get(Self::SERVICE, Self::ACCOUNT) {
            Ok(Some(bytes)) => {
                serde_json::from_slice(&bytes).context("Хранилище ключей в Keychain повреждено")?
            }
            Ok(None) => BTreeMap::new(),
            Err(error) => {
                if error.is::<KeychainAccessDenied>() {
                    *state = BundleState::Denied;
                }
                return Err(error);
            }
        };
        *state = BundleState::Loaded(map);
        let BundleState::Loaded(map) = state else {
            unreachable!()
        };
        Ok(map)
    }
    fn store(&self, map: &BTreeMap<String, String>) -> Result<()> {
        self.raw
            .set(Self::SERVICE, Self::ACCOUNT, &serde_json::to_vec(map)?)
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn read(&self, id: &str) -> Result<String> {
        let Cache {
            bundle,
            denied_legacy,
            missing_legacy,
        } = &mut *self.lock();
        if let BundleState::Loaded(map) = bundle
            && let Some(secret) = map.get(id)
        {
            return Ok(secret.clone());
        }
        if matches!(bundle, BundleState::Denied) || denied_legacy.contains(id) {
            return Err(KeychainAccessDenied.into());
        }
        if missing_legacy.contains(id) {
            return Err(CredentialNotFound.into());
        }
        // A legacy lookup may migrate a secret. Read and update the latest
        // bundle under the same inter-process lock as explicit mutations.
        let _guard = self.raw.lock_bundle()?;
        let map = self.reload_map(bundle)?;
        if let Some(secret) = map.get(id) {
            return Ok(secret.clone());
        }
        let bytes = match self.raw.get(Self::LEGACY, id) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                missing_legacy.insert(id.into());
                return Err(CredentialNotFound.into());
            }
            Err(error) => {
                if error.is::<KeychainAccessDenied>() {
                    denied_legacy.insert(id.into());
                }
                return Err(error);
            }
        };
        let secret = String::from_utf8(bytes).context("Некорректный ключ в Keychain")?;
        map.insert(id.into(), secret.clone());
        // Keep the readable legacy secret available for this run even if migration fails.
        let _ = self.store(map);
        Ok(secret)
    }
    fn write(&self, id: &str, key: &str) -> Result<()> {
        self.write_many(&[(id, key)])
    }
    fn write_many(&self, entries: &[(&str, &str)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        for &(_, key) in entries {
            anyhow::ensure!(
                !key.trim().is_empty() && key.len() <= 2560,
                "Пустой или слишком длинный ключ"
            );
        }
        let mut cache = self.lock();
        let _guard = self.raw.lock_bundle()?;
        let map = self.reload_map(&mut cache.bundle)?;
        let mut updated = map.clone();
        for &(id, key) in entries {
            updated.insert(id.into(), key.into());
        }
        self.store(&updated)?;
        *map = updated;
        for &(id, _) in entries {
            cache.missing_legacy.remove(id);
            cache.denied_legacy.remove(id);
        }
        Ok(())
    }
    fn delete(&self, id: &str) -> Result<()> {
        self.delete_many(&[id])
    }
    fn delete_many(&self, ids: &[&str]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let Cache {
            bundle,
            denied_legacy,
            missing_legacy,
        } = &mut *self.lock();
        let _guard = self.raw.lock_bundle()?;
        let map = self.reload_map(bundle)?;
        let mut updated = map.clone();
        let mut result = Ok(());
        for &id in ids {
            if !missing_legacy.contains(id) {
                // Remove the legacy copy before dropping the bundled one, so a failed
                // legacy deletion cannot resurrect an old secret in a fresh process.
                if let Err(error) = self.raw.remove(Self::LEGACY, id) {
                    result = result.and(Err(error));
                    continue;
                }
                denied_legacy.remove(id);
                missing_legacy.insert(id.into());
            }
            updated.remove(id);
        }
        if updated.len() != map.len() {
            self.store(&updated)?;
            *map = updated;
        }
        result
    }
}

#[cfg(target_os = "macos")]
struct Keychain;

#[cfg(target_os = "macos")]
impl RawItems for Keychain {
    fn lock_bundle(&self) -> Result<Option<std::fs::File>> {
        let path = crate::Config::path()?.with_extension("keychain.lock");
        std::fs::create_dir_all(path.parent().context("Нет каталога настроек")?)?;
        Ok(Some(notetaker_runtime::file_lock::exclusive(
            &path,
            std::time::Duration::from_secs(5),
        )?))
    }
    fn get(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>> {
        use security_framework::passwords::get_generic_password;
        match get_generic_password(service, account) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.code() == security_framework_sys::base::errSecItemNotFound => {
                Ok(None)
            }
            // errSecUserCanceled (-128) is not exported by security-framework-sys.
            Err(error)
                if matches!(
                    error.code(),
                    security_framework_sys::base::errSecAuthFailed | -128
                ) =>
            {
                Err(KeychainAccessDenied.into())
            }
            Err(_) => anyhow::bail!("Не удалось прочитать ключ в Keychain"),
        }
    }
    fn set(&self, service: &str, account: &str, data: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(service, account, data)
            .map_err(|_| anyhow::anyhow!("Не удалось сохранить ключ в Keychain"))
    }
    fn remove(&self, service: &str, account: &str) -> Result<()> {
        match security_framework::passwords::delete_generic_password(service, account) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == security_framework_sys::base::errSecItemNotFound => {
                Ok(())
            }
            Err(_) => anyhow::bail!("Не удалось удалить ключ из Keychain"),
        }
    }
}

#[cfg(target_os = "macos")]
static KEYCHAIN: Bundled<Keychain> = Bundled {
    raw: Keychain,
    cache: Mutex::new(Cache {
        bundle: BundleState::Unloaded,
        denied_legacy: BTreeSet::new(),
        missing_legacy: BTreeSet::new(),
    }),
};

#[cfg(target_os = "macos")]
impl CredentialStore for OsCredentialStore {
    fn read(&self, id: &str) -> Result<String> {
        KEYCHAIN.read(id)
    }
    fn write(&self, id: &str, key: &str) -> Result<()> {
        KEYCHAIN.write(id, key)
    }
    fn write_many(&self, entries: &[(&str, &str)]) -> Result<()> {
        KEYCHAIN.write_many(entries)
    }
    fn delete(&self, id: &str) -> Result<()> {
        KEYCHAIN.delete(id)
    }
    fn delete_many(&self, ids: &[&str]) -> Result<()> {
        KEYCHAIN.delete_many(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Memory(RefCell<String>);
    impl CredentialStore for Memory {
        fn read(&self, _: &str) -> Result<String> {
            Ok(self.0.borrow().clone())
        }
        fn write(&self, _: &str, key: &str) -> Result<()> {
            *self.0.borrow_mut() = key.into();
            Ok(())
        }
    }
    #[test]
    fn credentials_are_resolved_without_environment_or_config_keys() {
        let config = crate::Config::parse("[defaults]\nlocal='test'\nhybrid='test'\n[[providers]]\nid='test'\nkind='openai'\nbase_url='https://example.com/v1'\nmodel='test'\nkey_source='credential'").unwrap();
        let store = Memory::default();
        store.write("test", "test-secret").unwrap();
        assert_eq!(
            resolve_key(&config.providers[0], &store)
                .unwrap()
                .as_deref(),
            Some("test-secret")
        );
    }

    #[derive(Default)]
    struct Items {
        data: RefCell<BTreeMap<(String, String), Vec<u8>>>,
        gets: std::cell::Cell<usize>,
        sets: std::cell::Cell<usize>,
        removes: std::cell::Cell<usize>,
        denied: RefCell<BTreeSet<(String, String)>>,
        fail_set: std::cell::Cell<bool>,
        fail_get: std::cell::Cell<bool>,
    }
    impl RawItems for Items {
        fn lock_bundle(&self) -> Result<Option<std::fs::File>> {
            Ok(None)
        }
        fn get(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>> {
            self.gets.set(self.gets.get() + 1);
            anyhow::ensure!(!self.fail_get.get(), "storage error");
            let item = (service.into(), account.into());
            if self.denied.borrow().contains(&item) {
                return Err(KeychainAccessDenied.into());
            }
            Ok(self.data.borrow().get(&item).cloned())
        }
        fn set(&self, service: &str, account: &str, data: &[u8]) -> Result<()> {
            self.sets.set(self.sets.get() + 1);
            anyhow::ensure!(!self.fail_set.get(), "Не удалось сохранить ключ в Keychain");
            self.data
                .borrow_mut()
                .insert((service.into(), account.into()), data.to_vec());
            Ok(())
        }
        fn remove(&self, service: &str, account: &str) -> Result<()> {
            self.removes.set(self.removes.get() + 1);
            self.data
                .borrow_mut()
                .remove(&(service.into(), account.into()));
            Ok(())
        }
    }
    fn bundled() -> Bundled<Items> {
        Bundled {
            raw: Items::default(),
            cache: Default::default(),
        }
    }
    #[test]
    fn secrets_share_one_item_and_reads_are_cached() {
        let store = bundled();
        store.write("llm", "one").unwrap();
        store.write("calendar-1", "two").unwrap();
        assert_eq!(store.raw.data.borrow().len(), 1);
        let gets = store.raw.gets.get();
        assert_eq!(store.read("llm").unwrap(), "one");
        assert_eq!(store.read("calendar-1").unwrap(), "two");
        assert_eq!(
            store.raw.gets.get(),
            gets,
            "cached reads touch the Keychain"
        );
        assert!(store.read("missing").is_err());
    }
    #[test]
    fn legacy_items_move_into_the_shared_item_and_deleted_ones_stay_deleted() {
        let store = bundled();
        store.raw.set("notetaker/llm", "llm", b"old").unwrap();
        store.raw.set("notetaker/llm", "ktalk/1", b"token").unwrap();
        assert_eq!(store.read("llm").unwrap(), "old");
        assert_eq!(
            store.raw.gets.get(),
            2,
            "one bundle read and one legacy read"
        );
        assert_eq!(store.raw.sets.get(), 3, "one migration write");
        let shared: BTreeMap<String, String> =
            serde_json::from_slice(&store.raw.get("notetaker", "secrets").unwrap().unwrap())
                .unwrap();
        assert_eq!(shared.get("llm").map(String::as_str), Some("old"));
        // A fresh process reads from the shared item.
        let later = Bundled {
            raw: store.raw,
            cache: Default::default(),
        };
        assert_eq!(later.read("llm").unwrap(), "old");
        let sets = later.raw.sets.get();
        later.delete("ktalk/1").unwrap();
        assert_eq!(later.raw.sets.get(), sets);
        let gets = later.raw.gets.get();
        assert!(later.read("ktalk/1").is_err());
        assert_eq!(later.raw.gets.get(), gets);
        assert!(
            !later
                .raw
                .data
                .borrow()
                .contains_key(&("notetaker/llm".into(), "ktalk/1".into()))
        );
        later.write("llm", "new").unwrap();
        assert_eq!(later.read("llm").unwrap(), "new");
    }

    #[test]
    fn denied_bundle_is_cached_across_ids() {
        let store = bundled();
        store
            .raw
            .denied
            .borrow_mut()
            .insert(("notetaker".into(), "secrets".into()));
        for id in ["llm", "calendar-1", "llm"] {
            assert_eq!(
                store.read(id).unwrap_err().to_string(),
                "Доступ к Keychain запрещён"
            );
        }
        assert_eq!(store.raw.gets.get(), 1);
        assert_eq!(store.raw.sets.get(), 0);
    }

    #[test]
    fn denied_and_missing_legacy_lookups_are_cached_per_id() {
        let store = bundled();
        store
            .raw
            .denied
            .borrow_mut()
            .insert(("notetaker/llm".into(), "denied".into()));
        for _ in 0..2 {
            assert!(
                store
                    .read("denied")
                    .unwrap_err()
                    .is::<KeychainAccessDenied>()
            );
            assert_eq!(
                store.read("missing").unwrap_err().to_string(),
                CredentialNotFound.to_string()
            );
            assert_eq!(
                store.raw.gets.get(),
                4,
                "one fresh bundle and legacy lookup per id"
            );
        }
        store
            .write_many(&[("denied", "one"), ("missing", "two")])
            .unwrap();
        let cache = store.lock();
        assert!(cache.denied_legacy.is_empty());
        assert!(cache.missing_legacy.is_empty());
    }

    #[test]
    fn explicit_writes_retry_denied_bundle_and_keep_existing_values() {
        for batch in [false, true] {
            let store = bundled();
            store
                .raw
                .set("notetaker", "secrets", br#"{"existing":"old"}"#)
                .unwrap();
            store
                .raw
                .denied
                .borrow_mut()
                .insert(("notetaker".into(), "secrets".into()));
            assert!(
                store
                    .read("existing")
                    .unwrap_err()
                    .is::<KeychainAccessDenied>()
            );
            store.raw.denied.borrow_mut().clear();
            if batch {
                store
                    .write_many(&[("first", "one"), ("second", "two")])
                    .unwrap();
                assert_eq!(store.read("second").unwrap(), "two");
            } else {
                store.write("first", "one").unwrap();
            }
            assert_eq!(store.read("existing").unwrap(), "old");
            assert_eq!(store.read("first").unwrap(), "one");
            assert_eq!(store.raw.gets.get(), 2);
            assert_eq!(store.raw.sets.get(), 2);
        }
    }

    #[test]
    fn transient_keychain_failure_is_neither_missing_nor_denied() {
        let store = bundled();
        store.write("key", "saved").unwrap();
        store.raw.fail_get.set(true);
        let error = store.write("key", "other").unwrap_err();
        assert!(!error.is::<CredentialNotFound>() && !error.is::<KeychainAccessDenied>());
        store.raw.fail_get.set(false);
        assert_eq!(store.read("key").unwrap(), "saved");
    }

    #[test]
    fn mutations_preserve_other_process_updates() {
        let store = bundled();
        store.write("old", "one").unwrap();
        store
            .raw
            .set("notetaker", "secrets", br#"{"old":"one","other":"two"}"#)
            .unwrap();
        store.write("new", "three").unwrap();
        assert_eq!(store.read("other").unwrap(), "two");
        store
            .raw
            .set(
                "notetaker",
                "secrets",
                br#"{"old":"one","other":"updated"}"#,
            )
            .unwrap();
        store.delete("old").unwrap();
        assert_eq!(store.read("other").unwrap(), "updated");
        assert!(store.read("new").unwrap_err().is::<CredentialNotFound>());
    }

    #[test]
    fn warm_cache_writes_only_store_once_per_call() {
        let store = bundled();
        store.write("llm", "old").unwrap();
        store.write("llm", "new").unwrap();
        assert_eq!(store.raw.gets.get(), 2);
        assert_eq!(store.raw.sets.get(), 2);
        store
            .write_many(&[("calendar-1", "one"), ("calendar-2", "two")])
            .unwrap();
        assert_eq!(store.raw.gets.get(), 3);
        assert_eq!(store.raw.sets.get(), 3);
        assert_eq!(store.read("llm").unwrap(), "new");
        assert_eq!(store.read("calendar-1").unwrap(), "one");
        assert_eq!(store.read("calendar-2").unwrap(), "two");
    }

    #[test]
    fn invalid_batch_changes_nothing_and_never_opens_keychain() {
        let store = bundled();
        for invalid in [" ", &"x".repeat(2561)] {
            assert!(
                store
                    .write_many(&[("valid", "one"), ("invalid", invalid)])
                    .is_err()
            );
        }
        store.write_many(&[]).unwrap();
        assert_eq!(store.raw.gets.get(), 0);
        assert_eq!(store.raw.sets.get(), 0);
    }

    #[test]
    fn failed_migration_keeps_legacy_secret_without_repeating_the_write() {
        let store = bundled();
        store.raw.set("notetaker/llm", "legacy", b"old").unwrap();
        store.raw.fail_set.set(true);
        for _ in 0..2 {
            assert_eq!(store.read("legacy").unwrap(), "old");
            assert_eq!(store.raw.gets.get(), 2);
            assert_eq!(store.raw.sets.get(), 2);
        }
        assert!(
            !store
                .raw
                .data
                .borrow()
                .contains_key(&("notetaker".into(), "secrets".into()))
        );
        store.raw.fail_set.set(false);
        store.write("new", "new").unwrap();
        let later = Bundled {
            raw: store.raw,
            cache: Default::default(),
        };
        assert_eq!(later.read("legacy").unwrap(), "old");
        assert_eq!(later.raw.gets.get(), 5);
    }

    #[test]
    fn failed_explicit_write_preserves_cached_values() {
        let store = bundled();
        store.write("llm", "old").unwrap();
        store.raw.fail_set.set(true);
        assert!(store.write("llm", "new").is_err());
        assert_eq!(store.read("llm").unwrap(), "old");
        assert_eq!(store.raw.gets.get(), 2);
    }

    #[test]
    fn delete_batch_updates_bundle_once_and_does_not_probe_deleted_ids() {
        let store = bundled();
        store
            .write_many(&[("calendar-1", "one"), ("calendar-2", "two")])
            .unwrap();
        store.delete("missing").unwrap();
        assert_eq!(store.raw.sets.get(), 1);
        store
            .delete_many(&["calendar-1", "calendar-2", "missing"])
            .unwrap();
        assert_eq!(store.raw.sets.get(), 2);
        assert_eq!(store.raw.removes.get(), 3);
        assert!(store.read("calendar-1").is_err());
        assert!(store.read("calendar-2").is_err());
        assert!(store.read("missing").is_err());
        assert_eq!(store.raw.gets.get(), 3);
    }

    #[test]
    fn explicit_delete_retries_denied_bundle() {
        let store = bundled();
        store
            .raw
            .set("notetaker", "secrets", br#"{"calendar-1":"one"}"#)
            .unwrap();
        store
            .raw
            .denied
            .borrow_mut()
            .insert(("notetaker".into(), "secrets".into()));
        assert!(
            store
                .read("calendar-1")
                .unwrap_err()
                .is::<KeychainAccessDenied>()
        );
        store.raw.denied.borrow_mut().clear();
        store.delete("calendar-1").unwrap();
        assert_eq!(
            store.read("calendar-1").unwrap_err().to_string(),
            CredentialNotFound.to_string()
        );
        assert_eq!(store.raw.gets.get(), 2);
        assert_eq!(store.raw.sets.get(), 2);
    }

    #[test]
    fn corrupt_bundle_is_not_cached_as_denied_or_overwritten() {
        let store = bundled();
        store.raw.set("notetaker", "secrets", b"invalid").unwrap();
        let error = store.read("llm").unwrap_err().to_string();
        assert_eq!(error, "Хранилище ключей в Keychain повреждено");
        assert_eq!(store.write("llm", "new").unwrap_err().to_string(), error);
        assert_eq!(store.raw.gets.get(), 2);
        assert_eq!(store.raw.sets.get(), 1);
    }
}
