//! Versioned JSON-lines protocol for the isolated ASR process.
//!
//! Each message has a `type` tag. PCM is base64 of little-endian IEEE f32,
//! normalized to [-1, 1], mono at 16 kHz. Timestamps include `offset_ms`.
//! A client processes one request at a time; channels are caller-owned labels.

mod client;
pub use client::{AsrClient, CancellationHandle, ClientError};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;
/// Bounds allocations for either side of the process boundary (about 12 min PCM).
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Cpu,
    Cuda,
    Coreml,
    Directml,
    Auto,
}

/// Recognizer IDs. The wire protocol keeps string IDs for forward compatibility.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AsrModel {
    #[default]
    #[serde(rename = "gigaam-v3")]
    GigaAm,
    #[serde(rename = "gigaam-v4")]
    GigaAmV4,
    #[serde(rename = "parakeet-v3")]
    Parakeet,
    #[serde(rename = "auto")]
    Auto,
}

impl std::str::FromStr for AsrModel {
    type Err = &'static str;
    fn from_str(id: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(id))
            .map_err(|_| "unknown ASR model")
    }
}

/// ORT version pinned by the packaged CoreML and CUDA SDK archives.
pub const CALIBRATION_ORT_VERSION: &str = "1.28.2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsrTiming {
    pub load_us: u64,
    pub run_us: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AudioInput {
    WavPath(PathBuf),
    Pcm { samples_f32_16k_mono: String },
}

impl AudioInput {
    pub fn pcm(samples: &[f32]) -> Self {
        let bytes: Vec<_> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        Self::Pcm {
            samples_f32_16k_mono: STANDARD.encode(bytes),
        }
    }

    pub fn decode_pcm(encoded: &str) -> Result<Vec<f32>, String> {
        let bytes = STANDARD.decode(encoded).map_err(|e| e.to_string())?;
        let (values, remainder) = bytes.as_chunks::<4>();
        if !remainder.is_empty() {
            return Err("PCM byte count must be divisible by four".into());
        }
        let samples: Vec<_> = values.iter().map(|b| f32::from_le_bytes(*b)).collect();
        if samples.iter().any(|v| !v.is_finite() || v.abs() > 1.0) {
            return Err("PCM must contain finite samples in [-1, 1]".into());
        }
        Ok(samples)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Measure {
        model_id: String,
        provider: Provider,
        num_threads: u32,
    },
    LoadModel {
        model_id: String,
        #[serde(default)]
        provider: Provider,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hotwords: Vec<String>,
        /// Zero selects min(physical cores, 8) in the worker.
        #[serde(default)]
        num_threads: u32,
    },
    Transcribe {
        id: String,
        input: AudioInput,
        channel: String,
        offset_ms: u64,
    },
    Diarize {
        id: String,
        wav_path: PathBuf,
        channel: String,
        #[serde(default)]
        speakers: Option<u32>,
        #[serde(default)]
        embeddings: bool,
    },
    Embed {
        id: String,
        wav_path: PathBuf,
        ranges: Vec<TimeRange>,
    },
    Shutdown,
}

impl Request {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Transcribe { id, .. } | Self::Diarize { id, .. } | Self::Embed { id, .. } => {
                Some(id)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub w: String,
    pub t0_ms: u64,
    pub t1_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conf: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DonorStatus {
    Ok,
    Failed,
    Skipped,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub donor_words: Vec<Word>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cascade: Option<DonorStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerTurn {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diarization {
    pub turns: Vec<SpeakerTurn>,
    pub embeddings: std::collections::BTreeMap<String, Vec<f32>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Ready {
        protocol_version: u32,
    },
    ModelLoaded {
        model_id: String,
        provider: Provider,
    },
    Measured {
        timing: AsrTiming,
    },
    Segments {
        id: String,
        segments: Vec<Segment>,
    },
    Diarized {
        id: String,
        result: Diarization,
    },
    Embedded {
        id: String,
        embedding: Vec<f32>,
    },
    /// Samples processed, from 0 to 1; emitted while transcribing speech chunks.
    Progress {
        id: String,
        fraction: f32,
    },
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        message: String,
    },
}

/// Read exactly one bounded line. EOF between messages is distinct from bad JSON.
pub fn read_message<T: serde::de::DeserializeOwned>(
    reader: &mut impl BufRead,
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let count =
        std::io::Read::take(reader, (MAX_MESSAGE_BYTES + 1) as u64).read_until(b'\n', &mut line)?;
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "protocol message too large",
        ));
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete protocol line",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    if line.len() >= MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "protocol message too large",
        ));
    }
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

