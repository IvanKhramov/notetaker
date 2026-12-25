use std::{path::PathBuf, time::Instant};

use anyhow::{Context, Result, bail, ensure};
use notetaker_asr_proto::{AudioInput, Provider};

use crate::{parse_provider, recognizer::Recognizer, tuning};

pub fn run(args: &[String]) -> Result<()> {
    let mut wav = None;
    let mut reference = None;
    let mut terms = None;
    let mut model = "gigaam-v3";
    let mut provider = Provider::Cpu;
    let mut requested_threads = 0;
    let mut runs = 1;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with("--") {
            ensure!(wav.replace(arg).is_none(), "expected one WAV");
            continue;
        }
        let value = args.next().context("benchmark options require values")?;
        match arg.as_str() {
            "--model" => model = value,
            "--reference" => reference = Some(words(&std::fs::read_to_string(value)?)),
            "--terms" => terms = Some(std::fs::read_to_string(value)?),
            "--provider" => provider = parse_provider(value)?,
            "--threads" => requested_threads = value.parse().context("invalid threads")?,
            "--runs" => runs = value.parse::<u32>().context("invalid runs")?,
            other => bail!("unknown benchmark option: {other}"),
        }
    }
    let wav = wav.context("usage: notetaker-asr bench <wav> [--model gigaam-v4] [--reference ref.txt] [--terms terms.txt]")?;
    ensure!(
        terms.is_none() || reference.is_some(),
        "--terms requires --reference"
    );
    let targets = reference
        .as_deref()
        .map(|r| targets(r, terms.as_deref()))
        .transpose()?;
    ensure!((1..=10).contains(&runs), "runs must be 1..10");
    let threads = tuning::num_threads(requested_threads)?;
    let path = PathBuf::from(wav).canonicalize()?;
    let reader = hound::WavReader::open(&path)?;
    let duration = f64::from(reader.duration()) / f64::from(reader.spec().sample_rate);
    ensure!(duration > 0.0, "empty WAV");
    drop(reader);
    let start = Instant::now();
    let recognizer = Recognizer::load(model, provider, &[], threads)?;
    let load = start.elapsed().as_secs_f64();
    let provider = format!("{provider:?}").to_ascii_lowercase();
    println!(
        "model={model} provider={provider} threads={threads} audio_s={duration:.3} load_s={load:.3}"
    );
    for run in 1..=runs {
        let start = Instant::now();
        let segments = recognizer.transcribe(AudioInput::WavPath(path.clone()), 0, |_| Ok(()))?;
        let elapsed = start.elapsed().as_secs_f64();
        let rss = peak_rss_kib().map_or_else(|| "unavailable".into(), |n| n.to_string());
        let mut metrics = String::new();
        if let (Some(reference), Some(targets)) = (&reference, &targets) {
            let hypothesis = words(
                &segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            let hits = targets.iter().filter(|t| contains(&hypothesis, t)).count();
            metrics = format!(
                " WER={:.4} term_hit_rate={:.4} hits={hits}/{}",
                wer(reference, &hypothesis),
                hits as f64 / targets.len() as f64,
                targets.len()
            );
        }
        println!(
            "run={run} elapsed_s={elapsed:.3} RTF={:.4} segments={} peak_rss_kib={rss}{metrics}",
            elapsed / duration,
            segments.len()
        );
        for segment in segments {
            println!(
                "[{}-{}] lang={} {}",
                segment.start_ms,
                segment.end_ms,
                segment.lang.as_deref().unwrap_or("unknown"),
                segment.text
            );
        }
    }
    Ok(())
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn contains(words: &[String], term: &[String]) -> bool {
    words.windows(term.len()).any(|w| w == term)
}

fn targets(
    reference: &[String],
    terms: Option<&str>,
) -> Result<std::collections::BTreeSet<Vec<String>>> {
    ensure!(!reference.is_empty(), "empty reference");
    let targets: std::collections::BTreeSet<_> = match terms {
        Some(text) => text
            .lines()
            .map(words)
            .filter(|t| !t.is_empty() && contains(reference, t))
            .collect(),
        None => reference.iter().map(|w| vec![w.clone()]).collect(),
    };
    ensure!(!targets.is_empty(), "no terms in reference");
    Ok(targets)
}

// Word-level Levenshtein distance with a single row of working storage.
fn wer(reference: &[String], hypothesis: &[String]) -> f64 {
    let mut row: Vec<_> = (0..=hypothesis.len()).collect();
    for (i, word) in reference.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, other) in hypothesis.iter().enumerate() {
            let cost = (diagonal + usize::from(word != other)).min(1 + row[j].min(row[j + 1]));
            diagonal = std::mem::replace(&mut row[j + 1], cost);
        }
    }
    row[hypothesis.len()] as f64 / reference.len() as f64
}

fn peak_rss_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edit_distance_and_normalization() {
        let r = words("Раз, два!");
        for (text, expected) in [
            ("раз ДВА", 0.),
            ("два", 0.5),
            ("раз три", 0.5),
            ("раз и два", 0.5),
            ("", 1.),
            ("а б в", 1.5),
        ] {
            assert_eq!(wer(&r, &words(text)), expected);
        }
        assert!(targets(&[], None).is_err());
    }
    #[test]
    fn distinct_reference_phrases() {
        let r = words("Red Hat red");
        assert_eq!(targets(&r, None).unwrap().len(), 2);
        let t = targets(&r, Some("red hat\nRED HAT\nblue")).unwrap();
        assert_eq!(t.len(), 1);
        assert!(!contains(&words("redder hat"), t.first().unwrap()));
    }
}
