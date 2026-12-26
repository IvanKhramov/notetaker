use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

const BUILTINS: &[&str] = &[
    "general",
    "one-on-one",
    "client-call",
    "standup",
    "followup-team",
    "followup-client",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateDetail {
    pub id: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub builtin: bool,
    pub path: Option<PathBuf>,
}

impl TemplateDetail {
    fn new(id: &str, template: Template, path: Option<PathBuf>) -> Self {
        Self {
            id: id.into(),
            name: template.name,
            description: template.description,
            body: template.instruction,
            builtin: path.is_none(),
            path,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Template {
    pub name: String,
    pub description: String,
    pub instruction: String,
}

#[derive(Deserialize, Serialize)]
struct Header {
    name: String,
    description: String,
}

fn template_dir(library: &Path) -> Result<PathBuf> {
    let dir = library.join(".templates");
    match dir.symlink_metadata() {
        Ok(meta) => ensure!(meta.is_dir(), "expected a regular .templates directory"),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(dir)
}

fn user_path(library: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        (1..=48).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')),
        "template id must match [a-z0-9_-]{{1,48}}"
    );
    ensure!(
        Template::builtin(id).is_none(),
        "built-in templates are read-only"
    );
    Ok(template_dir(library)?.join(format!("{id}.md")))
}

pub fn list_templates_detailed(library: &Path) -> Result<Vec<TemplateDetail>> {
    // Read the real built-ins even if a legacy file shadows one in Template::load.
    let mut details = BUILTINS
        .iter()
        .map(|id| TemplateDetail::new(id, Template::builtin(id).expect("known built-in"), None))
        .collect::<Vec<_>>();
    let entries = match fs::read_dir(template_dir(library)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(details),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".md"))
            && let Ok(template) = Template::load(library, id)
        {
            details.push(TemplateDetail::new(id, template, Some(entry.path())));
        }
    }
    details[BUILTINS.len()..].sort_by(|a, b| a.id.cmp(&b.id));
    Ok(details)
}

pub fn save_user_template(
    library: &Path,
    id: &str,
    name: &str,
    description: &str,
    body: &str,
) -> Result<TemplateDetail> {
    write_template(library, id, name, description, body, false)
}

fn write_template(
    library: &Path,
    id: &str,
    name: &str,
    description: &str,
    body: &str,
    create_only: bool,
) -> Result<TemplateDetail> {
    let path = user_path(library, id)?;
    ensure!(body.len() <= 64 * 1024, "template body exceeds 64 KiB");
    let header = serde_yaml::to_string(&Header {
        name: name.into(),
        description: description.into(),
    })?;
    let text = format!("---\n{header}---\n{body}\n");
    let template = Template::parse(&text)?;
    let dir = path.parent().context("missing template directory")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new().suffix(".tmp").tempfile_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    if create_only {
        tmp.persist_noclobber(&path)?;
    } else {
        tmp.persist(&path)?;
    }
    Ok(TemplateDetail::new(id, template, Some(path)))
}

pub fn delete_user_template(library: &Path, id: &str) -> Result<()> {
    fs::remove_file(user_path(library, id)?)?;
    Ok(())
}

pub fn duplicate_template(
    library: &Path,
    source_id: &str,
    new_id: &str,
    new_name: &str,
) -> Result<TemplateDetail> {
    let source = match Template::builtin(source_id) {
        Some(template) => template,
        None => {
            // Existing hand-written templates may use uppercase letters.
            Template::validate_name(source_id)?;
            let path = template_dir(library)?.join(format!("{source_id}.md"));
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected a template file"
            );
            Template::load(library, source_id)?
        }
    };
    write_template(
        library,
        new_id,
        new_name,
        &source.description,
        &source.instruction,
        true,
    )
}

impl Template {
    fn validate_name(name: &str) -> Result<()> {
        ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "template name must contain only letters, digits, '-' or '_'"
        );
        Ok(())
    }

    /// User templates take precedence over built-ins; name is a filename stem.
    pub fn load(library: &Path, name: &str) -> Result<Self> {
        Self::validate_name(name)?;
        let path = library.join(".templates").join(format!("{name}.md"));
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::builtin(name).context("unknown template; expected general, one-on-one, client-call, standup or .templates/<name>.md")
            }
            Err(error) => Err(error).context("cannot read user template"),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.replace("\r\n", "\n");
        let text = text
            .strip_prefix("---\n")
            .context("template must start with YAML frontmatter")?;
        let Some((header, body)) = text.split_once("\n---\n") else {
            bail!("template has no closing frontmatter delimiter");
        };
        let header: Header =
            serde_yaml::from_str(header).context("invalid template frontmatter")?;
        ensure!(
            !header.name.trim().is_empty()
                && !header.description.trim().is_empty()
                && !body.trim().is_empty(),
            "template name, description and instruction must not be empty"
        );
        Ok(Self {
            name: header.name,
            description: header.description,
            instruction: body.trim().to_owned(),
        })
    }

    pub fn builtin(name: &str) -> Option<Self> {
        let (display_name, description, instruction) = match name {
            "followup-team" => (
                name,
                "Сообщение в команду",
                "Напиши короткое сообщение в команду на русском. Только решения и следующие действия: задача, ответственный, срок. Без вступления, благодарностей и воды. Не выдумывай отсутствующие сроки и имена.",
            ),
            "followup-client" => (
                name,
                "Сообщение клиенту",
                "Напиши короткое сообщение клиенту на русском. Только согласованные решения, действия, ответственные и сроки. Исключи внутренние замечания, оценки, внутренние обсуждения и строки с пометкой internal или внутреннее. Без воды и выдуманных обязательств.",
            ),
            "general" => (
                "Общий",
                "General meeting notes",
                "Для русского транскрипта используй заголовки: Кратко, Обсуждение, Решения, Задачи, Открытые вопросы. Только для английского транскрипта: Summary, Discussion, Decisions, Action items, Open questions. Сохраняй пользовательский план. Ответственных и сроки включай только из данных встречи.",
            ),
            "one-on-one" => (
                "Один на один",
                "One-on-one conversation",
                "Для русского транскрипта используй заголовки: Как дела, Обсуждение, Обратная связь, Развитие и поддержка, Задачи. Только для английского транскрипта: Check-in, Discussion, Feedback, Growth and support, Next steps. Сохраняй повестку пользователя и различай обязательства участников.",
            ),
            "client-call" => (
                "Звонок с клиентом",
                "Client conversation",
                "Для русского транскрипта используй заголовки: Цели клиента, Требования и ограничения, Обсуждение, Решения, Открытые вопросы, Задачи. Только для английского транскрипта: Client goals, Requirements and constraints, Discussion, Decisions, Open questions, Next steps. Различай запросы и согласованные обязательства.",
            ),
            "standup" => (
                "Стендап",
                "Daily team standup",
                "Группируй по участникам. Для русского транскрипта используй заголовки: Сделано, Планы, Блокеры, Задачи. Только для английского транскрипта: Progress, Plans, Blockers, Follow-ups. Сохраняй приоритеты пользователя, не выдумывай имена.",
            ),
            _ => return None,
        };
        Some(Self {
            name: display_name.into(),
            description: description.into(),
            instruction: if name.starts_with("followup-") {
                instruction.into()
            } else {
                format!(
                    "{instruction} Если есть пользовательские закладки, добавь раздел «Важные моменты» с метками времени и контекстом. Write the notes in the transcript language, Russian by default. Format every action item as `- [ ] Задача - Ответственный - срок` (translate labels into the transcript language). If an owner or deadline is missing, use `не указан` in that field; never invent them."
                )
            },
        })
    }
}