/// Keep the clean parts of a turn, rather than rejecting a whole long turn
/// because of one brief overlap. Prefer long evidence for stable centroids.
pub fn clean_ranges(turns: &[SpeakerTurn], id: &str) -> Vec<TimeRange> {
    let mut ranges = Vec::new();
    for turn in turns.iter().filter(|t| t.speaker == id) {
        let mut parts = vec![(turn.start_ms, turn.end_ms)];
        for other in turns.iter().filter(|t| t.speaker != id) {
            parts = parts
                .into_iter()
                .flat_map(|(start, end)| {
                    if other.start_ms >= end || other.end_ms <= start {
                        vec![(start, end)]
                    } else {
                        [
                            (start, other.start_ms.min(end)),
                            (other.end_ms.max(start), end),
                        ]
                        .into_iter()
                        .filter(|(a, b)| b > a)
                        .collect()
                    }
                })
                .collect();
        }
        ranges.extend(
            parts
                .into_iter()
                .map(|(start_ms, end_ms)| TimeRange { start_ms, end_ms }),
        );
    }
    ranges.sort_by_key(|r| std::cmp::Reverse(r.end_ms - r.start_ms));
    ranges
}

/// Shared by the worker's provisional whole-utterance choice and the final
/// diarized span merger. Returns the Latin word count only for accepted speech.
pub fn english_signal<'a>(words: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    let mut first = None;
    let mut distinct = false;
    let (mut count, mut latin, mut cyrillic) = (0, 0, 0);
    for word in words {
        let word = word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        let letters = word.chars().filter(char::is_ascii_alphabetic).count();
        count += usize::from(letters > 0);
        latin += letters;
        cyrillic += word
            .chars()
            .filter(|c| ('\u{0400}'..='\u{04ff}').contains(c))
            .count();
        match word.as_str() {
            "privet" | "spasibo" | "horosho" | "khorosho" | "zavtra" | "proverit" | "proverim"
            | "pozhaluysta" | "segodnya" | "davai" | "davay" | "davaite" | "davayte" | "nuzhno"
            | "sdelat" | "pochemu" | "seychas" | "potomu" | "budet" | "vstrecha" | "vopros"
            | "ponyatno" | "rabotaet" => return None,
            "the" | "is" | "are" | "we" | "for" | "with" | "that" | "this" | "to" | "of" | "in"
            | "and" | "not" | "have" | "from" | "on" | "it" | "be" | "can" | "will" | "would"
            | "could" | "should" | "has" | "was" | "were" | "a" | "an" | "do" | "does" | "i"
            | "you" | "they" | "he" | "she" | "your" | "our" | "my" | "at" | "by" | "if"
            | "but" | "as" | "or" | "what" | "how" | "there" | "so" | "it's" | "let's" => {
                if let Some(previous) = &first {
                    distinct |= previous != &word;
                } else {
                    first = Some(word);
                }
            }
            _ => {}
        }
    }
    (count >= 4 && distinct && latin >= 5 * cyrillic).then_some(count)
}

#[cfg(test)]
mod tests {
    #[test]
    fn model_ids() {
        assert_eq!(AsrModel::default(), AsrModel::GigaAm);
        for (id, model) in [
            ("gigaam-v3", AsrModel::GigaAm),
            ("gigaam-v4", AsrModel::GigaAmV4),
            ("auto", AsrModel::Auto),
            ("parakeet-v3", AsrModel::Parakeet),
        ] {
            assert_eq!(id.parse(), Ok(model));
            assert_eq!(serde_json::to_value(model).unwrap(), id);
        }
        assert!("gigaam".parse::<AsrModel>().is_err());
    }

