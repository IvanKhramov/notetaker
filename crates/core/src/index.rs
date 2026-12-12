use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Error, Library, Meeting, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub meeting_id: Uuid,
    pub path: PathBuf,
    pub title: String,
    /// Plain text, with matching words surrounded by `[` and `]`.
    pub snippet: String,
    pub anchor: Option<crate::Anchor>,
    pub chunks: Vec<crate::Chunk>,
}

/// Source metadata is checked before ranking limits, including with a stale index.
#[derive(Clone, Debug, Default)]
pub struct SearchFilter {
    pub folder: Option<String>,
    pub tag: Option<String>,
    pub exclude_local: bool,
}

impl SearchFilter {
    pub fn matches(&self, meta: &crate::MeetingMeta) -> bool {
        crate::folders::matches_folder(meta, self.folder.as_deref())
            && self.tag.as_ref().is_none_or(|tag| meta.tags.contains(tag))
            && (!self.exclude_local || meta.mode != crate::Mode::Local)
    }
}

impl Library {
    pub fn index_path(&self) -> PathBuf {
        self.local_state_dir().join("index.sqlite")
    }

    /// Rebuild all index content transactionally from the meeting files.
    pub fn reindex_full(&self) -> Result<()> {
        self.reindex(true)
    }

    /// Compare content hashes, also detecting missing/new files.
    /// A missing SQLite file is created and populated just like a full rebuild.
    pub fn reindex_incremental(&self) -> Result<()> {
        self.reindex(false)
    }

