//! Action items retain their source line; Markdown remains the source of truth.
use std::path::PathBuf;

use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::{Meeting, Result, Revision};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub meeting_id: uuid::Uuid,
    pub path: PathBuf,
    pub meeting_title: String,
    /// One-based source line; the task index uses enhanced.md.
    pub line: usize,
    pub text: String,
    pub owner: String,
    #[serde(default)]
    pub requester: String,
    pub due_text: String,
    pub due: Option<NaiveDate>,
    pub completed: bool,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    #[serde(skip)]
    pub revision: Revision,
}

impl Task {
    pub fn meeting(&self, library: &crate::Library) -> Result<Meeting> {
        let path = self.path.canonicalize()?;
        if path.parent() != Some(library.root()) {
            return Err(crate::Error::TaskEdit("Встреча вне библиотеки".into()));
        }
        let meeting = Meeting { path };
        meeting.validate_source_paths()?;
        if meeting.read_meta()?.id != self.meeting_id {
            return Err(crate::Error::TaskEdit("Встреча изменилась".into()));
        }
        Ok(meeting)
    }
}

pub fn person_matches(owner: &str, name: &str) -> bool {
    !name.trim().is_empty() && normalize_person(owner) == normalize_person(name)
}
fn normalize_person(value: &str) -> String {
    value
        .trim()
        .trim_start_matches('@')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace('ё', "е")
}

/// Fenced and indented code are ignored; nested list items are accepted.
pub fn parse_tasks(text: &str, date: NaiveDate) -> Vec<Task> {
    parse_task_lines(text, date)
        .into_iter()
        .map(|line| line.task)
        .collect()
}

#[derive(Clone, Debug)]
pub struct TaskLine {
    pub task: Task,
    /// Byte range of the checkbox marker within the original source line.
    pub marker: std::ops::Range<usize>,
}

