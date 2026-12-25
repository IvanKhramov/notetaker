use std::{io::Write, path::PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use notetaker_core::{AudioChannel, ExportFormat, Library};

#[derive(Parser)]
pub struct Args {
    /// Meeting directory.
    pub meeting: PathBuf,
    #[arg(long, required_unless_present = "audio", conflicts_with = "audio")]
    pub format: Option<ExportFormat>,
    /// Write PCM WAV to stdout using ffmpeg.
    #[arg(long, value_parser = ["wav"])]
    pub audio: Option<String>,
    #[arg(long, requires = "audio", conflicts_with = "format", value_parser = ["all", "system", "mic"])]
    pub channel: Option<String>,
}

pub fn run(args: Args) -> Result<()> {
    let path = args
        .meeting
        .canonicalize()
        .context("cannot open meeting directory")?;
    let library = Library::open(path.parent().context("meeting must be inside a library")?)?;
    let meeting = library
        .list_meetings()?
        .into_iter()
        .find(|m| m.path() == path)
        .context("meeting directory has no valid meta.yaml")?;
    if args.audio.is_some() {
        let channel = match args.channel.as_deref() {
            Some("mic") => AudioChannel::Mic,
            Some("system") => AudioChannel::System,
            _ => AudioChannel::All,
        };
        meeting.export_wav(channel, std::io::stdout().lock())?;
        return Ok(());
    }
    let mut transcript = meeting.read_transcript()?;
    transcript.default_self_name(&notetaker_core::configured_user_name()?);
    let text = transcript.export(args.format.context("missing format")?)?;
    std::io::stdout().lock().write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_one_export_type_and_valid_audio_channel() {
        for args in [
            vec!["export", "dir"],
            vec!["export", "dir", "--format", "txt", "--audio", "wav"],
            vec!["export", "dir", "--format", "txt", "--channel", "mic"],
            vec!["export", "dir", "--audio", "mp3"],
            vec!["export", "dir", "--audio", "wav", "--channel", "other"],
        ] {
            assert!(Args::try_parse_from(&args).is_err(), "{args:?}");
        }
        for channel in ["all", "system", "mic"] {
            let args =
                Args::try_parse_from(["export", "dir", "--audio", "wav", "--channel", channel])
                    .unwrap();
            assert_eq!(args.channel.as_deref(), Some(channel));
        }
    }
}
