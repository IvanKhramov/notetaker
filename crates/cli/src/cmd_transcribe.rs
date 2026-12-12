use anyhow::{Context, Result};
use clap::Parser;
use notetaker_asr_proto::{AsrClient, AudioInput};
use notetaker_pipeline::AsrConfig;
use std::{
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
pub struct Args {
    pub file: PathBuf,
    #[arg(long, default_value = "gigaam-v3", value_parser = ["auto", "gigaam-v3", "parakeet-v3"])]
    pub model: String,
}

pub fn run(args: Args) -> Result<()> {
    let file = args.file.canonicalize().context("cannot open input WAV")?;
    let settings = notetaker_core::app_config::AppSettings::load()?;
    let mut asr = AsrConfig::new(args.model)?;
    asr.timeout = wav_timeout(&mut std::fs::File::open(&file)?, asr.timeout)?;
    asr.provider = settings.asr_acceleration;
    asr.num_threads = settings.asr_threads;
    let (mut client, notice) = asr.start_client(|path| std::process::Command::new(path))?;
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    for segment in client.transcribe("cli", AudioInput::WavPath(file), "file", 0)? {
        println!(
            "[{} - {}] {}",
            timestamp(segment.start_ms),
            timestamp(segment.end_ms),
            segment.text
        );
    }
    client.shutdown()?;
    Ok(())
}

/// Match the import pipeline's allowance of four times the audio duration
/// plus startup. Skip RIFF metadata and padding without loading audio samples.
fn wav_timeout(input: &mut (impl Read + Seek), startup: Duration) -> Result<Duration> {
    let mut header = [0; 12];
    input.read_exact(&mut header)?;
    anyhow::ensure!(
        &header[..4] == b"RIFF" && &header[8..] == b"WAVE",
        "Ожидается WAV"
    );
    let mut rate = None;
    loop {
        let mut chunk = [0; 8];
        input
            .read_exact(&mut chunk)
            .context("В WAV отсутствуют аудиоданные")?;
        let size = u32::from_le_bytes(chunk[4..].try_into().unwrap());
        let mut skip = i64::from(size) + i64::from(size % 2);
        match &chunk[..4] {
            b"fmt " => {
                anyhow::ensure!(size >= 16, "Некорректный формат WAV");
                let mut format = [0; 16];
                input.read_exact(&mut format)?;
                let sample_rate = u32::from_le_bytes(format[4..8].try_into().unwrap());
                let frame_size = u16::from_le_bytes(format[12..14].try_into().unwrap());
                let bytes_per_second = u64::from(sample_rate) * u64::from(frame_size);
                anyhow::ensure!(
                    bytes_per_second > 0,
                    "Некорректная частота или размер кадра WAV"
                );
                rate = Some(bytes_per_second);
                skip -= 16;
            }
            b"data" => {
                let rate = rate.context("Нет описания формата WAV")?;
                let seconds = u64::from(size).div_ceil(rate);
                return Ok(startup.saturating_add(Duration::from_secs(seconds).saturating_mul(4)));
            }
            _ => {}
        }
        input.seek(SeekFrom::Current(skip))?;
    }
}

/// Starts the ASR worker with the models folder chosen in the app settings.
pub(crate) fn spawn_worker(binary: &std::path::Path) -> Result<AsrClient> {
    let mut command = std::process::Command::new(binary);
    command.env(
        "NOTETAKER_MODELS_DIR",
        notetaker_core::app_config::AppSettings::load()?.models_path(),
    );
    Ok(AsrClient::spawn_command(
        command,
        std::time::Duration::from_secs(300),
    )?)
}

pub(crate) fn worker_binary() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("NOTETAKER_ASR_BIN") {
        return Ok(path.into());
    }
    let name = format!("notetaker-asr{}", std::env::consts::EXE_SUFFIX);
    let sibling = notetaker_runtime::paths::current_sibling(&name)?;
    Ok(if sibling.is_file() {
        sibling
    } else {
        name.into()
    })
}

fn timestamp(ms: u64) -> String {
    format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_deadline_uses_frame_rate_and_skips_padded_chunks() {
        let mut bytes = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0x\0fmt \x10\0\0\0\x01\0\x01\0".to_vec();
        bytes.extend(16_000u32.to_le_bytes());
        bytes.extend(32_000u32.to_le_bytes());
        bytes.extend([2, 0, 16, 0]);
        bytes.extend(b"data");
        bytes.extend((32_000u32 * 3600).to_le_bytes());
        let timeout =
            wav_timeout(&mut std::io::Cursor::new(bytes), Duration::from_secs(300)).unwrap();
        assert_eq!(timeout, Duration::from_secs(14_700));
    }
    #[test]
    fn timestamps() {
        assert_eq!(timestamp(62_003), "01:02.003");
        assert_eq!(timestamp(3_600_001), "60:00.001");
    }
}
