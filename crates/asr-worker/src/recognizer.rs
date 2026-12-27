use crate::models::{self, ModelManifest};
use anyhow::{Context, Result, ensure};
use notetaker_asr_proto::{AudioInput, DonorStatus, Provider, Segment, Word, english_signal};
use sherpa_onnx::{
    LinearResampler, OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult,
    OfflineTransducerModelConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector,
};
use std::{io::Write, path::Path};

pub(crate) const SAMPLE_RATE: u64 = 16_000;

pub struct Recognizer {
    asr: OfflineRecognizer,
    english: Option<OfflineRecognizer>,
    cascade: bool,
    language: Option<&'static str>,
    vad: VoiceActivityDetector,
}

pub fn provider_name(provider: Provider) -> Result<&'static str> {
    match provider {
        // Auto resolves to CPU in this worker.
        Provider::Cpu | Provider::Auto => Ok("cpu"),
        Provider::Directml => anyhow::bail!("GPU (DirectML): недоступно в этой сборке"),
        Provider::Coreml => {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                crate::coreml::check()?;
                Ok("coreml")
            }
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            anyhow::bail!("GPU (CoreML): доступно только на macOS с Apple Silicon")
        }
        Provider::Cuda => {
            ensure!(
                cfg!(feature = "cuda"),
                "CUDA requires the cuda Cargo feature and a CUDA-enabled sherpa native library"
            );
            Ok("cuda")
        }
    }
}

pub fn check_provider(provider: Provider) -> Result<&'static str> {
    let name = provider_name(provider)?;
    #[cfg(feature = "cuda")]
    if provider == Provider::Cuda {
        crate::cuda::check()?;
    }
    Ok(name)
}

fn native_path(path: &Path) -> Result<String> {
    let path = path.to_str().context("sherpa requires UTF-8 model paths")?;
    ensure!(!path.contains('\0'), "NUL in model path");
    Ok(path.into())
}

