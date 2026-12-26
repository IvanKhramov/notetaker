use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDate};
use notetaker_core::{
    DigestFilter, DigestPeriod, Library, Meeting, MeetingMeta, Mode, Revision, Task,
    app_config::AppSettings, calendar::EventLink, decisions, folders::matches_folder, parse_tasks,
    person_matches, sharing::likely_synced,
};
use uuid::Uuid;

use crate::{document, dto::*, recording::RecordingHandle};

/// The owner may put this service behind a mutex for desktop commands. A
/// document read snapshots the revisions used by the next save. Task list
/// refreshes have separate snapshots so they cannot authorize stale edits.
pub struct NotetakerService {
    pub(crate) library: Library,
    pub(crate) settings: AppSettings,
    pub(crate) recording: Option<RecordingHandle>,
    pub(crate) events: HashMap<String, EventLink>,
    notes_revisions: RefCell<HashMap<Uuid, Revision>>,
    summary_revisions: RefCell<HashMap<Uuid, Revision>>,
    task_revisions: RefCell<HashMap<Uuid, Revision>>,
}

impl NotetakerService {
    pub fn new(library: Library, settings: AppSettings) -> Self {
        Self {
            library,
            settings,
            recording: None,
            events: HashMap::new(),
            notes_revisions: RefCell::default(),
            summary_revisions: RefCell::default(),
            task_revisions: RefCell::default(),
        }
    }

    pub fn open(settings: AppSettings) -> Result<Self> {
        Ok(Self::new(Library::open(&settings.library)?, settings))
    }

    pub fn list_templates_detailed(&self) -> Result<Vec<TemplateDetailDto>> {
        notetaker_llm::list_templates_detailed(self.library.root())
    }

    pub fn save_user_template(
        &self,
        id: &str,
        name: &str,
        description: &str,
        body: &str,
    ) -> Result<TemplateDetailDto> {
        notetaker_llm::save_user_template(self.library.root(), id, name, description, body)
    }

    pub fn delete_user_template(&self, id: &str) -> Result<()> {
        notetaker_llm::delete_user_template(self.library.root(), id)
    }

    pub fn duplicate_template(
        &self,
        source_id: &str,
        new_id: &str,
        new_name: &str,
    ) -> Result<TemplateDetailDto> {
        notetaker_llm::duplicate_template(self.library.root(), source_id, new_id, new_name)
    }