    /// Search all words with AND semantics and prefix matching. Punctuation and
    /// FTS operators are treated as separators; user text never becomes FTS syntax.
    /// Call a reindex method first to synchronize the disposable index with files.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
        let words: Vec<_> = query
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect();
        self.retrieve_query(&self.open_index()?, &words, " AND ", limit, None, false)
    }

    /// Natural-language retrieval with safe OR terms and weighted FTS5 BM25.
    /// Read privacy from source metadata before returning snippets or applying limit.
    pub fn retrieve(&self, question: &str, limit: usize, exclude_local: bool) -> Result<Vec<Hit>> {
        self.retrieve_filtered(
            question,
            limit,
            &SearchFilter {
                exclude_local,
                ..Default::default()
            },
        )
    }

    pub fn retrieve_filtered(
        &self,
        question: &str,
        limit: usize,
        filter: &SearchFilter,
    ) -> Result<Vec<Hit>> {
        self.retrieve_query(
            &self.open_index()?,
            &retrieval_query(question),
            " OR ",
            limit.min(100),
            Some(filter),
            false,
        )
    }

    pub(crate) fn retrieve_titles(&self, title: &str, limit: usize) -> Result<Vec<Hit>> {
        self.retrieve_query(
            &self.open_index()?,
            &retrieval_query(title),
            " OR ",
            limit.min(100),
            Some(&SearchFilter::default()),
            true,
        )
    }

    pub(crate) fn retrieve_query(
        &self,
        connection: &Connection,
        words: &[String],
        join: &str,
        limit: usize,
        filter: Option<&SearchFilter>,
        titles_only: bool,
    ) -> Result<Vec<Hit>> {
        if words.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut hits = Vec::new();
        let mut seen = HashSet::new();
        // Separate passes guarantee that a literal match outranks even a very
        // frequent inflection. External-content FTS reads snippets from originals.
        for (table, prefix) in [
            ("meetings", false),
            ("meeting_stems", false),
            ("meetings", true),
        ] {
            if table == "meeting_stems" && !has_stems(connection)? {
                continue;
            }
            let mut query = words
                .iter()
                .map(|word| {
                    let word = if table == "meeting_stems" {
                        stem(word)
                    } else {
                        word.as_str()
                    };
                    let suffix = if prefix && word.chars().count() > 1 {
                        "*"
                    } else {
                        ""
                    };
                    format!("\"{word}\"{suffix}")
                })
                .collect::<Vec<_>>()
                .join(join);
            if titles_only {
                query = format!("title : ({query})");
            }
            let mut statement = connection.prepare(&format!(
                "SELECT meeting_id, path, title, snippet({table}, -1, '[', ']', ' … ', 48)
                 FROM {table} WHERE {table} MATCH ?1
                 ORDER BY bm25({table}, 0, 0, 0, 5, 2, 2, 1), path"
            ))?;
            let mut rows = statement.query([query])?;
            while let Some(row) = rows.next()? {
                let path = PathBuf::from(row.get::<_, String>(1)?);
                if !seen.insert(path.clone()) {
                    continue;
                }
                let (meeting_id, title) = if let Some(filter) = filter {
                    // Index paths must still identify a direct child of this library.
                    if path.parent() != Some(self.root()) {
                        continue;
                    }
                    let meeting = Meeting { path: path.clone() };
                    if meeting.validate_source_paths().is_err() {
                        continue;
                    }
                    let Ok(meta) = meeting.read_meta() else {
                        continue;
                    };
                    if !filter.matches(&meta) {
                        continue;
                    }
                    (meta.id, meta.title)
                } else {
                    let id: String = row.get(0)?;
                    (
                        Uuid::parse_str(&id).map_err(|e| Error::InvalidIndex(e.to_string()))?,
                        row.get(2)?,
                    )
                };
                hits.push(Hit {
                    meeting_id,
                    path,
                    title,
                    snippet: row.get(3)?,
                    anchor: None,
                    chunks: Vec::new(),
                });
                if hits.len() >= limit {
                    return Ok(hits);
                }
            }
        }
        Ok(hits)
    }

    /// Recheck source privacy and revision even if the index is stale.
    pub fn list_tasks(
        &self,
        completed: Option<bool>,
        owner: Option<&str>,
        exclude_local: bool,
    ) -> Result<Vec<crate::Task>> {
        self.list_tasks_filtered(completed, owner, exclude_local, None)
    }

    pub(crate) fn list_tasks_filtered(
        &self,
        completed: Option<bool>,
        owner: Option<&str>,
        exclude_local: bool,
        folder: Option<&str>,
    ) -> Result<Vec<crate::Task>> {
        let connection = self.open_index()?;
        let mut statement =
            connection.prepare("SELECT path, item FROM tasks ORDER BY path, line")?;
        let mut rows = statement.query([])?;
        let mut result = Vec::new();
        let mut loaded = HashMap::new();
        while let Some(row) = rows.next()? {
            let path = PathBuf::from(row.get::<_, String>(0)?);
            let source = loaded.entry(path.clone()).or_insert_with(|| {
                if path.parent() != Some(self.root())
                    || path.canonicalize().ok().as_deref().and_then(Path::parent)
                        != Some(self.root())
                {
                    return None;
                }
                let meeting = Meeting { path: path.clone() };
                meeting.validate_source_paths().ok()?;
                let meta = meeting.read_meta().ok()?;
                if (exclude_local && meta.mode == crate::Mode::Local)
                    || !crate::folders::matches_folder(&meta, folder)
                {
                    return None;
                }
                Some((meta, meeting.load_enhanced().ok()?))
            });
            let Some((meta, text)) = source else { continue };
            let mut task: crate::Task = serde_json::from_str(&row.get::<_, String>(1)?)?;
            if text.value.lines().nth(task.line.saturating_sub(1)) != Some(task.source.as_str()) {
                continue;
            }
            if completed.is_some_and(|value| task.completed != value)
                || owner.is_some_and(|value| !crate::person_matches(&task.owner, value))
            {
                continue;
            }
            task.path = path;
            task.meeting_id = meta.id;
            task.revision = text.revision;
            task.meeting_title = meta.title.clone();
            result.push(task);
        }
        Ok(result)
    }

    pub(crate) fn indexed_people(&self, exclude_local: bool) -> Result<Vec<crate::Person>> {
        let connection = self.open_index()?;
        let mut statement =
            connection.prepare("SELECT path, stamp, item FROM people_sources ORDER BY path")?;
        let mut rows = statement.query([])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let path = PathBuf::from(row.get::<_, String>(0)?);
            if path.parent() != Some(self.root()) {
                continue;
            }
            let meeting = Meeting { path };
            if meeting.validate_source_paths().is_err() {
                continue;
            }
            let Ok(meta) = meeting.read_meta() else {
                continue;
            };
            if exclude_local && meta.mode == crate::Mode::Local {
                continue;
            }
            if source_stamp(&meeting, &meta)? != row.get::<_, String>(1)? {
                continue;
            }
            result.extend(serde_json::from_str::<Vec<crate::Person>>(
                &row.get::<_, String>(2)?,
            )?);
        }
        Ok(result)
    }

    pub(crate) fn open_index(&self) -> Result<Connection> {
        let path = self.index_path();
        fs::create_dir_all(path.parent().expect("index has a parent"))?;
        match connect_index(&path) {
            Ok(connection) => Ok(connection),
            Err(error) if disposable_index_error(&error) => {
                tracing::warn!(path = %path.display(), %error, "recreating invalid search index");
                fs::remove_file(&path)?;
                connect_index(&path)
            }
            Err(error) => Err(error),
        }
    }

    fn reindex(&self, full: bool) -> Result<()> {
        let mut connection = self.open_index()?;
        // Add the auxiliary index only on synchronization. Opening a v4 index
        // for reading remains schema-preserving and needs no vector rebuild.
        let full = full || !has_stems(&connection)?;
        let mut existing: HashMap<String, String> = {
            let mut statement = connection.prepare("SELECT path, stamp FROM meetings")?;
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        // Keep file reads, transcript parsing and task serialization outside the write lock.
        let mut updates = Vec::new();
        for (meeting, meta) in self.list_meetings_with_meta()? {
            let Some(path) = meeting.path.to_str() else {
                tracing::warn!(path = %meeting.path.display(), "skipping non-UTF8 meeting path");
                continue;
            };
            let contents = (|| -> Result<_> {
                let stamp = source_stamp(&meeting, &meta)?;
                if !full && existing.get(path) == Some(&stamp) {
                    return Ok(None);
                }
                let notes = meeting.read_notes()?;
                let enhanced = meeting.read_enhanced()?;
                let transcript = meeting.read_transcript()?;
                let people =
                    serde_json::to_string(&crate::people::meeting_people(&meta, &transcript))?;
                let mut tasks = Vec::new();
                for mut task in crate::parse_tasks(
                    &enhanced,
                    meta.started_at.with_timezone(&chrono::Local).date_naive(),
                ) {
                    task.meeting_id = meta.id;
                    task.path = meeting.path.clone();
                    task.meeting_title = meta.title.clone();
                    tasks.push((task.line as i64, serde_json::to_string(&task)?));
                }
                let transcript = transcript.named_text();
                Ok(Some(IndexUpdate {
                    path: path.to_owned(),
                    stamp,
                    id: meta.id.to_string(),
                    stems: [&meta.title, &notes, &enhanced, &transcript]
                        .map(|text| stem_text(text)),
                    title: meta.title,
                    notes,
                    enhanced,
                    transcript,
                    people,
                    tasks,
                }))
            })();
            match contents {
                Ok(Some(update)) => {
                    existing.remove(path);
                    updates.push(update);
                }
                Ok(None) => {
                    existing.remove(path);
                }
                Err(error) => {
                    tracing::warn!(%path, %error, "skipping invalid meeting during indexing");
                }
            }
        }
        if !full && updates.is_empty() && existing.is_empty() {
            return Ok(());
        }
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if full {
            transaction.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS meeting_stems USING fts5(
                    meeting_id UNINDEXED, path UNINDEXED, stamp UNINDEXED,
                    title, notes, enhanced, transcript, content='meetings',
                    tokenize = 'unicode61 remove_diacritics 2'
                 );
                 INSERT INTO meeting_stems(meeting_stems) VALUES('delete-all');
                 DELETE FROM meetings; DELETE FROM tasks; DELETE FROM people_sources;",
            )?;
        } else {
            // Include new paths too: a concurrent first pass may have inserted them.
            for path in existing.keys().chain(updates.iter().map(|u| &u.path)) {
                // External-content FTS needs the old tokens to remove postings.
                let mut old = transaction.prepare_cached(
                    "SELECT rowid, title, notes, enhanced, transcript FROM meetings WHERE path=?1",
                )?;
                let mut rows = old.query([path])?;
                while let Some(row) = rows.next()? {
                    transaction.execute(
                        "INSERT INTO meeting_stems(meeting_stems,rowid,title,notes,enhanced,transcript)
                         VALUES('delete',?1,?2,?3,?4,?5)",
                        params![row.get::<_, i64>(0)?, stem_text(&row.get::<_,String>(1)?),
                            stem_text(&row.get::<_,String>(2)?), stem_text(&row.get::<_,String>(3)?),
                            stem_text(&row.get::<_,String>(4)?)])?;
                }
                transaction.execute("DELETE FROM meetings WHERE path = ?1", [path])?;
                transaction.execute("DELETE FROM tasks WHERE path = ?1", [path])?;
                transaction.execute("DELETE FROM people_sources WHERE path = ?1", [path])?;
            }
        }
        for update in updates {
            for (line, item) in update.tasks {
                transaction.execute(
                    "INSERT INTO tasks (path, line, item) VALUES (?1, ?2, ?3)",
                    params![update.path, line, item],
                )?;
            }
            transaction.execute(
                "INSERT INTO people_sources (path, stamp, item) VALUES (?1, ?2, ?3)",
                params![update.path, update.stamp, update.people],
            )?;
            transaction.execute(
                "INSERT INTO meetings (meeting_id, path, stamp, title, notes, enhanced, transcript)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    update.id,
                    update.path,
                    update.stamp,
                    update.title,
                    update.notes,
                    update.enhanced,
                    update.transcript
                ],
            )?;
            transaction.execute(
                "INSERT INTO meeting_stems(rowid,title,notes,enhanced,transcript)
                 VALUES(?1,?2,?3,?4,?5)",
                params![
                    transaction.last_insert_rowid(),
                    update.stems[0],
                    update.stems[1],
                    update.stems[2],
                    update.stems[3]
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

struct IndexUpdate {
    stems: [String; 4],
    path: String,
    stamp: String,
    id: String,
    title: String,
    notes: String,
    enhanced: String,
    transcript: String,
    people: String,
    tasks: Vec<(i64, String)>,
}

/// Hash the same metadata snapshot used for indexing. Sync tools can preserve
/// both mtime and length across edits, including a single checkbox change.
pub(crate) fn source_stamp(meeting: &Meeting, meta: &crate::MeetingMeta) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(meta)?);
    content_stamp(meeting, hash)
}

pub(crate) fn semantic_stamp(meeting: &Meeting, meta: &crate::MeetingMeta) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(Sha256::digest(meta.title.as_bytes()));
    content_stamp(meeting, hash)
}

