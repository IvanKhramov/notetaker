use notetaker_pipeline::browser_ingest::{
    AttributionSource::*, AudioIndex, BrowserInboxSummary, JitterSample, MixTrack, SlotOwner,
    attribute_word, mix_tracks_windowed, pending_browser_recordings, serve_native_messaging,
    stream_delay_ms, validate_extension_id,
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};

fn packet(order: u64, kind: &str, ts: u64) -> Value {
    json!({"order":order, "kind":kind, "trackId":"r_1", "ts":ts as f64, "latestTs":(ts+3) as f64, "sampleRate":16000,
        "payload":{"source":"browser","value":order}})
}

fn audio(order: u64, ts: u64) -> Value {
    let mut p = packet(order, "audio", ts);
    p["pcmBase64"] = json!("AQAC".repeat(32)); // 96 bytes, 3 ms
    p
}

fn batch(packets: Vec<Value>) -> Value {
    json!({"v":2,"type":"batch","recordingId":"call-1","host":"meet.example.org",
        "startedAtMs":1000,"packets":packets})
}

fn dir(library: &Path) -> PathBuf {
    library.join(".notetaker/browser-inbox/call-1")
}

fn send(library: &Path, messages: &[Value]) -> anyhow::Result<Vec<Value>> {
    let mut input = Vec::new();
    for message in messages {
        let bytes = serde_json::to_vec(message)?;
        input.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        input.extend(bytes);
    }
    let mut out = Vec::new();
    serve_native_messaging(library, input.as_slice(), &mut out)?;
    let mut output = Cursor::new(out);
    let mut replies = Vec::new();
    while output.position() < output.get_ref().len() as u64 {
        let mut header = [0; 4];
        output.read_exact(&mut header)?;
        let mut body = vec![0; u32::from_le_bytes(header) as usize];
        output.read_exact(&mut body)?;
        replies.push(serde_json::from_slice(&body)?);
    }
    Ok(replies)
}

fn rows(path: PathBuf) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[test]
fn framed_ping_batch_replay_and_partial_overlap() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(
        pending_browser_recordings(root).unwrap(),
        BrowserInboxSummary::default()
    );
    assert!(!root.join(".notetaker").exists());
    let first = batch(vec![
        audio(1, 1000),
        packet(2, "event", 1001),
        packet(3, "quality", 1002),
    ]);
    let replies = send(
        root,
        &[json!({"v":2, "type":"ping"}), first.clone(), first.clone()],
    )
    .unwrap();
    assert_eq!(replies.len(), 3);
    assert_eq!(
        replies[0],
        json!({"v":2,"type":"pong","version":env!("CARGO_PKG_VERSION"),"status":"ok"})
    );
    assert_eq!(
        replies[1],
        json!({"v":2,"type":"ack","recordingId":"call-1","ackedOrder":3,"acceptedBytes":96})
    );
    assert_eq!(replies[1], replies[2]);
    let d = dir(root);
    assert_eq!(fs::read(d.join("r_1.pcm")).unwrap(), [1, 0, 2].repeat(32));
    let next = batch(vec![packet(3, "quality", 1002), audio(4, 1003)]);
    let replies = send(root, &[next, first]).unwrap();
    assert_eq!(replies[0], replies[1]);
    assert_eq!(replies[0]["acceptedBytes"], 192);
    assert_eq!(replies[0]["ackedOrder"], 4);
    let idx = rows(d.join("r_1.idx.ndjson"));
    assert_eq!(idx.len(), 2);
    assert_eq!(
        idx[1],
        json!({"order":4,"ts":1003.0,"latest_ts":1006.0,"sample_offset":48,"samples":48,
            "payload":{"source":"browser","value":4}})
    );
    assert_eq!(
        rows(d.join("events.ndjson")),
        vec![packet(2, "event", 1001)]
    );
    assert_eq!(
        rows(d.join("quality.ndjson")),
        vec![packet(3, "quality", 1002)]
    );
    let total = [
        "r_1.pcm",
        "r_1.idx.ndjson",
        "events.ndjson",
        "quality.ndjson",
    ]
    .iter()
    .map(|name| fs::metadata(d.join(name)).unwrap().len())
    .sum();
    assert_eq!(
        pending_browser_recordings(root).unwrap(),
        BrowserInboxSummary {
            active_recordings: 1,
            pending_packets: 4,
            total_bytes: total
        }
    );
}