impl Recognizer {
    pub fn load(id: &str, provider: Provider, hotwords: &[String], threads: i32) -> Result<Self> {
        let provider = check_provider(provider)?;
        let root = models::models_dir()?
            .canonicalize()
            .context("model directory missing; run notetaker-asr download <model_id>")?;
        let vad_directory = models::installed(&root, &models::SILERO)?;
        use notetaker_asr_proto::AsrModel;
        let model = id.parse::<AsrModel>().map_err(anyhow::Error::msg)?;
        let auto = model == AsrModel::Auto;
        let primary = if auto { models::GIGAAM.id } else { id };
        let asr = load_asr(&root, primary, provider, hotwords, threads)?;
        let english = if auto {
            // The primary and VAD are mandatory. A missing or unloadable donor
            // must not prevent recovery of a recording.
            load_asr(&root, models::PARAKEET.id, provider, hotwords, threads).ok()
        } else {
            None
        };
        let vad_config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(native_path(&vad_directory.join("silero_vad.onnx"))?),
                threshold: 0.5,
                min_silence_duration: 0.4,
                min_speech_duration: 0.15,
                window_size: 512,
                max_speech_duration: 29.0,
            },
            sample_rate: SAMPLE_RATE as i32,
            num_threads: threads,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        let vad =
            VoiceActivityDetector::create(&vad_config, 30.0).context("cannot create Silero VAD")?;
        Ok(Self {
            asr,
            english,
            cascade: auto,
            vad,
            language: matches!(
                model,
                AsrModel::GigaAm | AsrModel::GigaAmV4 | AsrModel::Auto
            )
            .then_some("ru"),
        })
    }

    pub(crate) fn decode_calibration(&self, samples: &[f32]) -> Result<()> {
        for recognizer in std::iter::once(&self.asr).chain(self.english.as_ref()) {
            for chunk in samples.chunks(MAX_SPEECH) {
                decode(recognizer, chunk)?;
            }
        }
        Ok(())
    }

    pub fn transcribe(
        &self,
        input: AudioInput,
        offset_ms: u64,
        mut progress: impl FnMut(f32) -> Result<()>,
    ) -> Result<Vec<Segment>> {
        self.vad.reset();
        let mut output = Output::default();
        let mut pending = Vec::new();
        let mut processed = 0usize;
        let mut window_start = 0usize;
        progress(0.0)?;
        let mut feed = |samples: &[f32], total: usize| -> Result<()> {
            ensure!(
                offset_ms.checked_add(total as u64 / 16).is_some(),
                "timestamp overflow"
            );
            pending.extend_from_slice(samples);
            let count = pending.len() / 512 * 512;
            for chunk in pending[..count].as_chunks::<512>().0 {
                self.vad.accept_waveform(chunk);
                processed += chunk.len();
                let window_end = processed - window_start == MAX_WINDOW;
                if window_end {
                    self.vad.flush();
                }
                self.drain(&mut output, offset_ms, window_start, processed)?;
                if window_end {
                    self.vad.reset();
                    window_start = processed;
                }
                if processed.is_multiple_of(16384) {
                    progress((processed as f32 / total.max(1) as f32).min(1.0))?;
                }
            }
            pending.drain(..count);
            Ok(())
        };
        match input {
            AudioInput::WavPath(path) => stream_wav(&path, &mut feed)?,
            AudioInput::Pcm {
                samples_f32_16k_mono: encoded,
            } => {
                stream_pcm(&encoded, &mut feed)?;
            }
        }
        if !pending.is_empty() {
            self.vad.accept_waveform(&pending);
            processed += pending.len();
        }
        self.vad.flush();
        self.drain(&mut output, offset_ms, window_start, processed)?;
        progress(1.0)?;
        Ok(output.segments)
    }

    fn drain(
        &self,
        output: &mut Output,
        offset_ms: u64,
        window_start: usize,
        processed: usize,
    ) -> Result<()> {
        while let Some(speech) = self.vad.front() {
            let start = usize::try_from(speech.start()).context("invalid VAD start")?;
            let length = speech
                .samples()
                .len()
                .min((processed - window_start).saturating_sub(start));
            for (i, samples) in speech.samples()[..length].chunks(MAX_SPEECH).enumerate() {
                let first = window_start + start + i * MAX_SPEECH;
                let start_ms = offset_ms
                    .checked_add(first as u64 / 16)
                    .context("timestamp overflow")?;
                let end_ms = offset_ms
                    .checked_add((first + samples.len()) as u64 / 16)
                    .context("timestamp overflow")?;
                if end_ms == start_ms {
                    continue;
                }
                let base = decode(&self.asr, samples)?;
                let donor = self
                    .english
                    .as_ref()
                    .and_then(|asr| decode(asr, samples).ok());
                let segment =
                    hypothesis(base, donor, self.cascade, self.language, start_ms, end_ms);
                if !segment.text.is_empty() {
                    output.push(segment)?;
                }
            }
            self.vad.pop();
        }
        Ok(())
    }
}

const MAX_SPEECH: usize = 29 * SAMPLE_RATE as usize;
const MAX_WINDOW: usize = 600 * SAMPLE_RATE as usize;
const _: () = assert!(MAX_WINDOW.is_multiple_of(512));

#[derive(Default)]
struct Output {
    segments: Vec<Segment>,
    bytes: usize,
}

impl Output {
    fn push(&mut self, segment: Segment) -> Result<()> {
        // Bound the whole response as well as the native input. Include JSON
        // string escaping, numeric fields and per-object overhead.
        self.bytes += 192 + 6 * segment.text.len();
        for word in segment.words.iter().chain(&segment.donor_words) {
            self.bytes += 100 + 6 * word.w.len();
        }
        ensure!(
            self.bytes < notetaker_asr_proto::MAX_MESSAGE_BYTES - 1024,
            "ASR result exceeds protocol limit"
        );
        self.segments.push(segment);
        Ok(())
    }
}

