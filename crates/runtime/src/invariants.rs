//! Evaluate a point-in-time view without touching the recording or its workers.
//! Missing optional observations are unknown and do not trigger alarms.
#[cfg(feature = "distribution")]
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "distribution",
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum InvariantSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "distribution",
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum InvariantCode {
    SilentRecordingWithActiveLevel,
    MissingSpeakerNames,
    StaleStatusHeartbeat,
    LowDiskSpace,
    HighAsrMemory,
    BrowserQueuePending,
    WorkerRestarting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "distribution", derive(Serialize, Deserialize))]
pub struct InvariantIssue {
    pub code: InvariantCode,
    pub severity: InvariantSeverity,
    pub title: String,
    pub detail: String,
    pub action_hint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "distribution", derive(Serialize, Deserialize))]
pub struct InvariantSnapshot {
    pub recording_active: bool,
    pub mic_level: f32,
    pub system_level: f32,
    pub pcm_bytes_written: u64,
    pub recording_elapsed_secs: u64,
    pub has_speaker_names: bool,
    pub last_heartbeat_age_secs: Option<u64>,
    pub free_disk_mb: Option<u64>,
    pub asr_rss_mb: Option<u64>,
    pub browser_pending_packets: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "distribution", derive(Serialize, Deserialize))]
pub struct InvariantReport {
    pub healthy: bool,
    pub summary: String,
    pub issues: Vec<InvariantIssue>,
}