fn content_stamp(meeting: &Meeting, mut hash: Sha256) -> Result<String> {
    for name in ["notes.md", "enhanced.md", "transcript.json"] {
        match fs::File::open(meeting.source_path(name)?) {
            Ok(mut file) => {
                let mut contents = Sha256::new();
                std::io::copy(&mut file, &mut contents)?;
                hash.update([1]);
                hash.update(contents.finalize());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => hash.update([0]),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn enable_wal(connection: &Connection) -> Result<()> {
    // SQLite can return SQLITE_BUSY without invoking busy_timeout when multiple
    // connections race to switch a brand-new database into WAL mode.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;") {
            Ok(()) => return Ok(()),
            Err(rusqlite::Error::SqliteFailure(code, _))
                if matches!(
                    code.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn connect_index(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    enable_wal(&connection)?;
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let initializing = version != 4;
    if initializing {
        // The GUI can start FTS and semantic jobs together on a new library.
        // Recheck after acquiring the lock so the second opener keeps the schema.
        connection.execute_batch("BEGIN IMMEDIATE")?;
        let current: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current != 4 {
            connection.execute_batch(
                "DROP TABLE IF EXISTS meeting_stems; DROP TABLE IF EXISTS meetings; DROP TABLE IF EXISTS tasks; DROP TABLE IF EXISTS people_sources; DROP TABLE IF EXISTS semantic_chunks; DROP TABLE IF EXISTS semantic_sources; PRAGMA user_version = 4;",
            )?;
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS semantic_chunks (id INTEGER PRIMARY KEY, path TEXT NOT NULL, model TEXT NOT NULL, stamp TEXT NOT NULL, local INTEGER NOT NULL, chunk TEXT NOT NULL, vector BLOB NOT NULL);
                CREATE INDEX IF NOT EXISTS semantic_model_path ON semantic_chunks(model,path);
                CREATE TABLE IF NOT EXISTS semantic_sources(path TEXT NOT NULL, model TEXT NOT NULL, stamp TEXT NOT NULL, local INTEGER NOT NULL, PRIMARY KEY(path,model));
                CREATE TABLE IF NOT EXISTS people_sources (path TEXT PRIMARY KEY, stamp TEXT NOT NULL, item TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS tasks (path TEXT NOT NULL, line INTEGER NOT NULL, item TEXT NOT NULL, PRIMARY KEY(path, line));
                CREATE VIRTUAL TABLE IF NOT EXISTS meetings USING fts5(
                    meeting_id UNINDEXED, path UNINDEXED, stamp UNINDEXED,
                    title, notes, enhanced, transcript,
                    tokenize = 'unicode61 remove_diacritics 2'
                );",
            )?;
        }
        connection
            .prepare("SELECT path,model,stamp,local,chunk,vector FROM semantic_chunks LIMIT 0")?;
        connection.execute_batch("COMMIT")?;
    } else {
        connection
            .prepare("SELECT path,model,stamp,local,chunk,vector FROM semantic_chunks LIMIT 0")?;
    }
    connection.prepare("SELECT path,model,stamp,local FROM semantic_sources LIMIT 0")?;
    connection.prepare("SELECT path, line, item FROM tasks LIMIT 0")?;
    connection.prepare("SELECT path, stamp, item FROM people_sources LIMIT 0")?;
    connection.prepare(
        "SELECT meeting_id, path, stamp, title, notes, enhanced, transcript FROM meetings LIMIT 0",
    )?;
    let schema: String = connection.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'meetings'",
        [],
        |row| row.get(0),
    )?;
    if !schema.to_ascii_lowercase().contains("using fts5(") {
        return Err(Error::InvalidIndex("meetings is not an FTS5 table".into()));
    }
    if initializing {
        let integrity: String =
            connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err(Error::InvalidIndex(integrity));
        }
    }
    Ok(connection)
}

fn disposable_index_error(error: &Error) -> bool {
    match error {
        Error::InvalidIndex(_) | Error::Sqlite(rusqlite::Error::SqlInputError { .. }) => true,
        Error::Sqlite(rusqlite::Error::SqliteFailure(code, _)) => matches!(
            code.extended_code & 0xff,
            rusqlite::ffi::SQLITE_CORRUPT
                | rusqlite::ffi::SQLITE_NOTADB
                | rusqlite::ffi::SQLITE_SCHEMA
                | rusqlite::ffi::SQLITE_ERROR
        ),
        _ => false, // Busy, permissions and I/O failures must not discard an index.
    }
}

fn has_stems(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='meeting_stems')",
        [],
        |row| row.get(0),
    )?)
}

// Keep exactly one token per original word for FTS5 snippet offsets.
fn stem_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let (word, separator) = part.split_at(
            part.find(|c: char| !c.is_alphanumeric())
                .unwrap_or(part.len()),
        );
        out.push_str(stem(&word.to_lowercase()));
        out.push_str(separator);
    }
    out
}

