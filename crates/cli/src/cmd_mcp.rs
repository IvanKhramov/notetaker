//! Local MCP server; stdout contains JSON-RPC messages only.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use notetaker_core::{Library, Meeting, Mode};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    library: Option<PathBuf>,
    /// Всегда скрывать встречи Local, независимо от настроек приложения.
    #[arg(long)]
    exclude_local: bool,
    /// Ограничить доступ папкой и её подпапками.
    #[arg(long, value_name = "FOLDER", value_parser = parse_scope)]
    scope_folder: Option<String>,
    /// Разрешить переименование встреч, спикеров и добавление терминов.
    #[arg(long)]
    allow_safe_writes: bool,
    /// Принимать POST /mcp на локальном адресе вместо stdio.
    #[arg(long, value_name = "BIND_ADDR")]
    http: Option<SocketAddr>,
    /// Bearer-токен (по умолчанию генерируется при запуске).
    #[arg(long, requires = "http")]
    http_token: Option<String>,
}
type Preferences = notetaker_core::app_config::AppSettings;
pub fn run(options: Options) -> Result<()> {
    let root = match options.library {
        Some(path) => path,
        None => Preferences::load()?.library,
    };
    let server = Server {
        library: Library::open(root)?,
        exclude_local: options.exclude_local,
        scope_folder: options.scope_folder,
        allow_safe_writes: options.allow_safe_writes,
        preferences: Box::new(Preferences::load),
    };
    if let Some(addr) = options.http {
        return serve_http(&server, addr, options.http_token);
    }
    serve(&server, std::io::stdin().lock(), std::io::stdout().lock())
}

struct Server {
    library: Library,
    exclude_local: bool,
    scope_folder: Option<String>,
    allow_safe_writes: bool,
    preferences: Box<dyn Fn() -> std::io::Result<Preferences>>,
}

#[derive(Debug)]
struct Validation(&'static str);
impl std::fmt::Display for Validation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Validation {}

// Tasks already carry meeting_id. MeetingSummary stores it in meta.id.
// Keep this protocol projection separate from on-disk serialization.
fn project_paths(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(project_paths),
        Value::Object(fields) => {
            if fields.remove("path").is_some()
                && let Some(id) = fields.get("meta").and_then(|meta| meta.get("id")).cloned()
            {
                fields.insert("meeting_id".into(), id);
            }
            fields.values_mut().for_each(project_paths);
        }
        _ => {}
    }
}

fn parse_scope(folder: &str) -> Result<String, &'static str> {
    if folder.contains('\\')
        || folder
            .split('/')
            .any(|p| matches!(p.trim(), "" | "." | ".."))
    {
        return Err("Некорректная папка");
    }
    Ok(folder.to_owned())
}

fn effective_folder(scope: Option<&str>, requested: Option<String>) -> Result<Option<String>> {
    let Some(scope) = scope else {
        return Ok(requested);
    };
    let folder = requested.unwrap_or_else(|| scope.to_owned());
    ensure!(
        parse_scope(&folder).is_ok()
            && (folder == scope
                || folder
                    .strip_prefix(scope)
                    .is_some_and(|tail| tail.starts_with('/'))),
        Validation("Папка недоступна")
    );
    Ok(Some(folder))
}

fn utterance(t: &notetaker_core::Transcript, s: &notetaker_core::Segment) -> Value {
    let seconds = s.start_ms / 1000;
    json!({"speaker_id":s.speaker.0,"speaker":t.speaker_name(&s.speaker.0),"start_ms":s.start_ms,"end_ms":s.end_ms,
        "timestamp":format!("[{:02}:{:02}]", seconds / 60, seconds % 60), "text":s.text})
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 1024 && !label.chars().any(char::is_control)
}

fn append_terms(text: &mut String, terms: Vec<String>) -> Result<()> {
    let mut known: std::collections::BTreeSet<_> = notetaker_core::Vocabulary::parse(text)
        .terms()
        .into_iter()
        .map(|t| t.to_lowercase())
        .collect();
    ensure!(
        (1..=100).contains(&terms.len()),
        Validation("Укажите от 1 до 100 терминов")
    );
    for term in terms {
        let term = term.trim();
        ensure!(
            valid_label(term) && notetaker_core::Vocabulary::parse(term).terms() == [term],
            Validation("Некорректный термин")
        );
        if known.insert(term.to_lowercase()) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(term);
            text.push('\n');
        }
    }
    Ok(())
}

impl Server {
    // Core's people_in_folder filters after identity resolution. Global merges and
    // aliases could reveal a name or email observed only outside this scope.
    fn people(
        &self,
        exclude_local: bool,
        folder: Option<&str>,
    ) -> Result<Vec<notetaker_core::Person>> {
        use notetaker_core::{Person, person_from_name, resolve_people};
        if folder.is_none() {
            return Ok(self.library.people(exclude_local, "", "")?);
        }
        let mut observations = Vec::new();
        let mut observe = |name: &str, address: &str, voice: Option<&str>| {
            let email = address.trim().to_lowercase();
            let email = email.trim_start_matches("mailto:");
            let mut person = Person {
                name: name.trim().into(),
                ..Default::default()
            };
            if !email.is_empty() {
                person.id = format!("email:{email}");
                person.emails.insert(email.into());
                if person.name.is_empty() {
                    person.name = email.into();
                }
            } else if let Some(id) = voice {
                person.id = format!("voice:{id}");
                person.voice_ids.insert(id.into());
            } else {
                observations.extend(person_from_name(name));
                return;
            }
            observations.push(person);
        };
        for (meeting, meta) in self.library.list_meetings_with_meta()? {
            if !notetaker_core::folders::matches_folder(&meta, folder)
                || !self.allowed(&meeting, exclude_local)?
            {
                continue;
            }
            if let Some(event) = meta.calendar_event {
                for a in event.attendees {
                    observe(&a.name, &a.email, None);
                }
            }
            for (_, identity) in meeting.read_transcript()?.speaker_identities() {
                observe(identity.name, "", identity.voice_id);
            }
        }
        self.library.reindex_incremental()?;
        for task in self
            .library
            .list_tasks_in_folder(None, None, exclude_local, folder)?
        {
            for name in [&task.owner, &task.requester] {
                let email = if name
                    .split_once('@')
                    .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
                {
                    name.as_str()
                } else {
                    ""
                };
                observe(name, email, None);
            }
        }
        let mut edits = self.library.read_people_edits()?;
        let keys: std::collections::BTreeSet<_> = observations.iter().map(|p| &p.id).collect();
        edits
            .merges
            .retain(|from, to| keys.contains(from) && keys.contains(to));
        edits.names.clear();
        edits.aliases.clear();
        Ok(resolve_people(observations, &edits))
    }

