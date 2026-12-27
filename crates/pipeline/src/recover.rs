//! Runs the final pass again from the saved audio of an existing meeting. This is
//! the way back after a crash, a power loss or a failed final pass: the opus tracks
//! are written continuously, so they outlive the process that recorded them.
use std::{sync::mpsc::Sender, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{TimeDelta, Utc};
use notetaker_asr_proto::AudioInput;
use notetaker_capture::Channel;
use notetaker_core::Meeting;

use crate::{Asr, PipelineEvent, RecordingConfig, StopHandle, asr::convert_final, decode};

pub(crate) fn run(
    meeting: &Meeting,
    mut asr: impl Asr,
    config: RecordingConfig,
    stop: StopHandle,
    events: &Sender<PipelineEvent>,
) -> Result<()> {
    let work = crate::work::AudioWork::create(meeting)?;
    let tracks = [
        (meeting.mic_audio_path(), Channel::Mic, "mic.wav"),
        (meeting.system_audio_path(), Channel::System, "system.wav"),
    ];
    let total = 4;
    let mut completed = 0;
    let progress = |completed: usize| {
        let _ = events.send(PipelineEvent::FinalPassProgress { completed, total });
    };
    progress(0);
    let mut wavs = Vec::new();
    let mut longest = 0;
    for (audio, channel, name) in tracks.clone() {
        if audio.is_file() {
            let wav = work.path().join(name);
            let count = decode::decode_recording(&audio, &wav, |_| {
                ensure!(!stop.is_stopped(), "Распознавание отменено");
                Ok(())
            })?;
            longest = longest.max(count);
            wavs.push((wav, channel));
        }
        completed += 1;
        progress(completed);
    }
    ensure!(!wavs.is_empty(), "Аудио этой встречи не сохранено");
    // The default request deadline is five minutes, too short for hour-long files.
    asr.set_timeout(
        Duration::from_secs(300)
            .saturating_add(Duration::from_millis(longest / 16).saturating_mul(4)),
    );
    stop.start_asr(&mut asr)?;
    if let Some(notice) = asr.take_notice() {
        let _ = events.send(PipelineEvent::Warning(notice));
    }
    let mut segments = Vec::new();
    let mut raw = Vec::new();
    for (wav, channel) in &wavs {
        ensure!(!stop.is_stopped(), "Распознавание отменено");
        segments.extend(convert_final(
            &mut raw,
            asr.transcribe(AudioInput::WavPath(wav.clone()), *channel, 0)?,
            *channel,
        ));
        completed += 1;
        progress(completed);
    }
    ensure!(!stop.is_stopped(), "Распознавание отменено");
    let recovered = |channel| wavs.iter().any(|(_, c)| *c == channel);
    meeting.update_transcript(|transcript| {
        let (replace, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut transcript.segments)
            .into_iter()
            .partition(|segment| {
                recovered(match segment.channel {
                    notetaker_core::Channel::Mic => Channel::Mic,
                    notetaker_core::Channel::System => Channel::System,
                })
            });
        transcript.segments = crate::session::replace_final(replace, segments.clone());
        transcript.segments.extend(keep);
        crate::session::sort(&mut transcript.segments);
        if recovered(Channel::Mic) {
            crate::echo::suppress_echo(&mut transcript.segments);
        }
    })?;
    let wav_of = |wanted: Channel| {
        wavs.iter()
            .find(|(_, channel)| *channel == wanted)
            .map(|(wav, _)| wav.as_path())
    };
    let diarization = wav_of(Channel::System).and_then(|system| {
        crate::diarization::final_pass(
            meeting,
            &mut asr,
            system,
            wav_of(Channel::Mic),
            &config.diarization,
            events,
            None,
        )
    });
    asr.finish_final_pass(
        meeting,
        raw,
        diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
    )?;
    crate::prosody::final_pass(
        meeting,
        wav_of(Channel::System),
        wav_of(Channel::Mic),
        diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
        events,
    );
    ensure!(!stop.is_stopped(), "Распознавание отменено");
    drop(work);
    let mut meta = meeting.read_meta()?;
    if meta.ended_at.is_none() {
        // An interrupted recording never got its end; the audio length is the best estimate.
        meta.ended_at = Some(
            meta.started_at
                .checked_add_signed(TimeDelta::milliseconds((longest / 16).try_into()?))
                .context("Слишком длинная запись")?,
        );
        meta.audio_expires_at = config
            .retention
            .map(|duration| -> Result<_> {
                Utc::now()
                    .checked_add_signed(TimeDelta::from_std(duration)?)
                    .context("Слишком большой срок хранения")
            })
            .transpose()?;
        meeting.update_meta(|current| {
            current.ended_at = meta.ended_at;
            current.audio_expires_at = meta.audio_expires_at;
        })?;
        if config.retention == Some(Duration::ZERO) {
            for (audio, _, _) in tracks {
                crate::session::remove_expired(&audio)?;
            }
        }
    }
    progress(total);
    Ok(())
}
