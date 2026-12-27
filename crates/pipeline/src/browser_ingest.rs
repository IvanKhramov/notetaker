//! Native Messaging v2. The checkpoint is the commit point for every evidence file.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const CHECKPOINT: &str = ".browser.json";
const SAMPLES_PER_MS: f64 = 16.0;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Request {
    Ping { v: u8 },
    Batch(Batch),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Batch {
    v: u8,
    recording_id: String,
    host: String,
    started_at_ms: f64,
    packets: Vec<Packet>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Packet {
    order: u64,
    kind: Kind,
    track_id: String,
    ts: f64,
    latest_ts: f64,
    sample_rate: u32,
    #[serde(skip_serializing)]
    pcm_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<serde_json::Value>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Audio,
    Event,
    Quality,
    Stop,
}

#[derive(Serialize, Deserialize)]
pub struct AudioIndex {
    pub order: u64,
    pub ts: f64,
    pub latest_ts: f64,
    pub sample_offset: u64,
    pub samples: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<AudioPayload>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPayload {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<AttributionSpan>,
    /// Median jitter delay already applied by the browser when resolving speakers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_delay_ms: Option<f64>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionSpan {
    /// Packet-relative start. Ends at the next span or the retained sample count.
    pub offset_samples: u64,
    pub source: AttributionSource,
    pub speaker: Option<String>,
}

impl AudioPayload {
    fn validate(&self, samples: u64) -> Result<()> {
        ensure!(
            self.stream_delay_ms.is_none_or(valid_ms),
            "invalid stream delay"
        );
        if let Some(first) = self.spans.first() {
            ensure!(
                first.offset_samples == 0
                    && self
                        .spans
                        .windows(2)
                        .all(|pair| pair[0].offset_samples < pair[1].offset_samples
                            && pair[1].offset_samples < samples),
                "invalid attribution span offset"
            );
        }
        Ok(())
    }
}

fn valid_ms(ms: f64) -> bool {
    ms.is_finite() && ms >= 0.0
}

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint {
    recording_id: String,
    host: String,
    started_at_ms: f64,
    stopped_at_ms: Option<f64>,
    acked_order: u64,
    accepted_bytes: u64,
    packet_count: u64,
    track_sizes: BTreeMap<String, u64>,
    // Redo list for a Stop committed before all the staged renames finished.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    clips: Vec<String>,
}

/// Serve a single browser connection. A truncated header or payload is a protocol error.
/// No diagnostics are written to the framed output.
pub fn serve_native_messaging(
    library: &Path,
    mut input: impl Read,
    mut output: impl Write,
) -> Result<()> {
    loop {
        let mut header = [0; 4];
        if input.read(&mut header[..1])? == 0 {
            return Ok(());
        }
        input.read_exact(&mut header[1..])?;
        let len = u32::from_le_bytes(header) as usize;
        ensure!(
            (1..=MAX_FRAME).contains(&len),
            "invalid native message length"
        );
        let mut frame = vec![0; len];
        input.read_exact(&mut frame)?;
        let response = match serde_json::from_slice(&frame)? {
            Request::Ping { v: 2 } => serde_json::json!({
                "v": 2, "type": "pong", "version": env!("CARGO_PKG_VERSION"), "status": "ok"
            }),
            Request::Batch(batch) if batch.v == 2 => {
                let state = ingest(library, batch)?;
                serde_json::json!({
                    "v": 2, "type": "ack", "recordingId": state.recording_id,
                    "ackedOrder": state.acked_order, "acceptedBytes": state.accepted_bytes
                })
            }
            _ => bail!("unsupported browser protocol version"),
        };
        let bytes = serde_json::to_vec(&response)?;
        output.write_all(&(bytes.len() as u32).to_le_bytes())?;
        output.write_all(&bytes)?;
        output.flush()?;
    }
}

pub fn validate_extension_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)),
        "invalid Chrome extension ID"
    );
    Ok(())
}

pub const NATIVE_HOST_NAME: &str = "com.notetaker.browser_bridge";
pub const HOST_BROWSERS: [&str; 4] = ["chrome", "edge", "chromium", "all"];

pub struct NativeHostTarget {
    pub path: PathBuf,
    #[cfg(windows)]
    pub registry_key: String,
}

