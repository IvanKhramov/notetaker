use std::{path::Path, sync::mpsc::Sender, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{TimeDelta, Utc};
use notetaker_asr_proto::AudioInput;
use notetaker_capture::{Channel, TrackWriter};
use notetaker_core::Meeting;

use crate::{Asr, PipelineEvent, RecordingConfig, StopHandle, asr::convert_final, decode};

pub(crate) fn run(
    meeting: &Meeting,
    file: &Path,
    remote: bool,
    mut asr: impl Asr,
    config: RecordingConfig,
    stop: StopHandle,
    events: &Sender<PipelineEvent>,
) -> Result<()> {
    let work = crate::work::AudioWork::create(meeting)?;
    let wav = work.path().join("import.wav");
    let mut last_progress = usize::MAX;
    let mut progress = |completed| {
        if completed == last_progress {
            return;
        }
        last_progress = completed;
        let _ = events.send(PipelineEvent::FinalPassProgress {
            completed,
            total: 200,
        });
    };
    progress(0);
    let mut decoding = |fraction: f32| {
        ensure!(!stop.is_stopped(), "Импорт отменён");
        progress((fraction * 100.0) as usize);
        Ok(())
    };
    // Never let a downloaded playlist instruct ffmpeg to open other URLs or files.
    let count = if remote {
        decode::decode_native(file, &wav, &mut decoding)?
    } else {
        decode::decode(file, &wav, decoding)?
    };
    let mut reader = hound::WavReader::open(&wav)?;
    let mut opus = TrackWriter::create(meeting.system_audio_path())?;
    let mut samples = reader.samples::<f32>();
    loop {
        ensure!(!stop.is_stopped(), "Импорт отменён");
        let block: Vec<_> = samples.by_ref().take(8192).collect::<Result<_, _>>()?;
        if block.is_empty() {
            break;
        }
        opus.write_samples(&block)?;
    }
    opus.finish()?;
    drop(reader);
    let mut meta = meeting.read_meta()?;
    meta.ended_at = Some(
        meta.started_at
            .checked_add_signed(TimeDelta::milliseconds((count / 16).try_into()?))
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
        current.audio_expires_at = None;
    })?;
    progress(100);
    // The default request deadline is five minutes, too short for hour-long
    // files. Keep a finite total budget, allowing slower-than-realtime CPUs.
    asr.set_timeout(
        Duration::from_secs(300)
            .saturating_add(Duration::from_millis(count / 16).saturating_mul(4)),
    );
    stop.start_asr(&mut asr)?;
    if let Some(notice) = asr.take_notice() {
        let _ = events.send(PipelineEvent::Warning(notice));
    }
    let segments = asr.transcribe_with_progress(
        AudioInput::WavPath(wav.clone()),
        Channel::System,
        0,
        &mut |fraction| {
            progress(100 + (fraction.clamp(0.0, 1.0) * 100.0) as usize);
        },
    );
    ensure!(!stop.is_stopped(), "Импорт отменён");
    let mut raw = Vec::new();
    let segments = convert_final(&mut raw, segments?, Channel::System);
    meeting.update_transcript(|transcript| {
        transcript.segments = crate::session::replace_final(
            std::mem::take(&mut transcript.segments),
            segments.clone(),
        );
    })?;
    let diarization = crate::diarization::final_pass(
        meeting,
        &mut asr,
        &wav,
        None,
        &config.diarization,
        events,
        None,
    );
    asr.finish_final_pass(
        meeting,
        raw,
        diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
    )?;
    crate::prosody::final_pass(
        meeting,
        Some(&wav),
        None,
        diarization.as_ref().map_or(&[], |d| d.turns.as_slice()),
        events,
    );
    ensure!(!stop.is_stopped(), "Импорт отменён");
    drop(work);
    meeting.update_meta(|current| current.audio_expires_at = meta.audio_expires_at)?;
    if config.retention == Some(Duration::ZERO) {
        crate::session::remove_expired(&meeting.system_audio_path())?;
    }
    progress(200);
    Ok(())
}
