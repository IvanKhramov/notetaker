//! Export the meeting's synchronized Ogg Opus tracks without loading them into RAM.
use crate::{Meeting, Result};
use std::{
    fs::File,
    io::{self, Write},
    process::Command,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioChannel {
    All,
    System,
    Mic,
}

impl Meeting {
    /// A seekable temporary file lets ffmpeg finalize RIFF lengths before copying
    /// to a non-seekable destination such as stdout.
    pub fn export_wav(&self, channel: AudioChannel, mut output: impl Write) -> Result<()> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-v", "error"]);
        let mut tracks = 0;
        for (kind, name) in [
            (AudioChannel::Mic, "audio/mic.opus"),
            (AudioChannel::System, "audio/system.opus"),
        ] {
            if channel != AudioChannel::All && channel != kind {
                continue;
            }
            let path = self.source_path(name)?;
            if path.try_exists()? {
                cmd.args(["-protocol_whitelist", "file", "-f", "ogg", "-i"])
                    .arg(path);
                tracks += 1;
            }
        }
        if tracks == 0 {
            return Err(
                io::Error::new(io::ErrorKind::NotFound, "Нет аудиодорожки для экспорта").into(),
            );
        }
        if tracks == 2 {
            cmd.args([
                "-filter_complex",
                "[0:a:0][1:a:0]amix=inputs=2:duration=longest:dropout_transition=0",
            ]);
        }
        let dir = tempfile::tempdir()?;
        let wav = dir.path().join("meeting.wav");
        let status = cmd
            .args(["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
            .arg(&wav)
            .status()
            .map_err(|e| io::Error::new(e.kind(), format!("Не удалось запустить ffmpeg: {e}")))?;
        if !status.success() {
            return Err(io::Error::other(format!("Ошибка экспорта WAV: {status}")).into());
        }
        io::copy(&mut File::open(wav)?, &mut output)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Library, MeetingMeta};

    #[test]
    fn missing_track_leaves_output_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = Library::open(dir.path())
            .unwrap()
            .create_meeting(MeetingMeta::new("Audio", chrono::Utc::now()))
            .unwrap();
        let mut out = Vec::new();
        for channel in [AudioChannel::All, AudioChannel::Mic, AudioChannel::System] {
            assert!(meeting.export_wav(channel, &mut out).is_err());
        }
        assert!(out.is_empty());
    }

    #[test]
    #[ignore = "requires ffmpeg with libopus"]
    fn exports_individual_and_mixed_pcm() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = Library::open(dir.path())
            .unwrap()
            .create_meeting(MeetingMeta::new("Audio", chrono::Utc::now()))
            .unwrap();
        std::fs::create_dir_all(meeting.path().join("audio")).unwrap();
        let render = |channel| {
            let mut out = Vec::new();
            meeting.export_wav(channel, &mut out).unwrap();
            assert_eq!(&out[..4], b"RIFF");
            assert_eq!(&out[8..12], b"WAVE");
            assert_eq!(
                u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize,
                out.len() - 8
            );
            out
        };
        for (freq, path) in [
            (400, meeting.mic_audio_path()),
            (800, meeting.system_audio_path()),
        ] {
            assert!(
                Command::new("ffmpeg")
                    .args([
                        "-v",
                        "error",
                        "-f",
                        "lavfi",
                        "-i",
                        &format!("sine=frequency={freq}:duration=0.2"),
                        "-c:a",
                        "libopus"
                    ])
                    .arg(path)
                    .status()
                    .unwrap()
                    .success()
            );
            if freq == 400 {
                assert_eq!(render(AudioChannel::All), render(AudioChannel::Mic));
            }
        }
        let mixed = render(AudioChannel::All);
        assert_ne!(mixed, render(AudioChannel::System));
        assert_ne!(mixed, render(AudioChannel::Mic));
    }
}