pub fn native_host_targets(browser: &str) -> Result<Vec<NativeHostTarget>> {
    ensure!(HOST_BROWSERS.contains(&browser), "invalid browser");
    let base =
        directories::BaseDirs::new().context("cannot locate user configuration directory")?;
    let root = if cfg!(windows) {
        base.data_local_dir().join("Notetaker")
    } else {
        base.config_dir().to_owned()
    };
    let mut targets = Vec::new();
    for (name, directory, mac_directory, _key) in [
        ("chrome", "google-chrome", "Google/Chrome", r"Google\Chrome"),
        (
            "edge",
            "microsoft-edge",
            "Microsoft Edge",
            r"Microsoft\Edge",
        ),
        ("chromium", "chromium", "Chromium", "Chromium"),
    ] {
        if browser != "all" && browser != name {
            continue;
        }
        let directory = if cfg!(target_os = "macos") {
            mac_directory
        } else {
            directory
        };
        targets.push(NativeHostTarget {
            path: root
                .join(directory)
                .join("NativeMessagingHosts")
                .join(format!("{NATIVE_HOST_NAME}.json")),
            #[cfg(windows)]
            registry_key: format!(r"HKCU\Software\{_key}\NativeMessagingHosts\{NATIVE_HOST_NAME}"),
        });
    }
    Ok(targets)
}

pub fn native_host_manifest(id: &str, exe: &Path) -> Result<String> {
    validate_extension_id(id)?;
    let exe = exe.to_str().context("host path is not UTF-8")?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "name": NATIVE_HOST_NAME, "description": "Notetaker browser recording bridge",
        "type": "stdio", "path": exe,
        "allowed_origins": [format!("chrome-extension://{id}/")]
    }))?)
}

pub fn install_native_host_manifests(id: &str, browser: &str, exe: &Path) -> Result<Vec<PathBuf>> {
    let manifest = native_host_manifest(id, exe)?;
    let targets = native_host_targets(browser)?;
    ensure!(
        exe.is_absolute() && exe.is_file(),
        "missing native messaging host: {}",
        exe.display()
    );
    let mut paths = Vec::new();
    for target in targets {
        let path = target.path;
        let parent = path.parent().context("missing manifest directory")?;
        fs::create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(manifest.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        #[cfg(windows)]
        {
            let result =
                notetaker_runtime::process::hide_window(&mut std::process::Command::new("reg.exe"))
                    .args(["add", &target.registry_key, "/ve", "/t", "REG_SZ", "/d"])
                    .arg(&path)
                    .arg("/f")
                    .output()?;
            ensure!(
                result.status.success(),
                "reg.exe failed with {}",
                result.status
            );
        }
        paths.push(path);
    }
    Ok(paths)
}

fn valid_manifest(path: &Path) -> Result<bool> {
    const LIMIT: u64 = 64 * 1024;
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() || meta.len() > LIMIT => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT).read_to_end(&mut bytes)?;
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(false);
    };
    Ok(doc["name"] == NATIVE_HOST_NAME
        && doc["type"] == "stdio"
        && doc["path"]
            .as_str()
            .map(Path::new)
            .is_some_and(|p| p.is_absolute() && p.is_file())
        && doc["allowed_origins"].as_array().is_some_and(|origins| {
            origins.iter().any(|origin| {
                origin
                    .as_str()
                    .and_then(|s| s.strip_prefix("chrome-extension://")?.strip_suffix('/'))
                    .is_some_and(|id| validate_extension_id(id).is_ok())
            })
        }))
}

/// Check the per-user registration. The browser may still have disabled the extension.
pub fn installed_manifest_paths() -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for target in native_host_targets("all")? {
        if !valid_manifest(&target.path)? {
            continue;
        }
        #[cfg(windows)]
        if !notetaker_runtime::process::hide_window(&mut std::process::Command::new("reg.exe"))
            .args(["query", &target.registry_key, "/f"])
            .arg(&target.path)
            .args(["/d", "/e"])
            .output()?
            .status
            .success()
        {
            continue;
        }
        paths.push(target.path);
    }
    Ok(paths)
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        (1..=96).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "invalid browser recording or track ID"
    );
    #[cfg(windows)]
    {
        let upper = id.to_ascii_uppercase();
        ensure!(
            !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(upper.len() == 4
                    && (upper.starts_with("COM") || upper.starts_with("LPT"))
                    && upper.as_bytes()[3].is_ascii_digit()),
            "reserved Windows device name"
        );
    }
    Ok(())
}