fn decode(asr: &OfflineRecognizer, samples: &[f32]) -> Result<OfflineRecognizerResult> {
    ensure!(samples.len() <= MAX_SPEECH, "speech chunk too long");
    let stream = asr.create_stream();
    stream.accept_waveform(SAMPLE_RATE as i32, samples);
    asr.decode(&stream);
    stream.get_result().context("recognizer returned no result")
}

fn hypothesis(
    base: OfflineRecognizerResult,
    donor: Option<OfflineRecognizerResult>,
    cascade: bool,
    language: Option<&str>,
    start_ms: u64,
    end_ms: u64,
) -> Segment {
    let words = timed_words(&base, start_ms, end_ms);
    let donor_words = donor
        .as_ref()
        .map(|r| timed_words(r, start_ms, end_ms))
        .unwrap_or_default();
    // A complete English utterance is useful immediately to live and v1
    // clients. The final pass revisits both raw hypotheses after diarization.
    let english = donor
        .as_ref()
        .filter(|r| english_signal(r.text.split_whitespace()).is_some());
    Segment {
        start_ms,
        end_ms,
        text: english.unwrap_or(&base).text.trim().into(),
        lang: if english.is_some() {
            Some("en".into())
        } else {
            language.map(str::to_owned)
        },
        words,
        donor_words,
        cascade: cascade.then_some(if donor.is_some() {
            DonorStatus::Ok
        } else {
            DonorStatus::Failed
        }),
    }
}

/// Align the display text with token pieces. Sherpa may expose SentencePiece
/// boundaries as either spaces or ▁. Never invent a uniform word grid.
fn timed_words(result: &OfflineRecognizerResult, start: u64, end: u64) -> Vec<Word> {
    let Some(times) = result.timestamps.as_deref() else {
        return vec![];
    };
    if times.len() != result.tokens.len()
        || times.iter().any(|t| !t.is_finite() || *t < 0.)
        || times.windows(2).any(|t| t[1] < t[0])
    {
        return vec![];
    }
    let mut pieces = result.tokens.iter().enumerate().flat_map(|(i, token)| {
        token
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '▁')
            .map(move |c| (i, c))
    });
    let mut words = Vec::<Word>::new();
    let timestamp = |seconds: f32| {
        start
            .saturating_add((seconds * 1000.).round() as u64)
            .min(end)
    };
    for text in result.text.split_whitespace() {
        let mut first = None;
        let mut last = 0;
        for c in text.chars() {
            let Some((index, piece)) = pieces.next() else {
                return vec![];
            };
            if !piece.eq_ignore_ascii_case(&c) && piece.to_lowercase().ne(c.to_lowercase()) {
                return vec![];
            }
            first.get_or_insert(index);
            last = index;
        }
        let t0_ms = timestamp(times[first.unwrap()]);
        let duration = result
            .durations
            .as_ref()
            .and_then(|d| d.get(last))
            .copied()
            .filter(|d| d.is_finite() && *d > 0.)
            .unwrap_or(0.12);
        let t1_ms = timestamp(times[last] + duration);
        if t0_ms >= end {
            return vec![];
        }
        if let Some(prev) = words.last_mut() {
            prev.t1_ms = prev.t1_ms.min(t0_ms.max(prev.t0_ms + 1));
        }
        words.push(Word {
            w: text.into(),
            t0_ms,
            t1_ms: t1_ms.max(t0_ms + 1),
            conf: None,
        });
    }
    if pieces.next().is_some() {
        return vec![];
    }
    words
}