/// Conservative Snowball-style inflection rules. Only strip suffixes after
/// the first vowel (Russian RV) and keep a minimum of three stem characters.
fn stem(word: &str) -> &str {
    if word.len() < 4 {
        return word;
    }
    if word.bytes().all(|b| b.is_ascii_alphabetic()) {
        for suffix in ["ingly", "edly", "ing", "ed", "es", "s"] {
            if let Some(root) = word.strip_suffix(suffix)
                && root.len() >= 3
                && root.contains(['a', 'e', 'i', 'o', 'u', 'y'])
            {
                if suffix == "s" && ["ss", "us", "is"].iter().any(|s| word.ends_with(s)) {
                    return word;
                }
                if suffix == "es"
                    && !["ch", "sh", "ss", "x", "z"]
                        .iter()
                        .any(|end| root.ends_with(end))
                {
                    continue;
                }
                if matches!(suffix, "ing" | "ed" | "ingly" | "edly")
                    && root.len() > 3
                    && ["bb", "dd", "ff", "gg", "mm", "nn", "pp", "rr", "tt"]
                        .iter()
                        .any(|end| root.ends_with(end))
                {
                    return &root[..root.len() - 1];
                }
                return root;
            }
        }
    } else if word.chars().all(|c| ('а'..='я').contains(&c) || c == 'ё') {
        let Some(vowel) = word.find(|c: char| "аеиоуыэюяё".contains(c)) else {
            return word;
        };
        for suffix in [
            "иями", "ями", "ами", "его", "ого", "ему", "ому", "ыми", "ими", "иях", "ию", "ия",
            "ии", "ие", "ей", "ой", "ий", "ый", "ая", "яя", "ое", "ее", "ую", "юю", "ые", "ых",
            "их", "ов", "ев", "ам", "ям", "ах", "ях", "ом", "ем", "ою", "ею", "а", "я", "ы", "и",
            "е", "у", "ю", "о", "ь", "й",
        ] {
            if let Some(root) = word.strip_suffix(suffix)
                && root.len() > vowel
                && root.chars().count() >= 3
            {
                return root;
            }
        }
    }
    word
}