// Strict standard alphabet with canonical padding. Neither pipeline nor CLI depends on a codec.
fn decode_pcm(encoded: &str) -> Result<Vec<u8>> {
    fn digit(b: u8) -> Result<u8> {
        Ok(match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("invalid base64 audio"),
        })
    }
    ensure!(
        !encoded.is_empty() && encoded.len().is_multiple_of(4),
        "invalid base64 length"
    );
    let mut pcm = Vec::with_capacity(encoded.len() / 4 * 3);
    for (i, chunk) in encoded.as_bytes().as_chunks::<4>().0.iter().enumerate() {
        let last = (i + 1) * 4 == encoded.len();
        let (a, b) = (digit(chunk[0])?, digit(chunk[1])?);
        pcm.push(a << 2 | b >> 4);
        if last && chunk[2..] == *b"==" {
            ensure!(b & 15 == 0, "invalid padding");
            break;
        }
        let c = digit(chunk[2])?;
        pcm.push(b << 4 | c >> 2);
        if last && chunk[3] == b'=' {
            ensure!(c & 3 == 0, "invalid padding");
            break;
        }
        pcm.push(c << 6 | digit(chunk[3])?);
    }
    ensure!(pcm.len().is_multiple_of(2), "incomplete s16le sample");
    Ok(pcm)
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(!meta.is_symlink(), "symlink in browser inbox");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "reparse point in browser inbox"
                );
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    !meta.is_file() || meta.nlink() == 1,
                    "hard link in browser inbox"
                );
            }
            Ok(Some(meta))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn directory(path: &Path, create: bool) -> Result<bool> {
    if metadata(path)?.is_none() {
        if !create {
            return Ok(false);
        }
        fs::create_dir_all(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_dir(parent)?;
        }
    }
    ensure!(
        metadata(path)?.is_some_and(|m| m.is_dir()),
        "expected browser inbox directory"
    );
    Ok(true)
}

fn inbox(library: &Path, create: bool) -> Result<Option<PathBuf>> {
    let data = library.join(".notetaker");
    let root = data.join("browser-inbox");
    for path in [library, &data, &root] {
        if !directory(path, create)? {
            return Ok(None);
        }
    }
    Ok(Some(root))
}

fn evidence_name(name: &str) -> Result<()> {
    if !matches!(name, "events.ndjson" | "quality.ndjson") {
        let track = name
            .strip_suffix(".pcm")
            .or_else(|| name.strip_suffix(".idx.ndjson"))
            .context("unknown browser evidence file")?;
        validate_id(track)?;
    }
    Ok(())
}

fn load(dir: &Path, id: &str) -> Result<Option<Checkpoint>> {
    let path = dir.join(CHECKPOINT);
    let Some(meta) = metadata(&path)? else {
        return Ok(None);
    };
    ensure!(
        meta.is_file() && meta.len() <= MAX_FRAME as u64,
        "invalid browser checkpoint"
    );
    let state: Checkpoint = serde_json::from_reader(File::open(path)?)?;
    ensure!(state.recording_id == id, "recording ID mismatch");
    ensure!(
        valid_ms(state.started_at_ms)
            && state
                .stopped_at_ms
                .is_none_or(|stop| valid_ms(stop) && stop >= state.started_at_ms),
        "invalid recording timestamps"
    );
    ensure!(
        state.accepted_bytes <= MAX_BYTES,
        "invalid accepted byte count"
    );
    let mut remaining_pcm = state.accepted_bytes;
    let mut remaining_metadata = MAX_BYTES;
    for (name, size) in &state.track_sizes {
        evidence_name(name)?;
        let remaining = if name.ends_with(".pcm") {
            &mut remaining_pcm
        } else {
            &mut remaining_metadata
        };
        *remaining = remaining
            .checked_sub(*size)
            .context("invalid evidence size")?;
    }
    for name in &state.clips {
        ensure!(state.track_sizes.contains_key(name), "invalid clip path");
    }
    Ok(Some(state))
}

