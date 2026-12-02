//! Application state and the UI/backend message boundary.

use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{DbBackend, MySql};
use crate::storage::Storage;

pub(crate) use crate::storage::{PasswordInput, PasswordStore, Profile, SslMode};

pub(crate) enum Command {
    Save(Profile, PasswordInput),
    Delete(Uuid),
    Test(Profile, PasswordInput, oneshot::Receiver<()>),
}

enum Event {
    Loaded(Result<Vec<Profile>>),
    Changed(Result<(Vec<Profile>, Option<String>)>),
    Tested(Result<Duration>),
    TestCanceled,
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
    events: UnboundedReceiver<Event>,
    cancel_test: Option<oneshot::Sender<()>>,
    pub profiles: Vec<Profile>,
    pub activity: Option<Activity>,
    pub notice: Option<Notice>,
    pub ready: bool,
}

impl App {
    pub fn new(ctx: egui::Context, runtime: &Handle) -> Self {
        let (commands, requests) = mpsc::unbounded_channel();
        let (events, responses) = mpsc::unbounded_channel();
        runtime.spawn(worker(ctx, requests, events));
        Self {
            commands,
            events: responses,
            cancel_test: None,
            profiles: Vec::new(),
            activity: Some(Activity::Loading),
            notice: None,
            ready: false,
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
        };
        self.notice = None;
        match self.commands.send(command) {
            Ok(()) => self.activity = Some(activity),
            Err(_) => {
                self.notice = Some(Notice {
                    text: "The connection worker stopped.".into(),
                    error: true,
                })
            }
        }
    }

    pub fn update(&mut self) -> bool {
        let event = match self.events.try_recv() {
            Ok(event) => event,
            Err(mpsc::error::TryRecvError::Disconnected) if self.activity.take().is_some() => {
                self.notice = Some(Notice {
                    text: "The connection worker stopped.".into(),
                    error: true,
                });
                return false;
            }
            Err(_) => return false,
        };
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
        };
        self.notice = Some(Notice {
            text: format!("{error:#}"),
            error: true,
        });
        false
    }
}

async fn worker(
    ctx: egui::Context,
    mut commands: UnboundedReceiver<Command>,
    events: UnboundedSender<Event>,
) {
    let send = |event| {
        if events.send(event).is_ok() {
            ctx.request_repaint();
        }
    };
    let mut storage = match tokio::task::block_in_place(Storage::open) {
        Ok(storage) => storage,
        Err(error) => {
            send(Event::Loaded(Err(error)));
            return;
        }
    };
    send(Event::Loaded(Ok(storage.profiles().to_vec())));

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
        };
        send(event);
    }
}