pub fn parse_task_lines(text: &str, date: NaiveDate) -> Vec<TaskLine> {
    let mut tasks = Vec::new();
    let parser = pulldown_cmark::Parser::new_ext(text, pulldown_cmark::Options::ENABLE_TASKLISTS);
    for (event, range) in parser.into_offset_iter() {
        let pulldown_cmark::Event::TaskListMarker(completed) = event else {
            continue;
        };
        let line_start = text[..range.start].rfind('\n').map_or(0, |index| index + 1);
        let line_end = text[range.end..]
            .find('\n')
            .map_or(text.len(), |index| range.end + index);
        let source = text[line_start..line_end].trim_end_matches('\r');
        let index = text[..line_start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        let body = text[range.end..line_end].trim();
        let (body, issue_url) = if let Some((body, suffix)) = body.rsplit_once(" [Трекер](") {
            if let Some(url) = suffix.strip_suffix(')') {
                (body.trim(), Some(url.to_owned()))
            } else {
                (body, None)
            }
        } else {
            (body, None)
        };
        if body.is_empty() {
            continue;
        }
        // Accept a typographic dash in input without emitting it in our assets.
        let normalized = body.replace(['\u{2013}', '\u{2014}'], "-");
        let mut requester = String::new();
        let normalized = normalized
            .split(" | ")
            .filter(|field| {
                let lower = field.trim().to_lowercase();
                if ["поручил:", "попросил:", "requester:", "assigned by:"]
                    .iter()
                    .any(|label| lower.starts_with(label))
                {
                    requester = field
                        .split_once(':')
                        .map(|(_, name)| name.trim().to_owned())
                        .unwrap_or_default();
                    false
                } else {
                    true
                }
            })
            .collect::<Vec<_>>()
            .join(" | ");
        let mut fields: Vec<_> = normalized.split(" - ").map(str::trim).collect();
        if fields.len() == 1 {
            fields = normalized.split(" | ").map(str::trim).collect();
        }
        if fields.len() == 1 {
            fields = normalized.split("; ").map(str::trim).collect();
        }
        let (title, owner, due_text) = match fields.as_slice() {
            [title @ .., owner, due] if !title.is_empty() => (
                title.join(" - "),
                clean_field(owner, &["ответственный:", "владелец:", "owner:"]),
                clean_field(due, &["срок:", "deadline:", "due:"]),
            ),
            [first, last] => {
                if resolve_due(last, date).is_some() || last.to_lowercase().starts_with("до ") {
                    (
                        (*first).into(),
                        String::new(),
                        clean_field(last, &["срок:", "due:"]),
                    )
                } else {
                    (
                        (*first).into(),
                        clean_field(last, &["ответственный:", "owner:"]),
                        String::new(),
                    )
                }
            }
            _ => (body.into(), String::new(), String::new()),
        };
        tasks.push(TaskLine {
            marker: range.start - line_start..range.end - line_start,
            task: Task {
                meeting_id: uuid::Uuid::nil(),
                path: PathBuf::new(),
                meeting_title: String::new(),
                line: index + 1,
                text: title,
                owner,
                requester,
                due: resolve_due(&due_text, date),
                due_text,
                completed,
                source: source.into(),
                issue_url,
                revision: Revision::default(),
            },
        });
    }
    tasks
}
fn clean_field(value: &str, prefixes: &[&str]) -> String {
    let unmarked = value.replace(['*', '`'], "");
    let value = unmarked.trim().trim_matches('_').trim();
    let value = value
        .split_once(':')
        .and_then(|(label, rest)| {
            let label = label.trim().trim_matches('_').trim().to_lowercase();
            prefixes
                .iter()
                .any(|prefix| prefix.trim_end_matches(':') == label)
                .then(|| rest.trim().trim_matches('_').trim())
        })
        .unwrap_or(value);
    if [
        "не указан",
        "не указана",
        "не указано",
        "нет",
        "n/a",
        "?",
        "-",
    ]
    .contains(&value.to_lowercase().as_str())
    {
        String::new()
    } else {
        value.into()
    }
}
pub fn resolve_due(value: &str, date: NaiveDate) -> Option<NaiveDate> {
    let lower = value.trim().to_lowercase();
    let value = lower.strip_prefix("до ").unwrap_or(&lower).trim();
    match value {
        "сегодня" => return Some(date),
        "завтра" => return date.checked_add_signed(Duration::days(1)),
        "послезавтра" => return date.checked_add_signed(Duration::days(2)),
        _ => {}
    }
    for format in ["%Y-%m-%d", "%d.%m.%Y", "%d/%m/%Y"] {
        if let Ok(parsed) = NaiveDate::parse_from_str(value, format) {
            return Some(parsed);
        }
    }
    if value.split('.').count() == 2 {
        let (day, month) = value.split_once('.')?;
        let parsed = NaiveDate::from_ymd_opt(date.year(), month.parse().ok()?, day.parse().ok()?)?;
        // A yearless date denotes the next occurrence from the meeting date.
        return if parsed < date {
            NaiveDate::from_ymd_opt(date.year() + 1, parsed.month(), parsed.day())
        } else {
            Some(parsed)
        };
    }
    let weekday = match value.trim_end_matches('.') {
        "пн" | "понедельника" | "понедельник" => 0,
        "вт" | "вторника" | "вторник" => 1,
        "ср" | "среды" | "среду" | "среда" => 2,
        "чт" | "четверга" | "четверг" => 3,
        "пт" | "пятницы" | "пятницу" | "пятница" => 4,
        "сб" | "субботы" | "субботу" | "суббота" => 5,
        "вс" | "воскресенья" | "воскресенье" => 6,
        _ => return None,
    };
    let days = (weekday - i64::from(date.weekday().num_days_from_monday())).rem_euclid(7);
    date.checked_add_signed(Duration::days(days))
}

impl Meeting {
    pub fn link_task_issue(&self, task: &Task, url: &str) -> Result<Revision> {
        if task.line == 0 || task.path != self.path {
            return Err(crate::Error::TaskEdit(
                "Задача относится к другой встрече".into(),
            ));
        }
        if !(url.starts_with("https://") || url.starts_with("http://"))
            || url.contains(['(', ')', '"', '\'', '\\', '<', '>'])
            || url.chars().any(|c| c.is_whitespace() || c.is_control())
            || !url::Url::parse(url).is_ok_and(|parsed| parsed.has_host())
        {
            return Err(crate::Error::TaskEdit("Некорректная ссылка трекера".into()));
        }
        let lock = crate::storage::meeting_lock(&self.path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_guard = crate::storage::lock_meeting_files(&self.path)?;
        let loaded = self.load_enhanced()?;
        if loaded.revision != task.revision
            || self.read_meta()?.id != task.meeting_id
            || loaded.value.lines().nth(task.line - 1) != Some(task.source.as_str())
        {
            return Err(crate::Error::TaskEdit(
                "Задача изменилась; обновите список".into(),
            ));
        }
        if task.issue_url.is_some() {
            return Err(crate::Error::TaskEdit("Задача уже отправлена".into()));
        }
        let mut lines = loaded
            .value
            .split_inclusive('\n')
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let line = &mut lines[task.line - 1];
        let ending = if line.ends_with("\r\n") {
            "\r\n"
        } else if line.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        *line = format!(
            "{} [Трекер]({url}){ending}",
            line.trim_end_matches(['\r', '\n'])
        );
        let revision = crate::storage::checked_write(
            &self.path.join("enhanced.md"),
            lines.concat().as_bytes(),
            task.revision,
        )?;
        self.clean_attachments_after_save();
        Ok(revision)
    }

    pub fn toggle_task(&self, task: &Task, completed: bool) -> Result<Revision> {
        self.toggle_task_source(task, completed, false)
    }
    /// Both document sources use the same revision-checked atomic edit.
    pub fn toggle_task_source(
        &self,
        task: &Task,
        completed: bool,
        notes: bool,
    ) -> Result<Revision> {
        if task.line == 0 || task.path != self.path {
            return Err(crate::Error::TaskEdit(
                "Задача относится к другой встрече".into(),
            ));
        }
        let loaded = if notes {
            self.load_notes()?
        } else {
            self.load_enhanced()?
        };
        if loaded.revision != task.revision {
            return Err(crate::Error::TaskEdit(
                "Документ изменился. Обновите список".into(),
            ));
        }
        let mut text = loaded.value;
        let line_start = text
            .split_inclusive('\n')
            .take(task.line - 1)
            .map(str::len)
            .sum::<usize>();
        let line = text[line_start..]
            .split_inclusive('\n')
            .next()
            .ok_or_else(|| crate::Error::TaskEdit("Строка задачи больше не существует".into()))?;
        if line.trim_end_matches(['\r', '\n']) != task.source {
            return Err(crate::Error::TaskEdit(
                "Задача изменилась. Обновите список".into(),
            ));
        }
        // The marker is the one the parser recognised on this line, not the
        // first bracket pair that looks like one: `[\t]` is a marker too, and
        // the task text may contain `[ ]`.
        let line_end = line_start + line.len();
        let marker =
            pulldown_cmark::Parser::new_ext(&text, pulldown_cmark::Options::ENABLE_TASKLISTS)
                .into_offset_iter()
                .find_map(|(event, range)| {
                    (matches!(event, pulldown_cmark::Event::TaskListMarker(_))
                        && range.start >= line_start
                        && range.end <= line_end)
                        .then_some(range)
                })
                .filter(|range| {
                    text[range.clone()].starts_with('[') && text[range.clone()].ends_with(']')
                })
                .ok_or_else(|| crate::Error::TaskEdit("Нет флажка задачи".into()))?;
        text.replace_range(
            marker.start + 1..marker.end - 1,
            if completed { "x" } else { " " },
        );
        if notes {
            self.save_notes(&text, task.revision)
        } else {
            self.save_enhanced(&text, task.revision)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_document_markers_change_only_their_source_byte() {
        let now = chrono::Utc::now();
        for text in [
            "> - [ ] ![Скриншот](attachments/a.png)\n> - [ ] Проверить",
            "- [ ] Родитель\r\n  - [x] Вложенная 🦀\r\n\r\n1. [ ] Проверить [ ] текст\r\n",
            "- [ ] Повтор\n- [ ] Повтор\n\n> - [X] Ёжик\n\n```md\n- [ ] Код\n```\n",
            "~~~\n- [ ] Код\n\n- [x] Ещё код\n~~~\n\n* [ ] ![图](attachments/b.png)\n",
            // A tab is a valid unchecked marker; the text has its own `[ ]`.
            "- [\t] Проверить [ ] текст\n",
        ] {
            for notes in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let library = crate::Library::open(root.path()).unwrap();
                let meeting = library
                    .create_meeting(crate::MeetingMeta::new("Задачи", now))
                    .unwrap();
                let lines = parse_task_lines(text, now.date_naive());
                assert!(!lines.is_empty());
                assert!(lines.iter().all(|line| !line.task.text.contains("Код")));
                for source in &lines {
                    let loaded = if notes {
                        meeting.write_notes(text).unwrap();
                        meeting.load_notes().unwrap()
                    } else {
                        meeting.write_enhanced(text).unwrap();
                        meeting.load_enhanced().unwrap()
                    };
                    let mut task = source.task.clone();
                    task.path = meeting.path().into();
                    task.revision = loaded.revision;
                    meeting
                        .toggle_task_source(&task, !task.completed, notes)
                        .unwrap();
                    let mut expected = text.to_owned();
                    let offset: usize = text
                        .split_inclusive('\n')
                        .take(task.line - 1)
                        .map(str::len)
                        .sum();
                    let marker = offset + source.marker.start + 1;
                    expected
                        .replace_range(marker..marker + 1, if task.completed { " " } else { "x" });
                    let actual = if notes {
                        meeting.load_notes()
                    } else {
                        meeting.load_enhanced()
                    }
                    .unwrap();
                    assert_eq!(actual.value, expected);
                }
            }
        }
    }

    #[test]
    fn stale_document_toggle_never_writes_or_creates_a_conflict_copy() {
        let root = tempfile::tempdir().unwrap();
        let library = crate::Library::open(root.path()).unwrap();
        let now = chrono::Utc::now();
        let meeting = library
            .create_meeting(crate::MeetingMeta::new("Задачи", now))
            .unwrap();
        meeting
            .write_enhanced("- [ ] Проверить\nДо правки")
            .unwrap();
        let loaded = meeting.load_enhanced().unwrap();
        let mut task = parse_tasks(&loaded.value, now.date_naive()).remove(0);
        task.path = meeting.path().into();
        task.revision = loaded.revision;
        let changed = "- [ ] Проверить\nПосле правки";
        meeting.write_enhanced(changed).unwrap();
        let before: Vec<_> = std::fs::read_dir(meeting.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let error = meeting.toggle_task_source(&task, true, false).unwrap_err();
        assert!(error.to_string().contains("Документ изменился"));
        assert_eq!(meeting.load_enhanced().unwrap().value, changed);
        let after: Vec<_> = std::fs::read_dir(meeting.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn atomic_document_toggle_keeps_body_markers_and_checks_each_source_revision() {
        for notes in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let library = crate::Library::open(root.path()).unwrap();
            let now = chrono::Utc::now();
            let meeting = library
                .create_meeting(crate::MeetingMeta::new("Задачи", now))
                .unwrap();
            let original = "- [x] Проверить [ ] в тексте\nДругая строка\n";
            let loaded = if notes {
                meeting.write_notes(original).unwrap();
                meeting.load_notes().unwrap()
            } else {
                meeting.write_enhanced(original).unwrap();
                meeting.load_enhanced().unwrap()
            };
            let mut task = parse_tasks(&loaded.value, now.date_naive()).remove(0);
            task.path = meeting.path().into();
            task.revision = loaded.revision;
            meeting.toggle_task_source(&task, false, notes).unwrap();
            let actual = if notes {
                meeting.read_notes().unwrap()
            } else {
                meeting.read_enhanced().unwrap()
            };
            assert_eq!(actual, "- [ ] Проверить [ ] в тексте\nДругая строка\n");
            task.source = actual.lines().next().unwrap().into();
            assert!(meeting.toggle_task_source(&task, true, notes).is_err());
            assert_eq!(
                if notes {
                    meeting.read_notes().unwrap()
                } else {
                    meeting.read_enhanced().unwrap()
                },
                actual
            );
            assert!(
                if notes {
                    meeting.read_enhanced().unwrap()
                } else {
                    meeting.read_notes().unwrap()
                }
                .is_empty()
            );
        }
    }
    #[test]
    fn marked_labels_missing_fields_and_unicode_separators() {
        let date = NaiveDate::from_ymd_opt(2026, 10, 27).unwrap();
        let text = "- [ ] Сделать \u{2014} **Ответственный:** Иван \u{2013} **Срок:** _завтра_\n- [ ] Проверить; owner: @Анна; due: до 30.10\n- [ ] Дело - не указан - не указан\n- [ ] Другое - завтра";
        let tasks = parse_tasks(text, date);
        assert_eq!(tasks.len(), 4);
        assert_eq!(tasks[0].owner, "Иван");
        assert_eq!(tasks[0].due, date.succ_opt());
        assert!(person_matches(&tasks[1].owner, "анна"));
        assert!(tasks[2].owner.is_empty());
        assert!(tasks[2].due.is_none());
        assert!(tasks[3].owner.is_empty());
        assert_eq!(tasks[3].due, date.succ_opt());
    }
    #[test]
    fn formats_dates_nesting_and_code() {
        let date = NaiveDate::from_ymd_opt(2026, 10, 27).unwrap();
        let items = parse_tasks(
            "- [ ] Релиз - Иван - до пт\n  * [X] Проверить | Ответственный: Анна | Срок: завтра\n1. [ ] Тест - Игорь - до 30.10\n- [ ] Без срока\n```md\n- [ ] код\n```\n\n    - [ ] тоже код\n~~~\n- [ ] код\n~~~\n- [ ] Год - Я - 2027-01-01\n",
            date,
        );
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].due.unwrap().to_string(), "2026-10-30");
        assert_eq!(items[1].owner, "Анна");
        assert!(items[1].completed);
        assert_eq!(items[1].due.unwrap().to_string(), "2026-10-28");
        assert_eq!(items[2].due, items[0].due);
        assert!(items[3].due.is_none());
        assert_eq!(
            resolve_due("до 02.01", NaiveDate::from_ymd_opt(2026, 12, 31).unwrap())
                .unwrap()
                .year(),
            2027
        );
        assert!(resolve_due("на следующей неделе", date).is_none());
        assert!(person_matches("@Иван Ёлкин", "иван елкин"));
    }
    #[test]
    fn toggle_preserves_lines_and_detects_stale_revision() {
        let dir = tempfile::tempdir().unwrap();
        let lib = crate::Library::open(dir.path()).unwrap();
        let meeting = lib
            .create_meeting(crate::MeetingMeta::new("Test", chrono::Utc::now()))
            .unwrap();
        meeting
            .write_enhanced("# Итоги\r\n- [ ] Дело - Иван - завтра\r\n")
            .unwrap();
        lib.reindex_full().unwrap();
        let task = lib.list_tasks(None, None, false).unwrap().remove(0);
        meeting
            .write_enhanced("# Итоги\r\n- [ ] Дело - Иван - завтра\r\nВнешняя правка\r\n")
            .unwrap();
        assert!(matches!(
            meeting.toggle_task(&task, true),
            Err(crate::Error::TaskEdit(message)) if message.contains("Документ изменился")
        ));
        assert!(meeting.read_enhanced().unwrap().contains("[ ] Дело"));
        lib.reindex_incremental().unwrap();
        let task = lib.list_tasks(None, None, false).unwrap().remove(0);
        meeting.toggle_task(&task, true).unwrap();
        assert!(meeting.read_enhanced().unwrap().contains("[x] Дело"));
        assert!(
            meeting
                .read_enhanced()
                .unwrap()
                .contains("Внешняя правка\r\n")
        );
        assert!(meeting.read_enhanced().unwrap().starts_with("# Итоги\r\n"));
    }
}
