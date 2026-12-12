//! Playback of TrackWriter's mono Ogg Opus streams on their shared capture timeline.
use std::{
    fs::File,
    io::{BufReader, Cursor},
    ops::Range,
    path::Path,
};

use anyhow::{Result, bail, ensure};
use notetaker_capture::{FRAME_SAMPLES, SAMPLE_RATE};
use ogg::PacketReader;
use opus_rs::OpusDecoder;

// Ogg Opus timestamps use a 48 kHz clock even when decoding directly at 16 kHz.
const TICKS: u64 = 48_000 / SAMPLE_RATE as u64;

struct Track {
    reader: PacketReader<BufReader<File>>,
    serial: u32,
    decoder: OpusDecoder,
    skip: usize,
    position: u64,
    done: bool,
    frame: [f32; FRAME_SAMPLES],
    pending: Range<usize>,
}

impl Track {
    fn open(path: &Path) -> Result<Self> {
        let mut reader = PacketReader::new(BufReader::new(File::open(path)?));
        let head = reader.read_packet_expected()?;
        ensure!(
            head.data.len() >= 19
                && head.data.starts_with(b"OpusHead\x01\x01")
                && head.data[18] == 0,
            "Некорректный заголовок записи Opus"
        );
        let serial = head.stream_serial();
        let tags = reader.read_packet_expected()?;
        ensure!(
            tags.stream_serial() == serial && tags.data.starts_with(b"OpusTags"),
            "Нет OpusTags"
        );
        let skip = u16::from_le_bytes([head.data[10], head.data[11]]);
        Ok(Self {
            reader,
            serial,
            decoder: OpusDecoder::new(SAMPLE_RATE as i32, 1).map_err(anyhow::Error::msg)?,
            skip: skip as usize / TICKS as usize,
            position: 0,
            done: false,
            frame: [0.0; FRAME_SAMPLES],
            pending: 0..0,
        })
    }

    fn sample(&mut self) -> Result<Option<f32>> {
        while self.pending.is_empty() && !self.done {
            let Some(packet) = self.reader.read_packet()? else {
                // Recordings interrupted before EOS may still have complete pages.
                self.done = true;
                break;
            };
            ensure!(packet.stream_serial() == self.serial, "Составной Ogg");
            let count = self
                .decoder
                .decode(&packet.data, FRAME_SAMPLES, &mut self.frame)
                .map_err(anyhow::Error::msg)?;
            self.done = packet.last_in_stream();
            let end = if self.done {
                (packet.absgp_page() / TICKS)
                    .saturating_sub(self.position)
                    .min(count as u64) as usize
            } else {
                count
            };
            self.pending = self.skip.min(end)..end;
            self.skip = self.skip.saturating_sub(count);
            self.position += count as u64;
        }
        Ok(self.pending.next().map(|i| self.frame[i]))
    }
}

// Keep normal speech at unity gain, compress only peaks near full scale.
fn soft_clip(sum: f32) -> f32 {
    let excess = sum.abs() - 0.8;
    if excess > 0.0 {
        (0.8 + 0.2 * excess / (0.2 + excess)).copysign(sum)
    } else {
        sum
    }
}

pub fn wav(mic: &Path, system: &Path, channel: &str) -> Result<Vec<u8>> {
    let paths: &[_] = match channel {
        "all" => &[mic, system],
        "mic" => &[mic],
        "system" => &[system],
        _ => bail!("Неизвестный аудиоканал"),
    };
    let mut tracks = paths
        .iter()
        .filter(|path| path.is_file() && path.canonicalize().is_ok_and(|real| real == **path))
        .map(|path| Track::open(path))
        .collect::<Result<Vec<_>>>()?;
    ensure!(!tracks.is_empty(), "Аудиоканал недоступен");

    // Only the final PCM buffer grows with meeting duration.
    let mut bytes = Vec::new();
    let mut writer = hound::WavWriter::new(
        Cursor::new(&mut bytes),
        hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    loop {
        let mut sum = 0.0;
        let mut count = 0;
        for track in &mut tracks {
            if let Some(sample) = track.sample()? {
                sum += sample;
                count += 1;
            }
        }
        let sample = match count {
            0 => break,
            1 => sum,
            _ => soft_clip(sum),
        };
        ensure!(
            writer.len() < (u32::MAX - 36) / 2,
            "Запись слишком длинная для WAV"
        );
        writer.write_sample((sample * i16::MAX as f32).round() as i16)?;
    }
    ensure!(writer.len() > 0, "В записи нет аудио");
    writer.finalize()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_capture::TrackWriter;

    fn tone(path: &Path, len: usize, frequency: f32) {
        let mut writer = TrackWriter::create(path).unwrap();
        let samples: Vec<_> = (0..len)
            .map(|n| {
                0.25 * (std::f32::consts::TAU * frequency * n as f32 / SAMPLE_RATE as f32).sin()
            })
            .collect();
        writer.write_samples(&samples).unwrap();
        writer.finish().unwrap();
    }

    fn pcm(bytes: Vec<u8>) -> Vec<i16> {
        let reader = hound::WavReader::new(Cursor::new(bytes)).unwrap();
        let spec = reader.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample),
            (1, 16_000, 16)
        );
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        reader.into_samples().map(Result::unwrap).collect()
    }

    #[test]
    fn mixes_aligned_tracks_and_preserves_the_longer_tail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mic = root.join("mic.opus");
        let system = root.join("system.opus");
        tone(&mic, 3207, 440.0);
        tone(&system, 4711, 660.0);
        let own = pcm(wav(&mic, &system, "mic").unwrap());
        let remote = pcm(wav(&mic, &system, "system").unwrap());
        let both = pcm(wav(&mic, &system, "all").unwrap());
        assert_eq!((own.len(), remote.len(), both.len()), (3207, 4711, 4711));
        assert_ne!(own, remote[..own.len()]);
        for (i, &sample) in own.iter().enumerate() {
            assert!((i32::from(both[i]) - i32::from(remote[i]) - i32::from(sample)).abs() <= 1);
        }
        assert_eq!(both[own.len()..], remote[own.len()..]);
        assert!(soft_clip(2.0) < 1.0 && soft_clip(2.0) > 0.8);
        assert_eq!(soft_clip(-2.0), -soft_clip(2.0));
    }

    #[test]
    fn missing_tracks_are_optional_only_in_the_mix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mic = root.join("mic.opus");
        let system = root.join("system.opus");
        assert!(wav(&mic, &system, "all").is_err());
        tone(&mic, 997, 440.0);
        assert_eq!(
            wav(&mic, &system, "all").unwrap(),
            wav(&mic, &system, "mic").unwrap()
        );
        assert!(wav(&mic, &system, "system").is_err());
        assert!(wav(&mic, &system, "unknown").is_err());
    }
}