    fn search_transcripts(
        &self,
        args: Value,
        folder: Option<&str>,
        exclude_local: bool,
    ) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            query: String,
            meeting_id: Option<String>,
            speaker: Option<String>,
            limit: Option<usize>,
            #[serde(default)]
            context: bool,
        }
        let input: Input = serde_json::from_value(args)?;
        ensure!(
            !input.query.trim().is_empty() && input.query.len() <= 16384,
            Validation("Некорректный запрос")
        );
        let query = input.query.trim().to_lowercase();
        let limit = input.limit.unwrap_or(20).min(100);
        let user = notetaker_core::configured_user_name()?;
        let mut hits = Vec::new();
        for meeting in self.library.list_meetings()? {
            if hits.len() == limit {
                break;
            }
            if !self.allowed(&meeting, exclude_local)? {
                continue;
            }
            let meta = meeting.read_meta()?;
            if !notetaker_core::folders::matches_folder(&meta, folder)
                || input
                    .meeting_id
                    .as_ref()
                    .is_some_and(|id| *id != meta.id.to_string())
            {
                continue;
            }
            let mut t = meeting.read_transcript()?;
            t.default_self_name(&user);
            for (i, s) in t.segments.iter().enumerate() {
                if input.speaker.as_ref().is_some_and(|name| {
                    *name != s.speaker.0
                        && name.to_lowercase() != t.speaker_name(&s.speaker.0).to_lowercase()
                }) || !s.text.to_lowercase().contains(&query)
                {
                    continue;
                }
                let mut hit = utterance(&t, s);
                hit["meeting_id"] = json!(meta.id);
                hit["title"] = json!(meta.title);
                hit["date"] = json!(meta.started_at.date_naive());
                hit["segment_offset"] = json!(i);
                if input.context {
                    hit["previous"] =
                        json!(i.checked_sub(1).map(|j| utterance(&t, &t.segments[j])));
                    hit["next"] = json!(t.segments.get(i + 1).map(|s| utterance(&t, s)));
                }
                hits.push(hit);
                if hits.len() == limit {
                    break;
                }
            }
        }
        Ok(Value::Array(hits))
    }

    fn write(
        &self,
        name: &str,
        args: Value,
        folder: Option<&str>,
        exclude_local: bool,
    ) -> Result<Value> {
        if name == "add_vocabulary_terms" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Terms {
                terms: Vec<String>,
            }
            let Terms { terms } = serde_json::from_value(args)?;
            if let Some(folder) = folder {
                ensure!(parse_scope(folder).is_ok(), Validation("Папка недоступна"));
                let mut folders = self.library.load_folders()?;
                append_terms(
                    &mut folders.value.entry(folder.into()).or_default().vocabulary,
                    terms,
                )?;
                self.library
                    .save_folders(&folders.value, folders.revision)?;
            } else {
                let mut current = self.library.load_shared_text("vocabulary.txt")?;
                append_terms(&mut current.value, terms)?;
                self.library.save_shared_text(
                    "vocabulary.txt",
                    &current.value,
                    current.revision,
                )?;
            }
            return Ok(json!({"ok":true}));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Edit {
            id: String,
            title: Option<String>,
            mappings: Option<std::collections::BTreeMap<String, String>>,
        }
        let edit: Edit = serde_json::from_value(args)?;
        for meeting in self.library.list_meetings()? {
            if !self.allowed(&meeting, exclude_local)? {
                continue;
            }
            let meta = meeting.read_meta()?;
            if meta.id.to_string() != edit.id
                || !notetaker_core::folders::matches_folder(&meta, folder)
            {
                continue;
            }
            match (name, edit.title, edit.mappings) {
                ("rename_meeting", Some(title), None) if valid_label(&title) => meeting
                    .update_meta_checked(|current| {
                        if current.id != meta.id
                            || current.title != meta.title
                            || (exclude_local && current.mode == Mode::Local)
                            || !notetaker_core::folders::matches_folder(current, folder)
                        {
                            return Err(notetaker_core::Error::TitleEdit(
                                "Встреча изменилась".into(),
                            ));
                        }
                        current.title = title.trim().into();
                        current.title_source = Some(notetaker_core::TitleSource::User);
                        Ok(())
                    })?,
                ("set_speaker_names", None, Some(names)) if !names.is_empty() => {
                    let mut t = meeting.load_transcript()?;
                    for (id, name) in names {
                        ensure!(
                            valid_label(&name)
                                && t.value.segments.iter().any(|s| s.speaker.0 == id),
                            Validation("Некорректный спикер")
                        );
                        t.value.rename_speaker(&id, &name);
                    }
                    let current = meeting.read_meta()?;
                    ensure!(
                        current.id == meta.id
                            && (!exclude_local || current.mode != Mode::Local)
                            && notetaker_core::folders::matches_folder(&current, folder),
                        Validation("Встреча недоступна")
                    );
                    meeting.save_transcript(&t.value, t.revision)?;
                }
                _ => anyhow::bail!(Validation("Некорректные параметры изменения")),
            }
            return Ok(json!({"ok":true}));
        }
        anyhow::bail!(Validation("Встреча недоступна"))
    }
}

impl Server {
    // Keep the filtered paths paired with their metadata throughout the query.
    // A UUID may also occur in a copy outside the server's scope.
    fn relation_sources(
        &self,
        folder: Option<&str>,
        exclude_local: bool,
    ) -> Result<Vec<(Meeting, notetaker_core::MeetingMeta)>> {
        let mut sources = Vec::new();
        for (meeting, meta) in self.library.list_meetings_with_meta()? {
            if notetaker_core::folders::matches_folder(&meta, folder)
                && (!exclude_local || meta.mode != Mode::Local)
                && self.allowed(&meeting, exclude_local)?
            {
                sources.push((meeting, meta));
            }
        }
        Ok(sources)
    }

