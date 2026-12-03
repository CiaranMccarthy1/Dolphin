//! Application state and the UI/backend message boundary.

pub(crate) mod browser;
pub(crate) mod editor;
pub(crate) mod edits;
pub(crate) mod export;
pub(crate) mod inspector;
pub(crate) mod library;
pub(crate) mod results;
mod sessions;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{DbBackend, MySql, PostgreSql, Sqlite};
use crate::storage::Engine;
use crate::storage::{Storage, Workspace};

pub(crate) use crate::storage::{
    EditorFont, FONT_SIZES, PasswordInput, PasswordStore, Preferences, Profile, SslMode, Theme,
};
pub(crate) use sessions::{Session, SessionStatus};
use sessions::{SessionCommand, SessionEvent};

pub(crate) enum Command {
    SaveEditor(u64, Workspace),
    FormatSql(Uuid, String, Engine),
    HistoryLimit(usize),
    ChangeSnippet(library::SnippetChange),
    Export(export::Export),
    SortResult(results::SortRequest),
    CopyRows(results::CopyRows),
    Save(Profile, PasswordInput),
    Delete(Uuid),
    Test(Profile, PasswordInput, oneshot::Receiver<()>),
    Open(Profile, PasswordInput),
    Session(Uuid, SessionCommand),
    FrameTimes {
        grid_rows: Option<usize>,
        frames: u64,
        mean_ms: f64,
        max_ms: f64,
        ui_max_ms: f64,
    },
}

enum Event {
    History(Result<library::HistorySnapshot>),
    Snippets(Result<Vec<library::Snippet>>),
    Exported(Result<Option<export::Exported>>),
    Sorted(results::Sorted),
    Copied(Result<String, &'static str>),
    EditorLoaded(Result<Workspace>),
    EditorSaved(u64, Result<()>),
    Formatted(Uuid, Result<(String, String)>),
    Loaded(Result<Vec<Profile>>),
    Changed(Result<(Vec<Profile>, Option<String>)>),
    Tested(Result<Duration>),
    TestCanceled,
    Session(Uuid, SessionEvent),
}

pub(crate) enum Activity {
    Loading,
    Saving,
    Deleting,
    Testing(Instant),
}

pub(crate) struct Notice {
    pub text: String,
    pub error: bool,
}

pub(crate) struct App {
    commands: UnboundedSender<Command>,
    events: Receiver<Event>,
    cancel_test: Option<oneshot::Sender<()>>,
    pub profiles: Vec<Profile>,
    pub activity: Option<Activity>,
    pub notice: Option<Notice>,
    pub ready: bool,
    pub history: Option<library::HistorySnapshot>,
    pub snippets: Option<Vec<library::Snippet>>,
    pub history_notice: Option<String>,
    pub snippet_notice: Option<String>,
    pub snippet_pending: bool,
    pub export_pending: bool,
    pub export_notice: Option<Notice>,
    pub clipboard_notice: Option<&'static str>,
    pub sessions: Vec<Session>,
    pub inspectors: Vec<inspector::Inspector>,
    pub active_inspector: Option<Uuid>,
    pub selected: Option<Uuid>,
    pub editor: Workspace,
    pub editor_loaded: bool,
    pub editor_notice: Option<String>,
    pub format_pending: Option<Uuid>,
    pub format_notice: Option<Notice>,
    pub editor_revision: u64,
    pub editor_saved: u64,
    pub editor_due: Option<Instant>,
    pub draft_changes: HashMap<Uuid, u64>,
}

impl App {
    pub fn new(ctx: egui::Context, runtime: &Handle, done: oneshot::Sender<()>) -> Self {
        let (commands, requests) = mpsc::unbounded_channel();
        let (events, responses) = mpsc::channel(16);
        runtime.spawn(async move {
            worker(requests, EventSender { ctx, events }).await;
            let _ = done.send(());
        });
        Self {
            commands,
            events: responses,
            cancel_test: None,
            profiles: Vec::new(),
            activity: Some(Activity::Loading),
            notice: None,
            ready: false,
            history: None,
            snippets: None,
            history_notice: None,
            snippet_notice: None,
            snippet_pending: false,
            export_pending: false,
            export_notice: None,
            clipboard_notice: None,
            sessions: Vec::new(),
            inspectors: Vec::new(),
            active_inspector: None,
            selected: None,
            editor: Workspace::default(),
            editor_loaded: false,
            editor_notice: None,
            format_pending: None,
            format_notice: None,
            editor_revision: 0,
            editor_saved: 0,
            editor_due: None,
            draft_changes: HashMap::new(),
        }
    }

