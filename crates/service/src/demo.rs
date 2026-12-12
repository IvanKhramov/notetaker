//! A deterministic in-memory example. Never create files in the user's library.
use chrono::{Duration, TimeZone, Utc};
use notetaker_core::{Channel, MeetingMeta, Segment, Source, SpeakerId, Transcript, parse_tasks};
use uuid::Uuid;

use crate::{AudioPaths, DemoMeeting, NotetakerService, TaskDto, document};

impl NotetakerService {
    pub fn demo_meeting(&self) -> DemoMeeting {
        let start = Utc.with_ymd_and_hms(2026, 4, 13, 10, 0, 0).unwrap();
        let mut meta = MeetingMeta::new("Запуск пилота в Казани", start);
        meta.id = Uuid::from_u128(1);
        meta.audio_expires_at = None;
        meta.ended_at = Some(start + Duration::minutes(12));
        meta.folder = Some("Демо".into());
        meta.template = Some("standup".into());

        let notes = "Пилот в Казани\nСпросить про доступы.\nСверить список участников.";
        let enhanced = "Пилот в Казани\n\n## Решения\n- Начинаем в среду с десяти участников.\n- Собираем отзывы до пятницы.\n\n## Задачи\n- [ ] Выдать доступы - Анна - 2026-04-14\n- [ ] Подготовить анкету - Илья - 2026-04-15\n- [x] Согласовать состав группы - Мария - 2026-04-13";
        let mut transcript = Transcript::default();
        for (id, name) in [("me", "Мария"), ("s1", "Анна"), ("s2", "Илья")] {
            transcript.rename_speaker(id, name);
        }
        for (index, (speaker, seconds, text)) in [
            (
                "me",
                5,
                "Коллеги, группа согласована. Когда можно открыть пилот?",
            ),
            ("s1", 22, "Завтра выдам доступы всей группе."),
            ("s1", 36, "Начинаем в среду с десяти участников."),
            ("s2", 83, "Я подготовлю короткую анкету к запуску."),
            ("me", 212, "Какие сроки у нас на обратную связь?"),
            ("s2", 228, "Собираем отзывы до пятницы."),
            ("me", 704, "Хорошо, в понедельник обсудим результаты."),
        ]
        .into_iter()
        .enumerate()
        {
            transcript.segments.push(Segment {
                id: Uuid::from_u128(index as u128 + 2),
                speaker: SpeakerId(speaker.into()),
                channel: if speaker == "me" {
                    Channel::Mic
                } else {
                    Channel::System
                },
                start_ms: seconds * 1000,
                end_ms: seconds * 1000 + 4000,
                text: text.into(),
                source: Source::Final,
                edited: false,
                lang: Some("ru".into()),
            });
        }
        let tasks = parse_tasks(enhanced, start.date_naive())
            .into_iter()
            .map(|mut task| {
                task.meeting_id = meta.id;
                task.meeting_title.clone_from(&meta.title);
                TaskDto::from(task)
            })
            .collect();
        DemoMeeting {
            meeting: document::detail(
                meta,
                notes.into(),
                enhanced.into(),
                transcript,
                AudioPaths::default(),
                vec![],
            ),
            tasks,
        }
    }
}