/// Never interpolate FTS operators. A small bilingual stop list is enough for v0.6.
pub(crate) fn retrieval_query(question: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "и",
        "а",
        "но",
        "в",
        "во",
        "на",
        "по",
        "о",
        "об",
        "от",
        "до",
        "из",
        "к",
        "ко",
        "с",
        "со",
        "у",
        "за",
        "для",
        "не",
        "это",
        "как",
        "что",
        "какие",
        "какой",
        "кто",
        "где",
        "когда",
        "мы",
        "вы",
        "я",
        "он",
        "она",
        "они",
        "ли",
        "же",
        "про",
        "были",
        "было",
        "был",
        "the",
        "a",
        "an",
        "and",
        "or",
        "to",
        "of",
        "in",
        "on",
        "for",
        "is",
        "are",
        "was",
        "were",
        "what",
        "which",
        "who",
        "when",
        "where",
        "how",
        "did",
        "do",
        "about",
        "we",
        "you",
        "i",
    ];
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for word in question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(128)
    {
        let term = word.to_lowercase();
        if !STOP.contains(&term.as_str()) && seen.insert(term.clone()) {
            terms.push(term);
            if terms.len() == 32 {
                break;
            }
        }
    }
    terms
}

#[cfg(test)]
mod retrieval_tests {
    use super::*;
    use crate::{MeetingMeta, Mode};
    #[test]
    fn ordered_terms_exact_ranking_and_inflection_search() {
        assert_eq!(
            retrieval_query("Z бюджет x 7 бюджет"),
            ["z", "бюджет", "x", "7"]
        );
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let mut meetings = vec![];
        for text in [
            "бюджет",
            "бюджету",
            "бюджетом",
            "бюджета",
            "running reports",
        ] {
            let meeting = library
                .create_meeting(MeetingMeta::new(text, chrono::Utc::now()))
                .unwrap();
            meetings.push(meeting);
        }
        library.reindex_full().unwrap();
        let hits = library.search("бюджета", 10).unwrap();
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].title, "бюджета");
        assert!(hits.iter().all(|h| h.snippet == format!("[{}]", h.title)));
        assert_eq!(library.search("run report", 10).unwrap().len(), 1);
        meetings[0].write_notes("проект").unwrap();
        library.reindex_incremental().unwrap();
        let keyword = |query| {
            library
                .search_with(query, 10, crate::SearchMode::Keyword, false, None)
                .unwrap()
        };
        assert_eq!(keyword("бюджета проект").len(), 1);
        assert_eq!(keyword("бюджета неттакогослова").len(), 4);
        meetings[0].write_notes("новый").unwrap();
        library.reindex_incremental().unwrap();
        assert!(keyword("проекту").is_empty());
    }

    #[test]
    fn tasks_incremental_rebuild_and_old_schema() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Задачи", chrono::Utc::now()))
            .unwrap();
        meeting
            .write_enhanced("- [ ] Сделать - Иван - завтра")
            .unwrap();
        library.reindex_full().unwrap();
        assert_eq!(
            library
                .list_tasks(Some(false), Some("ИВАН"), false)
                .unwrap()
                .len(),
            1
        );
        meeting
            .write_enhanced("- [x] Сделать - Иван - завтра\n- [ ] Ещё - Анна - до пт")
            .unwrap();
        library.reindex_incremental().unwrap();
        assert_eq!(
            library.list_tasks(Some(false), None, false).unwrap().len(),
            1
        );
        assert_eq!(library.list_tasks(None, None, false).unwrap().len(), 2);
        let connection = Connection::open(library.index_path()).unwrap();
        connection
            .execute_batch("DROP TABLE tasks; PRAGMA user_version = 0;")
            .unwrap();
        drop(connection);
        library.reindex_incremental().unwrap();
        assert_eq!(library.list_tasks(None, None, false).unwrap().len(), 2);
        meeting.write_enhanced("").unwrap();
        library.reindex_incremental().unwrap();
        assert!(library.list_tasks(None, None, false).unwrap().is_empty());
        meeting.write_enhanced("- [ ] Дело").unwrap();
        library.reindex_full().unwrap();
        std::fs::remove_dir_all(meeting.path()).unwrap();
        library.reindex_incremental().unwrap();
        assert!(library.list_tasks(None, None, false).unwrap().is_empty());
    }
    #[test]
    fn wal_connections_and_same_mtime_checkbox_edits() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(MeetingMeta::new("Tasks", chrono::Utc::now()))
            .unwrap();
        meeting.write_enhanced("- [ ] Ship").unwrap();
        library.reindex_incremental().unwrap();
        let connection = library.open_index().unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            connection
                .query_row("PRAGMA synchronous", [], |row| row.get::<_, i32>(0))
                .unwrap(),
            1
        );
        let path = meeting.path().join("enhanced.md");
        let modified = path.metadata().unwrap().modified().unwrap();
        meeting.write_enhanced("- [x] Ship").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
        library.reindex_incremental().unwrap();
        assert_eq!(
            library.list_tasks(Some(true), None, false).unwrap().len(),
            1
        );
        // An unchanged scan does not need a writer, even with another write in flight.
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        library.reindex_incremental().unwrap();
    }

    #[test]
    fn natural_question_bm25_ranking_and_source_privacy() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let relevant = library
            .create_meeting(MeetingMeta::new("Kubernetes", now))
            .unwrap();
        relevant.write_notes("решили обновить Kubernetes").unwrap();
        let other = library
            .create_meeting(MeetingMeta::new("Другое", now))
            .unwrap();
        other
            .write_notes("Kubernetes и много слов о погоде и об инфраструктуре")
            .unwrap();
        let mut meta = other.read_meta().unwrap();
        meta.mode = Mode::Hybrid;
        other.write_meta(&meta).unwrap();
        library.reindex_full().unwrap();
        let hits = library
            .retrieve("Что мы решили про Kubernetes?", 10, false)
            .unwrap();
        assert_eq!(hits[0].path, relevant.path());
        assert_eq!(hits.len(), 2);
        assert_eq!(
            library.retrieve("Kubernetes", 1, true).unwrap()[0].path,
            other.path()
        );
        // Privacy changes are authoritative even before reindexing.
        meta.mode = Mode::Local;
        other.write_meta(&meta).unwrap();
        assert!(library.retrieve("Kubernetes", 10, true).unwrap().is_empty());
        assert!(library.retrieve("что и как", 10, false).unwrap().is_empty());
        assert!(library.retrieve("\" OR *", 10, false).unwrap().is_empty());
    }
}