    pub fn test(&mut self, profile: Profile, input: PasswordInput) {
        let (cancel, canceled) = oneshot::channel();
        self.dispatch(Command::Test(profile, input, canceled));
        self.cancel_test = Some(cancel);
    }

    pub fn cancel_test(&mut self) {
        if let Some(cancel) = self.cancel_test.take() {
            let _ = cancel.send(());
        }
    }

    pub fn dispatch(&mut self, command: Command) {
        let activity = match command {
            Command::Save(..) => Activity::Saving,
            Command::Delete(..) => Activity::Deleting,
            Command::Test(..) => Activity::Testing(Instant::now()),
            Command::Open(..)
            | Command::Session(..)
            | Command::FrameTimes { .. }
            | Command::SaveEditor(..)
            | Command::FormatSql(..)
            | Command::SortResult(..)
            | Command::CopyRows(..)
            | Command::HistoryLimit(..)
            | Command::ChangeSnippet(..)
            | Command::Export(..) => {
                if self.commands.send(command).is_err() {
                    self.worker_stopped();
                }
                return;
            }
        };
        self.notice = None;
        match self.commands.send(command) {
            Ok(()) => self.activity = Some(activity),
            Err(_) => self.worker_stopped(),
        }
    }

    fn worker_stopped(&mut self) {
        self.notice = Some(Notice {
            text: "The connection worker stopped.".into(),
            error: true,
        });
    }

    pub fn update(&mut self, ctx: &egui::Context) -> bool {
        if let Some(due) = self.editor_due {
            if Instant::now() >= due {
                self.persist_editor();
            } else {
                ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
            }
        }
        let mut close_dialog = false;
        for _ in 0..16 {
            match self.events.try_recv() {
                Ok(Event::History(result)) => match result {
                    Ok(snapshot) => {
                        self.history = Some(snapshot);
                        self.history_notice = None;
                    }
                    Err(error) => self.history_notice = Some(format!("{error:#}")),
                },
                Ok(Event::Snippets(result)) => {
                    self.snippet_pending = false;
                    match result {
                        Ok(snippets) => {
                            self.snippets = Some(snippets);
                            self.snippet_notice = None;
                        }
                        Err(error) => self.snippet_notice = Some(format!("{error:#}")),
                    }
                }
                Ok(Event::Exported(result)) => {
                    self.export_pending = false;
                    self.export_notice = match result {
                        Ok(Some(exported)) => Some(Notice {
                            text: format!(
                                "Exported {} rows to {}",
                                exported.rows,
                                exported.path.display()
                            ),
                            error: false,
                        }),
                        Ok(None) => None,
                        Err(error) => Some(Notice {
                            text: format!("{error:#}"),
                            error: true,
                        }),
                    };
                }
                Ok(Event::Sorted(sorted)) => self.apply_sort(sorted),
                Ok(Event::Copied(result)) => match result {
                    Ok(text) => {
                        self.clipboard_notice = None;
                        ctx.copy_text(text);
                    }
                    Err(error) => self.clipboard_notice = Some(error),
                },
                Ok(Event::EditorLoaded(Ok(workspace))) => {
                    self.editor = workspace;
                    self.editor_loaded = true;
                }
                Ok(Event::EditorLoaded(Err(error))) => {
                    self.editor_notice = Some(format!("{error:#}"))
                }
                Ok(Event::EditorSaved(revision, result)) => match result {
                    Ok(()) => {
                        self.editor_saved = revision;
                        self.draft_changes.retain(|_, changed| *changed > revision);
                        self.editor_notice = None;
                    }
                    Err(error) => self.editor_notice = Some(format!("{error:#}")),
                },
                Ok(Event::Formatted(id, result)) => self.apply_format(id, result),
                Ok(Event::Session(id, event)) => self.update_session(id, event),
                Ok(event) => close_dialog |= self.update_profiles(event),
                Err(mpsc::error::TryRecvError::Disconnected) if self.activity.take().is_some() => {
                    self.worker_stopped();
                    break;
                }
                Err(_) => break,
            }
        }
        if !self.events.is_empty() {
            ctx.request_repaint();
        }
        close_dialog
    }