fn temporary(dir: &Path) -> io::Result<NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".browser-partial-")
        .tempfile_in(dir)
}

fn commit(dir: &Path, state: &Checkpoint) -> Result<()> {
    let mut tmp = temporary(dir)?;
    serde_json::to_writer(&mut tmp, state)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(CHECKPOINT))?;
    sync_dir(dir)
}

// Under the per-recording lock, finish committed Stop renames first. Files absent
// from the checkpoint belong to a failed first append and have a committed size of zero.
fn recover(dir: &Path, state: &mut Checkpoint) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(
            metadata(&entry.path())?.is_some_and(|m| m.is_file()),
            "expected regular browser evidence"
        );
    }
    for name in &state.clips {
        let staged = dir.join(format!(".clip-{name}"));
        if staged.try_exists()? {
            ensure!(
                staged.metadata()?.len() == state.track_sizes[name],
                "short staged browser evidence"
            );
            fs::rename(staged, dir.join(name))?;
        }
    }
    for name in state.track_sizes.keys() {
        ensure!(
            dir.join(name).try_exists()?,
            "missing committed browser evidence"
        );
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("invalid browser evidence path")?;
        if name.starts_with(".browser-partial-") {
            fs::remove_file(entry.path())?;
            continue;
        }
        if let Some(target) = name.strip_prefix(".clip-") {
            // A crash while preparing Stop left this uncommitted copy behind.
            evidence_name(target)?;
            fs::remove_file(entry.path())?;
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        evidence_name(name)?;
        let size = state.track_sizes.get(name).copied().unwrap_or(0);
        let actual = entry.metadata()?.len();
        ensure!(actual >= size, "short committed browser evidence");
        if actual > size {
            let file = File::options().write(true).open(entry.path())?;
            file.set_len(size)?;
            file.sync_all()?;
        }
    }
    if !state.clips.is_empty() {
        sync_dir(dir)?;
        state.clips.clear();
        commit(dir, state)?;
    }
    Ok(())
}

