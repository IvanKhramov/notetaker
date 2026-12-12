//! Preview every outgoing payload and require a separate Local consent checkbox.
use crate::state::AppState;
use eframe::egui;
use notetaker_core::{Library, Task};
use notetaker_llm::trackers::{self, Preview};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
};

enum Response {
    Preview(Vec<Preview>),
    Sent {
        paths: Vec<PathBuf>,
        error: Option<String>,
    },
}
#[derive(Default)]
pub struct Panel {
    receiver: Option<Receiver<Result<Response, String>>>,
    previews: Vec<Preview>,
    open: bool,
    local_consent: bool,
    message: String,
}
impl Panel {
    fn launch(
        &mut self,
        ctx: &egui::Context,
        job: impl FnOnce() -> anyhow::Result<Response> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let ctx = ctx.clone();
        self.message.clear();
        std::thread::spawn(move || {
            let _ = tx.send(job().map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
    }
    pub fn can_prepare(&self, state: &AppState) -> bool {
        self.receiver.is_none()
            && !state.unsaved()
            && !state.recording.busy()
            && state.enhancing.is_none()
    }
    pub fn prepare(&mut self, ctx: &egui::Context, state: &AppState, tasks: Vec<Task>) {
        if !self.can_prepare(state) {
            return;
        }
        self.open = true;
        self.previews.clear();
        self.local_consent = false;
        let root = state.settings.library.clone();
        self.launch(ctx, move || {
            let library = Library::open(root)?;
            let folders = library.load_folders()?.value;
            let mut previews = Vec::new();
            for task in tasks
                .into_iter()
                .filter(|t| !t.completed && t.issue_url.is_none())
            {
                let meta = task.meeting(&library)?.read_meta()?;
                let config = meta
                    .folder
                    .as_ref()
                    .and_then(|f| folders.get(f))
                    .and_then(|f| f.tracker.clone())
                    .ok_or_else(|| anyhow::anyhow!("Настройте трекер в папке встречи"))?;
                previews.push(trackers::preview(&library, task, config)?);
            }
            anyhow::ensure!(
                !previews.is_empty(),
                "Нет новых открытых задач для отправки"
            );
            Ok(Response::Preview(previews))
        });
    }
    pub fn poll(&mut self, ctx: &egui::Context, state: &mut AppState) {
        if let Some(result) = crate::worker::poll_result(ctx, &mut self.receiver) {
            match result {
                Ok(Response::Preview(p)) => self.previews = p,
                Ok(Response::Sent { paths, error }) => {
                    self.previews.drain(..paths.len());
                    self.message = format!(
                        "Отправлено: {}",
                        crate::wording::count(paths.len() as u64, crate::wording::TASKS)
                    );
                    if let Some(error) = error {
                        self.message.push_str(&format!(". Ошибка: {error}"));
                    }
                    for path in paths.into_iter().collect::<std::collections::BTreeSet<_>>() {
                        if let Some(doc) = state.documents.get(&path)
                            && !doc.dirty.any()
                            && !doc.saving
                        {
                            let meeting = doc.data.meeting.clone();
                            state.load_document(meeting);
                        }
                    }
                    state.refresh_tasks();
                    state.refresh();
                }
                Err(e) => {
                    self.message = e;
                    state.refresh_tasks();
                }
            }
        }
        let mut open = self.open;
        let mut cancel = false;
        let sending = self.receiver.is_some() && !self.previews.is_empty();
        crate::theme::modal(ctx, "Отправить в трекер: предварительный просмотр")
            .open(&mut open)
            .closable(!sending)
            .default_width(680.0)
            .show(ctx, |ui| {
                if self.receiver.is_some() {
                    crate::theme::spinner(ui);
                }
                egui::ScrollArea::vertical()
                    .id_salt("tracker_previews")
                    .max_height((ctx.content_rect().height() * 0.45).max(80.0))
                    .show(ui, |ui| {
                    for p in &self.previews {
                        crate::theme::card(crate::theme::Palette::of(ui), false).show(ui, |ui| {
                            ui.strong(&p.task.text);
                            ui.label(&p.endpoint);
                            ui.small(&p.context.summary_excerpt);
                            crate::theme::disclosure("Данные для отправки").show(ui, |ui| {
                                let json = serde_json::to_string_pretty(&p.body).unwrap_or_default();
                                ui.add(egui::Label::new(egui::RichText::new(json).monospace()).wrap());
                            });
                        });
                        ui.separator();
                    }
                });
                let local = self.previews.iter().any(|p| p.local);
                if local {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "Это данные локальной встречи. Задача и фрагмент конспекта покинут компьютер.",
                    );
                    ui.add(crate::theme::Checkbox::new(
                        &mut self.local_consent,
                        "Подтверждаю отправку данных локальной встречи в трекер",
                    ));
                }
                crate::theme::footer(ui, |ui| {
                    cancel = ui
                        .add_enabled(!sending, crate::theme::styled_button(
                            crate::theme::Palette::of(ui), "Отмена", crate::theme::ButtonStyle::Ghost,
                        ))
                        .clicked();
                    if ui
                        .add_enabled(
                            self.receiver.is_none()
                                && !self.previews.is_empty()
                                && (!local || self.local_consent)
                                && !state.unsaved()
                                && !state.recording.busy()
                                && state.enhancing.is_none(),
                            crate::theme::styled_button(
                                crate::theme::Palette::of(ui),
                                "Отправить",
                                crate::theme::ButtonStyle::Primary,
                            ),
                        )
                        .clicked()
                    {
                        let previews = self.previews.clone();
                        let consent = self.local_consent;
                        let root = state.settings.library.clone();
                        self.launch(ctx, move || {
                            let l = Library::open(root)?;
                            let mut paths = Vec::new();
                            for p in previews {
                                let path = p.task.path.clone();
                                if let Err(error) = send_one(&l, p, consent) {
                                    return Ok(Response::Sent {
                                        paths,
                                        error: Some(format!("{error:#}")),
                                    });
                                }
                                paths.push(path);
                            }
                            Ok(Response::Sent { paths, error: None })
                        });
                    }
                });
                ui.label(&self.message);
            });
        self.open = open && !cancel;
        if !self.open && !sending {
            self.receiver = None;
            self.previews.clear();
        }
    }
}

fn send_one(library: &Library, mut outgoing: Preview, consent: bool) -> anyhow::Result<()> {
    // Earlier items in this batch only append issue links. Reload
    // revisions, but reject changes to any originally previewed task.
    library.reindex_incremental()?;
    let current = library
        .list_tasks(None, None, false)?
        .into_iter()
        .find(|t| t.meeting_id == outgoing.task.meeting_id && t.line == outgoing.task.line)
        .ok_or_else(|| anyhow::anyhow!("Задача больше не найдена"))?;
    anyhow::ensure!(
        current.completed == outgoing.task.completed
            && current.text == outgoing.task.text
            && current.owner == outgoing.task.owner
            && current.due_text == outgoing.task.due_text,
        "Задача изменилась; обновите просмотр"
    );
    if current.issue_url.is_some() {
        return Ok(());
    }
    outgoing.task = current;
    trackers::send(
        library,
        &outgoing,
        consent,
        &notetaker_llm::OsCredentialStore,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_send_reloads_successes_and_leaves_only_unsent_previews() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let meeting = library
            .create_meeting(notetaker_core::MeetingMeta::new("Test", chrono::Utc::now()))
            .unwrap();
        meeting.write_enhanced("- [ ] First\n- [ ] Second").unwrap();
        library.reindex_incremental().unwrap();
        let previews: Vec<_> = library
            .list_tasks(None, None, false)
            .unwrap()
            .into_iter()
            .map(|task| {
                trackers::preview(
                    &library,
                    task,
                    notetaker_core::folders::TrackerConfig {
                        base_url: "https://example.com".into(),
                        ..Default::default()
                    },
                )
                .unwrap()
            })
            .collect();
        assert_eq!(previews.len(), 2);
        let remaining = previews[1].task.line;
        let (mut state, commands, _events) = crate::test_ui::state();
        state.settings.library = root.path().into();
        let path = meeting.path().to_owned();
        state.selected = Some(path.clone());
        state.documents.insert(
            path.clone(),
            crate::state::Document::new(crate::worker::DocumentData::read(meeting).unwrap()),
        );
        let (tx, rx) = mpsc::channel();
        let mut panel = Panel {
            receiver: Some(rx),
            open: true,
            previews,
            ..Default::default()
        };
        tx.send(Ok(Response::Sent {
            paths: vec![path.clone()],
            error: Some("offline".into()),
        }))
        .unwrap();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        crate::test_ui::frame(&ctx, vec![], &mut |_| panel.poll(&ctx, &mut state))
            .drop_without_applying_deltas();
        assert!(
            commands
                .try_iter()
                .any(|cmd| matches!(cmd, crate::worker::Command::Load(m) if m.path() == path))
        );
        assert_eq!(panel.previews.len(), 1);
        assert_eq!(panel.previews[0].task.line, remaining);
        assert!(panel.message.contains("offline"));
    }
}
