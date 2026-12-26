//! Drafts only. The actions format never constructs or calls a model.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    str::FromStr,
};

use anyhow::{Result, bail, ensure};
use notetaker_core::{Meeting, MeetingAnalytics, MeetingMeta, decisions, parse_tasks};

use crate::{
    Cancellation, CompletionRequest, Provider, ProviderConfig, drafts::compose,
    enhance::notes_without_images, strip_internal,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUpKind {
    Email,
    Messenger,
    ActionDigest,
    ExecutiveBrief,
}

impl FollowUpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Messenger => "messenger",
            Self::ActionDigest => "actions",
            Self::ExecutiveBrief => "brief",
        }
    }
}

impl FromStr for FollowUpKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "email" => Self::Email,
            "messenger" => Self::Messenger,
            "actions" => Self::ActionDigest,
            "brief" => Self::ExecutiveBrief,
            _ => bail!("Выберите формат email, messenger, actions или brief"),
        })
    }
}

struct Evidence {
    summary: String,
    notes: String,
    digest: String,
    analytics: MeetingAnalytics,
}

impl Evidence {
    fn load(meeting: &Meeting, meta: &MeetingMeta) -> Result<Self> {
        let clean = |text: &str| notes_without_images(&strip_internal(text));
        let summary = clean(&meeting.read_enhanced()?);
        let notes = clean(&meeting.read_notes()?);
        let analytics = MeetingAnalytics::from_transcript(meta, &meeting.read_transcript()?);
        let date = meta.started_at.date_naive();
        let mut owners = BTreeMap::<String, BTreeSet<String>>::new();
        let mut agreed = Vec::new();
        for source in [&summary, &notes] {
            for task in parse_tasks(source, date)
                .into_iter()
                .filter(|t| !t.completed)
            {
                let owner = if task.owner.is_empty() {
                    "Без ответственного".into()
                } else {
                    task.owner
                };
                let mut item = task.text;
                if !task.due_text.is_empty() {
                    write!(item, " (срок {})", task.due_text)?;
                }
                owners.entry(owner).or_default().insert(item);
            }
            for line in decisions(source).lines().map(str::trim) {
                if !line.is_empty() && !line.starts_with('#') && !agreed.iter().any(|s| s == line) {
                    agreed.push(line.to_owned());
                }
            }
        }
        let mut digest = format!("# {} · {date}\n\n## Решения\n", meta.title);
        if agreed.is_empty() {
            digest.push_str("Решения не зафиксированы.\n");
        } else {
            writeln!(digest, "{}", agreed.join("\n"))?;
        }
        digest.push_str("\n## Открытые задачи\n");
        if owners.is_empty() {
            digest.push_str("Нет открытых задач.\n");
        }
        for (owner, tasks) in owners {
            writeln!(digest, "\n### {owner}")?;
            for task in tasks {
                writeln!(digest, "- [ ] {task}")?;
            }
        }
        writeln!(
            digest,
            "\nДлительность {} · Спикеров {} · Реплик {} · Вопросов {}",
            notetaker_core::format_timestamp(analytics.total_duration_ms, '.'),
            analytics.speakers.len(),
            analytics.total_turns,
            analytics.question_count
        )?;
        Ok(Self {
            summary,
            notes,
            digest,
            analytics,
        })
    }
}

pub fn format_offline_action_digest(meeting: &Meeting) -> Result<String> {
    Ok(Evidence::load(meeting, &meeting.read_meta()?)?.digest)
}

// Recheck the current mode before every compression, retry and final request.
struct GuardedProvider<'a> {
    meeting: &'a Meeting,
    provider: &'a dyn Provider,
}

impl Provider for GuardedProvider<'_> {
    fn config(&self) -> &ProviderConfig {
        self.provider.config()
    }
    fn is_cancelled(&self) -> bool {
        self.provider.is_cancelled()
    }
    fn complete(
        &self,
        request: &CompletionRequest,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String> {
        self.provider.complete_checked(request, on_text, &|| {
            self.config().validate(self.meeting.read_meta()?.mode)?;
            Ok(())
        })
    }
}