    fn meetings(&self, ids: &[Uuid]) -> Result<Vec<Meeting>> {
        let wanted: HashSet<_> = ids.iter().copied().collect();
        let mut found = HashMap::new();
        for (meeting, meta) in self.library.list_meetings_with_meta()? {
            if wanted.contains(&meta.id) {
                meeting.validate_source_paths()?;
                ensure!(
                    found.insert(meta.id, meeting).is_none(),
                    "В библиотеке несколько встреч с одним идентификатором"
                );
            }
        }
        ensure!(found.len() == wanted.len(), "Встреча не найдена");
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    fn meeting(&self, id: Uuid) -> Result<Meeting> {
        self.meetings(&[id])?.pop().context("Встреча не найдена")
    }

    pub fn related_meetings(&self, id: Uuid, limit: usize) -> Result<Vec<RelatedMeetingDto>> {
        Ok(notetaker_core::find_related_meetings(
            &self.library,
            id,
            limit,
            None,
        )?)
    }

    pub fn topic_timeline(
        &self,
        query: &str,
        folder: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TopicMentionDto>> {
        let mut meetings = self.library.list_meetings_with_meta()?;
        meetings.retain(|(_, meta)| matches_folder(meta, folder));
        Ok(notetaker_core::relations::build_topic_timeline_in(
            meetings, query, limit,
        )?)
    }

    /// Empty text lists newest first. A nonempty query uses core's ranked FTS.
    /// `None` includes every folder, `Some("")` selects unassigned meetings.
    pub fn list_meetings(
        &self,
        query: &str,
        folder: Option<&str>,
        mode: Option<Mode>,
    ) -> Result<Vec<MeetingListItem>> {
        let query = query.trim();
        let meetings = self.library.list_meetings_with_meta()?;
        let mut hits = HashMap::new();
        if !query.is_empty() {
            self.library.reindex_incremental()?;
            for (rank, hit) in self
                .library
                .search(query, meetings.len())?
                .into_iter()
                .enumerate()
            {
                hits.insert(hit.path, (rank, hit.snippet));
            }
        }
        let mut rows = Vec::new();
        for (meeting, meta) in meetings {
            let hit = hits.get(meeting.path());
            if !matches_folder(&meta, folder)
                || mode.is_some_and(|m| m != meta.mode)
                || (!query.is_empty() && hit.is_none())
            {
                continue;
            }
            let mut transcript = meeting.read_transcript()?;
            transcript.default_self_name(&self.settings.user_name);
            let (preview, anchor_kind, anchor_time_ms) = document::snippet(
                query,
                &meeting.read_notes()?,
                &meeting.read_enhanced()?,
                &transcript,
            );
            let status = if let Some(active) = self.recording.as_ref().filter(|r| r.id() == meta.id)
            {
                active.status()
            } else if !meeting.sync_conflicts()?.is_empty() {
                MeetingStatus::Conflict
            } else if (meta.ended_at.is_none() || meeting.path().join("audio/.work").is_dir())
                && (meeting.mic_audio_path().is_file() || meeting.system_audio_path().is_file())
            {
                MeetingStatus::Unfinished
            } else {
                MeetingStatus::Ready
            };
            let row = MeetingListItem {
                duration_secs: document::duration(&meta, &transcript),
                participants_count: document::participants(&meta, &transcript).len(),
                id: meta.id,
                title: meta.title,
                started_at: meta.started_at,
                folder: meta.folder,
                mode: meta.mode,
                status,
                snippet: hit.map_or(preview, |(_, text)| text.clone()),
                anchor_kind,
                anchor_time_ms,
            };
            rows.push((hit.map_or(0, |(rank, _)| *rank), row));
        }
        rows.sort_by_key(|(rank, row)| (*rank, std::cmp::Reverse(row.started_at), row.id));
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    /// Loads every meeting detail in a single directory pass without O(N²) rescans.
    pub fn list_meeting_entries(&self) -> Result<Vec<MeetingEntry>> {
        let mut meetings = self.library.list_meetings_with_meta()?;
        meetings.sort_by_key(|(_, meta)| (std::cmp::Reverse(meta.started_at), meta.id));
        let mut entries = Vec::with_capacity(meetings.len());
        let mut notes_revs = self.notes_revisions.borrow_mut();
        let mut summary_revs = self.summary_revisions.borrow_mut();
        for (meeting, meta) in meetings {
            let notes = meeting.load_notes()?;
            let enhanced = meeting.load_enhanced()?;
            let mut transcript = meeting.read_transcript()?;
            transcript.default_self_name(&self.settings.user_name);
            let conflicts = document::conflicts(&meeting)?;
            let audio = |path: PathBuf| {
                let resolved = path.canonicalize().ok()?;
                (resolved == path && resolved.is_file()).then_some(resolved)
            };
            let paths = AudioPaths {
                mic: audio(meeting.mic_audio_path()),
                system: audio(meeting.system_audio_path()),
            };
            let status = if let Some(active) = self.recording.as_ref().filter(|r| r.id() == meta.id)
            {
                active.status()
            } else if !conflicts.is_empty() {
                MeetingStatus::Conflict
            } else if (meta.ended_at.is_none() || meeting.path().join("audio/.work").is_dir())
                && (paths.mic.is_some() || paths.system.is_some())
            {
                MeetingStatus::Unfinished
            } else {
                MeetingStatus::Ready
            };
            notes_revs.insert(meta.id, notes.revision);
            summary_revs.insert(meta.id, enhanced.revision);
            entries.push(MeetingEntry {
                status,
                detail: document::detail(
                    meta,
                    notes.value,
                    enhanced.value,
                    transcript,
                    paths,
                    conflicts,
                ),
            });
        }
        Ok(entries)
    }

    pub fn export_wav(
        &self,
        id: Uuid,
        channel: notetaker_core::AudioChannel,
        output: impl std::io::Write,
    ) -> Result<()> {
        self.meeting(id)?.export_wav(channel, output)?;
        Ok(())
    }

    pub fn get_meeting(&self, id: Uuid) -> Result<MeetingDetail> {
        let meeting = self.meeting(id)?;
        let meta = meeting.read_meta()?;
        let notes = meeting.load_notes()?;
        let enhanced = meeting.load_enhanced()?;
        let mut transcript = meeting.read_transcript()?;
        transcript.default_self_name(&self.settings.user_name);
        let conflicts = document::conflicts(&meeting)?;
        let audio = |path: PathBuf| {
            let resolved = path.canonicalize().ok()?;
            (resolved == path && resolved.is_file()).then_some(resolved)
        };
        let paths = AudioPaths {
            mic: audio(meeting.mic_audio_path()),
            system: audio(meeting.system_audio_path()),
        };
        self.notes_revisions.borrow_mut().insert(id, notes.revision);
        self.summary_revisions
            .borrow_mut()
            .insert(id, enhanced.revision);
        Ok(document::detail(
            meta,
            notes.value,
            enhanced.value,
            transcript,
            paths,
            conflicts,
        ))
    }

    pub fn save_notes(&self, id: Uuid, notes: &str) -> Result<()> {
        let meeting = self.meeting(id)?;
        let mut revisions = self.notes_revisions.borrow_mut();
        let expected = match revisions.get(&id) {
            Some(revision) => *revision,
            None => meeting.load_notes()?.revision,
        };
        revisions.insert(id, meeting.save_notes(notes, expected)?);
        Ok(())
    }

    pub fn save_summary(&self, id: Uuid, enhanced: &str) -> Result<()> {
        let meeting = self.meeting(id)?;
        let mut revisions = self.summary_revisions.borrow_mut();
        let expected = match revisions.get(&id) {
            Some(revision) => *revision,
            None => meeting.load_enhanced()?.revision,
        };
        revisions.insert(id, meeting.save_enhanced(enhanced, expected)?);
        Ok(())
    }

    pub fn rename_meeting(&self, id: Uuid, title: &str) -> Result<()> {
        ensure!(!title.trim().is_empty(), "Введите название встречи");
        self.meeting(id)?.rename_title(title.trim(), None)?;
        Ok(())
    }

    pub fn trash_meeting(&self, id: Uuid) -> Result<TrashReceipt> {
        ensure!(
            self.recording.as_ref().is_none_or(|r| r.id() != id),
            "Запись ещё не завершена"
        );
        let meeting = self.meeting(id)?;
        let trash = self.library.root().join(".trash");
        if trash.try_exists()? {
            ensure!(
                trash.canonicalize()? == trash && trash.is_dir(),
                "Недопустимая корзина"
            );
        }
        let trash_path = self.library.trash_meeting(&meeting)?;
        self.notes_revisions.borrow_mut().remove(&id);
        self.summary_revisions.borrow_mut().remove(&id);
        self.task_revisions.borrow_mut().remove(&id);
        Ok(TrashReceipt {
            meeting_id: id,
            trash_path,
        })
    }

    pub fn delete_meeting_audio(&self, id: Uuid) -> Result<usize> {
        ensure!(
            self.recording.as_ref().is_none_or(|r| r.id() != id),
            "Запись ещё не завершена"
        );
        let meeting = self.meeting(id)?;
        let removed = meeting.delete_audio()?;
        let mut meta = meeting.read_meta()?;
        meta.audio_expires_at = Some(chrono::Utc::now());
        meeting.write_meta(&meta)?;
        Ok(removed.len())
    }

    pub fn set_retention_days(&mut self, retention_days: Option<u32>) -> Result<()> {
        ensure!(
            retention_days.is_none_or(|days| days <= 36_500),
            "Срок хранения аудио должен быть от 0 до 36500 дней"
        );
        self.settings.retention_days = retention_days;
        Ok(())
    }

    /// Accept only a direct child of this library's real trash directory. A
    /// collision leaves both folders intact so the user can resolve it first.
    pub fn restore_trashed_meeting(&self, trash_path: impl AsRef<Path>) -> Result<Uuid> {
        let path = trash_path.as_ref();
        let trash = self.library.root().join(".trash");
        ensure!(
            path.parent() == Some(trash.as_path())
                && trash.canonicalize()? == trash
                && path.canonicalize()? == path
                && path.is_dir(),
            "Недопустимый путь в корзине"
        );
        let name = path.file_name().context("Нет имени папки")?;
        ensure!(!name.as_encoded_bytes().starts_with(b"."), "Скрытая папка");
        let target = self.library.root().join(name);
        ensure!(
            !target.try_exists()? && !target.is_symlink(),
            "Папка уже занята"
        );
        let metadata = path.join("meta.yaml");
        ensure!(
            metadata.canonicalize()? == metadata && metadata.is_file(),
            "Некорректный файл встречи"
        );
        let meta: MeetingMeta = serde_yaml::from_reader(fs::File::open(metadata)?)?;
        ensure!(
            !self
                .library
                .list_meetings_with_meta()?
                .iter()
                .any(|(_, m)| m.id == meta.id),
            "Встреча уже есть в библиотеке"
        );
        fs::rename(path, target)?;
        Ok(meta.id)
    }

    pub fn bulk_move_folder(&self, ids: &[Uuid], folder: Option<&str>) -> Result<()> {
        let meetings = self.meetings(ids)?;
        self.library.assign_folder(&meetings, folder)?;
        Ok(())
    }

    pub fn format_copy_payload(
        &self,
        id: Uuid,
        scope: CopyScope,
        format: CopyFormat,
    ) -> Result<String> {
        document::copy(&self.meeting(id)?, scope, format, &self.settings.user_name)
    }

    pub fn diff_text(&self, base: &str, theirs: &str) -> Vec<DiffHunk> {
        crate::diff_text(base, theirs)
    }

    pub fn diff_sync_conflict(&self, id: Uuid) -> Result<Vec<SyncConflictDto>> {
        document::conflicts(&self.meeting(id)?)
    }

    pub fn list_tasks(
        &self,
        folder: Option<&str>,
        mine_only: bool,
        include_completed: bool,
    ) -> Result<Vec<TaskDto>> {
        self.library.reindex_incremental()?;
        let tasks = self.library.list_tasks_in_folder(
            (!include_completed).then_some(false),
            None,
            false,
            folder,
        )?;
        let mut revisions = self.task_revisions.borrow_mut();
        Ok(tasks
            .into_iter()
            .filter(|task| {
                !mine_only
                    || person_matches(&task.owner, &self.settings.user_name)
                    || self
                        .settings
                        .user_aliases
                        .split([',', ';', '\n'])
                        .any(|alias| person_matches(&task.owner, alias))
            })
            .map(|task| {
                revisions.insert(task.meeting_id, task.revision);
                task.into()
            })
            .collect())
    }

    /// Lines are one-based and refer to enhanced.md, matching the core index.
    pub fn toggle_task(&self, meeting_id: Uuid, line: usize, completed: bool) -> Result<()> {
        let meeting = self.meeting(meeting_id)?;
        let summary = meeting.load_enhanced()?;
        let meta = meeting.read_meta()?;
        let mut task = task_at(&meta, &summary.value, line)?;
        task.path = meeting.path().to_owned();
        task.revision = self
            .task_revisions
            .borrow()
            .get(&meeting_id)
            .copied()
            .or_else(|| self.summary_revisions.borrow().get(&meeting_id).copied())
            .unwrap_or(summary.revision);
        let revision = meeting.toggle_task(&task, completed)?;
        self.task_revisions
            .borrow_mut()
            .insert(meeting_id, revision);
        let mut summaries = self.summary_revisions.borrow_mut();
        if summaries
            .get(&meeting_id)
            .is_none_or(|r| *r == task.revision)
        {
            summaries.insert(meeting_id, revision);
        }
        Ok(())
    }

    pub fn add_task(
        &self,
        meeting_id: Uuid,
        text: &str,
        owner: Option<&str>,
        due: Option<&str>,
    ) -> Result<TaskDto> {
        let owner = owner.unwrap_or_default().trim();
        let due = due.unwrap_or_default().trim();
        let text = text.trim();
        ensure!(
            !text.is_empty() && ![text, owner, due].iter().any(|s| s.contains(['\n', '\r'])),
            "Укажите задачу одной строкой"
        );
        let meeting = self.meeting(meeting_id)?;
        let meta = meeting.read_meta()?;
        let mut summary = meeting.load_enhanced()?;
        if !summary.value.is_empty() && !summary.value.ends_with('\n') {
            summary.value.push('\n');
        }
        if !summary.value.is_empty() {
            summary.value.push('\n');
        }
        let line = summary.value.lines().count() + 1;
        summary.value.push_str(&format!(
            "- [ ] {text} - Ответственный: {owner} - Срок: {due}\n"
        ));
        let task = task_at(&meta, &summary.value, line)?;
        ensure!(
            task.owner == owner && task.due_text == due,
            "Не удалось распознать исполнителя или срок"
        );
        let expected = self
            .summary_revisions
            .borrow()
            .get(&meeting_id)
            .copied()
            .unwrap_or(summary.revision);
        ensure!(
            expected == summary.revision,
            "Документ изменился. Обновите встречу"
        );
        let revision = meeting.save_enhanced(&summary.value, expected)?;
        self.summary_revisions
            .borrow_mut()
            .insert(meeting_id, revision);
        self.task_revisions
            .borrow_mut()
            .insert(meeting_id, revision);
        Ok(task.into())
    }

    pub fn list_people(&self, folder: Option<&str>) -> Result<Vec<PersonDto>> {
        Ok(self
            .library
            .people_in_folder(
                false,
                &self.settings.user_name,
                &self.settings.user_aliases,
                folder,
            )?
            .into_iter()
            .filter(|p| !p.hidden)
            .collect())
    }

    pub fn list_series(&self, folder: Option<&str>) -> Result<Vec<SeriesDto>> {
        Ok(self
            .library
            .series_in_folder(false, folder)?
            .into_iter()
            .map(|s| SeriesDto {
                id: s.id,
                title: s.title,
                meetings: s.meetings.iter().map(|m| (&m.meta).into()).collect(),
            })
            .collect())
    }

    /// A meeting ID sets a strict cutoff. A series ID prepares the next meeting.
    pub fn prepare_meeting_brief(&self, series_or_meeting_id: &str) -> Result<MeetingBriefDto> {
        let all = self.library.meeting_summaries(false)?;
        let target = Uuid::parse_str(series_or_meeting_id)
            .ok()
            .and_then(|id| all.iter().find(|m| m.meta.id == id));
        let mut attendees = BTreeSet::new();
        if let Some(m) = target {
            attendees.extend(document::participants(&m.meta, &m.transcript));
        }
        let mut sources = Vec::new();
        let mut previous_decisions = Vec::new();
        let mut ids = HashSet::new();
        for m in &all {
            let included = match target {
                Some(t) => {
                    t.series_id.is_some()
                        && m.series_id == t.series_id
                        && m.meta.started_at < t.meta.started_at
                }
                None => m.series_id.as_deref() == Some(series_or_meeting_id),
            };
            if !included {
                continue;
            }
            ids.insert(m.meta.id);
            sources.push(MeetingRef::from(&m.meta));
            attendees.extend(document::participants(&m.meta, &m.transcript));
            let text = decisions(&m.summary);
            if !text.is_empty() {
                previous_decisions.push(text);
            }
        }
        ensure!(
            target.is_some() || !sources.is_empty(),
            "Серия или встреча не найдена"
        );
        let open_commitments = self
            .library
            .list_tasks(Some(false), None, false)?
            .into_iter()
            .filter(|task| ids.contains(&task.meeting_id))
            .map(Into::into)
            .collect();
        Ok(MeetingBriefDto {
            open_commitments,
            previous_decisions,
            attendees: attendees.into_iter().collect(),
            source_meetings: sources,
        })
    }

    pub fn preview_digest_count(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        folder: Option<&str>,
    ) -> Result<usize> {
        let period = period(start, end)?;
        Ok(self
            .library
            .list_meetings_with_meta()?
            .iter()
            .filter(|(m, meta)| {
                matches_folder(meta, folder)
                    && period.contains(meta.started_at, &Local)
                    && m.validate_source_paths().is_ok()
            })
            .count())
    }

    pub fn build_digest(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        folder: Option<&str>,
    ) -> Result<DigestDto> {
        let filter = DigestFilter {
            folder: folder.map(str::to_owned),
            ..Default::default()
        };
        let digest = self
            .library
            .digest(period(start, end)?, &filter, &Local, false)?;
        // Core renders an exclusive end date. Keep the visible heading in
        // exactly the same inclusive terms as the UI's date picker.
        let body = digest
            .markdown
            .split_once('\n')
            .context("Нет заголовка дайджеста")?
            .1;
        Ok(DigestDto {
            start_inclusive: start,
            end_inclusive: end,
            folder: filter.folder,
            meeting_count: digest.meetings.len(),
            markdown: format!("# Дайджест с {start} по {end} включительно\n{body}"),
            filter_stamp: match folder {
                Some(name) => format!("{start}/{end}/folder/{name}"),
                None => format!("{start}/{end}/all"),
            },
        })
    }

    pub fn privacy_summary(&self) -> PrivacySummaryDto {
        let audio_storage = match self.settings.retention_days {
            None => "Аудио хранится в папке встречи без ограничения срока.".into(),
            Some(0) => "Аудио удаляется после успешной расшифровки.".into(),
            Some(n) => {
                let unit = match (n % 100, n % 10) {
                    (11..=14, _) => "дней",
                    (_, 1) => "день",
                    (_, 2..=4) => "дня",
                    _ => "дней",
                };
                format!("Аудио хранится в папке встречи {n} {unit}.")
            }
        };
        let ai_processing = match self.settings.mode {
            Mode::Local => {
                "По умолчанию ИИ работает локально. Перед записью проверьте режим папки."
            }
            Mode::Hybrid => {
                "В гибридном режиме заметки и текст встречи могут быть отправлены внешнему ИИ."
            }
        };
        let library_sync = if self.library.is_shared() {
            "Общая библиотека. Сервис синхронизации может передавать файлы встреч, включая аудио."
        } else if likely_synced(self.library.root()) {
            "Папка библиотеки похожа на облачную. Проверьте синхронизацию файлов встреч и аудио."
        } else {
            "Общий режим отключён. Сторонние программы могут синхронизировать папку библиотеки."
        };
        let ktalk_access = match notetaker_llm::Config::path()
            .and_then(|p| notetaker_llm::ktalk::Settings::from_path(&p))
        {
            Ok(None) => "Доступ к Контур.Толку не настроен.",
            Ok(Some(s)) if s.auto_sync() => {
                "Включена автоматическая сверка с Контур.Толком через API."
            }
            Ok(Some(_)) => "Контур.Толк подключён. Автоматическая сверка отключена.",
            Err(_) => "Не удалось проверить настройки доступа к Контур.Толку.",
        };
        PrivacySummaryDto {
            audio_storage,
            transcription: "Речь распознаётся на этом устройстве.".into(),
            ai_processing: ai_processing.into(),
            library_sync: library_sync.into(),
            ktalk_access: ktalk_access.into(),
        }
    }
}

fn period(start: NaiveDate, end: NaiveDate) -> Result<DigestPeriod> {
    ensure!(start <= end, "Конец периода раньше начала");
    Ok(DigestPeriod {
        start,
        end: end.succ_opt().context("Дата вне допустимого диапазона")?,
    })
}

fn task_at(meta: &MeetingMeta, summary: &str, line: usize) -> Result<Task> {
    let mut task = parse_tasks(summary, meta.started_at.with_timezone(&Local).date_naive())
        .into_iter()
        .find(|task| task.line == line)
        .context("Задача не найдена в документе")?;
    task.meeting_id = meta.id;
    task.meeting_title.clone_from(&meta.title);
    Ok(task)
}

#[cfg(test)]
#[test]
fn relations_use_the_open_library_and_folder_subtree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let service = NotetakerService::new(Library::open(temp.path())?, AppSettings::default());
    let mut ids = Vec::new();
    for folder in [None, Some("team/app"), Some("team-other")] {
        let mut meta = MeetingMeta::new("Релиз", chrono::Utc::now());
        meta.folder = folder.map(str::to_owned);
        ids.push(meta.id);
        service.library.create_meeting(meta)?;
    }
    let related = service.related_meetings(ids[0], 1)?;
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].id, ids[2]);
    let scoped = service.topic_timeline("релиз", Some("team"), 10)?;
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].meeting_id, ids[1]);
    assert_eq!(
        service.topic_timeline("релиз", Some(""), 10)?[0].meeting_id,
        ids[0]
    );
    assert_eq!(service.topic_timeline("релиз", None, 10)?.len(), 3);
    Ok(())
}

#[cfg(test)]
mod template_tests {
    use super::*;

    #[test]
    fn studio_uses_open_library_and_serializes_template_details() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let service = NotetakerService::new(Library::open(temp.path())?, AppSettings::default());
        let original = service.save_user_template("demo", "Demo", "Description", "Instructions")?;
        let copy = service.duplicate_template("demo", "copy", "Another")?;
        let templates = service.list_templates_detailed()?;
        assert!(templates.contains(&original));
        assert!(templates.contains(&copy));
        assert_eq!(
            serde_json::to_value(copy)?,
            serde_json::json!({
                "id":"copy", "name":"Another", "description":"Description",
                "body":"Instructions", "builtin":false,
                "path":service.library.root().join(".templates").join("copy.md"),
            })
        );
        service.delete_user_template("demo")?;
        assert!(!service.list_templates_detailed()?.contains(&original));
        Ok(())
    }
}
