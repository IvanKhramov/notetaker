//! Release validation. Inno Setup owns file installation.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

pub const REPOSITORY: &str = "https://github.com/IvanKhramov/notetaker";

/// Hex Ed25519 public key whose owner signs the installer checksum of every release.
/// The checksum sits next to the installer, so alone it proves integrity, not origin.
/// See docs/release-signing.md.
pub const SIGNING_KEY: Option<&str> =
    Some("f849c737da2abc5e5d5c207d798c0f178a3a0ed83a54eda5784456e03c6676b1");

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
    pub assets: Vec<Asset>,
    pub draft: bool,
    pub prerelease: bool,
    /// Release notes as published on GitHub: the CHANGELOG section of the version.
    #[serde(default)]
    pub body: Option<String>,
}
impl Release {
    /// The first changes of the release notes, short enough for a tooltip.
    /// The last entry says how many more there are.
    pub fn highlights(&self) -> Vec<String> {
        const SHOWN: usize = 6;
        const LENGTH: usize = 150;
        let items: Vec<&str> = self
            .body
            .as_deref()
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
            })
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect();
        let mut lines: Vec<String> = items
            .iter()
            .take(SHOWN)
            .map(|item| {
                let item = item.replace(['`', '*'], "");
                if item.chars().count() > LENGTH {
                    let cut: String = item.chars().take(LENGTH).collect();
                    format!("{}…", cut.trim_end())
                } else {
                    item
                }
            })
            .collect();
        if items.len() > SHOWN {
            lines.push(format!("и ещё {}", items.len() - SHOWN));
        }
        lines
    }
    pub fn newer_than(&self, current: &str) -> Result<bool> {
        let version = semver::Version::parse(self.tag_name.trim_start_matches('v'))?;
        Ok(!self.draft
            && !self.prerelease
            && version.pre.is_empty()
            && version
                .cmp_precedence(&semver::Version::parse(current)?)
                .is_gt())
    }
    /// The macOS disk image; a release published before it was uploaded has none.
    pub fn dmg(&self) -> Result<&Asset> {
        let version = self
            .tag_name
            .strip_prefix('v')
            .context("Некорректный тег релиза")?;
        semver::Version::parse(version)?;
        let name = format!("notetaker-{version}-macos-arm64.dmg");
        let asset = self
            .assets
            .iter()
            .find(|a| a.name == name)
            .context("Нет образа для macOS")?;
        ensure!(
            asset.browser_download_url
                == format!("{REPOSITORY}/releases/download/{}/{name}", self.tag_name),
            "Недопустимый URL файла релиза"
        );
        Ok(asset)
    }
    pub fn assets(&self) -> Result<(&Asset, &Asset)> {
        let version = self
            .tag_name
            .strip_prefix('v')
            .context("Некорректный тег релиза")?;
        semver::Version::parse(version)?;
        let name = format!("notetaker-v{version}-windows-x64-setup.exe");
        let archive = self
            .assets
            .iter()
            .find(|a| a.name == name)
            .context("Нет Windows x64 установщика")?;
        let checksum = self
            .assets
            .iter()
            .find(|a| a.name == format!("{name}.sha256"))
            .context("Нет SHA256 установщика")?;
        for asset in [archive, checksum] {
            ensure!(
                asset.browser_download_url
                    == format!(
                        "{REPOSITORY}/releases/download/{}/{}",
                        self.tag_name, asset.name
                    ),
                "Недопустимый URL файла релиза"
            );
        }
        Ok((archive, checksum))
    }
    /// The detached signature of a checksum file from this release.
    pub fn signature(&self, checksum: &Asset) -> Result<&Asset> {
        let name = format!("{}.sig", checksum.name);
        let signature = self
            .assets
            .iter()
            .find(|a| a.name == name)
            .context("У релиза нет подписи установщика")?;
        ensure!(
            signature.browser_download_url
                == format!("{REPOSITORY}/releases/download/{}/{name}", self.tag_name),
            "Недопустимый URL файла релиза"
        );
        Ok(signature)
    }
    pub fn notes_url(&self) -> String {
        // Do not open arbitrary URLs supplied in a JSON response.
        let expected = format!("{REPOSITORY}/releases/tag/{}", self.tag_name);
        if self.html_url == expected {
            expected
        } else {
            format!("{REPOSITORY}/releases")
        }
    }
}

fn unhex(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    ensure!(
        text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_hexdigit()),
        "Некорректная подпись релиза"
    );
    Ok((0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex digits"))
        .collect())
}

/// Checks a hex Ed25519 signature of `message` against a hex public key.
pub fn verify_signature(key: &str, message: &[u8], signature: &str) -> Result<()> {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, unhex(key)?)
        .verify(message, &unhex(signature)?)
        .map_err(|_| anyhow::anyhow!("Подпись релиза не совпадает"))
}