pub fn generate_followup(
    meeting: &Meeting,
    kind: FollowUpKind,
    provider: &dyn Provider,
) -> Result<String> {
    let format = match kind {
        FollowUpKind::ActionDigest => return format_offline_action_digest(meeting),
        FollowUpKind::Email => {
            "Письмо участникам. Начни с темы, затем приветствие, решения и следующие шаги."
        }
        FollowUpKind::Messenger => {
            "Сообщение для Telegram или Loop, до шести строк. Итог и список действий."
        }
        FollowUpKind::ExecutiveBrief => {
            "Сводка для руководителя до 150 слов. Итог, решения, риски и что требует внимания."
        }
    };
    let meta = meeting.read_meta()?;
    provider.config().validate(meta.mode)?;
    let data = Evidence::load(meeting, &meta)?;
    ensure!(
        !data.summary.trim().is_empty() || !data.notes.trim().is_empty(),
        "Сначала добавьте заметки или создайте конспект"
    );
    let instruction = format!(
        "{format} Верни только черновик на русском. Не выдумывай факты, ответственных и сроки. Не включай внутренние замечания. Статистика речи дана только для контекста."
    );
    let evidence = format!(
        "{}\n## Конспект\n{}\n\n## Заметки\n{}\n\n{}",
        data.digest,
        data.summary,
        data.notes,
        data.analytics.to_markdown()
    );
    let text = compose(
        &instruction,
        &evidence,
        &GuardedProvider { meeting, provider },
        &Cancellation::default(),
    )?;
    let text = strip_internal(&text);
    ensure!(!text.trim().is_empty(), "Модель вернула пустой черновик");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KeySource, ProviderKind};
    use notetaker_core::{Library, Mode};
    use std::sync::Mutex;

    struct Capture {
        config: ProviderConfig,
        prompts: Mutex<Vec<String>>,
        switch_after_request: Option<Meeting>,
    }
    impl Capture {
        fn new() -> Self {
            Self {
                config: ProviderConfig {
                    id: "test".into(),
                    kind: ProviderKind::Openai,
                    base_url: "https://example.org/v1".into(),
                    model: "test".into(),
                    api_key_env: None,
                    key_source: KeySource::Env,
                    context_tokens: 8192,
                },
                prompts: Mutex::default(),
                switch_after_request: None,
            }
        }
    }
    impl Provider for Capture {
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
        fn complete(&self, request: &CompletionRequest, _: &mut dyn FnMut(&str)) -> Result<String> {
            self.prompts.lock().unwrap().push(request.user.clone());
            if let Some(meeting) = &self.switch_after_request {
                meeting.update_meta(|meta| meta.mode = Mode::Local)?;
            }
            Ok("Готово\n[internal] Скрыто".into())
        }
    }

    #[test]
    fn offline_actions_deduplicate_and_skip_completed_and_internal_items() {
        let root = tempfile::tempdir().unwrap();
        let meeting = Library::open(root.path())
            .unwrap()
            .create_meeting(MeetingMeta::new("Релиз", chrono::Utc::now()))
            .unwrap();
        meeting.write_enhanced("## Решения\n- Запускаем\n## Задачи\n- [ ] Тесты - Анна - завтра\n- [x] Макет\n- [ ] План - Анна\n").unwrap();
        meeting
            .write_notes("- [ ] Тесты - Анна - завтра\n- [ ] Печать\n## Внутреннее\n- [ ] Секрет")
            .unwrap();
        let provider = Capture::new();
        let digest = generate_followup(&meeting, FollowUpKind::ActionDigest, &provider).unwrap();
        assert_eq!(digest, format_offline_action_digest(&meeting).unwrap());
        assert!(digest.contains("Запускаем") && digest.contains("Без ответственного"));
        assert_eq!(digest.matches("### Анна").count(), 1);
        assert_eq!(digest.matches("Тесты (срок завтра)").count(), 1);
        assert!(!digest.contains("Макет") && !digest.contains("Секрет"));
        assert!(provider.prompts.lock().unwrap().is_empty());
    }

    #[test]
    fn switching_to_local_during_compression_blocks_the_next_request() {
        let root = tempfile::tempdir().unwrap();
        let mut meta = MeetingMeta::new("Проект", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        let meeting = Library::open(root.path())
            .unwrap()
            .create_meeting(meta)
            .unwrap();
        meeting.write_notes(&"Заметка\n".repeat(3000)).unwrap();
        let mut provider = Capture::new();
        provider.switch_after_request = Some(meeting.clone());
        let error = generate_followup(&meeting, FollowUpKind::Email, &provider).unwrap_err();
        assert!(error.to_string().contains("Local"));
        assert_eq!(provider.prompts.lock().unwrap().len(), 1);
    }

    #[test]
    fn cloud_guard_and_prompt_formats() {
        let root = tempfile::tempdir().unwrap();
        let meeting = Library::open(root.path())
            .unwrap()
            .create_meeting(MeetingMeta::new("Планёрка", chrono::Utc::now()))
            .unwrap();
        meeting.write_notes("Бюджет\n[internal] Секрет").unwrap();
        meeting.write_enhanced("Решили: выпуск в пятницу").unwrap();
        let provider = Capture::new();
        assert!(generate_followup(&meeting, FollowUpKind::Email, &provider).is_err());
        assert!(provider.prompts.lock().unwrap().is_empty());
        meeting.update_meta(|m| m.mode = Mode::Hybrid).unwrap();
        for (kind, expected) in [
            ("email", "Письмо"),
            ("messenger", "Telegram"),
            ("brief", "руководителя"),
        ] {
            let parsed = kind.parse::<FollowUpKind>().unwrap();
            assert_eq!(parsed.as_str(), kind);
            assert_eq!(
                generate_followup(&meeting, parsed, &provider).unwrap(),
                "Готово"
            );
            let prompts = provider.prompts.lock().unwrap();
            let prompt = prompts.last().unwrap();
            for term in [
                expected,
                "Бюджет",
                "выпуск",
                "Статистика встречи",
                "Планёрка",
            ] {
                assert!(prompt.contains(term));
            }
            assert!(!prompt.contains("Секрет"));
        }
        assert_eq!(
            "actions".parse::<FollowUpKind>().unwrap(),
            FollowUpKind::ActionDigest
        );
        assert!("unknown".parse::<FollowUpKind>().is_err());
    }
}
