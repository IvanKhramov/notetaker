//! Public media only. curl follows no redirects itself. Resolve and pin each hop
//! independently for direct downloads and cloud APIs. Video hosts use only
//! their dedicated yt-dlp extractors, with no generic URL handler.
use std::{
    fs,
    net::{IpAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use notetaker_core::{Library, Meeting, Mode};
use notetaker_runtime::process::{self, Kind};

use crate::{AsrConfig, PipelineEvent, RecordingConfig, RecordingSession, StopHandle, WorkerAsr};

#[derive(Clone, Debug)]
pub struct DownloadOptions {
    pub max_bytes: u64,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            max_bytes: 2 * 1024 * 1024 * 1024,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(60),
        }
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_documentation()
                || a == 0
                || a >= 224
                || matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                ))
        }
        IpAddr::V6(v) => {
            // Only global unicast. Exclude transition and documentation ranges.
            let [a, b, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

// Accept a narrow unambiguous subset shared by curl and the system resolver.
// In particular never allow userinfo, percent escapes or numeric shorthand in hosts.
fn host(url: &str) -> Result<&str> {
    ensure!(
        url.len() <= 32768 && url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\'),
        "Недопустимый URL"
    );
    let authority = url
        .strip_prefix("https://")
        .context("Требуется ссылка https://")?
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let name = authority.strip_suffix(":443").unwrap_or(authority);
    if let Ok(ip) = name.parse::<IpAddr>() {
        ensure!(ip.is_ipv4() && public(ip), "Недопустимый IP-адрес");
    } else {
        ensure!(
            name.len() <= 253
                && name.contains('.')
                && name.split('.').all(|part| !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                && name
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic())
                && !name.to_ascii_lowercase().ends_with(".localhost"),
            "Недопустимый адрес сервера"
        );
    }
    Ok(name)
}

fn check(stop: &StopHandle) -> Result<()> {
    ensure!(!stop.is_stopped(), "Импорт отменён");
    Ok(())
}

fn resolve(name: &str, timeout: Duration, stop: &StopHandle) -> Result<IpAddr> {
    check(stop)?;
    let (tx, rx) = mpsc::channel();
    let name = name.to_owned();
    thread::Builder::new().spawn(move || {
        let _ = tx.send(
            (name.as_str(), 443)
                .to_socket_addrs()
                .map(|a| a.map(|s| s.ip()).collect::<Vec<_>>()),
        );
    })?;
    let start = Instant::now();
    loop {
        check(stop)?;
        ensure!(start.elapsed() < timeout, "Истекло время ожидания DNS");
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => {
                let ips = result?;
                ensure!(
                    ips.iter().copied().all(public),
                    "Сервер находится в закрытой сети"
                );
                return ips.first().copied().context("Сервер не найден");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

fn run(
    command: &mut Command,
    output: &Path,
    stop: &StopHandle,
    mut poll: impl FnMut() -> Result<()>,
) -> Result<String> {
    check(stop)?;
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(fs::File::create(output)?);
    let mut child = process::spawn(command, Kind::Background)?;
    loop {
        check(stop)?;
        let status = child.try_wait()?;
        poll()?;
        check(stop)?;
        ensure!(
            fs::metadata(output)?.len() <= 65536,
            "Слишком длинный ответ сервера"
        );
        if let Some(status) = status {
            ensure!(status.success(), "Не удалось скачать запись ({status})");
            return Ok(fs::read_to_string(output)?.trim().to_owned());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

impl DownloadOptions {
    fn fetch(
        &self,
        url: String,
        path: &Path,
        stop: &StopHandle,
        progress: &mut dyn FnMut(u64),
    ) -> Result<()> {
        self.fetch_with(url, path, stop, progress, || Command::new("curl"))
    }

    fn fetch_with(
        &self,
        mut url: String,
        path: &Path,
        stop: &StopHandle,
        progress: &mut dyn FnMut(u64),
        command: impl Fn() -> Command,
    ) -> Result<()> {
        for _ in 0..=5 {
            let name = host(&url)?;
            let ip = resolve(name, self.connect_timeout, stop)?;
            let address = match ip {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            };
            let mut curl = command();
            curl.args([
                "-q",
                "--silent",
                "--fail",
                "--globoff",
                "--proto",
                "=https",
                "--noproxy",
                "*",
                "--resolve",
            ])
            .arg(format!("{name}:443:{address}"))
            .arg("--connect-timeout")
            .arg(self.connect_timeout.as_secs().max(1).to_string())
            .arg("--max-filesize")
            .arg(self.max_bytes.to_string())
            .args(["--write-out", "%{http_code} %{redirect_url}", "--output"])
            .arg(path)
            .arg("--url")
            .arg(&url);
            fs::File::create(path)?;
            let mut last = Instant::now();
            let mut bytes = 0;
            let response = run(&mut curl, &path.with_extension("status"), stop, || {
                let size = fs::metadata(path)?.len();
                ensure!(size <= self.max_bytes, "Превышен размер записи");
                if size != bytes {
                    progress(size);
                    bytes = size;
                    last = Instant::now();
                }
                ensure!(
                    last.elapsed() < self.read_timeout,
                    "Истекло время ожидания данных"
                );
                Ok(())
            })
            .context("Ошибка загрузки через curl")?;
            if response == "200" {
                ensure!(bytes > 0, "Пустой файл");
                return Ok(());
            }
            let (status, next) = response.split_once(' ').context("Нет доступной записи")?;
            ensure!(
                matches!(status, "301" | "302" | "303" | "307" | "308"),
                "Ошибка перенаправления"
            );
            url = next.to_owned();
        }
        bail!("Слишком много перенаправлений")
    }

    // Provider streams can be fragmented or require extractor-specific headers.
    // Keep all fragments and the audio-only output inside one owned directory.
    fn video(
        &self,
        url: &str,
        dir: &Path,
        stop: &StopHandle,
        progress: &mut dyn FnMut(u64),
    ) -> Result<()> {
        let mut cmd = Command::new("yt-dlp");
        cmd.args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cookies",
            "--no-cookies-from-browser",
            "--no-playlist",
            "--no-cache-dir",
            "--proxy",
            "",
            "--proto",
            "https,-http,-file,-ftp,-rtsp,-mms,-rtmp",
            "--quiet",
            "--no-progress",
            "--use-extractors",
            "youtube,vk,rutube,rutube:embed",
            "--socket-timeout",
        ])
        .arg(self.connect_timeout.as_secs().max(1).to_string())
        .arg("--max-filesize")
        .arg(self.max_bytes.to_string())
        .args([
            "--format",
            "bestaudio/best",
            "--extract-audio",
            "--audio-format",
            "opus",
            "--paths",
        ])
        .arg(dir)
        .args(["--output", "recording.%(ext)s", "--", url]);
        let mut last = Instant::now();
        let mut previous = 0;
        run(&mut cmd, &dir.join("status"), stop, || {
            let mut size = 0;
            for entry in fs::read_dir(dir)? {
                match entry?.metadata() {
                    Ok(meta) => {
                        ensure!(meta.len() <= self.max_bytes, "Превышен размер записи");
                        size += meta.len();
                    }
                    // yt-dlp renames partial files and removes merged fragments.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            if previous != size {
                previous = size;
                last = Instant::now();
                progress(size);
            }
            ensure!(
                last.elapsed() < self.read_timeout,
                "Истекло время ожидания yt-dlp"
            );
            Ok(())
        })
        .map_err(|error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                error.context(
                    "Установите yt-dlp (pipx install yt-dlp) и FFmpeg и добавьте их в PATH",
                )
            } else {
                error.context("Не удалось извлечь аудио через yt-dlp и FFmpeg")
            }
        })?;
        Ok(())
    }

    fn download(
        &self,
        url: &str,
        stop: &StopHandle,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(tempfile::TempDir, PathBuf)> {
        let name = host(url)?.to_ascii_lowercase();
        check(stop)?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("recording.media");
        let direct = match name.as_str() {
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "youtu.be" | "vkvideo.ru"
            | "www.vkvideo.ru" | "vk.com" | "rutube.ru" | "www.rutube.ru" => {
                resolve(&name, self.connect_timeout, stop)?;
                self.video(url, dir.path(), stop, progress)?;
                let audio = dir.path().join("recording.opus");
                ensure!(
                    audio.is_file() && audio.metadata()?.len() > 0,
                    "yt-dlp не сохранил аудио"
                );
                return Ok((dir, audio));
            }
            "disk.yandex.ru" | "disk.yandex.com" | "yadi.sk" => {
                use std::fmt::Write;
                let mut key = String::new();
                for b in url.bytes() {
                    write!(&mut key, "%{b:02X}")?;
                }
                let json = dir.path().join("disk.json");
                let api = format!(
                    "https://cloud-api.yandex.net/v1/disk/public/resources/download?public_key={key}"
                );
                Self {
                    max_bytes: 65536,
                    ..self.clone()
                }
                .fetch(api, &json, stop, &mut |_| {})?;
                let data: serde_json::Value = serde_json::from_slice(&fs::read(json)?)?;
                data["href"]
                    .as_str()
                    .context("Нет публичной ссылки Яндекс Диска")?
                    .to_owned()
            }
            "drive.google.com" => drive_url(url)?,
            _ => url.to_owned(),
        };
        self.fetch(direct, &path, stop, progress)?;
        Ok((dir, path))
    }
}

fn drive_url(url: &str) -> Result<String> {
    let id = url
        .split_once("/file/d/")
        .map(|(_, tail)| tail.split(['/', '?', '#']).next().unwrap_or_default())
        .or_else(|| {
            url.split(['?', '&'])
                .find_map(|field| field.strip_prefix("id="))
        })
        .context("Нет идентификатора Google Drive")?;
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Недопустимая ссылка Google Drive"
    );
    Ok(format!(
        "https://drive.google.com/uc?export=download&id={id}"
    ))
}

#[derive(Clone, Debug)]
pub enum ImportSource {
    File(PathBuf),
    /// Downloaded or externally supplied file restricted to native-only decoding.
    UntrustedFile(PathBuf),
    Url(String),
}

pub struct ImportOptions {
    pub library: Library,
    pub mode: Mode,
    pub asr: AsrConfig,
    pub recording: RecordingConfig,
    pub download: DownloadOptions,
}

impl RecordingSession {
    /// Downloads synchronously, then transfers the temporary directory to the worker.
    pub fn import_url(
        options: &ImportOptions,
        url: &str,
        stop: StopHandle,
        mut progress: impl FnMut(u64),
    ) -> Result<Self> {
        let (dir, file) = options.download.download(url, &stop, &mut progress)?;
        Self::import_source(
            options.library.clone(),
            &file,
            options.mode,
            WorkerAsr::new(options.asr.clone()),
            options.recording.clone(),
            stop,
            Some(dir),
            true,
        )
    }
}

pub enum ImportProgress<'a> {
    Downloaded(u64),
    Pipeline(&'a PipelineEvent),
}

/// A shared cancellation token interrupts the current item and ends the queue.
pub fn import_batch(
    options: &ImportOptions,
    sources: impl IntoIterator<Item = ImportSource>,
    stop: &StopHandle,
    mut progress: impl FnMut(usize, ImportProgress<'_>),
) -> Vec<Result<Meeting>> {
    batch_with_asr(options, sources, stop, &mut progress, || {
        WorkerAsr::new(options.asr.clone())
    })
}

fn batch_with_asr<A: crate::Asr>(
    options: &ImportOptions,
    sources: impl IntoIterator<Item = ImportSource>,
    stop: &StopHandle,
    progress: &mut impl FnMut(usize, ImportProgress<'_>),
    asr: impl Fn() -> A,
) -> Vec<Result<Meeting>> {
    let mut results = Vec::new();
    for (index, source) in sources.into_iter().enumerate() {
        if stop.is_stopped() {
            break;
        }
        let session = match source {
            ImportSource::Url(url) => {
                RecordingSession::import_url(options, &url, stop.clone(), |bytes| {
                    progress(index, ImportProgress::Downloaded(bytes))
                })
            }
            ImportSource::File(file) => RecordingSession::import_source(
                options.library.clone(),
                &file,
                options.mode,
                asr(),
                options.recording.clone(),
                stop.clone(),
                None,
                false,
            ),
            ImportSource::UntrustedFile(file) => RecordingSession::import_source(
                options.library.clone(),
                &file,
                options.mode,
                asr(),
                options.recording.clone(),
                stop.clone(),
                None,
                true,
            ),
        };
        results.push(session.and_then(|session| {
            for event in session.events() {
                progress(index, ImportProgress::Pipeline(&event));
            }
            session.wait()
        }));
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_authorities_and_nonpublic_addresses() {
        for url in [
            "file:///etc/passwd",
            "http://example.org",
            "https://localhost",
            "https://a.localhost",
            "https://127.0.0.1:443/",
            "https://127.1",
            "https://0x7f000001",
            "https://2130706433",
            "https://10.0.0.1",
            "https://172.31.255.255",
            "https://192.168.0.1",
            "https://169.254.169.254/latest",
            "https://100.64.0.1",
            "https://[::1]",
            "https://example.org@127.0.0.1",
            "https://example.org%2f@localhost",
            "https://example.org\\@localhost",
            "https://example.org\n--config",
            "https://example.org:8000",
        ] {
            assert!(host(url).is_err(), "{url}");
        }
        for ip in [
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "2002:7f00:1::",
            "64:ff9b::7f00:1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
        assert_eq!(
            host("https://example.org:443/path?a=1&b=2").unwrap(),
            "example.org"
        );
        assert_eq!(
            drive_url("https://drive.google.com/file/d/id_1/view?usp=sharing").unwrap(),
            "https://drive.google.com/uc?export=download&id=id_1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn transfer_checks_limits_redirects_and_cancellation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("recording.media");
        let stop = StopHandle::default();
        let fetch = |script: &str, progress: &mut dyn FnMut(u64)| {
            DownloadOptions {
                max_bytes: 4,
                ..Default::default()
            }
            .fetch_with("https://1.1.1.1/a".into(), &path, &stop, progress, || {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", script, "curl"]).arg(&path);
                cmd
            })
        };
        let mut bytes = Vec::new();
        fetch(r#"printf data > "$1"; printf 200"#, &mut |n| bytes.push(n))?;
        assert_eq!(bytes, [4]);
        let error = fetch(r#"printf excess > "$1"; printf 200"#, &mut |_| {}).unwrap_err();
        assert!(format!("{error:#}").contains("размер"));
        let error = fetch("printf '302 https://127.0.0.1/'", &mut |_| {}).unwrap_err();
        assert!(error.to_string().contains("IP"));
        let error = fetch(r#"printf x > "$1"; sleep 30"#, &mut |_| stop.stop()).unwrap_err();
        assert!(format!("{error:#}").contains("отменён"));
        Ok(())
    }

    #[test]
    fn cancelled_before_dns() {
        let stop = StopHandle::default();
        stop.stop();
        let error = DownloadOptions::default()
            .download("https://example.org", &stop, &mut |_| unreachable!())
            .unwrap_err();
        assert!(error.to_string().contains("отменён"));
    }

    struct Fake;
    impl crate::Asr for Fake {
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn transcribe(
            &mut self,
            _: notetaker_asr_proto::AudioInput,
            _: notetaker_capture::Channel,
            _: u64,
        ) -> Result<Vec<notetaker_asr_proto::Segment>> {
            Ok(vec![])
        }
    }

    #[test]
    fn batch_continues_after_failure_and_reports_each_success() -> Result<()> {
        let root = tempfile::tempdir()?;
        let options = ImportOptions {
            library: Library::open(root.path())?,
            mode: Mode::Local,
            asr: AsrConfig::new("auto")?,
            recording: Default::default(),
            download: Default::default(),
        };
        let source = || {
            ImportSource::File(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.mp3"),
            )
        };
        let mut progress = Vec::new();
        let results = batch_with_asr(
            &options,
            [source(), ImportSource::Url("file:///bad".into()), source()],
            &StopHandle::default(),
            &mut |index, _| progress.push(index),
            || Fake,
        );
        assert_eq!(results.len(), 3);
        assert!(
            results[0].is_ok() && results[1].is_err() && results[2].is_ok(),
            "{results:?}"
        );
        assert!(progress.contains(&0) && progress.contains(&2));
        assert_eq!(options.library.list_meetings_with_meta()?.len(), 2);
        Ok(())
    }

    #[test]
    fn temporary_download_is_removed_on_worker_success_and_decode_error() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = Library::open(root.path())?;
        for valid in [true, false] {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("recording.media");
            if valid {
                fs::copy(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.mp3"),
                    &path,
                )?;
            } else {
                fs::write(&path, "#EXTM3U\nhttp://localhost")?;
            }
            let session = RecordingSession::import_source(
                library.clone(),
                &path,
                Mode::Local,
                Fake,
                Default::default(),
                StopHandle::default(),
                Some(temp),
                true,
            )?;
            assert_eq!(session.wait().is_ok(), valid);
            assert!(!path.parent().unwrap().exists());
        }
        Ok(())
    }
}