#[cfg(test)]
mod heading_tests {
    #[test]
    fn display_names_do_not_replace_ids_or_user_headers() {
        for (id, name) in [
            ("general", "Общий"),
            ("one-on-one", "Один на один"),
            ("client-call", "Звонок с клиентом"),
            ("standup", "Стендап"),
        ] {
            assert_eq!(super::Template::builtin(id).unwrap().name, name);
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".templates")).unwrap();
        std::fs::write(
            root.path().join(".templates/general.md"),
            "---\nname: Мой обзор\ndescription: Обзор\n---\nСвоя инструкция",
        )
        .unwrap();
        assert_eq!(
            super::Template::load(root.path(), "general").unwrap().name,
            "Мой обзор"
        );
    }
    #[test]
    fn summary_headings_follow_transcript_language() {
        for id in ["general", "one-on-one", "client-call", "standup"] {
            let instruction = super::Template::builtin(id).unwrap().instruction;
            assert!(instruction.contains("Для русского транскрипта"));
            assert!(instruction.contains("Только для английского транскрипта"));
            assert!(instruction.contains("Задачи"));
        }
    }
}

#[cfg(test)]
mod studio_tests {
    use super::*;

    #[test]
    fn round_trip_edit_list_and_delete() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = root.path();
        let builtins = list_templates_detailed(library)?;
        assert_eq!(builtins.len(), BUILTINS.len());
        for item in &builtins {
            assert!(item.builtin && item.path.is_none());
            assert_eq!(item.body, Template::builtin(&item.id).unwrap().instruction);
        }
        let name = "Design: #1\n---\nReview";
        let description = "Quotes: 'yes'\nnext";
        let saved = save_user_template(
            library,
            "my_1-id",
            name,
            description,
            "First\r\n---\r\nSecond",
        )?;
        assert_eq!(saved.path, Some(library.join(".templates/my_1-id.md")));
        assert!(!saved.builtin);
        assert_eq!(saved.body, "First\n---\nSecond");
        let loaded = Template::load(library, &saved.id)?;
        assert_eq!(loaded.name, name);
        assert_eq!(loaded.description, description);
        assert_eq!(loaded.instruction, saved.body);
        assert_eq!(list_templates_detailed(library)?.last(), Some(&saved));
        let edited = save_user_template(library, &saved.id, "New", "Description", "New body")?;
        assert_eq!(list_templates_detailed(library)?.last(), Some(&edited));
        delete_user_template(library, &saved.id)?;
        assert_eq!(list_templates_detailed(library)?, builtins);
        assert_eq!(fs::read_dir(library.join(".templates"))?.count(), 0);
        Ok(())
    }

    #[test]
    fn rejects_invalid_ids_and_reserved_destinations() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = root.path();
        for id in [
            "",
            "..",
            "../out",
            "sub/file",
            "sub\\file",
            "Foo",
            "a.md",
            "а",
            &"a".repeat(49),
        ]
        .into_iter()
        .chain(BUILTINS.iter().copied())
        {
            assert!(
                save_user_template(library, id, "n", "d", "b").is_err(),
                "{id}"
            );
            assert!(delete_user_template(library, id).is_err(), "{id}");
            assert!(
                duplicate_template(library, "general", id, "n").is_err(),
                "{id}"
            );
        }
        assert!(duplicate_template(library, "../out", "valid", "n").is_err());
        assert!(!library.join(".templates").exists());
        let id = "a".repeat(48);
        let body = "я".repeat(32768);
        save_user_template(library, &id, "n", "d", &body)?;
        for invalid in ["", " \t\n", &format!("{body}a")] {
            assert!(save_user_template(library, &id, "n", "d", invalid).is_err());
        }
        assert!(save_user_template(library, &id, " ", "d", "b").is_err());
        assert!(save_user_template(library, &id, "n", " ", "b").is_err());
        assert_eq!(Template::load(library, &id)?.instruction, body);
        Ok(())
    }

    #[test]
    fn duplicates_builtin_and_user_without_clobbering() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = root.path();
        let first = duplicate_template(library, "general", "one", "First")?;
        assert_eq!(
            first.body,
            Template::builtin("general").unwrap().instruction
        );
        assert!(!first.builtin);
        let second = duplicate_template(library, "one", "two", "Second")?;
        assert_eq!(second.name, "Second");
        assert_eq!(second.description, first.description);
        assert_eq!(second.body, first.body);
        assert!(duplicate_template(library, "standup", "two", "Overwrite").is_err());
        assert_eq!(Template::load(library, "two")?.name, "Second");
        fs::rename(
            library.join(".templates/two.md"),
            library.join(".templates/Legacy.md"),
        )?;
        let legacy = duplicate_template(library, "Legacy", "copy", "Copy")?;
        assert_eq!(legacy.body, second.body);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_directory_cannot_redirect_writes_or_deletes() -> Result<()> {
        let library = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        std::os::unix::fs::symlink(outside.path(), library.path().join(".templates"))?;
        fs::write(outside.path().join("file.md"), "original")?;
        assert!(save_user_template(library.path(), "file", "n", "d", "b").is_err());
        assert!(delete_user_template(library.path(), "file").is_err());
        assert_eq!(
            fs::read_to_string(outside.path().join("file.md"))?,
            "original"
        );
        Ok(())
    }
}