fn load_asr(
    root: &Path,
    id: &str,
    provider: &str,
    hotwords: &[String],
    threads: i32,
) -> Result<OfflineRecognizer> {
    ensure!(
        id == models::GIGAAM.id || id == models::GIGAAM_V4.id || id == models::PARAKEET.id,
        "not an ASR model: {id}"
    );
    let model = models::manifest(id)?;
    let directory = models::installed(root, model)?;
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.transducer = transducer_config(&directory, model)?;
    config.model_config.tokens = Some(native_path(&directory.join("tokens.txt"))?);
    config.model_config.num_threads = threads;
    config.model_config.provider = Some(provider.into());
    config.model_config.model_type = Some("nemo_transducer".into());
    config.decoding_method = Some("greedy_search".into());
    let _hotword_files = configure_hotwords(&mut config, &directory, hotwords)?;
    OfflineRecognizer::create(&config)
        .context("cannot create recognizer; see stderr for sherpa diagnostics")
}

fn transducer_config(
    directory: &Path,
    model: &ModelManifest,
) -> Result<OfflineTransducerModelConfig> {
    Ok(OfflineTransducerModelConfig {
        encoder: Some(native_path(&directory.join(model.files[0].0))?),
        decoder: Some(native_path(&directory.join(model.files[1].0))?),
        joiner: Some(native_path(&directory.join(model.files[2].0))?),
    })
}

fn stream_pcm(encoded: &str, mut emit: impl FnMut(&[f32], usize) -> Result<()>) -> Result<()> {
    // Sixteen base64 bytes encode three f32 samples. Decode aligned blocks
    // without a second full PCM copy, preserving padding checks across blocks.
    let data = encoded.trim_end_matches('=');
    ensure!(
        !data.contains('=') && encoded.len() - data.len() <= 2,
        "invalid PCM padding"
    );
    let total = data.len() * 3 / 16;
    for block in encoded.as_bytes().chunks(65536) {
        let samples =
            AudioInput::decode_pcm(std::str::from_utf8(block)?).map_err(anyhow::Error::msg)?;
        emit(&samples, total)?;
    }
    Ok(())
}

/// Bounded WAV decoding; VAD owns at most one speech chunk, never a full track.
fn stream_wav(path: &Path, mut emit: impl FnMut(&[f32], usize) -> Result<()>) -> Result<()> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("read WAV {}", path.display()))?;
    let spec = reader.spec();
    ensure!(
        spec.channels == 1 && (8000..=192000).contains(&spec.sample_rate),
        "expected mono WAV at 8-192 kHz"
    );
    ensure!(
        (1..=32).contains(&spec.bits_per_sample),
        "unsupported WAV bit depth"
    );
    let total = reader.duration() as usize * SAMPLE_RATE as usize / spec.sample_rate as usize;
    let resampler = if spec.sample_rate != SAMPLE_RATE as u32 {
        Some(
            LinearResampler::create(spec.sample_rate as i32, SAMPLE_RATE as i32)
                .context("cannot create WAV resampler")?,
        )
    } else {
        None
    };
    let scale = 2f32.powi(i32::from(spec.bits_per_sample) - 1);
    let mut samples: Box<dyn Iterator<Item = Result<f32, hound::Error>> + '_> =
        match spec.sample_format {
            hound::SampleFormat::Float => Box::new(reader.samples::<f32>()),
            hound::SampleFormat::Int => {
                Box::new(reader.samples::<i32>().map(|s| s.map(|v| v as f32 / scale)))
            }
        };
    loop {
        let block: Vec<_> = samples.by_ref().take(8192).collect::<Result<_, _>>()?;
        if block.is_empty() {
            break;
        }
        ensure!(
            block.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
            "WAV samples must be finite and normalized"
        );
        if let Some(resampler) = &resampler {
            emit(&resampler.resample(&block, false), total)?;
        } else {
            emit(&block, total)?;
        }
    }
    if let Some(resampler) = &resampler {
        emit(&resampler.resample(&[], true), total)?;
    }
    Ok(())
}

#[cfg(test)]
fn read_wav(path: &Path) -> Result<Vec<f32>> {
    let mut samples = Vec::new();
    stream_wav(path, |block, _| {
        samples.extend_from_slice(block);
        Ok(())
    })?;
    Ok(samples)
}