    use super::*;
    #[test]
    fn protocol_roundtrips() {
        let requests = [
            Request::LoadModel {
                model_id: "gigaam-v3".into(),
                provider: Provider::Auto,
                hotwords: Vec::new(),
                num_threads: 0,
            },
            Request::Transcribe {
                id: "a".into(),
                input: AudioInput::WavPath("файл.wav".into()),
                channel: "mic".into(),
                offset_ms: 123,
            },
            Request::Transcribe {
                id: "b".into(),
                input: AudioInput::pcm(&[0.5, -0.25]),
                channel: "system".into(),
                offset_ms: 0,
            },
            Request::Diarize {
                id: "d".into(),
                wav_path: "two.wav".into(),
                channel: "system".into(),
                speakers: Some(2),
                embeddings: true,
            },
            Request::Embed {
                id: "e".into(),
                wav_path: "mic.wav".into(),
                ranges: vec![TimeRange {
                    start_ms: 0,
                    end_ms: 2000,
                }],
            },
            Request::Shutdown,
        ];
        for request in requests {
            let mut bytes = Vec::new();
            write_message(&mut bytes, &request).unwrap();
            assert_eq!(
                read_message::<Request>(&mut bytes.as_slice()).unwrap(),
                Some(request)
            );
        }
        let responses = [
            Response::Ready {
                protocol_version: 1,
            },
            Response::ModelLoaded {
                model_id: "gigaam-v3".into(),
                provider: Provider::Cpu,
            },
            Response::Progress {
                id: "a".into(),
                fraction: 0.5,
            },
            Response::Segments {
                id: "a".into(),
                segments: vec![Segment {
                    start_ms: 123,
                    end_ms: 456,
                    text: "Привет!".into(),
                    lang: None,
                    ..Default::default()
                }],
            },
            Response::Diarized {
                id: "d".into(),
                result: Diarization {
                    turns: vec![SpeakerTurn {
                        start_ms: 0,
                        end_ms: 1000,
                        speaker: "s1".into(),
                    }],
                    embeddings: std::collections::BTreeMap::from([("s1".into(), vec![1.0, 0.0])]),
                },
            },
            Response::Embedded {
                id: "e".into(),
                embedding: vec![1.0, 0.0],
            },
            Response::Error {
                id: None,
                message: "bad model".into(),
            },
            Response::Error {
                id: Some("a".into()),
                message: "bad audio".into(),
            },
        ];
        for response in responses {
            let mut bytes = Vec::new();
            write_message(&mut bytes, &response).unwrap();
            assert_eq!(
                read_message::<Response>(&mut bytes.as_slice()).unwrap(),
                Some(response)
            );
        }
        assert_eq!(
            serde_json::to_string(&Request::Shutdown).unwrap(),
            r#"{"type":"shutdown"}"#
        );
    }
    #[test]
    fn legacy_model_requests_default_to_no_hotwords() {
        let request: Request =
            serde_json::from_str(r#"{"type":"load_model","model_id":"gigaam-v3"}"#).unwrap();
        assert!(matches!(request, Request::LoadModel { hotwords, .. } if hotwords.is_empty()));
        let request = Request::LoadModel {
            model_id: "gigaam-v3".into(),
            provider: Provider::Cpu,
            hotwords: vec!["Deckhouse".into()],
            num_threads: 0,
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
    }

    #[test]
    fn legacy_segments_and_load_requests_remain_compatible() {
        let segment: Segment =
            serde_json::from_str(r#"{"start_ms":1,"end_ms":2,"text":"hi"}"#).unwrap();
        assert_eq!(segment.lang, None);
        assert_eq!(
            serde_json::to_string(&segment).unwrap(),
            r#"{"start_ms":1,"end_ms":2,"text":"hi"}"#
        );
        let mut localized = segment;
        localized.lang = Some("en".into());
        assert_eq!(
            serde_json::from_str::<Segment>(&serde_json::to_string(&localized).unwrap()).unwrap(),
            localized
        );
        let request: Request =
            serde_json::from_str(r#"{"type":"load_model","model_id":"auto"}"#).unwrap();
        assert!(matches!(request, Request::LoadModel { num_threads: 0, .. }));
    }

    #[test]
    fn pcm_validation_and_framing() {
        let AudioInput::Pcm {
            samples_f32_16k_mono,
        } = AudioInput::pcm(&[0.5, -1.0])
        else {
            unreachable!()
        };
        assert_eq!(
            AudioInput::decode_pcm(&samples_f32_16k_mono).unwrap(),
            [0.5, -1.0]
        );
        for data in [
            "?".into(),
            STANDARD.encode([0u8]),
            STANDARD.encode(f32::NAN.to_le_bytes()),
            STANDARD.encode(2f32.to_le_bytes()),
        ] {
            assert!(AudioInput::decode_pcm(&data).is_err());
        }
        assert!(read_message::<Request>(&mut b"{}".as_slice()).is_err());
        assert!(read_message::<Request>(&mut b"invalid\n".as_slice()).is_err());
        assert!(
            read_message::<Request>(&mut b"".as_slice())
                .unwrap()
                .is_none()
        );
    }
}
