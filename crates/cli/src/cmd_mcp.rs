//! A small read-only MCP stdio server; stdout contains JSON-RPC messages only.
use std::{
    fs,
    io::{BufRead, Write},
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
        preferences: Box::new(Preferences::load),
    };
    serve(&server, std::io::stdin().lock(), std::io::stdout().lock())
}

struct Server {
    library: Library,
    exclude_local: bool,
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

impl Server {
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
        match name {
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
                    self.library
                        .people_in_folder(exclude_local, "", "", folder.as_deref())?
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
                    .library
                    .people_in_folder(exclude_local, "", "", folder.as_deref())?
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
                let series = self
                    .library
                    .series_in_folder(exclude_local, folder.as_deref())?
                    .into_iter()
                    .find(|s| {
                        s.meetings.iter().any(|m| {
                            m.meta.id.to_string() == input.meeting
                                || requested.as_deref() == Some(m.path.as_path())
                        })
                    })
                    .context(Validation("Серия не найдена или недоступна"))?;
                Ok(serde_json::to_value(series)?)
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
                            .library
                            .people_in_folder(exclude_local, "", "", folder.as_deref())?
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
                Ok(serde_json::to_value(self.library.digest(
                    period,
                    &notetaker_core::DigestFilter {
                        person,
                        series_id: input.series,
                        folder: folder.clone(),
                    },
                    &chrono::Local,
                    exclude_local,
                )?)?)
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
                        folder,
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
            "get_meeting" | "get_speaker_timeline" => {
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
                }
                let input: Input = if let Some(meeting) = &timeline_meeting {
                    Input {
                        id: Some(meeting.clone()),
                        path: None,
                        include_transcript: None,
                        max_chars: None,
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
fn ten() -> usize {
    10
}
fn tools() -> Value {
    let mut result = json!({"tools":[
        {"name":"list_folders","description":"Папки доступных встреч без локальных путей и настроек.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_people","description":"Люди из доступных встреч и задач. Соблюдает фильтр Local.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_person","description":"Встречи, задачи и время речи человека по имени, email или id.","inputSchema":{"type":"object","properties":{"person":{"type":"string"}},"required":["person"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_series","description":"Серия по UUID или пути доступной встречи.","inputSchema":{"type":"object","properties":{"meeting":{"type":"string"}},"required":["meeting"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_digest","description":"Дайджест без LLM и записи на диск. Локальные даты start включительно, end исключительно; по умолчанию текущая ISO-неделя.","inputSchema":{"type":"object","properties":{"start":{"type":"string"},"end":{"type":"string"},"prev":{"type":"boolean"},"person":{"type":"string"},"series":{"type":"string"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_tasks","description":"Задачи из конспектов. Соблюдает фильтр Local.","inputSchema":{"type":"object","properties":{"status":{"type":"string","enum":["all","open","completed","done"]},"owner":{"type":"string"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"search_meetings","description":"Поиск встреч: keyword, semantic или hybrid (по умолчанию). Local-встречи скрыты по настройке; удалённые embeddings только для Hybrid.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"mode":{"type":"string","enum":["keyword","semantic","hybrid"],"default":"hybrid"},"limit":{"type":"integer","minimum":0,"maximum":100}},"required":["query"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":true}},
        {"name":"get_meeting","description":"Заметки, конспект и транскрипт с именами. Укажите id или path внутри библиотеки.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"},"include_transcript":{"type":"boolean","default":true},"max_chars":{"type":"integer","minimum":0,"description":"Лимит символов отдельно для заметок, конспекта и транскрипта"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"get_speaker_timeline","description":"Таймлайн спикеров, суммарное время, доли, реплики и монологи. meeting: UUID или путь внутри библиотеки. Политика Local применяется.","inputSchema":{"type":"object","properties":{"meeting":{"type":"string"}},"required":["meeting"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}},
        {"name":"list_recent","description":"Последние доступные встречи.","inputSchema":{"type":"object","properties":{"n":{"type":"integer","minimum":0,"maximum":100}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}
    ]});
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
        "tools/list" => tools(),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "Missing tool name"));
            };
            if ![
                "list_folders",
                "list_people",
                "get_person",
                "get_series",
                "get_digest",
                "list_tasks",
                "search_meetings",
                "get_meeting",
                "get_speaker_timeline",
                "list_recent",
            ]
            .contains(&name)
            {
                return Some(error(id, -32602, "Unknown tool"));
            }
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
                    let schema = tools();
                    let input = schema["tools"]
                        .as_array()?
                        .iter()
                        .find(|tool| tool["name"] == name)?;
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
            10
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
        let schema = tools();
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