fn line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn ingest(library: &Path, mut batch: Batch) -> Result<Checkpoint> {
    validate_id(&batch.recording_id)?;
    ensure!(valid_ms(batch.started_at_ms), "invalid recording start");
    ensure!(
        (1..=253).contains(&batch.host.len()),
        "invalid browser host"
    );
    ensure!(
        (1..=4096).contains(&batch.packets.len()),
        "invalid packet count"
    );
    for packet in &batch.packets {
        if packet.kind == Kind::Audio || !packet.track_id.is_empty() {
            validate_id(&packet.track_id)?;
        }
        ensure!(packet.order > 0, "invalid packet order");
        ensure!(
            valid_ms(packet.ts) && valid_ms(packet.latest_ts) && packet.latest_ts >= packet.ts,
            "invalid packet timestamps"
        );
        if packet.kind == Kind::Audio {
            ensure!(packet.sample_rate == 16_000, "expected 16 kHz audio");
        }
    }
    batch.packets.sort_by_key(|packet| packet.order);
    batch.packets.dedup_by_key(|packet| packet.order);
    let dir = inbox(library, true)?
        .context("missing browser inbox")?
        .join(&batch.recording_id);
    directory(&dir, true)?;
    let lock_path = dir.join(".lock");
    ensure!(
        metadata(&lock_path)?.is_none_or(|m| m.is_file()),
        "invalid lock file"
    );
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    lock.lock()?;
    let mut state = load(&dir, &batch.recording_id)?.unwrap_or_else(|| Checkpoint {
        recording_id: batch.recording_id,
        started_at_ms: batch.started_at_ms,
        host: batch.host.clone(),
        ..Default::default()
    });
    ensure!(
        state.host == batch.host && state.started_at_ms == batch.started_at_ms,
        "recording metadata changed"
    );
    recover(&dir, &mut state)?;
    let mut writes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    // Bound indexes and controls separately so a full PCM budget can still be finalized.
    let mut metadata_bytes: u64 = state
        .track_sizes
        .iter()
        .filter(|(name, _)| !name.ends_with(".pcm"))
        .map(|(_, size)| size)
        .sum();
    let previous = state.packet_count;
    for packet in batch.packets {
        if packet.order <= state.acked_order {
            continue;
        }
        if packet.order != state.acked_order + 1 {
            break;
        }
        ensure!(state.stopped_at_ms.is_none(), "recording already stopped");
        let pcm_name = format!("{}.pcm", packet.track_id);
        let sample_offset = state.track_sizes.get(&pcm_name).copied().unwrap_or(0) / 2;
        let mut append = |name: String, data: &[u8]| -> Result<()> {
            if !name.ends_with(".pcm") {
                metadata_bytes += data.len() as u64;
                ensure!(
                    metadata_bytes <= MAX_BYTES,
                    "browser metadata exceeds 128 MiB"
                );
            }
            *state.track_sizes.entry(name.clone()).or_default() += data.len() as u64;
            writes.entry(name).or_default().extend_from_slice(data);
            Ok(())
        };
        match packet.kind {
            Kind::Audio => {
                let pcm = decode_pcm(packet.pcm_base64.as_deref().context("missing PCM")?)?;
                state.accepted_bytes += pcm.len() as u64;
                ensure!(
                    state.accepted_bytes <= MAX_BYTES,
                    "browser PCM exceeds 128 MiB"
                );
                let samples = pcm.len() as u64 / 2;
                let payload = packet
                    .payload
                    .map(serde_json::from_value::<AudioPayload>)
                    .transpose()?;
                if let Some(payload) = &payload {
                    payload.validate(samples)?;
                }
                let index = AudioIndex {
                    order: packet.order,
                    ts: packet.ts,
                    latest_ts: packet.latest_ts,
                    sample_offset,
                    samples,
                    payload,
                };
                append(pcm_name, &pcm)?;
                append(format!("{}.idx.ndjson", packet.track_id), &line(&index)?)?;
            }
            Kind::Event => append("events.ndjson".into(), &line(&packet)?)?,
            Kind::Quality => append("quality.ndjson".into(), &line(&packet)?)?,
            Kind::Stop => {
                ensure!(
                    packet.ts >= state.started_at_ms,
                    "stop before recording start"
                );
                state.stopped_at_ms = Some(packet.ts);
            }
        }
        state.acked_order = packet.order;
        state.packet_count += 1;
    }
    if previous == state.packet_count {
        return Ok(state);
    }
    ensure!(state.track_sizes.len() <= 514, "too many browser tracks");
    for (name, data) in writes {
        let path = dir.join(&name);
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        ensure!(
            file.metadata()?.len() + data.len() as u64 == state.track_sizes[&name],
            "browser evidence path collision"
        );
        file.write_all(&data)?;
        file.sync_all()?;
    }
    if let Some(stop) = state.stopped_at_ms {
        stage_stop(&dir, &mut state, stop)?;
    }
    sync_dir(&dir)?;
    commit(&dir, &state)?;
    if !state.clips.is_empty() {
        recover(&dir, &mut state)?;
    }
    Ok(state)
}

// Never shorten an acknowledged file in place before the Stop commit. A crash
// before commit leaves the original prefix intact, and a retry replaces the staging files.
fn stage(dir: &Path, state: &mut Checkpoint, name: &str, file: NamedTempFile) -> Result<()> {
    file.as_file().sync_all()?;
    state
        .track_sizes
        .insert(name.into(), file.as_file().metadata()?.len());
    file.persist(dir.join(format!(".clip-{name}")))?;
    state.clips.push(name.into());
    Ok(())
}

