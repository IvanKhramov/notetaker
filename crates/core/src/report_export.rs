//! Offline reports. Only generated markup reaches the HTML document, even
//! when a meeting contains raw HTML, attachment references or remote images.
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::{
    Library, Meeting, MeetingMeta, Mode, Result, SpeakerTimeline, export::markdown_text,
    folders::matches_folder, format_timestamp,
};

struct Report {
    meta: MeetingMeta,
    timeline: SpeakerTimeline,
    participants: BTreeSet<String>,
    duration_ms: u64,
    notes: Sections,
}

impl Report {
    fn load(meeting: &Meeting, meta: MeetingMeta) -> Result<Self> {
        let mut transcript = meeting.read_transcript()?;
        transcript.default_self_name(&crate::configured_user_name()?);
        let timeline = transcript.speaker_timeline();
        let participants = meta
            .calendar_event
            .iter()
            .flat_map(|event| &event.attendees)
            .map(|attendee| attendee.label())
            .chain(
                timeline
                    .speakers
                    .iter()
                    .map(|speaker| speaker.name.as_str()),
            )
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        let duration_ms = meta
            .ended_at
            .map(|end| (end - meta.started_at).num_milliseconds().max(0) as u64)
            .unwrap_or(timeline.duration_ms);
        let mut notes = meeting.read_enhanced()?;
        if notes.trim().is_empty() {
            notes = meeting.read_notes()?;
        }
        Ok(Self {
            meta,
            timeline,
            participants,
            duration_ms,
            notes: Sections::parse(&notes),
        })
    }
}

#[derive(Default)]
struct Sections {
    summary: String,
    decisions: String,
    actions: String,
}