fn configure_hotwords(
    config: &mut OfflineRecognizerConfig,
    directory: &Path,
    hotwords: &[String],
) -> Result<Option<tempfile::TempDir>> {
    if hotwords.is_empty() {
        return Ok(None);
    }
    ensure!(
        hotwords.iter().all(|s| !s.trim().is_empty()
            && s.chars()
                .all(|c| c.is_alphanumeric() || c == ' ' || c == '-')),
        "invalid hotword"
    );
    let temporary = tempfile::tempdir()?;
    let bpe = temporary.path().join("bpe.vocab");
    let mut vocab = std::fs::File::create(&bpe)?;
    for line in std::fs::read_to_string(directory.join("tokens.txt"))?.lines() {
        if let Some((piece, _)) = line.rsplit_once(' ') {
            writeln!(vocab, "{piece}\t-1.0")?;
        }
    }
    drop(vocab);
    let words = temporary.path().join("hotwords.txt");
    // Include both cases: the English/Russian models have different casing.
    let words_text = hotwords
        .iter()
        .flat_map(|s| [s.clone(), s.to_lowercase(), s.to_uppercase()])
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&words, words_text)?;
    config.model_config.modeling_unit = Some("bpe".into());
    config.model_config.bpe_vocab = Some(native_path(&bpe)?);
    config.decoding_method = Some("modified_beam_search".into());
    config.max_active_paths = 4;
    config.hotwords_score = 1.5;
    config.hotwords_file = Some(native_path(&words)?);
    Ok(Some(temporary))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> OfflineRecognizerResult {
        OfflineRecognizerResult {
            text: "Привет мир!".into(),
            tokens: ["▁При", "вет", " мир", "!"].map(str::to_string).into(),
            timestamps: Some(vec![0., 0.16, 1.8, 2.0]),
            durations: Some(vec![0.16, 0.08, 0.2, 0.16]),
        }
    }

    #[test]
    fn words_use_real_pieces_offsets_and_durations_or_are_omitted() {
        let mut result = fixture();
        let words = timed_words(&result, 1200, 3300);
        assert_eq!(words.len(), 2);
        assert_eq!(
            (&*words[0].w, words[0].t0_ms, words[0].t1_ms),
            ("Привет", 1200, 1440)
        );
        assert_eq!(
            (&*words[1].w, words[1].t0_ms, words[1].t1_ms),
            ("мир!", 3000, 3300)
        );
        result.durations = None;
        assert!(timed_words(&result, 0, 3000)[0].t1_ms < 500);
        for times in [
            None,
            Some(vec![0.]),
            Some(vec![0., 1., 0., 2.]),
            Some(vec![0., f32::NAN, 1., 2.]),
        ] {
            result.timestamps = times;
            assert!(timed_words(&result, 0, 3000).is_empty());
        }
    }

    #[test]
    fn donor_failure_keeps_the_primary_hypothesis() {
        let base = fixture();
        let segment = hypothesis(base.clone(), None, true, Some("ru"), 0, 3000);
        assert_eq!(segment.cascade, Some(DonorStatus::Failed));
        assert_eq!(segment.text, base.text);
        assert_eq!(segment.words.len(), 2);
        assert!(segment.donor_words.is_empty());
        assert_eq!(
            hypothesis(base, None, false, Some("ru"), 0, 3000).cascade,
            None
        );
    }

    #[test]
    fn pcm_and_response_allocations_are_bounded() {
        let count = 160_017;
        let AudioInput::Pcm {
            samples_f32_16k_mono: data,
        } = AudioInput::pcm(&vec![0.25; count])
        else {
            unreachable!()
        };
        let mut seen = 0;
        stream_pcm(&data, |samples, total| {
            assert_eq!(total, count);
            assert!(samples.len() <= 12288);
            assert!(samples.iter().all(|s| *s == 0.25));
            seen += samples.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, count);
        let mut output = Output {
            bytes: notetaker_asr_proto::MAX_MESSAGE_BYTES - 1100,
            ..Default::default()
        };
        assert!(output.push(Segment::default()).is_err());
        assert!(output.segments.is_empty());
    }

    #[test]
    fn hotwords_use_beam_search_and_temporary_bpe_files() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("tokens.txt"),
            "<unk> 0\n▁ 1\nwerf 2\n<blk> 3\n",
        )
        .unwrap();
        let mut config = OfflineRecognizerConfig::default();
        assert!(
            configure_hotwords(&mut config, directory.path(), &[])
                .unwrap()
                .is_none()
        );
        let files = configure_hotwords(&mut config, directory.path(), &["werf".into()])
            .unwrap()
            .unwrap();
        assert_eq!(
            config.decoding_method.as_deref(),
            Some("modified_beam_search")
        );
        assert_eq!(config.model_config.modeling_unit.as_deref(), Some("bpe"));
        assert_eq!(config.hotwords_score, 1.5);
        assert!(
            std::fs::read_to_string(files.path().join("bpe.vocab"))
                .unwrap()
                .contains("werf\t-1.0")
        );
        let words = std::fs::read_to_string(files.path().join("hotwords.txt")).unwrap();
        assert_eq!(words.lines().count(), 2);
        assert!(configure_hotwords(&mut config, directory.path(), &["bad:999".into()]).is_err());
    }

    #[test]
    fn wav_stream_bounds_memory_and_preserves_all_samples() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("long.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for _ in 0..160017 {
            writer.write_sample(0.25_f32).unwrap();
        }
        writer.finalize().unwrap();
        let mut count = 0;
        let mut blocks = 0;
        stream_wav(&path, |samples, total| {
            assert_eq!(total, 160017);
            assert!(samples.len() <= 8192);
            assert!(samples.iter().all(|s| *s == 0.25));
            count += samples.len();
            blocks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 160017);
        assert!(blocks > 1);
    }

    /// A reproducible CPU comparison, with no speed thresholds. Both routes
    /// reuse the same VAD chunks and native sessions; no model load is timed.
    #[test]
    #[ignore = "requires GigaAM, Parakeet, Whisper tiny and Silero; prints routing cost study"]
    fn routing_costs_on_real_russian_english_and_mixed_audio() {
        use std::time::Instant;
        let root = models::models_dir().unwrap();
        let ru = read_wav(&root.join("gigaam-v3/test_wavs/example.wav")).unwrap();
        let en = read_wav(&root.join("parakeet-v3/test_wavs/en.wav")).unwrap();
        let mut mixed = ru.clone();
        mixed.extend(vec![0.0; 16000]);
        mixed.extend(&en);
        mixed.extend(vec![0.0; 16000]);
        let recognizer = Recognizer::load("auto", Provider::Cpu, &[], 2).unwrap();
        use sherpa_onnx::{
            SpokenLanguageIdentification, SpokenLanguageIdentificationConfig,
            SpokenLanguageIdentificationWhisperConfig,
        };
        let identifier = (|| -> Result<SpokenLanguageIdentification> {
            let threads = 2;
            let directory = models::installed(&root, &models::WHISPER_TINY)?;
            let config = SpokenLanguageIdentificationConfig {
                whisper: SpokenLanguageIdentificationWhisperConfig {
                    encoder: Some(native_path(&directory.join("tiny-encoder.int8.onnx"))?),
                    decoder: Some(native_path(&directory.join("tiny-decoder.int8.onnx"))?),
                    ..Default::default()
                },
                num_threads: threads,
                provider: Some("cpu".into()),
                ..Default::default()
            };
            let language_id = SpokenLanguageIdentification::create(&config)
                .context("cannot create Whisper tiny language identifier")?;
            Ok(language_id)
        })()
        .unwrap();
        let decode = |asr: &OfflineRecognizer, samples: &[f32]| {
            let start = Instant::now();
            let stream = asr.create_stream();
            stream.accept_waveform(16000, samples);
            asr.decode(&stream);
            (
                stream.get_result().unwrap().text,
                start.elapsed().as_secs_f64(),
            )
        };
        for (case, samples) in [("ru", ru), ("en", en), ("ru+en", mixed)] {
            recognizer.vad.reset();
            let mut chunks = Vec::new();
            let mut drain = || {
                while let Some(speech) = recognizer.vad.front() {
                    chunks.push(speech.samples().to_vec());
                    recognizer.vad.pop();
                }
            };
            for block in samples.chunks(512) {
                recognizer.vad.accept_waveform(block);
                drain();
            }
            recognizer.vad.flush();
            drain();
            // Three runs report cold/warm variation without asserting a speed.
            for run in 1..=3 {
                let mut gigaam_s = 0.0;
                let mut parakeet_s = 0.0;
                let mut lid_s = 0.0;
                let mut routed_s = 0.0;
                let mut heuristic_s = 0.0;
                let mut languages = Vec::new();
                for chunk in &chunks {
                    let (ru, g) = decode(&recognizer.asr, chunk);
                    let (multi, p) = decode(recognizer.english.as_ref().unwrap(), chunk);
                    let start = Instant::now();
                    let stream = identifier.create_stream();
                    stream.accept_waveform(16000, chunk);
                    let lang = identifier.compute(&stream).unwrap().lang;
                    let l = start.elapsed().as_secs_f64();
                    let letters = multi.chars().filter(|c| c.is_alphabetic()).count();
                    let cyrillic = multi
                        .chars()
                        .filter(|c| ('\u{0400}'..='\u{04ff}').contains(c))
                        .count();
                    let heuristic_ru = cyrillic * 2 > letters;
                    println!(
                        "case={case} run={run} lid={lang} heuristic_ru={heuristic_ru} gigaam={ru:?} parakeet={multi:?}"
                    );
                    gigaam_s += g;
                    parakeet_s += p;
                    lid_s += l;
                    routed_s += l + if lang == "ru" { g } else { p };
                    heuristic_s += p + if heuristic_ru { g } else { 0.0 };
                    languages.push(lang);
                }
                println!(
                    "ROUTING case={case} run={run} audio_s={:.3} gigaam_s={gigaam_s:.3} parakeet_s={parakeet_s:.3} lid_s={lid_s:.3} routed_s={routed_s:.3} heuristic_s={heuristic_s:.3} languages={languages:?}",
                    samples.len() as f64 / 16000.0
                );
            }
        }
    }

    #[test]
    fn provider_defaults() {
        assert_eq!(provider_name(Provider::Auto).unwrap(), "cpu");
        assert_eq!(provider_name(Provider::Cpu).unwrap(), "cpu");
        assert!(provider_name(Provider::Directml).is_err());
        #[cfg(feature = "cuda")]
        assert_eq!(provider_name(Provider::Cuda).unwrap(), "cuda");
        #[cfg(not(feature = "cuda"))]
        assert!(provider_name(Provider::Cuda).is_err());
    }

    #[test]
    fn coreml_provider_requires_apple_silicon() {
        let provider = provider_name(Provider::Coreml);
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!(provider.unwrap(), "coreml");
        } else {
            assert!(provider.unwrap_err().to_string().contains("CoreML"));
        }
    }
    #[test]
    fn wav_resampling_preserves_duration() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("24k.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 24000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..2400 {
            writer.write_sample(16384i16).unwrap();
        }
        writer.finalize().unwrap();
        let samples = read_wav(&path).unwrap();
        assert!((1599..=1601).contains(&samples.len()));
        assert!((samples[800] - 0.5).abs() < 0.01);
    }

    #[test]
    fn wav_formats() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for sample in [0i16, 16384, -32768] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        assert_eq!(read_wav(&path).unwrap(), [0.0, 0.5, -1.0]);
        let writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                ..spec
            },
        )
        .unwrap();
        writer.finalize().unwrap();
        assert!(read_wav(&path).is_err());
    }
}