#[test]
fn unfinished_appends_are_truncated_before_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    send(
        root,
        &[batch(vec![audio(1, 1000), packet(2, "event", 1000)])],
    )
    .unwrap();
    let d = dir(root);
    for name in [
        "r_1.pcm",
        "r_1.idx.ndjson",
        "events.ndjson",
        "quality.ndjson",
    ] {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(d.join(name))
            .unwrap()
            .write_all(b"torn tail")
            .unwrap();
    }
    let retry = batch(vec![audio(3, 1003), packet(4, "quality", 1004)]);
    assert_eq!(send(root, &[retry]).unwrap()[0]["ackedOrder"], 4);
    assert_eq!(fs::read(d.join("r_1.pcm")).unwrap(), [1, 0, 2].repeat(64));
    assert_eq!(rows(d.join("r_1.idx.ndjson")).len(), 2);
    assert_eq!(rows(d.join("events.ndjson")).len(), 1);
    assert_eq!(rows(d.join("quality.ndjson")).len(), 1);
    fs::write(d.join("r_1.pcm"), [0]).unwrap();
    assert!(send(root, &[batch(vec![audio(5, 1006)])]).is_err());
}

#[test]
fn late_stop_clips_exactly_and_replays_interrupted_stop_renames() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut late_track = audio(4, 1004);
    late_track["trackId"] = json!("r2");
    send(
        root,
        &[batch(vec![
            audio(1, 1000),
            audio(2, 1003),
            audio(3, 1006),
            late_track,
            packet(5, "event", 1004),
            packet(6, "quality", 1007),
        ])],
    )
    .unwrap();
    let stop = batch(vec![packet(7, "stop", 1005)]);
    let ack = send(root, std::slice::from_ref(&stop)).unwrap();
    assert_eq!(ack[0]["acceptedBytes"], 384);
    let d = dir(root);
    assert_eq!(fs::metadata(d.join("r_1.pcm")).unwrap().len(), 5 * 32);
    assert_eq!(fs::metadata(d.join("r2.pcm")).unwrap().len(), 32);
    let idx = rows(d.join("r_1.idx.ndjson"));
    assert_eq!(idx.len(), 2);
    assert_eq!(idx[1]["samples"], 32);
    assert_eq!(idx[1]["latest_ts"], 1005.0);
    assert_eq!(rows(d.join("events.ndjson"))[0]["latestTs"], 1005.0);
    assert!(rows(d.join("quality.ndjson")).is_empty());
    let checkpoint = d.join(".browser.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
    assert_eq!(state["stopped_at_ms"], 1005.0);
    assert_eq!(state["track_sizes"]["r_1.pcm"], 160);
    state["clips"] = json!(["r_1.pcm", "r2.pcm"]);
    fs::rename(d.join("r_1.pcm"), d.join(".clip-r_1.pcm")).unwrap();
    fs::write(d.join("r_1.pcm"), [0; 288]).unwrap();
    fs::write(checkpoint, serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(send(root, &[stop]).unwrap(), ack);
    assert_eq!(
        fs::read(d.join("r_1.pcm")).unwrap(),
        [1, 0, 2].repeat(64)[..160]
    );
    assert_eq!(
        pending_browser_recordings(root).unwrap().active_recordings,
        0
    );
    assert!(send(root, &[batch(vec![audio(8, 1008)])]).is_err());
}

#[test]
fn rejects_invalid_ids_before_creating_any_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    for id in [
        "",
        ".",
        "..",
        "a..b",
        "../file",
        "a/b",
        "x\\y",
        "x\0y",
        "x:y",
        "é",
        &"a".repeat(97),
    ] {
        let mut msg = batch(vec![audio(1, 1000)]);
        msg["recordingId"] = json!(id);
        assert!(send(tmp.path(), &[msg]).is_err());
        let mut msg = batch(vec![audio(1, 1000), packet(2, "event", 1000)]);
        let index = if id.is_empty() { 0 } else { 1 };
        msg["packets"][index]["trackId"] = json!(id);
        assert!(send(tmp.path(), &[msg]).is_err());
    }
    assert!(!tmp.path().join(".notetaker").exists());
    assert!(validate_extension_id("abcdefghijklmnopabcdefghijklmnop").is_ok());
    for id in [
        "a".repeat(31),
        "p".repeat(33),
        "q".repeat(32),
        "A".repeat(32),
        ".".repeat(32),
    ] {
        assert!(validate_extension_id(&id).is_err());
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlink_components_and_evidence() {
    use std::os::unix::fs::symlink;
    for component in [
        ".notetaker",
        ".notetaker/browser-inbox",
        ".notetaker/browser-inbox/call-1",
        ".notetaker/browser-inbox/call-1/r_1.pcm",
        ".notetaker/browser-inbox/call-1/.browser.json",
        ".notetaker/browser-inbox/call-1/.lock",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("outside");
        fs::create_dir(&target).unwrap();
        let link = tmp.path().join(component);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, link).unwrap();
        assert!(send(tmp.path(), &[batch(vec![audio(1, 1000)])]).is_err());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }
}

#[test]
fn rejects_bad_frames_and_pcm_without_acknowledging_partial_batches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for bytes in [
        vec![1, 2],
        vec![4, 0, 0, 0, 1],
        vec![0; 4],
        (4_194_305_u32).to_le_bytes().to_vec(),
    ] {
        let mut output = Vec::new();
        assert!(serve_native_messaging(root, bytes.as_slice(), &mut output).is_err());
        assert!(output.is_empty());
    }
    for (field, value) in [
        ("pcmBase64", json!("AA==")),
        ("pcmBase64", json!("A!==")),
        ("pcmBase64", json!("AB/=")),
        ("pcmBase64", json!("")),
        ("sampleRate", json!(48000)),
    ] {
        let mut msg = batch(vec![audio(1, 1000), audio(2, 1003)]);
        msg["packets"][1][field] = value;
        assert!(send(root, &[msg]).is_err());
        assert!(!dir(root).join(".browser.json").exists());
        assert!(!dir(root).join("r_1.pcm").exists());
    }
    assert!(send(root, &[json!({"v":1,"type":"ping"})]).is_err());
    let mut valid = audio(1, 1000);
    valid.as_object_mut().unwrap().remove("payload");
    valid["pcmBase64"] = json!("//8=");
    send(root, &[batch(vec![valid])]).unwrap();
    assert_eq!(fs::read(dir(root).join("r_1.pcm")).unwrap(), [255, 255]);
}

