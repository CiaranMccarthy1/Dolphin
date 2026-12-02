//! Application state and the UI/backend message boundary.

pub(crate) mod browser;
mod sessions;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{DbBackend, MySql};
use crate::storage::Storage;

pub(crate) use crate::db::Cell;
pub(crate) use crate::storage::{PasswordInput, PasswordStore, Profile, SslMode};
pub(crate) use sessions::{Session, SessionStatus};
use sessions::{SessionCommand, SessionEvent};

pub(crate) enum Command {
    Save(Profile, PasswordInput),
    Delete(Uuid),
    Test(Profile, PasswordInput, oneshot::Receiver<()>),
    Open(Profile, PasswordInput),
    Session(Uuid, SessionCommand),
    FrameTimes {
        frames: u64,
        mean_ms: f64,
        max_ms: f64,
        ui_max_ms: f64,
    },
}

enum Event {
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
    pub sessions: Vec<Session>,
    pub selected: Option<Uuid>,
}

impl App {
    pub fn new(ctx: egui::Context, runtime: &Handle) -> Self {
        let (commands, requests) = mpsc::unbounded_channel();
        let (events, responses) = mpsc::channel(16);
        runtime.spawn(worker(requests, EventSender { ctx, events }));
        Self {
            commands,
            events: responses,
            cancel_test: None,
            profiles: Vec::new(),
            activity: Some(Activity::Loading),
            notice: None,
            ready: false,
            sessions: Vec::new(),
            selected: None,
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
            Command::Open(..) | Command::Session(..) | Command::FrameTimes { .. } => {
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
        let mut close_dialog = false;
        for _ in 0..16 {
            match self.events.try_recv() {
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
            Event::Session(..) => return false,
        };
        self.notice = Some(Notice {
            text: format!("{error:#}"),
            error: true,
        });
        false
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
    let mut sessions = HashMap::<Uuid, UnboundedSender<SessionCommand>>::new();

    while let Some(command) = commands.recv().await {
        let event = match command {
            Command::Save(profile, input) => Event::Changed(tokio::task::block_in_place(|| {
                MySql::connection_url(&profile)?;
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
                        result = MySql::test_connection(&profile, &password) => Event::Tested(result.map_err(Into::into)),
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
                        tokio::spawn(sessions::run(profile, password, queue, events.clone()));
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
                frames,
                mean_ms,
                max_ms,
                ui_max_ms,
            } => {
                tracing::debug!(target: "dolphin::frames", frames, mean_ms, max_ms, ui_max_ms, "UI frames while a query was running");
                continue;
            }
        };
        events.send(event).await;
    }
}