#[cfg(test)]
mod legacy_compatibility {
    use super::*;

    #[test]
    fn opens_0241_index_without_rebuilding_or_changing_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        fs::write(
            &path,
            include_bytes!("../tests/fixtures/index-0.24.1.sqlite"),
        )
        .unwrap();
        let schema = |c: &Connection| -> Vec<(String, Option<String>)> {
            c.prepare("SELECT name,sql FROM sqlite_master ORDER BY name")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = schema(&Connection::open(&path).unwrap());
        let c = connect_index(&path).unwrap();
        assert_eq!(schema(&c), before);
        assert_eq!(
            c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(
            c.query_row(
                "SELECT title FROM meetings WHERE meetings MATCH 'compatibility'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "Legacy title"
        );
        assert_eq!(
            c.query_row("SELECT vector FROM semantic_chunks", [], |r| r
                .get::<_, Vec<u8>>(0))
                .unwrap(),
            [0, 0, 128, 63]
        );
        for table in ["tasks", "people_sources", "semantic_sources"] {
            assert_eq!(
                c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        }
        c.execute("UPDATE meetings SET notes='updated token'", [])
            .unwrap();
        drop(c);
        let reopened = connect_index(&path).unwrap();
        assert_eq!(
            reopened
                .query_row(
                    "SELECT count(*) FROM meetings WHERE meetings MATCH 'updated'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
    }
}
