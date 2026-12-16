use std::{fs, path::PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Anchor, Error, Library, Meeting, Mode, Result,
    storage::{atomic_write, lock_meeting_files, meeting_lock, read_bytes, slug},
};

pub const CHAT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatHistoryScope {
    All,
    Folder { name: String },
    Meeting { id: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCitation {
    pub number: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_id: Option<Uuid>,
    pub title: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntry {
    pub id: Uuid,
    pub asked_at: DateTime<Utc>,
    pub question: String,
    pub answer: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub scope: ChatHistoryScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ChatCitation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistory {
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<ChatEntry>,
}

impl Default for ChatHistory {
    fn default() -> Self {
        Self {
            version: CHAT_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

impl ChatHistory {
    pub fn to_markdown(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out = String::from("# Вопросы и ответы\n\n");
        for entry in &self.entries {
            let when = entry.asked_at.format("%Y-%m-%d %H:%M UTC");
            let mut meta = vec![when.to_string()];
            if let Some(provider) = &entry.provider {
                let model = entry
                    .model
                    .as_deref()
                    .filter(|m| !m.is_empty())
                    .map(|m| format!("{provider}/{m}"))
                    .unwrap_or_else(|| provider.clone());
                meta.push(model);
            }
            if let ChatHistoryScope::Folder { name } = &entry.scope {
                meta.push(format!("папка: {name}"));
            }
            out.push_str(&format!(
                "## {} ({})\n\n",
                entry.question.replace(['\r', '\n'], " "),
                meta.join(" · ")
            ));
            out.push_str(entry.answer.trim());
            out.push_str("\n\n");
            if !entry.citations.is_empty() {
                out.push_str("Источники:\n");
                for citation in &entry.citations {
                    out.push_str(&format!(
                        "- [{}] {} ({})\n",
                        citation.number, citation.title, citation.date
                    ));
                }
                out.push('\n');
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisRecord {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub title: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub mode: Mode,
    pub scope: ChatHistoryScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meeting_ids: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub included_sections: Vec<String>,
    pub content: String,
    #[serde(default)]
    pub file_name: String,
}

impl AnalysisRecord {
    pub fn build_file_stem(&self) -> String {
        let ts = self.created_at.format("%Y-%m-%d_%H%M%S");
        let prov = slug(&self.provider);
        let title_slug = slug(&self.title);
        format!("{ts}_{prov}_{title_slug}")
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::from("---\n");
        out.push_str(&format!("id: {}\n", self.id));
        out.push_str(&format!("created_at: {}\n", self.created_at.to_rfc3339()));
        out.push_str(&format!("title: {:?}\n", self.title));
        out.push_str(&format!("provider: {:?}\n", self.provider));
        if !self.model.is_empty() {
            out.push_str(&format!("model: {:?}\n", self.model));
        }
        out.push_str(&format!(
            "mode: {}\n",
            match self.mode {
                Mode::Local => "local",
                Mode::Hybrid => "hybrid",
            }
        ));
        if let Some(preset) = &self.preset {
            out.push_str(&format!("preset: {:?}\n", preset));
        }
        if !self.included_sections.is_empty() {
            out.push_str(&format!(
                "included_sections: [{}]\n",
                self.included_sections.join(", ")
            ));
        }
        out.push_str("---\n\n");
        out.push_str(&format!("# {}\n\n", self.title));
        out.push_str(&format!("> Запрос: {}\n\n", self.prompt.trim()));
        out.push_str(self.content.trim());
        out.push('\n');
        out
    }
}

fn parse_chat(bytes: Option<Vec<u8>>) -> Result<ChatHistory> {
    let Some(bytes) = bytes else {
        return Ok(ChatHistory::default());
    };
    if bytes.is_empty() {
        return Ok(ChatHistory::default());
    }
    let history: ChatHistory = serde_json::from_slice(&bytes)?;
    if history.version != CHAT_SCHEMA_VERSION {
        return Err(Error::UnsupportedVersion(history.version));
    }
    Ok(history)
}

fn save_analysis_in_dir(
    dir: &PathBuf,
    record: &AnalysisRecord,
) -> Result<(PathBuf, AnalysisRecord)> {
    fs::create_dir_all(dir)?;
    let mut stored = record.clone();
    if stored.file_name.trim().is_empty() {
        stored.file_name = format!("{}.md", stored.build_file_stem());
    }
    let md_path = dir.join(&stored.file_name);
    let json_name = stored
        .file_name
        .strip_suffix(".md")
        .unwrap_or(&stored.file_name)
        .to_owned()
        + ".json";
    let json_path = dir.join(json_name);
    atomic_write(&md_path, stored.to_markdown().as_bytes())?;
    atomic_write(&json_path, &serde_json::to_vec_pretty(&stored)?)?;
    Ok((md_path, stored))
}

fn list_analyses_in_dir(dir: &PathBuf) -> Result<Vec<AnalysisRecord>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
            continue;
        }
        if let Ok(bytes) = fs::read(&path)
            && let Ok(record) = serde_json::from_slice::<AnalysisRecord>(&bytes)
        {
            records.push(record);
        }
    }
    records.sort_by_key(|r| (std::cmp::Reverse(r.created_at), r.id));
    Ok(records)
}

impl Meeting {
    pub fn chat_path(&self) -> PathBuf {
        self.path.join("chat.json")
    }

    pub fn analyses_dir(&self) -> PathBuf {
        self.path.join("analyses")
    }

    pub fn read_chat(&self) -> Result<ChatHistory> {
        parse_chat(read_bytes(&self.chat_path())?)
    }

    pub fn append_chat_entry(&self, entry: ChatEntry) -> Result<ChatHistory> {
        let lock = meeting_lock(&self.path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_lock = lock_meeting_files(&self.path)?;
        let mut history = self.read_chat()?;
        history.entries.push(entry);
        let bytes = serde_json::to_vec_pretty(&history)?;
        atomic_write(&self.chat_path(), &bytes)?;
        Ok(history)
    }

    pub fn clear_chat(&self) -> Result<()> {
        let lock = meeting_lock(&self.path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_lock = lock_meeting_files(&self.path)?;
        let path = self.chat_path();
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn save_analysis(&self, record: &AnalysisRecord) -> Result<(PathBuf, AnalysisRecord)> {
        let lock = meeting_lock(&self.path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_lock = lock_meeting_files(&self.path)?;
        save_analysis_in_dir(&self.analyses_dir(), record)
    }

    pub fn list_analyses(&self) -> Result<Vec<AnalysisRecord>> {
        list_analyses_in_dir(&self.analyses_dir())
    }
}

impl Library {
    pub fn global_chat_path(&self) -> PathBuf {
        self.root.join(".notetaker/chats.json")
    }

    pub fn global_analyses_dir(&self) -> PathBuf {
        self.root.join(".notetaker/analyses")
    }

    pub fn read_all_global_chat(&self) -> Result<ChatHistory> {
        parse_chat(read_bytes(&self.global_chat_path())?)
    }

    pub fn read_global_chat(&self, folder: Option<&str>) -> Result<Vec<ChatEntry>> {
        let history = self.read_all_global_chat()?;
        Ok(history
            .entries
            .into_iter()
            .filter(|entry| match (&entry.scope, folder) {
                (ChatHistoryScope::All, None | Some("")) => true,
                (ChatHistoryScope::Folder { name }, Some(wanted)) if !wanted.is_empty() => {
                    name == wanted
                }
                _ => false,
            })
            .collect())
    }

    pub fn append_global_chat(&self, entry: ChatEntry) -> Result<ChatHistory> {
        let dir = self.root.join(".notetaker");
        fs::create_dir_all(&dir)?;
        let lock = meeting_lock(&dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_lock = lock_meeting_files(&dir)?;
        let mut history = self.read_all_global_chat()?;
        history.entries.push(entry);
        let bytes = serde_json::to_vec_pretty(&history)?;
        atomic_write(&self.global_chat_path(), &bytes)?;
        Ok(history)
    }

    pub fn clear_global_chat(&self, folder: Option<&str>) -> Result<()> {
        let dir = self.root.join(".notetaker");
        if !self.global_chat_path().exists() {
            return Ok(());
        }
        let lock = meeting_lock(&dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_lock = lock_meeting_files(&dir)?;
        let mut history = self.read_all_global_chat()?;
        history
            .entries
            .retain(|entry| match (&entry.scope, folder) {
                (ChatHistoryScope::All, None | Some("")) => false,
                (ChatHistoryScope::Folder { name }, Some(wanted)) if !wanted.is_empty() => {
                    name != wanted
                }
                _ => true,
            });
        let bytes = serde_json::to_vec_pretty(&history)?;
        atomic_write(&self.global_chat_path(), &bytes)?;
        Ok(())
    }

    pub fn save_global_analysis(
        &self,
        record: &AnalysisRecord,
    ) -> Result<(PathBuf, AnalysisRecord)> {
        let dir = self.global_analyses_dir();
        fs::create_dir_all(&dir)?;
        let lock = meeting_lock(&dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        save_analysis_in_dir(&dir, record)
    }

    pub fn list_global_analyses(&self) -> Result<Vec<AnalysisRecord>> {
        list_analyses_in_dir(&self.global_analyses_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeetingMeta;

    #[test]
    fn meeting_and_global_chat_persist_and_render_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path()).unwrap();
        let meeting = lib
            .create_meeting(MeetingMeta::new("Архитектура", Utc::now()))
            .unwrap();
        let meta = meeting.read_meta().unwrap();

        let entry = ChatEntry {
            id: Uuid::now_v7(),
            asked_at: Utc::now(),
            question: "Какие сроки согласовали?".into(),
            answer: "Релиз запланирован на пятницу [1].".into(),
            mode: Mode::Hybrid,
            provider: Some("openai".into()),
            model: Some("gpt-4.1".into()),
            scope: ChatHistoryScope::Meeting { id: meta.id },
            citations: vec![ChatCitation {
                number: 1,
                meeting_id: Some(meta.id),
                title: meta.title.clone(),
                date: "16.12.2026".into(),
                anchor: None,
            }],
        };
        let saved = meeting.append_chat_entry(entry).unwrap();
        assert_eq!(saved.entries.len(), 1);
        let reloaded = meeting.read_chat().unwrap();
        assert_eq!(reloaded, saved);
        let md = reloaded.to_markdown();
        assert!(md.contains("Какие сроки согласовали?"));
        assert!(md.contains("openai/gpt-4.1"));
        assert!(md.contains("[1] Архитектура"));

        // Global + folder chats stay isolated by scope.
        let global_entry = ChatEntry {
            id: Uuid::now_v7(),
            asked_at: Utc::now(),
            question: "Общий вопрос".into(),
            answer: "Общий ответ".into(),
            mode: Mode::Hybrid,
            provider: None,
            model: None,
            scope: ChatHistoryScope::All,
            citations: vec![],
        };
        let folder_entry = ChatEntry {
            id: Uuid::now_v7(),
            asked_at: Utc::now(),
            question: "Вопрос по команде".into(),
            answer: "Ответ по команде".into(),
            mode: Mode::Local,
            provider: None,
            model: None,
            scope: ChatHistoryScope::Folder {
                name: "team".into(),
            },
            citations: vec![],
        };
        lib.append_global_chat(global_entry).unwrap();
        lib.append_global_chat(folder_entry).unwrap();
        assert_eq!(lib.read_global_chat(None).unwrap().len(), 1);
        assert_eq!(lib.read_global_chat(Some("team")).unwrap().len(), 1);
        lib.clear_global_chat(Some("team")).unwrap();
        assert_eq!(lib.read_global_chat(Some("team")).unwrap().len(), 0);
        assert_eq!(lib.read_global_chat(None).unwrap().len(), 1);
    }

    #[test]
    fn analysis_records_save_markdown_and_list_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path()).unwrap();
        let meeting = lib
            .create_meeting(MeetingMeta::new("Синк", Utc::now()))
            .unwrap();
        let meta = meeting.read_meta().unwrap();

        let record = AnalysisRecord {
            id: Uuid::now_v7(),
            created_at: Utc::now(),
            title: "Анализ рисков".into(),
            prompt: "Найди скрытые риски и открытые вопросы".into(),
            preset: Some("risks".into()),
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            mode: Mode::Hybrid,
            scope: ChatHistoryScope::Meeting { id: meta.id },
            meeting_ids: vec![meta.id],
            included_sections: vec!["summary".into(), "chat".into()],
            content: "## Риски\n\n- Нет срока по миграции".into(),
            file_name: String::new(),
        };
        let (md_path, stored) = meeting.save_analysis(&record).unwrap();
        assert!(md_path.is_file());
        let md = fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("provider: \"anthropic\""));
        assert!(md.contains("Нет срока по миграции"));
        let listed = meeting.list_analyses().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].file_name, stored.file_name);
    }
}