    fn update_profiles(&mut self, event: Event) -> bool {
        self.activity = None;
        self.cancel_test = None;
        let error = match event {
            Event::Loaded(Ok(profiles)) => {
                self.profiles = profiles;
                self.ready = true;
                return false;
            }
            Event::Changed(Ok((profiles, warning))) => {
                self.profiles = profiles;
                self.notice = warning.map(|text| Notice { text, error: true });
                return true;
            }
            Event::Tested(Ok(elapsed)) => {
                self.notice = Some(Notice {
                    text: format!(
                        "Connection successful ({:.1} ms)",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    error: false,
                });
                return false;
            }
            Event::TestCanceled => {
                self.notice = Some(Notice {
                    text: "Connection test canceled.".into(),
                    error: false,
                });
                return false;
            }
            Event::Loaded(Err(error)) | Event::Changed(Err(error)) | Event::Tested(Err(error)) => {
                error
            }
            Event::Session(..)
            | Event::EditorLoaded(..)
            | Event::EditorSaved(..)
            | Event::Formatted(..)
            | Event::Sorted(..)
            | Event::Copied(..)
            | Event::History(..)
            | Event::Snippets(..)
            | Event::Exported(..) => return false,
        };
        self.notice = Some(Notice {
            text: format!("{error:#}"),
            error: true,
        });
        false
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.editor_saved < self.editor_revision {
            self.editor_due = Some(Instant::now());
            self.persist_editor();
        }
    }
}

#[derive(Clone)]
struct EventSender {
    ctx: egui::Context,
    events: Sender<Event>,
}

impl EventSender {
    async fn send(&self, event: Event) {
        if self.events.send(event).await.is_ok() {
            self.ctx.request_repaint();
        }
    }