    fn allowed(&self, meeting: &Meeting, exclude_local: bool) -> Result<bool> {
        // No arbitrary paths or symlinks outside the configured library.
        let path = meeting.path().canonicalize()?;
        Ok(path.parent() == Some(self.library.root())
            && meeting.validate_source_paths().is_ok()
            && (!exclude_local || meeting.read_meta()?.mode != Mode::Local))
    }
    fn call(&self, name: &str, args: Value) -> Result<Value> {
        let exclude_local = self.exclude_local
            || (self.preferences)().map_or(true, |prefs| prefs.mcp_exclude_local);
        let mut data = self.execute(name, args, exclude_local)?;
        if matches!(
            name,
            "list_tasks" | "get_person" | "get_series" | "get_digest"
        ) {
            project_paths(&mut data);
        }
        Ok(data)
    }
    fn execute(&self, name: &str, mut args: Value, exclude_local: bool) -> Result<Value> {
        if args.is_null() {
            args = json!({});
        }
        ensure!(
            args.is_object(),
            Validation("Аргументы должны быть объектом")
        );
        let folder = args
            .as_object_mut()
            .and_then(|a| a.remove("folder"))
            .filter(|v| !v.is_null())
            .map(serde_json::from_value::<String>)
            .transpose()?;
        let folder = effective_folder(self.scope_folder.as_deref(), folder)?;
        match name {
            "get_related_meetings" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    id: Option<String>,
                    path: Option<PathBuf>,
                    #[serde(default = "five")]
                    limit: usize,
                }
                ensure!(
                    args.get("id").is_some() != args.get("path").is_some(),
                    Validation("Укажите id или path")
                );
                let input: Input = serde_json::from_value(args)?;
                ensure!(
                    (1..=20).contains(&input.limit),
                    Validation("limit от 1 до 20")
                );
                let requested = input
                    .path
                    .and_then(|p| self.library.root().join(p).canonicalize().ok());
                let sources = self.relation_sources(folder.as_deref(), exclude_local)?;
                let mut matches = sources.iter().filter(|(meeting, meta)| {
                    input.id.as_deref() == Some(&meta.id.to_string())
                        || requested.as_deref() == Some(meeting.path())
                });
                let (target, _) = matches
                    .next()
                    .context(Validation("Встреча не найдена или недоступна"))?;
                ensure!(
                    matches.next().is_none(),
                    Validation("Несколько встреч с таким id. Укажите path нужной встречи")
                );
                let path = target.path().to_owned();
                Ok(serde_json::to_value(
                    notetaker_core::relations::find_related_meetings_by_path_in(
                        sources,
                        &path,
                        input.limit,
                    )?,
                )?)
            }
            "topic_timeline" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    query: String,
                    #[serde(default = "twenty")]
                    limit: usize,
                }
                let input: Input = serde_json::from_value(args)?;
                ensure!(
                    !input.query.trim().is_empty() && input.query.len() <= 16384,
                    Validation("Некорректный запрос")
                );
                ensure!(
                    (1..=50).contains(&input.limit),
                    Validation("limit от 1 до 50")
                );
                let sources = self.relation_sources(folder.as_deref(), exclude_local)?;
                Ok(serde_json::to_value(
                    notetaker_core::relations::build_topic_timeline_in(
                        sources,
                        &input.query,
                        input.limit,
                    )?,
                )?)
            }
            "search_transcripts" => self.search_transcripts(args, folder.as_deref(), exclude_local),
            "rename_meeting" | "set_speaker_names" | "add_vocabulary_terms"
                if self.allow_safe_writes =>
            {
                self.write(name, args, folder.as_deref(), exclude_local)
            }
            "list_folders" => {
                ensure!(
                    args == json!({}),
                    Validation("Неизвестные аргументы list_folders")
                );
                let mut names = std::collections::BTreeSet::new();
                for meeting in self.library.list_meetings()? {
                    if !self.allowed(&meeting, exclude_local)? {
                        continue;
                    }
                    let meta = meeting.read_meta()?;
                    if notetaker_core::folders::matches_folder(&meta, folder.as_deref())
                        && let Some(name) = meta.folder
                    {
                        names.insert(name);
                    }
                }
                Ok(json!(names))
            }
            "list_people" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {}
                let _: Input = serde_json::from_value(args)?;
                Ok(serde_json::to_value(
                    self.people(exclude_local, folder.as_deref())?
                        .into_iter()
                        .filter(|p| !p.hidden)
                        .collect::<Vec<_>>(),
                )?)
            }
            "get_person" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    person: String,
                }
                let input: Input = serde_json::from_value(args)?;
                let people: Vec<_> = self
                    .people(exclude_local, folder.as_deref())?
                    .into_iter()
                    .filter(|p| !p.hidden && (p.id == input.person || p.matches(&input.person)))
                    .collect();
                ensure!(
                    people.len() == 1,
                    Validation("Человек не найден или имя неоднозначно")
                );
                Ok(serde_json::to_value(self.library.person_page_in_folder(
                    people.into_iter().next().unwrap(),
                    exclude_local,
                    folder.as_deref(),
                )?)?)
            }
            "get_series" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    meeting: String,
                }
                let input: Input = serde_json::from_value(args)?;
                let requested = PathBuf::from(&input.meeting);
                let requested = if requested.is_absolute() {
                    requested
                } else {
                    self.library.root().join(requested)
                };
                let requested = requested.canonicalize().ok();
                let visible: Vec<_> = self
                    .library
                    .meeting_summaries(exclude_local)?
                    .into_iter()
                    .filter(|m| notetaker_core::folders::matches_folder(&m.meta, folder.as_deref()))
                    .collect();
                let id = visible
                    .iter()
                    .find(|m| {
                        m.meta.id.to_string() == input.meeting
                            || requested.as_deref() == Some(m.path.as_path())
                    })
                    .and_then(|m| m.series_id.clone())
                    .context(Validation("Серия не найдена или недоступна"))?;
                let meetings: Vec<_> = visible
                    .into_iter()
                    .filter(|m| m.series_id.as_ref() == Some(&id))
                    .collect();
                let meta = &meetings[0].meta;
                let title = meta
                    .calendar_event
                    .as_ref()
                    .map_or_else(|| meta.title.clone(), |e| e.title.clone());
                Ok(serde_json::to_value(notetaker_core::Series {
                    id,
                    title,
                    meetings,
                })?)
            }
            "get_digest" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    start: Option<chrono::NaiveDate>,
                    end: Option<chrono::NaiveDate>,
                    #[serde(default)]
                    prev: bool,
                    person: Option<String>,
                    series: Option<String>,
                }
                let input: Input = serde_json::from_value(args)?;
                let period = match (input.start, input.end) {
                    (Some(start), Some(end)) => notetaker_core::DigestPeriod { start, end },
                    (None, None) => {
                        notetaker_core::DigestPeriod::week(chrono::Local::now(), input.prev)
                    }
                    _ => anyhow::bail!(Validation("Укажите start и end вместе")),
                };
                ensure!(
                    period.start < period.end,
                    Validation("Начало периода должно быть раньше конца")
                );
                let person = input
                    .person
                    .map(|name| -> Result<_> {
                        let matches: Vec<_> = self
                            .people(exclude_local, folder.as_deref())?
                            .into_iter()
                            .filter(|p| !p.hidden && (p.id == name || p.matches(&name)))
                            .collect();
                        ensure!(
                            matches.len() == 1,
                            Validation("Человек не найден или имя неоднозначно")
                        );
                        Ok(matches.into_iter().next().unwrap())
                    })
                    .transpose()?;
                let mut digest = self.library.digest(
                    period,
                    &notetaker_core::DigestFilter {
                        person,
                        series_id: input.series,
                        folder: folder.clone(),
                    },
                    &chrono::Local,
                    exclude_local,
                )?;
                if folder.is_some() {
                    // Recompute highlights from scoped observations. Global aliases
                    // must not affect either attribution or display labels.
                    digest.highlights.clear();
                    for p in self
                        .people(exclude_local, folder.as_deref())?
                        .into_iter()
                        .filter(|p| !p.hidden)
                    {
                        let mut items: std::collections::BTreeSet<_> = digest
                            .meetings
                            .iter()
                            .filter(|m| m.has_person(&p))
                            .map(|m| format!("{}: {}", m.meta.title, m.excerpt()))
                            .collect();
                        for task in digest
                            .new_tasks
                            .iter()
                            .chain(&digest.overdue_tasks)
                            .filter(|t| p.matches(&t.owner))
                        {
                            items.insert(format!("Задача: {} ({})", task.text, task.due_text));
                        }
                        if !items.is_empty() {
                            let label = if p.emails.is_empty() {
                                p.name
                            } else {
                                format!(
                                    "{} <{}>",
                                    p.name,
                                    p.emails.into_iter().collect::<Vec<_>>().join(", ")
                                )
                            };
                            digest.highlights.insert(label, items);
                        }
                    }
                    digest.markdown = digest.plain_markdown(&chrono::Local);
                }
                Ok(serde_json::to_value(digest)?)
            }
            "list_tasks" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    status: Option<String>,
                    owner: Option<String>,
                }
                let input: Input = serde_json::from_value(args)?;
                let completed = match input.status.as_deref() {
                    None | Some("all") => None,
                    Some("open") => Some(false),
                    Some("completed") | Some("done") => Some(true),
                    _ => anyhow::bail!(Validation("status: open, completed или all")),
                };
                self.library.reindex_incremental()?;
                Ok(serde_json::to_value(self.library.list_tasks_in_folder(
                    completed,
                    input.owner.as_deref(),
                    exclude_local,
                    folder.as_deref(),
                )?)?)
            }

            "search_meetings" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    query: String,
                    #[serde(default)]
                    mode: notetaker_core::SearchMode,
                    #[serde(default = "ten")]
                    limit: usize,
                }
                let input: Input = serde_json::from_value(args)?;
                ensure!(
                    input.query.len() <= 16_384,
                    Validation("Слишком длинный запрос")
                );
                self.library.reindex_incremental()?;
                let config = notetaker_llm::Config::load().ok();
                let hits = notetaker_llm::search::search(
                    &self.library,
                    &input.query,
                    input.limit.min(100),
                    input.mode,
                    &notetaker_core::SearchFilter {
                        folder: folder.clone(),
                        exclude_local,
                        ..Default::default()
                    },
                    config.as_ref(),
                    true,
                )?
                .hits;
                let available = self.library.list_meetings()?;
                let mut result = Vec::new();
                for hit in hits {
                    if let Some(meeting) = available.iter().find(|m| m.path() == hit.path)
                        && self.allowed(meeting, exclude_local)?
                        && notetaker_core::folders::matches_folder(
                            &meeting.read_meta()?,
                            folder.as_deref(),
                        )
                    {
                        result.push(
                            json!({"id":hit.meeting_id,"title":hit.title,"snippet":hit.snippet,"anchor":hit.anchor,"chunks":hit.chunks}),
                        );
                    }
                }
                Ok(json!(result))
            }
            "list_recent" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    #[serde(default = "ten")]
                    n: usize,
                }
                let input: Input = serde_json::from_value(args)?;
                let mut result = Vec::new();
                for meeting in self.library.list_meetings()? {
                    if !self.allowed(&meeting, exclude_local)? {
                        continue;
                    }
                    let meta = meeting.read_meta()?;
                    if !notetaker_core::folders::matches_folder(&meta, folder.as_deref()) {
                        continue;
                    }
                    result.push((
                        meta.started_at,
                        json!({"id":meta.id,"title":meta.title,"started_at":meta.started_at}),
                    ));
                }
                result.sort_by_key(|(date, _)| std::cmp::Reverse(*date));
                result.truncate(input.n.min(100));
                Ok(json!(
                    result.into_iter().map(|(_, row)| row).collect::<Vec<_>>()
                ))
            }
            "get_meeting" | "get_speaker_timeline" | "get_meeting_analytics" => {
                if name == "get_meeting_analytics" {
                    ensure!(
                        args.as_object().is_some_and(|obj| obj.len() == 1
                            && (args["id"].is_string() || args["path"].is_string())),
                        Validation("Укажите id или path")
                    );
                }
                let timeline_meeting = if name == "get_speaker_timeline" {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct TimelineInput {
                        meeting: String,
                    }
                    let input = TimelineInput::deserialize(&args)?;
                    Some(input.meeting)
                } else {
                    None
                };
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    id: Option<String>,
                    path: Option<PathBuf>,
                    include_transcript: Option<bool>,
                    max_chars: Option<usize>,
                    segment_offset: Option<usize>,
                    segment_limit: Option<usize>,
                    from_ms: Option<u64>,
                    to_ms: Option<u64>,
                }
                let input: Input = if let Some(meeting) = &timeline_meeting {
                    Input {
                        id: Some(meeting.clone()),
                        path: None,
                        include_transcript: None,
                        max_chars: None,
                        segment_offset: None,
                        segment_limit: None,
                        from_ms: None,
                        to_ms: None,
                    }
                } else {
                    serde_json::from_value(args)?
                };
                ensure!(
                    input.id.is_some() != input.path.is_some(),
                    Validation("Укажите id или path")
                );
                let requested_path = input
                    .path
                    .or_else(|| timeline_meeting.map(PathBuf::from))
                    .map(|p| {
                        if p.is_absolute() {
                            p
                        } else {
                            self.library.root().join(p)
                        }
                    })
                    .map(fs::canonicalize)
                    .transpose()
                    .ok()
                    .flatten();
                for meeting in self.library.list_meetings()? {
                    if !self.allowed(&meeting, exclude_local)? {
                        continue;
                    }
                    let meta = meeting.read_meta()?;
                    if !notetaker_core::folders::matches_folder(&meta, folder.as_deref()) {
                        continue;
                    }
                    if input.id.as_deref() == Some(&meta.id.to_string())
                        || requested_path.as_deref() == Some(meeting.path())
                    {
                        // Check privacy again immediately before reading content.
                        ensure!(
                            self.allowed(&meeting, exclude_local)?,
                            Validation("Встреча недоступна")
                        );
                        let limit = |mut text: String| {
                            if let Some(n) = input.max_chars
                                && let Some((end, _)) = text.char_indices().nth(n)
                            {
                                text.truncate(end);
                            }
                            text
                        };
                        let mut data = json!({"meta":meta});
                        if input.include_transcript.unwrap_or(true) {
                            let mut transcript = meeting.read_transcript()?;
                            transcript.default_self_name(&notetaker_core::configured_user_name()?);
                            if name == "get_speaker_timeline" {
                                return Ok(serde_json::to_value(transcript.speaker_timeline())?);
                            }
                            if name == "get_meeting_analytics" {
                                let analytics = notetaker_core::MeetingAnalytics::from_transcript(
                                    &meta,
                                    &transcript,
                                );
                                let chapters = notetaker_core::chapters::chapters_from_transcript(
                                    &meta,
                                    &transcript,
                                    &meeting.read_enhanced()?,
                                );
                                let chapters: Vec<_> = chapters
                                    .iter()
                                    .map(|chapter| {
                                        let mut value = json!(chapter);
                                        value["speaker_count"] = json!(chapter.speakers.len());
                                        value
                                    })
                                    .collect();
                                return Ok(json!({"analytics": analytics, "chapters": chapters}));
                            }
                            if input.segment_offset.is_some()
                                || input.segment_limit.is_some()
                                || input.from_ms.is_some()
                                || input.to_ms.is_some()
                            {
                                let from = input.from_ms.unwrap_or(0);
                                let to = input.to_ms.unwrap_or(u64::MAX);
                                ensure!(from < to, Validation("Неверный интервал времени"));
                                transcript
                                    .segments
                                    .retain(|s| s.start_ms >= from && s.start_ms < to);
                                let total = transcript.segments.len();
                                let offset = input.segment_offset.unwrap_or(0).min(total);
                                let count = input.segment_limit.unwrap_or(100).min(500);
                                ensure!(count > 0, Validation("Некорректный размер страницы"));
                                transcript.segments.drain(..offset);
                                transcript.segments.truncate(count);
                                data["total_segments"] = json!(total);
                                data["has_more"] =
                                    json!(offset + transcript.segments.len() < total);
                                let mut segments = Vec::new();
                                let mut remaining = input.max_chars.unwrap_or(usize::MAX);
                                for segment in &transcript.segments {
                                    let mut row = utterance(&transcript, segment);
                                    let text =
                                        segment.text.chars().take(remaining).collect::<String>();
                                    remaining -= text.chars().count();
                                    row["text"] = json!(text);
                                    segments.push(row);
                                }
                                data["segments"] = json!(segments);
                            }
                            data["transcript"] = json!(limit(transcript.named_text()));
                        }
                        data["notes"] = json!(limit(meeting.read_notes()?));
                        data["summary"] = json!(limit(meeting.read_enhanced()?));
                        return Ok(data);
                    }
                }
                anyhow::bail!(Validation(
                    "Встреча не найдена или недоступна по политике MCP"
                ))
            }
            _ => anyhow::bail!(Validation("Неизвестный инструмент")),
        }
    }
}
fn five() -> usize {
    5
}
fn ten() -> usize {
    10
}
fn twenty() -> usize {
    20
}
fn tools(writes: bool) -> Value {
    let mut result = json!({"tools":[
        {"name":"list_folders","description":"Папки доступных встреч без локальных путей и настроек.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_people","description":"Люди из доступных встреч и задач. Соблюдает фильтр Local.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_person","description":"Встречи, задачи и время речи человека по имени, email или id.","inputSchema":{"type":"object","properties":{"person":{"type":"string"}},"required":["person"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_series","description":"Серия по UUID или пути доступной встречи.","inputSchema":{"type":"object","properties":{"meeting":{"type":"string"}},"required":["meeting"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_related_meetings","description":"Похожие встречи по серии, участникам, папке и темам. Укажите id или path.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":20,"default":5}},"oneOf":[{"required":["id"]},{"required":["path"]}],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"topic_timeline","description":"Упоминания темы от ранних встреч к поздним с фрагментом и числом совпадений.","inputSchema":{"type":"object","properties":{"query":{"type":"string","minLength":1},"limit":{"type":"integer","minimum":1,"maximum":50,"default":20}},"required":["query"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_digest","description":"Дайджест без LLM и записи на диск. Локальные даты start включительно, end исключительно; по умолчанию текущая ISO-неделя.","inputSchema":{"type":"object","properties":{"start":{"type":"string"},"end":{"type":"string"},"prev":{"type":"boolean"},"person":{"type":"string"},"series":{"type":"string"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_tasks","description":"Задачи из конспектов. Соблюдает фильтр Local.","inputSchema":{"type":"object","properties":{"status":{"type":"string","enum":["all","open","completed","done"]},"owner":{"type":"string"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"search_meetings","description":"Поиск встреч: keyword, semantic или hybrid (по умолчанию). Local-встречи скрыты по настройке; удалённые embeddings только для Hybrid.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"mode":{"type":"string","enum":["keyword","semantic","hybrid"],"default":"hybrid"},"limit":{"type":"integer","minimum":0,"maximum":100}},"required":["query"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":true}},
        {"name":"search_transcripts","description":"Поиск подстроки в репликах с таймкодами. context добавляет соседние реплики.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"meeting_id":{"type":"string"},"speaker":{"type":"string"},"context":{"type":"boolean"},"limit":{"type":"integer","minimum":0,"maximum":100,"default":20}},"required":["query"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_meeting","description":"Заметки, конспект и транскрипт с именами. Укажите id или path внутри библиотеки.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"},"include_transcript":{"type":"boolean","default":true},"segment_offset":{"type":"integer","minimum":0},"segment_limit":{"type":"integer","minimum":1,"maximum":500},"from_ms":{"type":"integer","minimum":0},"to_ms":{"type":"integer","minimum":0},"max_chars":{"type":"integer","minimum":0,"description":"Лимит символов отдельно для заметок, конспекта и транскрипта"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_meeting_analytics","description":"Статистика речи и главы встречи без LLM. Укажите id или path внутри библиотеки.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"oneOf":[{"required":["id"]},{"required":["path"]}],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_speaker_timeline","description":"Таймлайн спикеров, суммарное время, доли, реплики и монологи. meeting: UUID или путь внутри библиотеки. Политика Local применяется.","inputSchema":{"type":"object","properties":{"meeting":{"type":"string"}},"required":["meeting"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_recent","description":"Последние доступные встречи.","inputSchema":{"type":"object","properties":{"n":{"type":"integer","minimum":0,"maximum":100}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}
    ]});
    if writes {
        for (name, description, properties, required) in [
            (
                "rename_meeting",
                "Изменить название встречи.",
                json!({"id":{"type":"string"},"title":{"type":"string"}}),
                json!(["id", "title"]),
            ),
            (
                "set_speaker_names",
                "Подтвердить имена по идентификаторам спикеров.",
                json!({"id":{"type":"string"},"mappings":{"type":"object","additionalProperties":{"type":"string"}}}),
                json!(["id", "mappings"]),
            ),
            (
                "add_vocabulary_terms",
                "Добавить термины в словарь папки или библиотеки.",
                json!({"terms":{"type":"array","items":{"type":"string"}}}),
                json!(["terms"]),
            ),
        ] {
            result["tools"].as_array_mut().unwrap().push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false}}));
        }
    }
    for tool in result["tools"].as_array_mut().expect("tool list") {
        tool["inputSchema"]["properties"]["folder"] = json!({"type":["string","null"],"description":"Папка с подпапками; пустая строка - без папки, null - все папки"});
    }
    result
}
fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn handle(server: &Server, request: Value, initialized: &mut bool) -> Option<Value> {
    if request.get("jsonrpc") != Some(&json!("2.0"))
        || !request["method"].is_string()
        || request
            .get("id")
            .is_some_and(|id| !id.is_string() && !id.is_number())
    {
        return Some(error(Value::Null, -32600, "Invalid Request"));
    }
    let method = request["method"].as_str().unwrap();
    let id = request.get("id")?.clone(); // Notifications never produce responses.
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Some(error(id, -32602, "Invalid params"));
    }
    let result = match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|version| ["2024-11-05", "2025-03-26", "2025-06-18"].contains(version))
                .unwrap_or("2025-06-18");
            *initialized = true;
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"notetaker","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(error(id, -32002, "Server not initialized")),
        "tools/list" => tools(server.allow_safe_writes),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "Missing tool name"));
            };
            let schema = tools(server.allow_safe_writes);
            let Some(input) = schema["tools"]
                .as_array()?
                .iter()
                .find(|tool| tool["name"] == name)
            else {
                return Some(error(id, -32602, "Unknown tool"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match server.call(name, args) {
                Ok(data) => {
                    json!({"content":[{"type":"text","text":data.to_string()}],"isError":false})
                }
                Err(error_value) if error_value.is::<serde_json::Error>() => {
                    // Describe the schema without including values from a serde error.
                    let mut reply = error(id, -32602, "Invalid tool arguments");
                    reply["error"]["data"] =
                        json!({"tool":name,"inputSchema":input["inputSchema"]});
                    return Some(reply);
                }
                Err(error_value) if error_value.is::<Validation>() => {
                    let message = error_value.downcast_ref::<Validation>().unwrap().0;
                    json!({"content":[{"type":"text","text":message}],"isError":true})
                }
                // Do not expose filesystem errors or file content in protocol errors.
                Err(_) => {
                    json!({"content":[{"type":"text","text":"Не удалось прочитать встречу: проверьте аргументы, библиотеку и политику Local в настройках MCP."}],"isError":true})
                }
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn serve_http(server: &Server, addr: SocketAddr, token: Option<String>) -> Result<()> {
    ensure!(addr.ip().is_loopback(), "HTTP доступен только на loopback");
    let listener = TcpListener::bind(addr)?;
    let token = token.unwrap_or_else(|| {
        let token = notetaker_cloud::oauth::random_urlsafe(32);
        eprintln!("MCP bearer token: {token}");
        token
    });
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "Некорректный токен"
    );
    eprintln!("MCP http://{}/mcp", listener.local_addr()?);
    for stream in listener.incoming() {
        let mut stream = stream?;
        let timeout = Some(std::time::Duration::from_secs(10));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let (status, body) = http_post(server, &token, &mut BufReader::new(&stream))
            .unwrap_or(("400 Bad Request", String::new()));
        let challenge = if status.starts_with("401") {
            "WWW-Authenticate: Bearer\r\n"
        } else {
            ""
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\n{challenge}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    Ok(())
}

// Stateless Streamable HTTP. A single bounded request per connection, no SSE.
fn http_post(
    server: &Server,
    token: &str,
    input: &mut impl BufRead,
) -> Result<(&'static str, String)> {
    let mut headers = input.take(16384);
    let mut line = String::new();
    headers.read_line(&mut line)?;
    if !matches!(
        line.as_str(),
        "POST /mcp HTTP/1.1\r\n" | "POST /mcp HTTP/1.0\r\n"
    ) {
        return Ok(("405 Method Not Allowed", String::new()));
    }
    let mut authorized = None;
    let mut length = None;
    let mut json_content = false;
    loop {
        line.clear();
        headers.read_line(&mut line)?;
        if line == "\r\n" {
            break;
        }
        ensure!(line.ends_with("\r\n"), "Incomplete headers");
        let (name, value) = line.split_once(':').context("Invalid header")?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "origin" => return Ok(("403 Forbidden", String::new())),
            "transfer-encoding" => anyhow::bail!("Unsupported framing"),
            "authorization" => {
                ensure!(authorized.is_none(), "Duplicate authorization");
                authorized = Some(value.strip_prefix("Bearer ") == Some(token));
            }
            "content-length" => {
                ensure!(length.is_none(), "Duplicate length");
                length = Some(value.parse::<usize>()?);
            }
            "content-type" => {
                json_content = value
                    .split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
            }
            _ => {}
        }
    }
    if authorized != Some(true) {
        return Ok(("401 Unauthorized", String::new()));
    }
    if !json_content {
        return Ok(("415 Unsupported Media Type", String::new()));
    }
    let size = length.context("Missing length")?;
    if size > 1024 * 1024 {
        return Ok(("413 Payload Too Large", String::new()));
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body)?;
    let Ok(request) = serde_json::from_slice(&body) else {
        return Ok((
            "400 Bad Request",
            error(Value::Null, -32700, "Parse error").to_string(),
        ));
    };
    Ok(match handle(server, request, &mut true) {
        Some(reply) => ("200 OK", reply.to_string()),
        None => ("202 Accepted", String::new()),
    })
}

fn serve(server: &Server, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut initialized = false;
    loop {
        let mut line = Vec::new();
        let count =
            std::io::Read::take(&mut input, 1024 * 1024 + 1).read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        let response = if count > 1024 * 1024 {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Some(error(Value::Null, -32600, "MCP request exceeds 1 MiB"))
        } else {
            match serde_json::from_slice(&line) {
                Ok(request) => handle(server, request, &mut initialized),
                Err(_) => Some(error(Value::Null, -32700, "Parse error")),
            }
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use notetaker_core::{Channel, MeetingMeta, Segment, Source, SpeakerId, Transcript};
    use std::io::Cursor;

    #[test]
    fn cli_defaults_to_read_only_stdio_and_validates_scope() {
        use clap::Parser;
        let crate::Command::Mcp(defaults) = crate::Args::try_parse_from(["notetaker", "mcp"])
            .unwrap()
            .command
        else {
            panic!()
        };
        assert!(!defaults.allow_safe_writes);
        assert!(defaults.scope_folder.is_none() && defaults.http.is_none());
        assert!(
            crate::Args::try_parse_from(["notetaker", "mcp", "--scope-folder", "team/../other"])
                .is_err()
        );
        assert!(
            crate::Args::try_parse_from(["notetaker", "mcp", "--http-token", "token"]).is_err()
        );
        let crate::Command::Mcp(options) = crate::Args::try_parse_from([
            "notetaker",
            "mcp",
            "--scope-folder",
            "team/project",
            "--allow-safe-writes",
            "--http",
            "[::1]:8765",
        ])
        .unwrap()
        .command
        else {
            panic!()
        };
        assert!(options.allow_safe_writes);
        assert_eq!(options.scope_folder.as_deref(), Some("team/project"));
        assert!(options.http.unwrap().ip().is_loopback());
    }
    #[test]
    fn scope_and_writes_are_enforced_before_access() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let mut ids = Vec::new();
        for (folder, mode) in [
            ("team/project", Mode::Hybrid),
            ("team-secret", Mode::Hybrid),
            ("team", Mode::Local),
        ] {
            let mut meta = MeetingMeta::new(folder, chrono::Utc::now());
            meta.mode = mode;
            meta.folder = Some(folder.into());
            ids.push(meta.id);
            let meeting = library.create_meeting(meta).unwrap();
            let mut t = Transcript::default();
            t.rename_speaker("s1", folder);
            for (i, text) in ["before", "TARGET", "after"].iter().enumerate() {
                t.segments.push(Segment {
                    id: MeetingMeta::new("", chrono::Utc::now()).id,
                    speaker: SpeakerId("s1".into()),
                    channel: Channel::System,
                    start_ms: 60000 + i as u64 * 1000,
                    end_ms: 61000 + i as u64 * 1000,
                    text: text.to_string(),
                    source: Source::Final,
                    edited: false,
                    lang: None,
                });
            }
            meeting.write_transcript(&t).unwrap();
            meeting
                .write_enhanced(&format!("- [ ] Task - {folder} - завтра\n"))
                .unwrap();
        }
        let mut edits = library.read_people_edits().unwrap();
        edits.merge(
            &notetaker_core::person_from_name("team/project").unwrap(),
            &notetaker_core::person_from_name("team-secret").unwrap(),
        );
        library.write_people_edits(&edits).unwrap();
        let mut server = Server {
            library,
            scope_folder: Some("team".into()),
            exclude_local: true,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        assert_eq!(
            server.call("list_folders", json!({})).unwrap(),
            json!(["team/project"])
        );
        for name in ["list_people", "list_tasks", "list_recent"] {
            let rows = server.call(name, json!({"folder":null})).unwrap();
            assert_eq!(rows.as_array().unwrap().len(), 1);
            assert!(!rows.to_string().contains("team-secret"));
        }
        for (name, args) in [
            ("get_digest", json!({})),
            ("get_series", json!({"meeting":ids[0]})),
            ("get_person", json!({"person":"team/project"})),
        ] {
            let data = server.call(name, args).unwrap().to_string();
            assert!(!data.contains("team-secret"));
        }
        for denied in [
            "team-secret",
            "",
            "team/../team-secret",
            "team/./project",
            "team//project",
            "team\\project",
        ] {
            let err = server
                .call("list_recent", json!({"folder":denied}))
                .unwrap_err();
            assert_eq!(err.to_string(), "Папка недоступна");
        }
        assert!(
            server
                .call("get_person", json!({"person":"team-secret"}))
                .is_err()
        );
        let hits = server
            .call(
                "search_transcripts",
                json!({"query":"target","context":true}),
            )
            .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["meeting_id"], json!(ids[0]));
        assert_eq!(hits[0]["timestamp"], "[01:01]");
        assert_eq!(hits[0]["previous"]["text"], "before");
        assert_eq!(hits[0]["next"]["text"], "after");
        assert_eq!(
            server
                .call(
                    "search_transcripts",
                    json!({"query":"target","speaker":"wrong"})
                )
                .unwrap(),
            json!([])
        );
        let page = server.call("get_meeting",json!({"id":ids[0],"folder":"team/project","from_ms":61000,"to_ms":63000,"segment_limit":1})).unwrap();
        assert_eq!(page["total_segments"], 2);
        assert_eq!(page["segments"][0]["text"], "TARGET");
        assert_eq!(page["has_more"], true);
        let stats = server
            .call(
                "get_meeting_analytics",
                json!({"id":ids[0],"folder":"team/project"}),
            )
            .unwrap();
        assert_eq!(stats["analytics"]["total_words"], 3);
        assert_eq!(stats["analytics"]["speech_duration_ms"], 3000);
        assert_eq!(stats["chapters"][0]["speakers"], json!(["team/project"]));
        assert_eq!(stats["chapters"][0]["speaker_count"], 1);
        assert!(stats.get("transcript").is_none());
        for (meeting, meta) in server.library.list_meetings_with_meta().unwrap() {
            assert_eq!(
                server
                    .call("get_meeting_analytics", json!({"path":meeting.path()}))
                    .is_ok(),
                meta.id == ids[0]
            );
        }
        for args in [
            json!({"path":"../outside"}),
            json!({"id":ids[0],"path":"other"}),
            json!({"id":ids[0],"include_transcript":false}),
            json!({"id":ids[0],"folder":"team-secret"}),
        ] {
            assert!(server.call("get_meeting_analytics", args).is_err());
        }
        let last = server
            .call(
                "get_meeting",
                json!({"id":ids[0],"segment_offset":2,"max_chars":3}),
            )
            .unwrap();
        assert_eq!(last["has_more"], false);
        assert_eq!(last["segments"][0]["text"], "aft");
        assert_eq!(last["transcript"], "tea");
        let rename = |id| json!({"id":id,"title":"Updated"});
        for (name, args) in [
            ("rename_meeting", rename(ids[0])),
            (
                "set_speaker_names",
                json!({"id":ids[0],"mappings":{"s1":"Alice"}}),
            ),
            ("add_vocabulary_terms", json!({"terms":["Rust"]})),
        ] {
            assert!(server.call(name, args).is_err());
            assert!(!tools(false).to_string().contains(name));
            assert!(tools(true).to_string().contains(name));
        }
        server.allow_safe_writes = true;
        for id in &ids[1..] {
            assert!(server.call("rename_meeting", rename(*id)).is_err());
            assert!(
                server
                    .call(
                        "set_speaker_names",
                        json!({"id":id,"mappings":{"s1":"Alice"}})
                    )
                    .is_err()
            );
            assert!(server.call("get_meeting", json!({"id":id})).is_err());
            assert!(
                server
                    .call("get_meeting_analytics", json!({"id":id}))
                    .is_err()
            );
            assert!(
                server
                    .call("get_speaker_timeline", json!({"meeting":id}))
                    .is_err()
            );
        }
        server.call("rename_meeting", rename(ids[0])).unwrap();
        server
            .call(
                "set_speaker_names",
                json!({"id":ids[0],"mappings":{"s1":"Alice"}}),
            )
            .unwrap();
        let hits = server
            .call(
                "search_transcripts",
                json!({"query":"target","speaker":"alice","meeting_id":ids[0]}),
            )
            .unwrap();
        assert_eq!(hits[0]["title"], "Updated");
        assert_eq!(hits[0]["speaker"], "Alice");
        assert!(
            server
                .call(
                    "add_vocabulary_terms",
                    json!({"folder":"team-secret","terms":["Rust"]})
                )
                .is_err()
        );
        server
            .call("add_vocabulary_terms", json!({"terms":["Rust","rust"]}))
            .unwrap();
        assert_eq!(
            server.library.load_folders().unwrap().value["team"].vocabulary,
            "Rust\n"
        );
        assert!(
            server
                .library
                .load_shared_text("vocabulary.txt")
                .unwrap()
                .value
                .is_empty()
        );
    }

    #[test]
    fn http_requires_loopback_and_bearer() {
        let root = tempfile::tempdir().unwrap();
        let server = Server {
            library: Library::open(root.path()).unwrap(),
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        assert!(serve_http(&server, "0.0.0.0:0".parse().unwrap(), None).is_err());
        for (auth, status) in [
            ("", 401),
            ("Authorization: Bearer bad\r\n", 401),
            (
                "Authorization: Bearer ok\r\nOrigin: https://example.org\r\n",
                403,
            ),
            ("Authorization: Bearer ok\r\n", 200),
        ] {
            let body = r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#;
            let req = format!(
                "POST /mcp HTTP/1.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let (code, response) = http_post(&server, "ok", &mut Cursor::new(req)).unwrap();
            assert!(code.starts_with(&status.to_string()));
            assert_eq!(response.contains("list_recent"), status == 200);
        }
    }
    #[test]
    fn related_meetings_require_path_for_duplicate_visible_ids() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = Library::open(root.path())?;
        let create = |title: &str| {
            let mut meta = MeetingMeta::new(title, chrono::Utc::now());
            meta.mode = Mode::Hybrid;
            library.create_meeting(meta)
        };
        let first = create("Redis")?;
        let second = create("Postgres")?;
        let peer = create("Redis Cluster")?;
        let id = first.read_meta()?.id;
        second.update_meta(|m| m.id = id)?;
        let server = Server {
            library,
            scope_folder: None,
            exclude_local: true,
            allow_safe_writes: false,
            preferences: Box::new(|| Ok(Preferences::default())),
        };
        let error = server
            .call("get_related_meetings", json!({"id":id}))
            .unwrap_err();
        assert!(error.is::<Validation>() && error.to_string().contains("path"));
        let rows = server.call("get_related_meetings", json!({"path":first.path()}))?;
        assert_eq!(rows[0]["id"], json!(peer.read_meta()?.id));
        assert_eq!(
            server.call("get_related_meetings", json!({"path":second.path()}))?,
            json!([])
        );
        second.update_meta(|m| m.mode = Mode::Local)?;
        // Excluding the copy also changes IDF. Compare within the same scope.
        assert_eq!(
            server.call("get_related_meetings", json!({"id":id}))?,
            server.call("get_related_meetings", json!({"path":first.path()}))?
        );
        Ok(())
    }

    #[test]
    fn relation_tools_filter_before_scoring_matching_and_limiting() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = Library::open(root.path())?;
        let create = |title: &str, folder: &str, mode: Mode| -> Result<Meeting> {
            let mut meta = MeetingMeta::new(title, chrono::Utc::now());
            meta.mode = mode;
            meta.folder = Some(folder.into());
            let meeting = library.create_meeting(meta)?;
            meeting.write_notes("релиз")?;
            Ok(meeting)
        };
        let target = create("Проект", "team", Mode::Hybrid)?;
        let id = target.read_meta()?.id;
        let peer = create("План", "team/app", Mode::Hybrid)?;
        let peer_id = peer.read_meta()?.id;
        let server = Server {
            library: library.clone(),
            scope_folder: Some("team".into()),
            exclude_local: false,
            allow_safe_writes: false,
            preferences: Box::new(|| {
                Ok(Preferences {
                    mcp_exclude_local: true,
                    ..Default::default()
                })
            }),
        };
        let related = server.call("get_related_meetings", json!({"id":id}))?;
        assert_eq!(related.as_array().unwrap().len(), 1);
        assert_eq!(related[0]["id"], json!(peer_id));
        let timeline = server.call("topic_timeline", json!({"query":"релиз"}))?;
        assert_eq!(timeline.as_array().unwrap().len(), 2);
        let local = create("Проект Local", "team/app", Mode::Local)?;
        let outside = create("Проект Outside", "team-secret", Mode::Hybrid)?;
        for hidden in [&local, &outside] {
            hidden.update_meta(|m| m.started_at = chrono::DateTime::UNIX_EPOCH)?;
            for args in [
                json!({"id":hidden.read_meta()?.id}),
                json!({"path":hidden.path()}),
            ] {
                assert!(server.call("get_related_meetings", args).is_err());
            }
        }
        // A copied UUID must not make a hidden path readable.
        outside.update_meta(|m| m.id = peer_id)?;
        assert_eq!(
            server.call("get_related_meetings", json!({"path":target.path()}))?,
            related
        );
        assert_eq!(
            server.call("get_related_meetings", json!({"id":id,"limit":1}))?,
            related
        );
        assert_eq!(
            server.call("topic_timeline", json!({"query":"релиз","folder":null}))?,
            timeline
        );
        let narrow = server.call(
            "topic_timeline",
            json!({"query":"релиз","folder":"team/app","limit":1}),
        )?;
        assert_eq!(narrow, json!([timeline[1]]));
        assert!(
            server
                .call(
                    "topic_timeline",
                    json!({"query":"релиз","folder":"team-secret"})
                )
                .is_err()
        );
        assert!(
            server
                .call("get_related_meetings", json!({"id":id,"folder":"team/app"}))
                .is_err()
        );
        peer.update_meta(|m| m.mode = Mode::Local)?;
        assert_eq!(
            server.call("get_related_meetings", json!({"id":id}))?,
            json!([])
        );
        assert_eq!(
            server.call("topic_timeline", json!({"query":"релиз"}))?,
            json!([timeline[0]])
        );
        Ok(())
    }

    #[test]
    fn relation_tools_publish_and_enforce_read_only_schemas() -> Result<()> {
        let root = tempfile::tempdir()?;
        let library = Library::open(root.path())?;
        let mut meta = MeetingMeta::new("Релиз", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        let id = meta.id;
        let meeting = library.create_meeting(meta)?;
        let server = Server {
            library,
            scope_folder: None,
            exclude_local: true,
            allow_safe_writes: false,
            preferences: Box::new(|| Ok(Preferences::default())),
        };
        let tools = tools(false);
        for (name, args, default, max) in [
            ("get_related_meetings", json!({"id":id}), 5, 20),
            ("topic_timeline", json!({"query":"Релиз"}), 20, 50),
        ] {
            let tool = tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            assert_eq!(
                tool["annotations"],
                json!({"readOnlyHint":true,"openWorldHint":false})
            );
            assert_eq!(
                tool["inputSchema"]["properties"]["limit"],
                json!({"type":"integer","minimum":1,"maximum":max,"default":default})
            );
            for limit in [0, 1, max, max + 1] {
                let mut input = args.clone();
                input["limit"] = json!(limit);
                assert_eq!(server.call(name, input).is_ok(), (1..=max).contains(&limit));
            }
            let mut extra = args;
            extra["exclude_local"] = json!(false);
            assert!(server.call(name, extra).is_err());
        }
        assert!(server.call("get_related_meetings", json!({})).is_err());
        assert!(
            server
                .call(
                    "get_related_meetings",
                    json!({"id":id,"path":meeting.path()})
                )
                .is_err()
        );
        assert!(
            server
                .call("topic_timeline", json!({"query":"  "}))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn policy_reloads_per_call_and_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let mut meta = MeetingMeta::new("Private", chrono::Utc::now());
        meta.folder = Some("secret".into());
        let id = meta.id;
        library
            .create_meeting(meta)
            .unwrap()
            .write_notes("Привет")
            .unwrap();
        let path = root.path().join("prefs.toml");
        let prefs = path.clone();
        let server = Server {
            library,
            exclude_local: false,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(move || {
                toml::from_str(&fs::read_to_string(&prefs)?).map_err(std::io::Error::other)
            }),
        };
        for (value, visible) in [
            ("false", true),
            ("true", false),
            ("false", true),
            ("!", false),
        ] {
            fs::write(&path, format!("mcp_exclude_local={value}")).unwrap();
            let folders = server.call("list_folders", json!({"folder":null})).unwrap();
            assert_eq!(
                folders,
                if visible {
                    json!(["secret"])
                } else {
                    json!([])
                }
            );
            let data = server.call(
                "get_meeting",
                json!({"id":id,"include_transcript":false,"max_chars":3}),
            );
            assert_eq!(data.is_ok(), visible);
            assert_eq!(
                server
                    .call("get_related_meetings", json!({"id":id}))
                    .is_ok(),
                visible
            );
            assert_eq!(
                server
                    .call("topic_timeline", json!({"query":"Привет"}))
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                usize::from(visible)
            );
            assert_eq!(
                server
                    .call("get_meeting_analytics", json!({"id":id}))
                    .is_ok(),
                visible
            );
            if let Ok(data) = data {
                assert_eq!(data["notes"], "При");
                assert!(data.get("transcript").is_none());
            }
        }
        let mut input = "X".repeat(1024 * 1024 + 100);
        input.push('\n');
        for request in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_folders","arguments":null}}),
            json!({"jsonrpc":"2.0","id":null,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_meeting","arguments":{}}}),
        ] {
            input += &format!("{request}\n");
        }
        let mut output = Vec::new();
        serve(&server, Cursor::new(input), &mut output).unwrap();
        let replies: Vec<Value> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies[0]["error"]["code"], -32600);
        assert_eq!(replies[2]["result"]["isError"], false);
        assert_eq!(replies[3]["error"]["code"], -32600);
        assert_eq!(
            replies[4]["result"]["content"][0]["text"],
            "Укажите id или path"
        );
    }
    #[test]
    fn search_modes_default_hybrid_and_reject_unknown_modes() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let mut meta = MeetingMeta::new("Бюджет", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        library
            .create_meeting(meta)
            .unwrap()
            .write_notes("Расходы команды")
            .unwrap();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        for mode in [None, Some("keyword"), Some("semantic"), Some("hybrid")] {
            let mut args = json!({"query":"Расходы"});
            if let Some(mode) = mode {
                args["mode"] = json!(mode);
            }
            let hits = server.call("search_meetings", args).unwrap();
            assert_eq!(hits.as_array().unwrap().len(), 1);
            assert!(hits[0].get("anchor").is_some());
        }
        assert!(
            server
                .call(
                    "search_meetings",
                    json!({"query":"Расходы","mode":"unsafe"})
                )
                .is_err()
        );
    }
    #[test]
    fn people_series_and_digest_recheck_privacy_without_reusing_saved_digest() {
        use notetaker_core::calendar::{Attendee, EventLink};
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let now = chrono::Utc::now();
        let mut meta = MeetingMeta::new("SECRET", now);
        meta.calendar_event = Some(EventLink {
            uid: "private-series".into(),
            title: "SECRET".into(),
            attendees: vec![Attendee {
                name: "SECRET PERSON".into(),
                email: "secret@example.org".into(),
            }],
            call_url: None,
        });
        let meeting = library.create_meeting(meta).unwrap();
        meeting
            .write_enhanced("## Решения\nSECRET\n- [ ] SECRET TASK - SECRET PERSON - сегодня")
            .unwrap();
        library.reindex_full().unwrap();
        std::fs::create_dir(root.path().join(".digests")).unwrap();
        std::fs::write(
            root.path().join(".digests/private.md"),
            "SECRET CACHED DIGEST",
        )
        .unwrap();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        for tool in ["list_people", "get_digest"] {
            assert!(
                !server
                    .call(tool, json!({}))
                    .unwrap()
                    .to_string()
                    .contains("SECRET")
            );
        }
        assert!(
            server
                .call("get_person", json!({"person":"secret@example.org"}))
                .is_err()
        );
        assert!(
            server
                .call("get_series", json!({"meeting":meeting.path()}))
                .is_err()
        );
        let mut meta = meeting.read_meta().unwrap();
        meta.mode = Mode::Hybrid;
        meeting.write_meta(&meta).unwrap();
        assert_eq!(
            server
                .call("list_people", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            server
                .call("get_person", json!({"person":"secret@example.org"}))
                .unwrap()
                .to_string()
                .contains("SECRET")
        );
        assert!(
            server
                .call("get_series", json!({"meeting":meta.id}))
                .unwrap()
                .to_string()
                .contains("SECRET")
        );
        for (name, args) in [
            ("get_person", json!({"person":"secret@example.org"})),
            ("get_series", json!({"meeting":meta.id})),
            ("list_tasks", json!({})),
            ("get_digest", json!({})),
        ] {
            let data = server.call(name, args).unwrap().to_string();
            assert!(
                !data.contains("\"path\":") && !data.contains(root.path().to_str().unwrap()),
                "{name}"
            );
            assert!(data.contains("meeting_id"), "{name}");
        }
        meta.mode = Mode::Local;
        meeting.write_meta(&meta).unwrap();
        assert!(server.library.people(true, "", "").unwrap().is_empty());
        assert!(
            !server
                .call("get_digest", json!({}))
                .unwrap()
                .to_string()
                .contains("SECRET")
        );
    }
    #[test]
    fn people_merges_do_not_reveal_local_identity_keys_or_aliases() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let local = library
            .create_meeting(MeetingMeta::new("SECRET", chrono::Utc::now()))
            .unwrap();
        let mut transcript = local.read_transcript().unwrap();
        transcript.rename_speaker("s1", "SECRET PERSON");
        local.write_transcript(&transcript).unwrap();
        let mut meta = MeetingMeta::new("Public", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        let public = library.create_meeting(meta).unwrap();
        let mut transcript = public.read_transcript().unwrap();
        transcript.rename_speaker("s1", "Public Person");
        public.write_transcript(&transcript).unwrap();
        let people = library.people(false, "", "").unwrap();
        let private_person = people.iter().find(|p| p.name == "SECRET PERSON").unwrap();
        let public_person = people.iter().find(|p| p.name == "Public Person").unwrap();
        let mut edits = library.read_people_edits().unwrap();
        edits.merge(public_person, private_person);
        library.write_people_edits(&edits).unwrap();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        assert!(
            !server
                .call("list_people", json!({}))
                .unwrap()
                .to_string()
                .to_lowercase()
                .contains("secret")
        );
        assert!(
            !server
                .call("get_person", json!({"person":"Public Person"}))
                .unwrap()
                .to_string()
                .to_lowercase()
                .contains("secret")
        );
        let mut edits = server.library.read_people_edits().unwrap();
        edits.merge(private_person, public_person);
        server.library.write_people_edits(&edits).unwrap();
        assert!(
            !server
                .call("list_people", json!({}))
                .unwrap()
                .to_string()
                .to_lowercase()
                .contains("secret")
        );
    }
    #[test]
    fn tasks_recheck_source_privacy() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new(
                "Secret",
                chrono::Utc::now(),
            ))
            .unwrap();
        meeting
            .write_enhanced("- [ ] Secret task - Иван - завтра")
            .unwrap();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        assert_eq!(server.call("list_tasks", json!({})).unwrap(), json!([]));
        let mut meta = meeting.read_meta().unwrap();
        meta.mode = Mode::Hybrid;
        meeting.write_meta(&meta).unwrap();
        assert_eq!(
            server
                .call("list_tasks", json!({"status":"open","owner":"иван"}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let response = handle(&server, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_tasks","arguments":{"status":"open"}}}), &mut true).unwrap();
        assert_eq!(response["result"]["isError"], false);
        meta.mode = Mode::Local;
        meeting.write_meta(&meta).unwrap();
        assert!(
            server
                .library
                .list_tasks(None, None, true)
                .unwrap()
                .is_empty()
        );
        assert!(
            server
                .call("list_tasks", json!({"status":"invalid"}))
                .is_err()
        );
    }
    #[cfg(unix)]
    #[test]
    fn all_tools_refuse_sources_linked_outside_the_specific_meeting() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let local = library
            .create_meeting(MeetingMeta::new("SECRET", chrono::Utc::now()))
            .unwrap();
        local.write_notes("privateword").unwrap();
        let mut meta = MeetingMeta::new("Hybrid", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        let public = library.create_meeting(meta).unwrap();
        public.write_notes("publicword").unwrap();
        let id = public.read_meta().unwrap().id.to_string();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        // Start with cached content, then replace each source independently.
        for name in ["notes.md", "enhanced.md", "transcript.json", "meta.yaml"] {
            server.library.reindex_full().unwrap();
            let path = public.path().join(name);
            let original = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            symlink(local.path().join(name), &path).unwrap();
            assert!(
                server
                    .call("get_related_meetings", json!({"id":id}))
                    .is_err()
            );
            assert_eq!(
                server
                    .call("topic_timeline", json!({"query":"word"}))
                    .unwrap(),
                json!([]),
                "{name}"
            );
            assert!(
                server.call("get_meeting", json!({"id":id})).is_err(),
                "{name}"
            );
            assert!(
                server
                    .call("get_speaker_timeline", json!({"meeting":id}))
                    .is_err(),
                "{name}"
            );
            assert_eq!(
                server.call("list_recent", json!({})).unwrap(),
                json!([]),
                "{name}"
            );
            assert_eq!(
                server
                    .call("search_meetings", json!({"query":"privateword publicword"}))
                    .unwrap(),
                json!([]),
                "{name}"
            );
            assert!(
                server
                    .library
                    .retrieve("privateword publicword", 10, true)
                    .unwrap()
                    .is_empty()
            );
            fs::remove_file(path).unwrap();
            fs::write(public.path().join(name), original).unwrap();
        }
        let secret = root.path().join("voices.json");
        fs::write(&secret, "privateword").unwrap();
        fs::remove_file(public.path().join("notes.md")).unwrap();
        symlink(secret, public.path().join("notes.md")).unwrap();
        assert!(public.read_notes().is_err());
        assert!(server.call("get_meeting", json!({"id":id})).is_err());
        assert!(
            server
                .call("get_meeting_analytics", json!({"id":id}))
                .is_err()
        );
        server.library.reindex_full().unwrap();
        assert!(
            server
                .library
                .search("privateword", 10)
                .unwrap()
                .iter()
                .all(|hit| hit.path == local.path())
        );
    }

    #[test]
    fn json_rpc_roundtrip_and_privacy_for_all_tools() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let now = chrono::Utc::now();
        let local = library
            .create_meeting(MeetingMeta::new("SECRET", now))
            .unwrap();
        local.write_notes("секрет Kubernetes").unwrap();
        let mut meta = MeetingMeta::new("План", now);
        meta.mode = Mode::Hybrid;
        let public = library.create_meeting(meta).unwrap();
        public.write_notes("Kubernetes").unwrap();
        let mut transcript = Transcript::default();
        transcript.rename_speaker("s1", "Иван");
        transcript.segments.push(Segment {
            id: public.read_meta().unwrap().id,
            speaker: SpeakerId("s1".into()),
            channel: Channel::System,
            start_ms: 0,
            end_ms: 1000,
            text: "Готово".into(),
            source: Source::Final,
            edited: false,
            lang: None,
        });
        public.write_transcript(&transcript).unwrap();
        let id = public.read_meta().unwrap().id;
        let hidden = local.read_meta().unwrap().id;
        let privacy_server = Server {
            library: library.clone(),
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        let timeline = privacy_server
            .call("get_speaker_timeline", json!({"meeting":id}))
            .unwrap();
        assert_eq!(timeline["speakers"][0]["name"], "Иван");
        assert_eq!(timeline["speakers"][0]["total_ms"], 1000);
        assert!(
            privacy_server
                .call("get_speaker_timeline", json!({"meeting":hidden}))
                .is_err()
        );
        assert!(
            privacy_server
                .call("get_speaker_timeline", json!({"meeting":local.path()}))
                .is_err()
        );
        assert!(
            privacy_server
                .call("get_speaker_timeline", json!({"meeting":"../outside"}))
                .is_err()
        );
        let requests = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_meetings","arguments":{"query":"Kubernetes"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_recent"}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_meeting","arguments":{"id":id}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"get_meeting","arguments":{"id":hidden}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"get_meeting","arguments":{"path":local.path()}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"get_meeting","arguments":{"path":"../outside"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"bad"}),
        ];
        let input = requests
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n{bad}\n";
        let mut output = Vec::new();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        serve(&server, Cursor::new(input), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains("SECRET"));
        let responses: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 10);
        assert_eq!(
            responses[1]["result"]["tools"].as_array().unwrap().len(),
            14
        );
        for response in &responses[2..5] {
            assert_eq!(response["result"]["isError"], false);
        }
        assert!(
            responses[4]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Иван: Готово")
        );
        for response in &responses[5..8] {
            assert_eq!(response["result"]["isError"], true);
        }
        assert_eq!(responses[8]["error"]["code"], -32601);
        assert_eq!(responses[9]["error"]["code"], -32700);
        let server = Server {
            exclude_local: false,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(|| {
                Ok(Preferences {
                    mcp_exclude_local: false,
                    ..Default::default()
                })
            }),
            ..server
        };
        assert!(server.call("get_meeting", json!({"id":hidden})).is_ok());
        assert!(
            server
                .call("get_speaker_timeline", json!({"meeting":hidden}))
                .is_ok()
        );
    }
    #[test]
    fn folder_filters_are_optional_and_apply_to_source_views() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let mut client_id = String::new();
        let mut other_id = String::new();
        for folder in ["client", "other"] {
            let mut meta = MeetingMeta::new(folder, chrono::Utc::now());
            meta.mode = Mode::Hybrid;
            meta.folder = Some(folder.into());
            let meeting = library.create_meeting(meta).unwrap();
            meeting
                .write_enhanced(&format!("- [ ] Task - {folder} - завтра\n"))
                .unwrap();
            let mut transcript = meeting.read_transcript().unwrap();
            transcript.rename_speaker("s1", folder);
            meeting.write_transcript(&transcript).unwrap();
            if folder == "client" {
                client_id = meeting.read_meta().unwrap().id.to_string();
            } else {
                other_id = meeting.read_meta().unwrap().id.to_string();
            }
        }
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        assert_eq!(
            server
                .call("list_recent", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let recent = server
            .call("list_recent", json!({"folder":"client"}))
            .unwrap();
        assert_eq!(recent.as_array().unwrap().len(), 1);
        assert_eq!(recent[0]["title"], "client");
        let tasks = server
            .call("list_tasks", json!({"folder":"client"}))
            .unwrap();
        assert_eq!(tasks.as_array().unwrap().len(), 1);
        assert_eq!(tasks[0]["owner"], "client");
        let people = server
            .call("list_people", json!({"folder":"client"}))
            .unwrap();
        assert_eq!(people.as_array().unwrap().len(), 1);
        assert_eq!(people[0]["name"], "client");
        assert!(
            server
                .call("get_meeting", json!({"id":client_id,"folder":"client"}))
                .is_ok()
        );
        assert!(
            server
                .call("get_meeting", json!({"id":other_id,"folder":"client"}))
                .is_err()
        );
        assert!(server.call("list_recent", json!({"folder":42})).is_err());
    }
    #[test]
    fn search_folder_applies_before_limits_and_keeps_local_policy() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        for i in 0..105 {
            let mut meta = MeetingMeta::new(format!("Бюджет {i}"), chrono::Utc::now());
            meta.mode = Mode::Hybrid;
            meta.folder = Some("client-other".into());
            library
                .create_meeting(meta)
                .unwrap()
                .write_notes("бюджет")
                .unwrap();
        }
        let mut meta = MeetingMeta::new("Целевой план", chrono::Utc::now());
        meta.mode = Mode::Hybrid;
        meta.folder = Some("client/project".into());
        let target = library.create_meeting(meta).unwrap();
        target.write_notes("бюджет").unwrap();
        let mut meta = MeetingMeta::new("Бюджет личный", chrono::Utc::now());
        meta.folder = Some("client".into());
        library
            .create_meeting(meta)
            .unwrap()
            .write_notes("бюджет SECRET")
            .unwrap();
        let server = Server {
            library,
            exclude_local: true,
            scope_folder: None,
            allow_safe_writes: false,
            preferences: Box::new(Preferences::load),
        };
        for mode in ["keyword", "semantic", "hybrid"] {
            let hits = server
                .call(
                    "search_meetings",
                    json!({"query":"бюджет", "folder":"client", "mode":mode, "limit":1}),
                )
                .unwrap();
            assert_eq!(hits.as_array().unwrap().len(), 1);
            assert_eq!(hits[0]["id"], target.read_meta().unwrap().id.to_string());
            let hits = server
                .call(
                    "search_meetings",
                    json!({"query":"бюджет", "folder":"", "mode":mode, "limit":1}),
                )
                .unwrap();
            assert!(hits.as_array().unwrap().is_empty());
        }
        assert!(
            server
                .call("search_meetings", json!({"query":"бюджет", "folder":42}))
                .is_err()
        );
        let server = Server {
            scope_folder: Some("client".into()),
            ..server
        };
        for mode in ["keyword", "semantic", "hybrid"] {
            let hits = server
                .call(
                    "search_meetings",
                    json!({"query":"бюджет","limit":1,"mode":mode}),
                )
                .unwrap();
            assert_eq!(hits[0]["id"], target.read_meta().unwrap().id.to_string());
        }
        let schema = tools(server.allow_safe_writes);
        let search = schema["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "search_meetings")
            .unwrap();
        assert_eq!(
            search["inputSchema"]["properties"]["folder"]["type"],
            json!(["string", "null"])
        );
    }
}