pub fn evaluate_invariants(snapshot: &InvariantSnapshot) -> InvariantReport {
    use InvariantCode::*;
    use InvariantSeverity::*;

    let mut issues = Vec::new();
    let mut issue = |code, severity, title: &str, detail: String, hint: &str| {
        issues.push(InvariantIssue {
            code,
            severity,
            title: title.into(),
            detail,
            action_hint: Some(hint.into()),
        });
    };
    if snapshot.recording_active
        && snapshot.recording_elapsed_secs > 5
        && snapshot.mic_level.max(snapshot.system_level) > 0.02
        && snapshot.pcm_bytes_written == 0
    {
        issue(
            SilentRecordingWithActiveLevel,
            Error,
            "Нет звука в записи",
            "Индикатор показывает звук, но в запись не попало ни одного сэмпла.".into(),
            "Проверьте устройства захвата и доступ к папке записи.",
        );
    }
    if snapshot.recording_active
        && snapshot.recording_elapsed_secs > 30
        && !snapshot.has_speaker_names
    {
        issue(
            MissingSpeakerNames,
            Warning,
            "Нет имён участников",
            "В записи пока нет списка участников или подписей спикеров.".into(),
            "Проверьте список участников или подпишите спикеров вручную.",
        );
    }
    if let Some(age) = snapshot.last_heartbeat_age_secs.filter(|&secs| secs > 10) {
        issue(
            StaleStatusHeartbeat,
            Warning,
            "Статус воркера устарел",
            format!("Последнее обновление получено {age} с назад."),
            "Проверьте, продолжается ли запись.",
        );
    }
    if let Some(free) = snapshot.free_disk_mb.filter(|&mb| mb < 500) {
        issue(
            LowDiskSpace,
            Error,
            "Мало места на диске",
            format!("На диске библиотеки свободно {free} МБ."),
            "Освободите место на диске библиотеки.",
        );
    }
    if let Some(rss) = snapshot.asr_rss_mb.filter(|&mb| mb > 3072) {
        issue(
            HighAsrMemory,
            Warning,
            "Высокое потребление памяти ASR",
            format!("Распознавание речи занимает {rss} МБ оперативной памяти."),
            "Закройте ненужные приложения или выберите модель меньшего размера.",
        );
    }
    if snapshot.browser_pending_packets > 0 {
        issue(
            BrowserQueuePending,
            Warning,
            "Записи из браузера ожидают импорта",
            format!(
                "В локальной очереди браузера пакетов: {}.",
                snapshot.browser_pending_packets
            ),
            "Откройте «Настройки → Диктовка и импорт» или проверьте состояние расширения.",
        );
    }
    InvariantReport {
        healthy: issues.is_empty(),
        summary: match issues.as_slice() {
            [] => "Проблем не обнаружено".into(),
            [only] => only.title.clone(),
            many => format!("Обнаружено проблем: {}", many.len()),
        },
        issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use InvariantCode::*;

    fn codes(snapshot: &InvariantSnapshot) -> Vec<InvariantCode> {
        let report = evaluate_invariants(snapshot);
        assert_eq!(report.healthy, report.issues.is_empty());
        assert!(!report.summary.is_empty());
        report.issues.into_iter().map(|i| i.code).collect()
    }

    #[test]
    fn idle_unknown_and_exact_limits_are_healthy() {
        assert!(codes(&InvariantSnapshot::default()).is_empty());
        let snapshot = InvariantSnapshot {
            recording_active: true,
            mic_level: 0.02,
            recording_elapsed_secs: 30,
            last_heartbeat_age_secs: Some(10),
            free_disk_mb: Some(500),
            asr_rss_mb: Some(3072),
            ..Default::default()
        };
        assert!(codes(&snapshot).is_empty());
    }

    #[cfg(feature = "distribution")]
    #[test]
    fn wire_names_are_snake_case() {
        assert_eq!(
            serde_json::to_value(WorkerRestarting).unwrap(),
            "worker_restarting"
        );
        assert_eq!(
            serde_json::to_value(HighAsrMemory).unwrap(),
            "high_asr_memory"
        );
        assert_eq!(
            serde_json::to_value(InvariantSeverity::Warning).unwrap(),
            "warning"
        );
    }

    #[test]
    fn either_active_channel_requires_pcm_after_grace_period() {
        for (mic_level, system_level) in [(0.03, 0.), (0., 0.03)] {
            let mut s = InvariantSnapshot {
                recording_active: true,
                recording_elapsed_secs: 5,
                mic_level,
                system_level,
                ..Default::default()
            };
            assert!(codes(&s).is_empty());
            s.recording_elapsed_secs += 1;
            assert_eq!(codes(&s), [SilentRecordingWithActiveLevel]);
            s.pcm_bytes_written = 1;
            assert!(codes(&s).is_empty());
        }
    }

    #[test]
    fn recording_checks_respect_phase_and_speaker_identity() {
        let mut s = InvariantSnapshot {
            recording_elapsed_secs: 31,
            mic_level: 1.,
            ..Default::default()
        };
        assert!(codes(&s).is_empty());
        s.recording_active = true;
        s.mic_level = 0.;
        assert_eq!(codes(&s), [MissingSpeakerNames]);
        s.has_speaker_names = true;
        assert!(codes(&s).is_empty());
    }

    #[test]
    fn independent_problems_are_reported_together_with_distinct_titles() {
        let s = InvariantSnapshot {
            recording_active: true,
            recording_elapsed_secs: 31,
            system_level: 0.5,
            last_heartbeat_age_secs: Some(11),
            free_disk_mb: Some(499),
            asr_rss_mb: Some(3073),
            browser_pending_packets: 1,
            ..Default::default()
        };
        let report = evaluate_invariants(&s);
        assert!(!report.healthy);
        assert_eq!(report.issues.len(), 6);
        for (code, title) in [
            (SilentRecordingWithActiveLevel, "Нет звука в записи"),
            (MissingSpeakerNames, "Нет имён участников"),
            (StaleStatusHeartbeat, "Статус воркера устарел"),
            (LowDiskSpace, "Мало места на диске"),
            (HighAsrMemory, "Высокое потребление памяти ASR"),
            (BrowserQueuePending, "Записи из браузера ожидают импорта"),
        ] {
            let issue = report.issues.iter().find(|i| i.code == code).unwrap();
            assert_eq!(issue.title, title);
            assert!(!issue.detail.is_empty());
            assert!(issue.action_hint.is_some());
        }
    }

    #[test]
    fn background_checks_do_not_require_recording() {
        for (observation, code) in [
            (
                InvariantSnapshot {
                    last_heartbeat_age_secs: Some(11),
                    ..Default::default()
                },
                StaleStatusHeartbeat,
            ),
            (
                InvariantSnapshot {
                    free_disk_mb: Some(0),
                    ..Default::default()
                },
                LowDiskSpace,
            ),
            (
                InvariantSnapshot {
                    asr_rss_mb: Some(3073),
                    ..Default::default()
                },
                HighAsrMemory,
            ),
            (
                InvariantSnapshot {
                    browser_pending_packets: 1,
                    ..Default::default()
                },
                BrowserQueuePending,
            ),
        ] {
            assert_eq!(codes(&observation), [code]);
        }
    }
}