    async fn session(&self, id: Uuid, event: SessionEvent) {
        self.send(Event::Session(id, event)).await;
    }
}

async fn worker(mut commands: UnboundedReceiver<Command>, events: EventSender) {
    let mut storage = match tokio::task::block_in_place(Storage::open) {
        Ok(storage) => storage,
        Err(error) => {
            events.send(Event::Loaded(Err(error))).await;
            return;
        }
    };
    events
        .send(Event::Loaded(Ok(storage.profiles().to_vec())))
        .await;
    events
        .send(Event::EditorLoaded(tokio::task::block_in_place(|| {
            storage.load_editor()
        })))
        .await;
    let mut history = match tokio::task::block_in_place(|| storage.history()) {
        Ok(history) => {
            events.send(Event::History(Ok(history.snapshot()))).await;
            Some(history)
        }
        Err(error) => {
            events.send(Event::History(Err(error))).await;
            None
        }
    };
    let mut snippets = match tokio::task::block_in_place(|| storage.load_snippets()) {
        Ok(snippets) => {
            events.send(Event::Snippets(Ok(snippets.clone()))).await;
            Some(snippets)
        }
        Err(error) => {
            events.send(Event::Snippets(Err(error))).await;
            None
        }
    };
    let (history_tx, mut history_rx) = mpsc::unbounded_channel();
    let mut sessions = HashMap::<Uuid, UnboundedSender<SessionCommand>>::new();
    let mut session_tasks = tokio::task::JoinSet::new();

    loop {
        let command = tokio::select! {
            biased;
            Some(entry) = history_rx.recv() => {
                if let Some(store) = &mut history {
                    let result = tokio::task::block_in_place(|| store.record(entry)).map(|()| store.snapshot());
                    events.send(Event::History(result)).await;
                }
                continue;
            }
            Some(_) = session_tasks.join_next(), if !session_tasks.is_empty() => continue,
            command = commands.recv() => {
                let Some(command) = command else { break };
                command
            }
        };
        let event = match command {
            Command::HistoryLimit(limit) => {
                let Some(store) = &mut history else { continue };
                Event::History(
                    tokio::task::block_in_place(|| store.set_limit(limit))
                        .map(|()| store.snapshot()),
                )
            }
            Command::ChangeSnippet(change) => {
                let Some(current) = &mut snippets else {
                    continue;
                };
                let mut next = current.clone();
                match change {
                    library::SnippetChange::Save(mut snippet) => {
                        snippet.name = snippet.name.trim().to_owned();
                        snippet.folder = snippet.folder.trim().to_owned();
                        if snippet.name.is_empty() || snippet.sql.trim().is_empty() {
                            events
                                .send(Event::Snippets(Err(anyhow::anyhow!(
                                    "A snippet needs a name and SQL"
                                ))))
                                .await;
                            continue;
                        }
                        if let Some(saved) = next.iter_mut().find(|saved| saved.id == snippet.id) {
                            *saved = snippet;
                        } else {
                            next.push(snippet);
                        }
                    }
                    library::SnippetChange::Delete(id) => next.retain(|snippet| snippet.id != id),
                }
                let result = tokio::task::block_in_place(|| storage.save_snippets(&next));
                Event::Snippets(result.map(|()| {
                    *current = next;
                    current.clone()
                }))
            }
            Command::Export(job) => {
                let events = events.clone();
                tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(move || job.run())
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result);
                    events.send(Event::Exported(result)).await;
                });
                continue;
            }
            Command::SortResult(request) => {
                let events = events.clone();
                tokio::spawn(async move {
                    if let Ok(sorted) = tokio::task::spawn_blocking(move || request.run()).await {
                        events.send(Event::Sorted(sorted)).await;
                    }
                });
                continue;
            }
            Command::CopyRows(request) => {
                let events = events.clone();
                tokio::spawn(async move {
                    if let Ok(copied) = tokio::task::spawn_blocking(move || request.format()).await
                    {
                        events.send(Event::Copied(copied)).await;
                    }
                });
                continue;
            }
            Command::FormatSql(id, source, engine) => {
                let events = events.clone();
                tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let formatted = editor::intelligence::format_sql(&source, engine)?;
                        Ok((source, formatted))
                    })
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result);
                    events.send(Event::Formatted(id, result)).await;
                });
                continue;
            }
            Command::SaveEditor(revision, workspace) => {
                let result = tokio::task::block_in_place(|| storage.save_editor(&workspace));
                if result.is_err() && events.events.is_closed() {
                    tracing::error!("Could not save the editor workspace on exit");
                }
                Event::EditorSaved(revision, result)
            }
            Command::Save(profile, input) => Event::Changed(tokio::task::block_in_place(|| {
                profile.validate()?;
                if profile.engine == Engine::MySql {
                    MySql::connection_url(&profile)?;
                }
                let warning = storage.save(profile, &input)?;
                Ok((storage.profiles().to_vec(), warning))
            })),
            Command::Delete(id) => Event::Changed(tokio::task::block_in_place(|| {
                let warning = storage.delete(id)?;
                Ok((storage.profiles().to_vec(), warning))
            })),
            Command::Test(profile, input, canceled) => {
                let password = tokio::task::block_in_place(|| storage.password(&profile, input));
                match password {
                    Ok(password) => tokio::select! {
                        biased;
                        _ = canceled => Event::TestCanceled,
                        result = async {
                            match profile.engine {
                                Engine::MySql => MySql::test_connection(&profile, &password).await,
                                Engine::PostgreSql => PostgreSql::test_connection(&profile, &password).await,
                                Engine::Sqlite => Sqlite::test_connection(&profile, &password).await,
                            }
                        } => Event::Tested(result.map_err(Into::into)),
                    },
                    Err(error) => Event::Tested(Err(error)),
                }
            }
            Command::Open(profile, input) => {
                let id = profile.id;
                match tokio::task::block_in_place(|| storage.password(&profile, input)) {
                    Ok(password) => {
                        let (requests, queue) = mpsc::unbounded_channel();
                        sessions.insert(id, requests);
                        session_tasks.spawn(sessions::run(
                            profile,
                            password,
                            queue,
                            events.clone(),
                            history_tx.clone(),
                        ));
                    }
                    Err(error) => {
                        events
                            .session(id, SessionEvent::Lost(format!("{error:#}")))
                            .await
                    }
                }
                continue;
            }
            Command::Session(id, request) => {
                let disconnect = matches!(request, SessionCommand::Disconnect);
                let sender = if disconnect {
                    sessions.remove(&id)
                } else {
                    sessions.get(&id).cloned()
                };
                if sender.is_none_or(|sender| sender.send(request).is_err()) {
                    let event = if disconnect {
                        SessionEvent::Closed
                    } else {
                        SessionEvent::Lost("The connection is closed.".into())
                    };
                    events.session(id, event).await;
                }
                continue;
            }
            Command::FrameTimes {
                grid_rows,
                frames,
                mean_ms,
                max_ms,
                ui_max_ms,
            } => {
                if let Some(rows) = grid_rows {
                    tracing::debug!(target: "dolphin::grid_frames", rows, frames, mean_ms, max_ms, ui_max_ms, "UI frames while scrolling the result grid");
                } else {
                    tracing::debug!(target: "dolphin::frames", frames, mean_ms, max_ms, ui_max_ms, "UI frames while a query was running");
                }
                continue;
            }
        };
        events.send(event).await;
    }
    session_tasks.shutdown().await;
}