#[test]
fn pcm_budget_allows_controls_and_finalization_at_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    send(root, &[batch(vec![audio(1, 1000)])]).unwrap();
    let d = dir(root);
    let path = d.join(".browser.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let size = 128 * 1024 * 1024;
    state["accepted_bytes"] = json!(size);
    OpenOptions::new()
        .write(true)
        .open(d.join("r_1.pcm"))
        .unwrap()
        .set_len(size)
        .unwrap();
    state["track_sizes"]["r_1.pcm"] = json!(size);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(send(root, &[batch(vec![audio(2, 1003)])]).is_err());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
        state
    );
    let controls = batch(vec![packet(2, "event", 1001), packet(3, "quality", 1002)]);
    let stop = batch(vec![packet(4, "stop", 1003)]);
    let replies = send(root, &[controls, stop.clone(), stop]).unwrap();
    assert_eq!(replies[0]["ackedOrder"], 3);
    assert_eq!(replies[1]["ackedOrder"], 4);
    assert_eq!(replies[1]["acceptedBytes"], size);
    assert_eq!(replies[1], replies[2]);
    assert_eq!(rows(d.join("events.ndjson")).len(), 1);
    assert_eq!(rows(d.join("quality.ndjson")).len(), 1);
}

#[test]
fn priorities_and_jitter_are_track_local_and_dom_is_uncertain() {
    let sample = |track: &str, delay: f64, count: u64| JitterSample {
        track_id: track.into(),
        jitter_buffer_delay: delay,
        jitter_buffer_emitted_count: count,
    };
    let mut stats = vec![
        sample("r", 0.3, 2),
        sample("r", 1.0, 10),
        sample("r", 8.0, 2),
        sample("r", 10.0, 0),
        sample("other", 0.8, 2),
        sample("mic-1", 0.5, 1),
    ];
    let delay = stream_delay_ms("r", &stats);
    assert_eq!(delay, 150.0);
    assert_eq!(stream_delay_ms("mic-1", &stats), 0.0);
    assert_eq!(stream_delay_ms("missing", &stats), 0.0);
    stats.push(sample("r", 0.05, 1));
    assert_eq!(stream_delay_ms("r", &stats), 125.0);
    let mut slots = Vec::new();
    for source in [Unknown, Dom, SingleRemote, Jingle, Bridge, Mic] {
        slots.insert(
            0,
            SlotOwner {
                track_id: "r".into(),
                start_ms: 1100,
                end_ms: 1101,
                speaker_name: "Ann".into(),
                source,
                uncertain: false,
            },
        );
        let speaker = attribute_word(&slots, "r", 1000, 0.1, 0.4, delay).unwrap();
        assert_eq!(speaker.source, source);
        assert_eq!(speaker.uncertain, source == Dom);
        assert_eq!(
            speaker.speaker_name,
            if source == Dom { "Ann (?)" } else { "Ann" }
        );
        assert_eq!(slots[0].speaker_name, "Ann");
    }
    assert!(attribute_word(&slots, "r", 1000, 0.1, 0.4, 0.0).is_none());
    assert!(attribute_word(&slots, "other", 1000, 0.1, 0.4, delay).is_none());
    assert!(attribute_word(&slots, "r", 1101, 0.0, 0.0, 0.0).is_none());
}