pub fn verify_sha256(path: &Path, checksum: &str, name: &str) -> Result<()> {
    let fields: Vec<_> = checksum.split_whitespace().collect();
    ensure!(
        fields.len() == 2 && fields[1].trim_start_matches('*') == name,
        "Некорректный файл SHA256"
    );
    ensure!(
        fields[0].len() == 64 && fields[0].bytes().all(|b| b.is_ascii_hexdigit()),
        "Некорректный SHA256"
    );
    let mut hash = Sha256::new();
    let mut file = File::open(path)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    ensure!(
        format!("{:x}", hash.finalize()).eq_ignore_ascii_case(fields[0]),
        "SHA256 установщика не совпадает"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            html_url: format!("{REPOSITORY}/releases/tag/{tag}"),
            assets: Vec::new(),
            draft: false,
            prerelease: false,
            body: None,
        }
    }
    #[test]
    fn highlights_take_the_first_changes_and_count_the_rest() {
        let mut release = release("v1.2.3");
        assert!(release.highlights().is_empty());
        let long = "я".repeat(200);
        release.body = Some(format!(
            "### Добавлено\n- Кнопка `Установить`\n\n### Исправлено\n- {long}\n- 3\n- 4\n- 5\n- 6\n- 7\n- 8\n"
        ));
        let lines = release.highlights();
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0], "Кнопка Установить");
        assert_eq!(lines[1].chars().count(), 151);
        assert!(lines[1].ends_with('…'));
        assert_eq!(lines[6], "и ещё 2");
    }
    #[test]
    fn semver_order_is_numeric_and_excludes_prereleases() {
        assert!(release("v0.10.0").newer_than("0.9.9").unwrap());
        assert!(!release("v0.7.0").newer_than("0.7.0").unwrap());
        assert!(!release("v0.7.0+rebuild").newer_than("0.7.0").unwrap());
        assert!(!release("v0.8.0-rc.1").newer_than("0.7.0").unwrap());
        assert!(release("bad").newer_than("0.7.0").is_err());
        let mut draft = release("v1.0.0");
        draft.draft = true;
        assert!(!draft.newer_than("0.7.0").unwrap());
    }
    #[test]
    fn selects_exact_windows_assets_from_our_release() {
        let mut r = release("v0.8.0");
        for name in [
            "notetaker-v0.8.0-linux-x64.zip",
            "notetaker-v0.8.0-windows-x64-setup.exe",
            "notetaker-v0.8.0-windows-x64-setup.exe.sha256",
        ] {
            r.assets.push(Asset {
                name: name.into(),
                browser_download_url: format!("{REPOSITORY}/releases/download/v0.8.0/{name}"),
            });
        }
        assert_eq!(
            r.assets().unwrap().0.name,
            "notetaker-v0.8.0-windows-x64-setup.exe"
        );
        r.assets[1].browser_download_url = "https://example.com/evil".into();
        assert!(r.assets().is_err());
        r.assets.pop();
        assert!(r.assets().is_err());
    }
    #[test]
    fn macos_release_needs_its_disk_image() {
        let mut r = release("v0.8.0");
        assert!(r.dmg().is_err());
        r.assets.push(Asset {
            name: "notetaker-0.8.0-macos-arm64.dmg".into(),
            browser_download_url: String::new(),
        });
        assert!(r.dmg().is_err());
        let name = r.assets[0].name.clone();
        r.assets[0].browser_download_url = format!("{REPOSITORY}/releases/download/v0.8.0/{name}");
        assert!(r.dmg().is_ok());
        for url in [
            format!("https://example.com/releases/download/v0.8.0/{name}"),
            format!("{REPOSITORY}/releases/download/v0.7.0/{name}"),
            format!("{REPOSITORY}/releases/download/v0.8.0/{name}?other"),
        ] {
            r.assets[0].browser_download_url = url;
            assert!(r.dmg().is_err());
        }
    }
    #[test]
    fn signature_binds_the_checksum_to_the_key() {
        use ring::signature::KeyPair;
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let random = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&random).unwrap();
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let key = hex(pair.public_key().as_ref());
        let message = b"ba78  notetaker-v0.8.0-windows-x64-setup.exe\n";
        let signature = hex(pair.sign(message).as_ref());
        assert!(verify_signature(&key, message, &format!("{signature}\n")).is_ok());
        assert!(verify_signature(&key, b"other", &signature).is_err());
        assert!(verify_signature(&key, message, "zz").is_err());
        assert!(verify_signature(&key, message, "").is_err());

        let mut r = release("v0.8.0");
        let checksum = Asset {
            name: "notetaker-v0.8.0-windows-x64-setup.exe.sha256".into(),
            browser_download_url: String::new(),
        };
        assert!(r.signature(&checksum).is_err());
        r.assets.push(Asset {
            name: format!("{}.sig", checksum.name),
            browser_download_url: format!(
                "{REPOSITORY}/releases/download/v0.8.0/{}.sig",
                checksum.name
            ),
        });
        assert!(r.signature(&checksum).is_ok());
    }
    #[test]
    fn verifies_hash_and_filename() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.zip");
        fs::write(&file, "abc").unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(&file, &format!("{hash}  test.zip\n"), "test.zip").is_ok());
        fs::write(&file, "changed").unwrap();
        assert!(verify_sha256(&file, &format!("{hash} test.zip"), "test.zip").is_err());
        assert!(verify_sha256(&file, &format!("{hash} other.zip"), "test.zip").is_err());
        assert!(verify_sha256(&file, "invalid", "test.zip").is_err());
    }
}