fn stage_stop(dir: &Path, state: &mut Checkpoint, stop: f64) -> Result<()> {
    // Match the extension's Math.floor((cutoff - ts) * 16) for complete samples.
    let until_stop = |ts: f64| ((stop - ts).max(0.0) * SAMPLES_PER_MS).floor() as u64;
    let max_samples = until_stop(state.started_at_ms);
    for name in state.track_sizes.keys().cloned().collect::<Vec<_>>() {
        if name.ends_with(".pcm") {
            continue;
        }
        let input = BufReader::new(File::open(dir.join(&name))?);
        let mut clipped = temporary(dir)?;
        if let Some(track) = name.strip_suffix(".idx.ndjson") {
            let pcm_name = format!("{track}.pcm");
            let mut source = File::open(dir.join(&pcm_name))?;
            let mut pcm = temporary(dir)?;
            let mut offset = 0;
            for row in input.lines() {
                let mut index: AudioIndex = serde_json::from_str(&row?)?;
                let available = until_stop(index.ts);
                index.samples = index.samples.min(available).min(max_samples - offset);
                if index.samples == 0 {
                    continue;
                }
                source.seek(SeekFrom::Start(
                    index
                        .sample_offset
                        .checked_mul(2)
                        .context("invalid sample offset")?,
                ))?;
                let bytes = index
                    .samples
                    .checked_mul(2)
                    .context("invalid sample count")?;
                ensure!(
                    io::copy(&mut (&mut source).take(bytes), &mut pcm)? == bytes,
                    "short track"
                );
                index.sample_offset = offset;
                index.latest_ts = index
                    .latest_ts
                    .min(stop)
                    .min(index.ts + index.samples as f64 / SAMPLES_PER_MS);
                if let Some(payload) = &mut index.payload {
                    payload
                        .spans
                        .retain(|span| span.offset_samples < index.samples);
                }
                offset += index.samples;
                clipped.write_all(&line(&index)?)?;
            }
            stage(dir, state, &pcm_name, pcm)?;
        } else {
            for row in input.lines() {
                let mut packet: Packet = serde_json::from_str(&row?)?;
                if packet.ts <= stop {
                    packet.latest_ts = packet.latest_ts.min(stop);
                    clipped.write_all(&line(&packet)?)?;
                }
            }
        }
        stage(dir, state, &name, clipped)?;
    }
    Ok(())
}

#[derive(Default, Debug, Serialize, PartialEq, Eq)]
pub struct BrowserInboxSummary {
    pub active_recordings: u64,
    pub pending_packets: u64,
    pub total_bytes: u64,
}

/// Read only committed checkpoints. Stopped recordings stay pending until imported.
pub fn pending_browser_recordings(library: &Path) -> Result<BrowserInboxSummary> {
    let mut summary = BrowserInboxSummary::default();
    if let Some(root) = inbox(library, false)? {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let id = entry.file_name();
            let id = id.to_str().context("invalid recording path")?;
            validate_id(id)?;
            let dir = entry.path();
            if directory(&dir, false)?
                && let Some(state) = load(&dir, id)?
            {
                summary.active_recordings += u64::from(state.stopped_at_ms.is_none());
                summary.pending_packets = summary
                    .pending_packets
                    .checked_add(state.packet_count)
                    .context("packet count overflow")?;
                summary.total_bytes += state.track_sizes.values().sum::<u64>();
            }
        }
    }
    Ok(summary)
}

