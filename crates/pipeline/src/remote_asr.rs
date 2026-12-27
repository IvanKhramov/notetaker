//! Opt-in remote recognition. Construct a new provider for each meeting's mode.
use crate::{Asr, AsrConfig};
use anyhow::{Context, Result, bail, ensure};
use notetaker_asr_proto::{AudioInput, CancellationHandle, Diarization, Segment, TimeRange};
use notetaker_capture::Channel;
use notetaker_core::{Mode, Vocabulary};
use notetaker_runtime::process::{self, Kind};
use serde::Deserialize;
use std::{
    io::Write,
    net::IpAddr,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

pub const SPEECHKIT_URL: &str = "https://stt.api.cloud.yandex.net/speech/v1/stt:recognize";

pub enum Backend {
    OpenAi {
        base_url: String,
        model: String,
        api_key: Option<String>,
        vocabulary: Vocabulary,
    },
    SpeechKit {
        endpoint: String,
        api_key: String,
        folder_id: Option<String>,
    },
}

pub struct RemoteAsr {
    backend: Backend,
    url: String,
    language: String,
    timeout: Duration,
    cancel: CancellationHandle,
}

// Accept a narrow authority grammar shared with curl. No URL credentials,
// query parameters, globbing, redirects or ambient proxy configuration.
fn endpoint(mode: Mode, url: &str) -> Result<String> {
    let (scheme, rest) = url.split_once("://").context("missing ASR scheme")?;
    ensure!(
        matches!(scheme, "http" | "https")
            && !url.contains(['?', '#', '\\'])
            && !url.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid ASR URL"
    );
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (ip, suffix) = v6.split_once(']').context("invalid IPv6 address")?;
        ip.parse::<std::net::Ipv6Addr>()?;
        (ip, suffix)
    } else {
        let host = authority.split(':').next().unwrap_or_default();
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')),
            "invalid ASR host"
        );
        (host, &authority[host.len()..])
    };
    if !port.is_empty() {
        port.strip_prefix(':')
            .context("invalid port")?
            .parse::<u16>()?;
    }
    let localhost = host.eq_ignore_ascii_case("localhost");
    let local = localhost || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    ensure!(
        mode != Mode::Local || local,
        "Local mode requires a loopback ASR endpoint"
    );
    ensure!(local || scheme == "https", "remote ASR requires HTTPS");
    Ok(if localhost {
        format!("{scheme}://127.0.0.1{}", &rest[host.len()..])
    } else {
        url.to_owned()
    })
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl RemoteAsr {
    pub fn new(mode: Mode, backend: Backend, language: impl Into<String>) -> Result<Self> {
        let language = language.into();
        ensure!(identifier(&language), "invalid ASR language");
        let (url, key) = match &backend {
            Backend::OpenAi {
                base_url,
                model,
                api_key,
                ..
            } => {
                ensure!(!model.trim().is_empty(), "empty ASR model");
                (
                    format!(
                        "{}/audio/transcriptions",
                        endpoint(mode, base_url)?.trim_end_matches('/')
                    ),
                    api_key.as_deref(),
                )
            }
            Backend::SpeechKit {
                endpoint: base,
                api_key,
                folder_id,
            } => {
                let mut url = format!(
                    "{}?format=lpcm&sampleRateHertz=16000&lang={language}",
                    endpoint(mode, base)?
                );
                if let Some(id) = folder_id {
                    ensure!(identifier(id), "invalid folder ID");
                    url.push_str(&format!("&folderId={id}"));
                }
                (url, Some(api_key.as_str()))
            }
        };
        ensure!(
            key.is_none_or(|s| !s.is_empty()
                && s.len() <= 2048
                && s.bytes().all(|b| b.is_ascii_graphic())),
            "invalid ASR API key"
        );
        Ok(Self {
            backend,
            url,
            language,
            timeout: Duration::from_secs(60),
            cancel: CancellationHandle::default(),
        })
    }

    fn request(&self, dir: &Path, samples: &[f32], offset: u64) -> Result<Vec<Segment>> {
        ensure!(!self.cancel.is_cancelled(), "ASR cancelled");
        let duration = (samples.len() as u64).div_ceil(16);
        let mut cmd = Command::new("curl");
        cmd.current_dir(dir)
            .args([
                "--disable",
                "--silent",
                "--globoff",
                "--noproxy",
                "*",
                "--proto",
                "=http,https",
                "--max-filesize",
                "4194304",
                "--max-time",
            ])
            .arg(format!("{:.3}", self.timeout.as_secs_f64().max(0.001)))
            .args([
                "--output",
                "response",
                "--write-out",
                "%{http_code}",
                "--url",
                &self.url,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let pcm = samples.iter().map(|s| (s * 32768.).round() as i16);
        let auth = match &self.backend {
            Backend::OpenAi {
                model,
                api_key,
                vocabulary,
                ..
            } => {
                let mut writer = hound::WavWriter::create(
                    dir.join("audio.wav"),
                    hound::WavSpec {
                        channels: 1,
                        sample_rate: 16000,
                        bits_per_sample: 16,
                        sample_format: hound::SampleFormat::Int,
                    },
                )?;
                for sample in pcm {
                    writer.write_sample(sample)?;
                }
                writer.finalize()?;
                cmd.args([
                    "--form",
                    "file=@audio.wav;type=audio/wav",
                    "--form-string",
                    "response_format=verbose_json",
                    "--form-string",
                    &format!("model={model}"),
                    "--form-string",
                    &format!("language={}", self.language),
                ]);
                let prompt = vocabulary.prompt_context();
                if !prompt.is_empty() {
                    std::fs::write(dir.join("prompt"), prompt)?;
                    cmd.args(["--form", "prompt=<prompt"]);
                }
                api_key.as_deref().map(|key| ("Bearer", key))
            }
            Backend::SpeechKit { api_key, .. } => {
                std::fs::write(
                    dir.join("audio.pcm"),
                    pcm.flat_map(i16::to_le_bytes).collect::<Vec<_>>(),
                )?;
                cmd.args([
                    "--header",
                    "Content-Type: application/octet-stream",
                    "--data-binary",
                    "@audio.pcm",
                ]);
                Some(("Api-Key", api_key.as_str()))
            }
        };
        if auth.is_some() {
            cmd.args(["--header", "@-"]);
        }
        let mut child = process::spawn(&mut cmd, Kind::Asr).context("cannot launch curl")?;
        if let Some((scheme, key)) = auth {
            writeln!(
                child.stdin.take().context("curl stdin")?,
                "Authorization: {scheme} {key}"
            )?;
        }
        child.stdin.take();
        while child.try_wait()?.is_none() {
            if self.cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                bail!("ASR cancelled");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            // DNS, connection, partial transfer, timeout, TLS handshake, empty
            // reply, send/receive and HTTP/2 stream failures.
            if matches!(
                output.status.code(),
                Some(5 | 6 | 7 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92)
            ) {
                return Err(Unavailable.into());
            }
            bail!("ASR transport failed ({})", output.status);
        }
        let status = std::str::from_utf8(&output.stdout)?.parse::<u16>()?;
        if matches!(status, 408 | 429 | 500..=599) {
            return Err(Unavailable.into());
        }
        ensure!((200..300).contains(&status), "ASR HTTP {status}");
        let bytes = std::fs::read(dir.join("response"))?;
        let whole = |text: String| -> Result<Vec<Segment>> {
            if text.trim().is_empty() {
                return Ok(vec![]);
            }
            Ok(vec![Segment {
                start_ms: offset,
                end_ms: offset.checked_add(duration).context("timestamp overflow")?,
                text,
                lang: Some(self.language.clone()),
                ..Default::default()
            }])
        };
        match self.backend {
            Backend::SpeechKit { .. } => {
                #[derive(Deserialize)]
                struct Reply {
                    result: String,
                }
                whole(serde_json::from_slice::<Reply>(&bytes)?.result)
            }
            Backend::OpenAi { .. } => {
                #[derive(Deserialize)]
                struct Reply {
                    segments: Option<Vec<Span>>,
                    text: Option<String>,
                }
                #[derive(Deserialize)]
                struct Span {
                    start: f64,
                    end: f64,
                    text: String,
                }
                let reply: Reply = serde_json::from_slice(&bytes)?;
                let Some(spans) = reply.segments else {
                    return whole(reply.text.context("missing ASR text")?);
                };
                spans
                    .into_iter()
                    .map(|s| {
                        ensure!(
                            s.start >= 0.
                                && s.start <= s.end
                                && s.end <= duration as f64 / 1000. + 1.,
                            "invalid ASR timestamps"
                        );
                        let time = |t: f64| {
                            offset
                                .checked_add(((t * 1000.).round() as u64).min(duration))
                                .context("timestamp overflow")
                        };
                        Ok(Segment {
                            start_ms: time(s.start)?,
                            end_ms: time(s.end)?,
                            text: s.text,
                            lang: Some(self.language.clone()),
                            ..Default::default()
                        })
                    })
                    .collect()
            }
        }
    }
}

impl Asr for RemoteAsr {
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }
    fn set_cancellation_handle(&mut self, cancel: CancellationHandle) {
        self.cancel = cancel;
    }
    fn cancellation_handle(&self) -> Option<CancellationHandle> {
        Some(self.cancel.clone())
    }
    fn transcribe(&mut self, input: AudioInput, _: Channel, offset: u64) -> Result<Vec<Segment>> {
        let mut temp = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = temp.prefix("notetaker-asr-").tempdir()?;
        let mut out = vec![];
        let mut next = offset;
        let mut send = |samples: &[f32]| -> Result<()> {
            out.extend(self.request(dir.path(), samples, next)?);
            next = next
                .checked_add((samples.len() as u64).div_ceil(16))
                .context("timestamp overflow")?;
            Ok(())
        };
        const LIMIT: usize = 30 * 16000;
        match input {
            AudioInput::Pcm {
                samples_f32_16k_mono,
            } => {
                for chunk in AudioInput::decode_pcm(&samples_f32_16k_mono)
                    .map_err(anyhow::Error::msg)?
                    .chunks(LIMIT)
                {
                    send(chunk)?;
                }
            }
            AudioInput::WavPath(path) => {
                let wav = dir.path().join("normalized.wav");
                crate::decode::decode_native(&path, &wav, &mut |_| {
                    ensure!(!self.cancel.is_cancelled(), "ASR cancelled");
                    Ok(())
                })?;
                let mut reader = hound::WavReader::open(wav)?;
                let mut samples = reader.samples::<f32>();
                loop {
                    let block = samples
                        .by_ref()
                        .take(LIMIT)
                        .collect::<Result<Vec<_>, _>>()?;
                    if block.is_empty() {
                        break;
                    }
                    send(&block)?;
                }
            }
        }
        Ok(out)
    }
}

/// A retryable remote failure. Authentication and invalid payloads stay visible.
#[derive(Debug)]
pub struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote ASR unavailable")
    }
}
impl std::error::Error for Unavailable {}