impl Sections {
    // Use Markdown offsets so examples in fenced code never become real tasks.
    // Move actionable items instead of duplicating checkboxes in the vault.
    fn parse(source: &str) -> Self {
        let mut notes = Self::default();
        let mut section = &mut notes.summary;
        let mut tasks = String::new();
        let mut in_actions = false;
        let mut cursor = 0;
        for (event, span) in Parser::new_ext(source, Options::ENABLE_TASKLISTS).into_offset_iter() {
            if span.start < cursor {
                continue;
            }
            match event {
                Event::Start(Tag::Heading { .. }) => {
                    section.push_str(&source[cursor..span.start]);
                    let label = source[span.clone()]
                        .trim()
                        .trim_matches(['#', '*', ':', ' '])
                        .to_lowercase();
                    cursor = span.end;
                    in_actions = false;
                    section = match label.as_str() {
                        "решения" | "договорились" | "принятые решения" | "decisions" => {
                            &mut notes.decisions
                        }
                        "задачи"
                        | "поручения"
                        | "следующие шаги"
                        | "action items"
                        | "next steps"
                        | "tasks" => {
                            in_actions = true;
                            &mut notes.actions
                        }
                        _ => {
                            cursor = span.start;
                            &mut notes.summary
                        }
                    };
                }
                Event::Start(Tag::Item) if in_actions => {
                    let item = &source[span.clone()];
                    if let Some((_, text)) = item.split_once([' ', '\t']) {
                        let text = text.trim_start_matches([' ', '\t']);
                        section.push_str(&source[cursor..span.start]);
                        section.push_str("- ");
                        if !["[ ]", "[x]", "[X]"]
                            .iter()
                            .any(|prefix| text.starts_with(prefix))
                        {
                            section.push_str("[ ] ");
                        }
                        cursor = span.end - text.len();
                    }
                }
                Event::TaskListMarker(_) if !in_actions => {
                    let line = source[..span.start].rfind('\n').map_or(0, |n| n + 1);
                    if line < cursor {
                        continue;
                    }
                    section.push_str(&source[cursor..line]);
                    cursor = source[span.end..]
                        .find('\n')
                        .map_or(source.len(), |n| span.end + n + 1);
                    tasks.push_str("- ");
                    tasks.push_str(&source[span.start..cursor]);
                }
                _ => {}
            }
        }
        section.push_str(&source[cursor..]);
        if !notes.actions.is_empty() && !notes.actions.ends_with('\n') {
            notes.actions.push('\n');
        }
        notes.actions.push_str(&tasks);
        notes
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_notes(source: &str) -> String {
    let mut html = String::new();
    for event in Parser::new_ext(source, Options::ENABLE_TASKLISTS) {
        match event {
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                html.push_str(&escape(&text))
            }
            Event::Code(text) => write!(html, "<code>{}</code>", escape(&text)).unwrap(),
            Event::Start(Tag::Heading { level, .. }) => write!(html, "<{level}>").unwrap(),
            Event::End(TagEnd::Heading(level)) => write!(html, "</{level}>").unwrap(),
            Event::Start(Tag::Paragraph) => html.push_str("<p>"),
            Event::End(TagEnd::Paragraph) => html.push_str("</p>"),
            Event::Start(Tag::Strong) => html.push_str("<strong>"),
            Event::End(TagEnd::Strong) => html.push_str("</strong>"),
            Event::Start(Tag::Emphasis) => html.push_str("<em>"),
            Event::End(TagEnd::Emphasis) => html.push_str("</em>"),
            Event::Start(Tag::CodeBlock(_)) => html.push_str("<pre><code>"),
            Event::End(TagEnd::CodeBlock) => html.push_str("</code></pre>"),
            Event::Start(Tag::List(None)) => html.push_str("<ul>"),
            Event::Start(Tag::List(Some(_))) => html.push_str("<ol>"),
            Event::End(TagEnd::List(false)) => html.push_str("</ul>"),
            Event::End(TagEnd::List(true)) => html.push_str("</ol>"),
            Event::Start(Tag::Item) => html.push_str("<li>"),
            Event::End(TagEnd::Item) => html.push_str("</li>"),
            Event::TaskListMarker(true) => {
                html.push_str("<input type=\"checkbox\" disabled checked> ")
            }
            Event::TaskListMarker(false) => html.push_str("<input type=\"checkbox\" disabled> "),
            Event::SoftBreak | Event::HardBreak => html.push_str("<br>"),
            Event::Rule => html.push_str("<hr>"),
            // Keep visible link text and image alt text, discard all destinations.
            _ => {}
        }
    }
    html
}

const STYLE: &str = r#"
* { box-sizing: border-box }
body { margin: 0; background: #f6f4ef; color: #302d28; font: 16px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif }
main { max-width: 52rem; margin: 2rem auto; padding: clamp(1.25rem,5vw,4rem); background: #fffefa; border: 1px solid #e8e3d8; border-radius: 24px; overflow-wrap: anywhere }
header { border-bottom: 1px solid #e8e3d8; padding-bottom: 1.5rem }
header h1 { font: 600 clamp(2rem,5vw,3rem)/1.1 Georgia,serif; letter-spacing: -.035em; margin: .4em 0 }
h2,summary { font-size: 1.2rem; font-weight: 650; margin: 1.6em 0 .5em }
section h1,section h2,aside h2 { font-size: 1.05rem; margin: .6em 0 }
small,time,th { color: #716b60; font-variant-numeric: tabular-nums }
small { font-weight: 600; letter-spacing: .09em }
.pill,b { display: inline-block; border-radius: 1em; background: #f2eee5; padding: .15em .75em; margin: .25em .4em .25em 0; font-size: .88em }
b { background: #fae6b2; color: #69420d }
aside { background: #eef4eb; border-left: 3px solid #61845d; border-radius: 8px; padding: .5rem 1.25rem; margin-top: 1.25rem }
.actions { background: #fff4da; border-color: #c68d29 }
ul,ol { padding-left: 1.3rem }
li:has(input) { list-style: none }
input { accent-color: #528257 }
code { background: #f2eee5; padding: .1em .25em; border-radius: 4px }
pre { white-space: pre-wrap }
table { width: 100%; border-collapse: collapse }
td,th { border-bottom: 1px solid #e8e3d8; text-align: right; padding: .5em 0 }
td:first-child,th:first-child { text-align: left }
summary { cursor: pointer }
time { margin-right: .65em; font-size: .85rem }
@page { margin: 16mm }
@media print {
  body,main,aside,.actions,.pill,b,code { color: #111; background: white }
  body { font-size: 11pt }
  main { max-width: none; margin: 0; padding: 0; border: none }
  small,time,th { color: #333 }
  header,tr,li,details p,aside { break-inside: avoid }
  h1,h2,h3,summary { break-after: avoid }
  p { orphans: 3; widows: 3 }
  details::details-content { display: block; content-visibility: visible }
  details > * { display: block }
}
"#;

/// Standalone, printable HTML5 with no active content or external resources.
pub fn export_html_report(meeting: &Meeting) -> Result<String> {
    let report = Report::load(meeting, meeting.read_meta()?)?;
    let meta = &report.meta;
    let title = escape(&meta.title);
    let mut html = format!(
        r#"<!DOCTYPE html>
<html lang="ru"><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title><style>{STYLE}</style></head>
<body><main><header><small>NOTETAKER</small> <b>{:?}</b><h1>{title}</h1>
<div>{} UTC · {} мин · {}</div>"#,
        meta.mode,
        meta.started_at.format("%d.%m.%Y %H:%M"),
        report.duration_ms.div_ceil(60_000),
        escape(meta.folder.as_deref().unwrap_or("Без папки"))
    );
    for name in &report.participants {
        write!(html, "<span class=\"pill\">{}</span>", escape(name)).unwrap();
    }
    html.push_str("</header><h2>Итоги встречи</h2><section>");
    html.push_str(&render_notes(&report.notes.summary));
    html.push_str("</section>");
    for (class, title, notes) in [
        ("decisions", "Решения", &report.notes.decisions),
        ("actions", "Задачи", &report.notes.actions),
    ] {
        if !notes.trim().is_empty() {
            write!(
                html,
                "<aside class=\"{class}\"><h2>{title}</h2>{}</aside>",
                render_notes(notes)
            )
            .unwrap();
        }
    }
    if !report.timeline.speakers.is_empty() {
        html.push_str("<h2>Участие в разговоре</h2><table><thead><tr><th>Спикер</th><th>Время речи</th><th>Доля</th><th>Реплики</th></tr></thead><tbody>");
        for speaker in &report.timeline.speakers {
            write!(
                html,
                "<tr><td>{}</td><td>{}</td><td>{:.1}%</td><td>{}</td></tr>",
                escape(&speaker.name),
                format_timestamp(speaker.total_ms, '.'),
                speaker.share_percent,
                speaker.segment_count
            )
            .unwrap();
        }
        html.push_str("</tbody></table>");
    }
    html.push_str("<details open><summary>Расшифровка встречи</summary>");
    for segment in &report.timeline.segments {
        write!(
            html,
            "<p><time>{}</time><span class=\"pill\">{}</span> {}</p>",
            format_timestamp(segment.start_ms, '.'),
            escape(&segment.name),
            escape(&segment.text)
        )
        .unwrap();
    }
    html.push_str("</details></main></body></html>\n");
    Ok(html)
}

#[derive(serde::Serialize)]
struct Frontmatter<'a> {
    id: uuid::Uuid,
    title: &'a str,
    date: chrono::NaiveDate,
    duration_min: u64,
    folder: Option<&'a str>,
    mode: Mode,
    participants: &'a BTreeSet<String>,
}

// Use plain text for unsupported wikilink destinations. Keep the full name in
// frontmatter, including any characters Obsidian treats as link syntax.
fn participant_link(name: &str) -> String {
    if name.contains([
        '[', ']', '|', '#', '^', '/', '\\', ':', '<', '>', '"', '*', '?',
    ]) || name.contains(char::is_control)
        || matches!(name, "." | "..")
    {
        markdown_text(name)
    } else {
        format!("[[{name}]]")
    }
}

fn callout(out: &mut String, kind: &str, label: &str, text: &str) {
    writeln!(out, "\n> [!{kind}] {label}").unwrap();
    for line in text.trim().lines() {
        // Preserve emphasis, code and lists, but don't embed remote media or
        // transclude another vault note. Only task markers need literal brackets.
        let (marker, body) = ["- [ ] ", "- [x] ", "- [X] "]
            .into_iter()
            .find_map(|marker| line.strip_prefix(marker).map(|body| (marker, body)))
            .unwrap_or(("", line));
        let body = body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('[', "&#91;")
            .replace(']', "&#93;")
            .replace('\r', " ");
        writeln!(out, "> {marker}{body}").unwrap();
    }
}

fn obsidian(report: &Report) -> Result<String> {
    let meta = &report.meta;
    let yaml = serde_yaml::to_string(&Frontmatter {
        id: meta.id,
        title: &meta.title,
        date: meta.started_at.date_naive(),
        duration_min: report.duration_ms.div_ceil(60_000),
        folder: meta.folder.as_deref(),
        mode: meta.mode,
        participants: &report.participants,
    })?;
    let mut out = format!(
        "---\n{yaml}tags: [notetaker, meeting]\n---\n\n# {}\n",
        markdown_text(&meta.title)
    );
    if !report.participants.is_empty() {
        let links = report
            .participants
            .iter()
            .map(|name| participant_link(name))
            .collect::<Vec<_>>();
        writeln!(out, "\nУчастники · {}", links.join(", ")).unwrap();
    }
    callout(&mut out, "summary", "Итоги встречи", &report.notes.summary);
    if !report.notes.decisions.trim().is_empty() {
        callout(&mut out, "info", "Решения", &report.notes.decisions);
    }
    if !report.notes.actions.trim().is_empty() {
        callout(&mut out, "todo", "Задачи", &report.notes.actions);
    }
    if !report.timeline.segments.is_empty() {
        out.push_str("\n> [!quote]- Расшифровка встречи\n");
        for segment in &report.timeline.segments {
            writeln!(
                out,
                ">\n> `{}` **{}** · {}",
                format_timestamp(segment.start_ms, '.'),
                markdown_text(&segment.name),
                markdown_text(&segment.text)
            )
            .unwrap();
        }
    }
    Ok(out)
}

/// One Obsidian note with YAML properties and a folded transcript, if present.
pub fn export_obsidian_markdown(meeting: &Meeting) -> Result<String> {
    obsidian(&Report::load(meeting, meeting.read_meta()?)?)
}

/// Files written by a folder export, in index order.
#[derive(Debug)]
pub struct BatchExportReport {
    pub notes: Vec<PathBuf>,
    pub index: PathBuf,
    pub skipped_local: usize,
}

fn note_stem(meta: &MeetingMeta) -> String {
    let mut title = String::new();
    for c in meta.title.chars() {
        // Reserve space for the date, UUID and extension without splitting UTF-8.
        if title.len() + c.len_utf8() > 140 {
            break;
        }
        if c.is_alphanumeric() || matches!(c, '-' | '_') {
            title.push(c);
        } else if !title.ends_with(' ') {
            title.push(' ');
        }
    }
    let title = title.trim();
    let title = if title.is_empty() { "Meeting" } else { title };
    format!("{} {title} {}", meta.started_at.date_naive(), meta.id)
}

/// Export one virtual folder (including descendants), or the whole library for
/// `None`. Existing vault files, including INDEX.md, are never overwritten.
pub fn export_folder_obsidian(
    library: &Library,
    folder: Option<&str>,
    out_dir: &Path,
    include_local: bool,
) -> Result<BatchExportReport> {
    fs::create_dir_all(out_dir)?;
    let out_dir = out_dir.canonicalize()?;
    let mut result = BatchExportReport {
        notes: Vec::new(),
        index: out_dir.join("INDEX.md"),
        skipped_local: 0,
    };
    let mut index = String::from("# Notetaker\n\n");
    let mut files = Vec::new();
    for (meeting, meta) in library.list_meetings_with_meta()? {
        if !matches_folder(&meta, folder) {
            continue;
        }
        if !include_local && meta.mode == Mode::Local {
            result.skipped_local += 1;
            continue;
        }
        let stem = note_stem(&meta);
        let path = out_dir.join(format!("{stem}.md"));
        writeln!(index, "- [[{stem}]]").unwrap();
        let note = obsidian(&Report::load(&meeting, meta)?)?;
        files.push((
            path.clone(),
            stage(&out_dir, |file| Ok(file.write_all(note.as_bytes())?))?,
        ));
        result.notes.push(path);
    }
    files.push((
        result.index.clone(),
        stage(&out_dir, |file| Ok(file.write_all(index.as_bytes())?))?,
    ));
    let mut destinations = BTreeSet::new();
    for (path, _) in &files {
        if path.is_symlink() || path.try_exists()? || !destinations.insert(path) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("refusing to overwrite {}", path.display()),
            )
            .into());
        }
    }
    for (path, temporary) in files {
        temporary.persist_noclobber(path).map_err(|e| e.error)?;
    }
    Ok(result)
}

/// Publish a single export only after the writer has completed successfully.
/// Never follow or replace a pre-existing destination, including a symlink.
pub fn write_new_export(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing output filename"))?;
    stage(parent, write)?
        .persist_noclobber(path)
        .map_err(|e| e.error)?;
    Ok(())
}

fn stage(
    dir: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<tempfile::TempPath> {
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    write(temporary.as_file_mut())?;
    Ok(temporary.into_temp_path())
}