/// Declaration order is the priority used to break overlapping claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttributionSource {
    Unknown,
    Dom,
    SingleRemote,
    Jingle,
    Bridge,
    Mic,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotOwner {
    pub track_id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker_name: String,
    pub source: AttributionSource,
    pub uncertain: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JitterSample {
    pub track_id: String,
    pub jitter_buffer_delay: f64,
    pub jitter_buffer_emitted_count: u64,
}

/// RTC stats report accumulated delay in seconds, not milliseconds.
pub fn stream_delay_ms(track_id: &str, samples: &[JitterSample]) -> f64 {
    if track_id.starts_with("mic-") {
        return 0.0;
    }
    let mut values: Vec<_> = samples
        .iter()
        .filter(|s| s.track_id == track_id && s.jitter_buffer_emitted_count != 0)
        .map(|s| 1000.0 * s.jitter_buffer_delay / s.jitter_buffer_emitted_count as f64)
        .filter(|delay| delay.is_finite() && *delay >= 0.0)
        .collect();
    values.sort_unstable_by(f64::total_cmp);
    match values.len() {
        0 => 0.0,
        n if n % 2 == 1 => values[n / 2],
        n => values[n / 2 - 1].midpoint(values[n / 2]),
    }
}

/// Resolve a word locally. No enrollment or changes to the library's people.
pub fn attribute_word(
    owners: &[SlotOwner],
    track_id: &str,
    wav_start_ms: u64,
    start_sec: f64,
    end_sec: f64,
    delay_ms: f64,
) -> Option<SlotOwner> {
    let delay = if track_id.starts_with("mic-") {
        0.0
    } else {
        delay_ms
    };
    let time = wav_start_ms as f64 + start_sec.midpoint(end_sec) * 1000.0 - delay;
    let mut slot = owners
        .iter()
        .filter(|s| s.track_id == track_id && s.start_ms as f64 <= time && time < s.end_ms as f64)
        .max_by_key(|s| (s.source, s.start_ms))?
        .clone();
    if slot.source == AttributionSource::Dom {
        slot.uncertain = true;
        if !slot.speaker_name.ends_with(" (?)") {
            slot.speaker_name.push_str(" (?)");
        }
    }
    Some(slot)
}

pub struct MixTrack {
    pub path: PathBuf,
    /// Track start relative to the beginning of the output timeline.
    pub start_ms: u64,
    pub stream_delay_ms: f64,
}

/// Sum mono 16 kHz s16le tracks, clipping once after all contributions.
/// Return the number of output samples. Negative aligned positions are discarded.
pub fn mix_tracks_windowed(tracks: &[MixTrack], mut output: impl Write) -> Result<u64> {
    const WINDOW: usize = 20 * 16_000;
    ensure!(tracks.len() <= 256, "too many tracks");
    let mut inputs = Vec::new();
    let mut end = 0_i64;
    for track in tracks {
        ensure!(
            track.stream_delay_ms.is_finite() && track.stream_delay_ms >= 0.0,
            "invalid track delay"
        );
        ensure!(
            metadata(&track.path)?.is_some_and(|m| m.is_file()),
            "invalid PCM file"
        );
        let file = File::open(&track.path)?;
        let len = file.metadata()?.len();
        ensure!(len.is_multiple_of(2), "incomplete s16le sample");
        let start = i64::try_from(track.start_ms)?
            .checked_mul(16)
            .context("track start overflow")?
            - (track.stream_delay_ms * 16.0).round() as i64;
        let until = start
            .checked_add((len / 2) as i64)
            .context("track end overflow")?;
        if len > 0 && until > 0 {
            end = end.max(until);
            inputs.push((file, start, until));
        }
    }
    let mut sum = vec![0_i32; WINDOW];
    let mut scratch = vec![0_u8; 64 * 1024];
    let mut base = 0_i64;
    while base < end {
        let count = (end - base).min(WINDOW as i64) as usize;
        sum[..count].fill(0);
        for (file, start, until) in &mut inputs {
            let lo = base.max(*start);
            let hi = (base + count as i64).min(*until);
            if hi <= lo {
                continue;
            }
            file.seek(SeekFrom::Start((lo - *start) as u64 * 2))?;
            for chunk in
                sum[(lo - base) as usize..(hi - base) as usize].chunks_mut(scratch.len() / 2)
            {
                let buf = &mut scratch[..chunk.len() * 2];
                file.read_exact(buf)?;
                for (acc, pair) in chunk.iter_mut().zip(buf.as_chunks::<2>().0) {
                    *acc += i16::from_le_bytes(*pair) as i32;
                }
            }
        }
        for chunk in sum[..count].chunks(scratch.len() / 2) {
            for (value, pair) in chunk.iter().zip(scratch.as_chunks_mut::<2>().0) {
                *pair = ((*value).clamp(i16::MIN as i32, i16::MAX as i32) as i16).to_le_bytes();
            }
            output.write_all(&scratch[..chunk.len() * 2])?;
        }
        base += count as i64;
    }
    Ok(end as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_manifest_status_requires_a_valid_origin_and_existing_host() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("host.json");
        let id = "abcdefghijklmnopabcdefghijklmnop";
        let exe = std::env::current_exe()?;
        assert!(!valid_manifest(&path)?);
        fs::write(&path, "{")?;
        assert!(!valid_manifest(&path)?);
        fs::write(
            &path,
            native_host_manifest(id, &temp.path().join("missing"))?,
        )?;
        assert!(!valid_manifest(&path)?);
        let manifest = native_host_manifest(id, &exe)?;
        fs::write(&path, manifest.replace(id, "invalid"))?;
        assert!(!valid_manifest(&path)?);
        fs::write(&path, manifest)?;
        assert!(valid_manifest(&path)?);
        Ok(())
    }
}