#[test]
fn mixer_aligns_across_twenty_second_windows_and_saturates_only_the_sum() {
    let tmp = tempfile::tempdir().unwrap();
    let track = |name: &str, start_ms: u64, delay: f64, samples: &[i16]| {
        let path = tmp.path().join(name);
        fs::write(
            &path,
            samples
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        MixTrack {
            path,
            start_ms,
            stream_delay_ms: delay,
        }
    };
    let window = 320_000;
    let mut first = vec![0; window * 2 + 2];
    first[..3].copy_from_slice(&[2, -2, 0]);
    first[window - 1..window + 2].copy_from_slice(&[30000, -30000, 30000]);
    first[window * 2 + 1] = 117;
    let mut early = vec![123; 16];
    early.extend([3, -3, 8]);
    let mut second = vec![0; 15];
    second.extend([10000, -10000, 10000]);
    let mut third = vec![0; 17];
    third.push(-15000);
    let tracks = [
        track("first", 0, 0.0, &first),
        track("early", 0, 1.0, &early),
        track("second", 20003, 4.0, &second),
        track("third", 19999, 0.0, &third),
    ];
    let mut out = Vec::new();
    assert_eq!(
        mix_tracks_windowed(&tracks, &mut out).unwrap(),
        first.len() as u64
    );
    let samples: Vec<_> = out
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect();
    assert_eq!(&samples[..3], &[5, -5, 8]);
    assert_eq!(
        &samples[window - 1..window + 2],
        &[i16::MAX, i16::MIN, 25000]
    );
    assert_eq!(samples[window * 2 + 1], 117);
    assert_eq!(samples.len(), first.len());
    struct BoundedSink(usize);
    impl Write for BoundedSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            assert!(buf.len() <= 64 * 1024);
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = BoundedSink(0);
    mix_tracks_windowed(&tracks, &mut sink).unwrap();
    assert_eq!(sink.0, first.len() * 2);
}

#[test]
fn recover_first_batch_and_sort_before_advancing_ack() {
    let tmp = tempfile::tempdir().unwrap();
    let d = dir(tmp.path());
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("r_1.pcm"), [42; 100]).unwrap();
    fs::write(d.join(".browser-partial-torn"), [42; 30]).unwrap();
    fs::write(d.join(".clip-r_1.pcm"), [42; 50]).unwrap();
    let msg = batch(vec![audio(2, 1003), audio(1, 1000), audio(2, 1003)]);
    let replies = send(tmp.path(), &[msg]).unwrap();
    assert_eq!(replies[0]["ackedOrder"], 2);
    assert_eq!(replies[0]["acceptedBytes"], 192);
    assert_eq!(fs::read(d.join("r_1.pcm")).unwrap(), [1, 0, 2].repeat(64));
    assert_eq!(rows(d.join("r_1.idx.ndjson"))[0]["order"], 1);
    assert!(!d.join(".clip-r_1.pcm").exists());
    assert!(!d.join(".browser-partial-torn").exists());
}