fn retryable(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    error.is::<Unavailable>()
        || error.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                TimedOut
                    | ConnectionRefused
                    | ConnectionReset
                    | ConnectionAborted
                    | NotConnected
                    | NetworkUnreachable
                    | HostUnreachable
                    | BrokenPipe
                    | UnexpectedEof
            )
        })
}

/// Use e.g. WorkerAsr as the lazy local provider. Retry remote on the next input.
pub struct FallbackAsr<R, L> {
    remote: R,
    local: L,
    ready: bool,
    remote_ready: bool,
    notice: Option<String>,
    cancel: CancellationHandle,
}

impl<R: Asr, L: Asr> FallbackAsr<R, L> {
    pub fn new(mut remote: R, mut local: L) -> Self {
        let cancel = CancellationHandle::default();
        remote.set_cancellation_handle(cancel.clone());
        local.set_cancellation_handle(cancel.clone());
        Self {
            remote,
            local,
            ready: false,
            remote_ready: true,
            notice: None,
            cancel,
        }
    }
    fn local(&mut self) -> Result<&mut L> {
        if !self.ready {
            self.local.start()?;
            self.ready = true;
        }
        Ok(&mut self.local)
    }
}

impl<R: Asr, L: Asr> Asr for FallbackAsr<R, L> {
    fn start(&mut self) -> Result<()> {
        self.ready = false;
        match self.remote.start() {
            Err(error) if retryable(&error) && !self.cancel.is_cancelled() => {
                self.remote_ready = false;
                self.local()?;
                Ok(())
            }
            result => {
                self.remote_ready = result.is_ok();
                result
            }
        }
    }
    fn live_embedding_config(&self) -> Option<AsrConfig> {
        self.local.live_embedding_config()
    }
    fn set_timeout(&mut self, timeout: Duration) {
        self.remote.set_timeout(timeout);
        self.local.set_timeout(timeout);
    }
    fn take_notice(&mut self) -> Option<String> {
        self.notice
            .take()
            .or_else(|| self.local.take_notice())
            .or_else(|| self.remote.take_notice())
    }
    fn set_cancellation_handle(&mut self, cancel: CancellationHandle) {
        self.remote.set_cancellation_handle(cancel.clone());
        self.local.set_cancellation_handle(cancel.clone());
        self.cancel = cancel;
    }
    fn cancellation_handle(&self) -> Option<CancellationHandle> {
        Some(self.cancel.clone())
    }
    fn diarize(
        &mut self,
        wav: &Path,
        speakers: Option<u32>,
        embeddings: bool,
    ) -> Result<Diarization> {
        self.local()?.diarize(wav, speakers, embeddings)
    }
    fn embed(&mut self, wav: &Path, ranges: Vec<TimeRange>) -> Result<Vec<f32>> {
        self.local()?.embed(wav, ranges)
    }
    fn transcribe(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset: u64,
    ) -> Result<Vec<Segment>> {
        self.transcribe_with_progress(input, channel, offset, &mut |_| {})
    }
    fn transcribe_with_progress(
        &mut self,
        input: AudioInput,
        channel: Channel,
        offset: u64,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Vec<Segment>> {
        ensure!(!self.cancel.is_cancelled(), "ASR cancelled");
        let result = if self.remote_ready {
            self.remote
                .transcribe_with_progress(input.clone(), channel, offset, progress)
        } else {
            Err(Unavailable.into())
        };
        match result {
            Err(error) if retryable(&error) && !self.cancel.is_cancelled() => {
                self.notice =
                    Some("Сервер распознавания недоступен. Аудио обрабатывается локально.".into());
                self.local()?
                    .transcribe_with_progress(input, channel, offset, progress)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read},
        net::TcpListener,
        thread,
    };

    fn server(
        status: u16,
        body: &'static str,
        delay: Duration,
    ) -> (String, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        (
            url,
            thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                }
                let len = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut request = headers.into_bytes();
                let start = request.len();
                request.resize(start + len, 0);
                reader.read_exact(&mut request[start..]).unwrap();
                thread::sleep(delay);
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                request
            }),
        )
    }

    fn openai(base_url: String) -> Result<RemoteAsr> {
        RemoteAsr::new(
            Mode::Local,
            Backend::OpenAi {
                base_url,
                model: "whisper-1".into(),
                api_key: Some("secret".into()),
                vocabulary: Vocabulary::parse("Notetaker"),
            },
            "ru",
        )
    }

    #[test]
    fn local_rejects_external_before_start() {
        for url in [
            "https://example.org",
            "http://127.0.0.1@evil.test",
            "http://localhost.evil.test",
            "http://[::1]@evil.test",
            "http://127.0.0.1:80,evil",
            "http://127.0.0.1\\@evil.test",
            "file:///tmp/audio",
        ] {
            assert!(openai(url.into()).is_err(), "{url}");
        }
        assert!(openai("http://[::1]:9000/v1".into()).is_ok());
        assert!(openai("http://localhost:9000/v1".into()).is_ok());
        assert!(
            RemoteAsr::new(
                Mode::Local,
                Backend::SpeechKit {
                    endpoint: SPEECHKIT_URL.into(),
                    api_key: "key".into(),
                    folder_id: None
                },
                "ru-RU"
            )
            .is_err()
        );
    }

    #[test]
    fn multipart_and_timestamps() {
        let (url, handle) = server(
            200,
            r#"{"segments":[{"start":0.125,"end":0.5,"text":"да"}]}"#,
            Duration::ZERO,
        );
        let result = openai(format!("{url}/v1/"))
            .unwrap()
            .transcribe(AudioInput::pcm(&vec![0.; 8000]), Channel::Mic, 1000)
            .unwrap();
        assert_eq!(
            result,
            vec![Segment {
                start_ms: 1125,
                end_ms: 1500,
                text: "да".into(),
                lang: Some("ru".into()),
                ..Default::default()
            }]
        );
        let request = handle.join().unwrap();
        let text = String::from_utf8_lossy(&request);
        for part in [
            "POST /v1/audio/transcriptions ",
            "Authorization: Bearer secret",
            "multipart/form-data",
            "name=\"file\"",
            "RIFF",
            "name=\"model\"",
            "whisper-1",
            "name=\"language\"",
            "name=\"prompt\"",
            "Notetaker",
            "verbose_json",
        ] {
            assert!(text.contains(part), "{part}");
        }
    }

    #[test]
    fn speechkit_sends_raw_lpcm_from_wav() {
        let (url, handle) = server(200, r#"{"result":"да"}"#, Duration::ZERO);
        let mut remote = RemoteAsr::new(
            Mode::Local,
            Backend::SpeechKit {
                endpoint: format!("{url}/speech/v1/stt:recognize"),
                api_key: "secret".into(),
                folder_id: Some("folder".into()),
            },
            "ru-RU",
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let wav = temp.path().join("test.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..1600 {
            writer.write_sample(16384i16).unwrap();
        }
        writer.finalize().unwrap();
        let result = remote
            .transcribe(AudioInput::WavPath(wav), Channel::System, 500)
            .unwrap();
        assert_eq!((result[0].start_ms, result[0].end_ms), (500, 600));
        let request = handle.join().unwrap();
        let text = String::from_utf8_lossy(&request);
        assert!(text.contains("POST /speech/v1/stt:recognize?format=lpcm&sampleRateHertz=16000&lang=ru-RU&folderId=folder "));
        assert!(text.contains("Authorization: Api-Key secret"));
        assert!(request.ends_with(&[0, 64].repeat(1600)));
    }

    #[derive(Default)]
    struct Local(bool);
    impl Asr for Local {
        fn start(&mut self) -> Result<()> {
            self.0 = true;
            Ok(())
        }
        fn transcribe(
            &mut self,
            input: AudioInput,
            channel: Channel,
            offset: u64,
        ) -> Result<Vec<Segment>> {
            assert!(self.0);
            assert_eq!(input, AudioInput::pcm(&[0.5]));
            assert_eq!(channel, Channel::Mic);
            assert_eq!(offset, 42);
            Ok(vec![])
        }
    }

    #[test]
    fn refused_connection_falls_back_but_cancellation_does_not() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = openai(format!("http://{}", socket.local_addr().unwrap())).unwrap();
        drop(socket);
        let mut asr = FallbackAsr::new(remote, Local::default());
        asr.start().unwrap();
        asr.transcribe(AudioInput::pcm(&[0.5]), Channel::Mic, 42)
            .unwrap();
        assert!(asr.take_notice().is_some());
        asr.cancellation_handle().unwrap().cancel();
        assert!(
            asr.transcribe(AudioInput::pcm(&[0.5]), Channel::Mic, 42)
                .is_err()
        );
        assert!(asr.take_notice().is_none());
    }

    #[test]
    fn anonymous_server_can_return_plain_text_field() {
        let (url, handle) = server(200, r#"{"text":"test"}"#, Duration::ZERO);
        let mut remote = RemoteAsr::new(
            Mode::Local,
            Backend::OpenAi {
                base_url: url,
                model: "whisper".into(),
                api_key: None,
                vocabulary: Vocabulary::default(),
            },
            "en",
        )
        .unwrap();
        let output = remote
            .transcribe(AudioInput::pcm(&[0.5; 160]), Channel::Mic, 42)
            .unwrap();
        assert_eq!(output[0].end_ms, 52);
        let request = handle.join().unwrap();
        let text = String::from_utf8_lossy(&request);
        assert!(!text.contains("Authorization:"));
        assert!(!text.contains("name=\"prompt\""));
    }

    #[test]
    fn failover_with_one_shot_notice() {
        for (status, delay) in [(503, 0), (429, 0), (200, 600), (401, 0)] {
            let (url, handle) = server(status, "{}", Duration::from_millis(delay));
            let mut asr = FallbackAsr::new(openai(url).unwrap(), Local::default());
            asr.start().unwrap();
            if delay > 0 {
                asr.set_timeout(Duration::from_millis(250));
            }
            let result = asr.transcribe(AudioInput::pcm(&[0.5]), Channel::Mic, 42);
            assert_eq!(result.is_ok(), status != 401);
            assert_eq!(asr.local.0, status != 401);
            assert_eq!(asr.take_notice().is_some(), status != 401);
            assert!(asr.take_notice().is_none());
            handle.join().unwrap();
        }
    }
}