#[test]
fn only_acknowledges_a_contiguous_prefix_including_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let third = batch(vec![audio(3, 1006)]);
    assert_eq!(
        send(root, std::slice::from_ref(&third)).unwrap()[0]["ackedOrder"],
        0
    );
    assert!(!dir(root).join(".browser.json").exists());
    let gap = batch(vec![audio(3, 1006), audio(1, 1000), audio(1, 1000)]);
    let replies = send(root, &[gap, third]).unwrap();
    assert_eq!(replies[0]["ackedOrder"], 1);
    assert_eq!(replies[0]["acceptedBytes"], 96);
    assert_eq!(replies[1], replies[0]);
    let fill = batch(vec![audio(3, 1006), audio(2, 1003)]);
    let reply = send(root, &[fill]).unwrap();
    assert_eq!(reply[0]["ackedOrder"], 3);
    assert_eq!(reply[0]["acceptedBytes"], 288);
    assert_eq!(rows(dir(root).join("r_1.idx.ndjson")).len(), 3);
}

#[test]
fn rejects_invalid_clocks_orders_and_attribution_before_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for field in ["ts", "latestTs", "startedAtMs"] {
        for value in [json!(-0.125), json!(null), json!("NaN"), json!("Infinity")] {
            let mut msg = batch(vec![audio(1, 1000)]);
            if field == "startedAtMs" {
                msg[field] = value;
            } else {
                msg["packets"][0][field] = value;
            }
            assert!(send(root, &[msg]).is_err());
        }
    }
    assert!(send(root, &[batch(vec![audio(0, 1000)])]).is_err());
    for payload in [
        json!({"streamDelayMs":-0.5}),
        json!({"spans":[{"offsetSamples":1,"source":"dom"}]}),
        json!({"spans":[{"offsetSamples":0,"source":"bad"}]}),
        json!({"spans":[{"offsetSamples":0,"source":"unknown"},{"offsetSamples":48,"source":"mic"}]}),
        json!({"spans":[{"offsetSamples":0,"source":"unknown"},{"offsetSamples":0,"source":"mic"}]}),
    ] {
        let mut p = audio(1, 1000);
        p["payload"] = payload;
        assert!(send(root, &[batch(vec![p])]).is_err());
    }
    assert!(!dir(root).join(".browser.json").exists());
}

#[test]
fn stop_retains_only_complete_samples_and_their_speaker_spans() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut p = audio(1, 1000);
    p["ts"] = json!(1000.125);
    p["latestTs"] = json!(1003.125);
    p["payload"] = json!({"streamDelayMs": 5.75, "spans":[
        {"offsetSamples":0, "source":"unknown", "speaker":null},
        {"offsetSamples":1, "source":"single-remote", "speaker":"Ann"},
        {"offsetSamples":2, "source":"bridge", "speaker":"Bob"}
    ]});
    let mut stop = packet(2, "stop", 1000);
    stop["ts"] = json!(1000.28125);
    stop["latestTs"] = stop["ts"].clone();
    send(root, &[batch(vec![p]), batch(vec![stop])]).unwrap();
    let d = dir(root);
    assert_eq!(fs::read(d.join("r_1.pcm")).unwrap(), [1, 0, 2, 1]);
    let index: AudioIndex =
        serde_json::from_slice(&fs::read(d.join("r_1.idx.ndjson")).unwrap()).unwrap();
    assert_eq!(index.samples, 2);
    assert_eq!(index.latest_ts, 1000.25);
    let payload = index.payload.unwrap();
    assert_eq!(payload.stream_delay_ms, Some(5.75));
    assert_eq!(payload.spans.len(), 2);
    assert_eq!(payload.spans[0].speaker, None);
    assert_eq!(payload.spans[1].source, SingleRemote);
    assert_eq!(payload.spans[1].speaker.as_deref(), Some("Ann"));
}
