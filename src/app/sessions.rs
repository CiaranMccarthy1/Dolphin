use std::pin::pin;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use tokio::sync::{mpsc::UnboundedReceiver, oneshot};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::db::{CancelOutcome, Cell, Column, DbBackend, MySql, QueryEvent};

use super::browser::{self, Browser, Load, Metadata};
use super::editor::Run;
use super::{App, Command, EventSender, Notice, PasswordInput, Profile};

pub(crate) enum SessionCommand {
    Execute {
        text: String,
        run: Run,
        schema: String,
        row_limit: usize,
        cancel: oneshot::Receiver<()>,
    },
    Metadata(Load, oneshot::Receiver<()>),
    Disconnect,
}

pub(super) enum SessionEvent {
    Connected,
    Lost(String),
    Closed,
    Query(QueryEvent),
    Metadata(Result<Metadata, String>),
    QueryEnded { elapsed: Duration, notice: Notice },
}

#[derive(PartialEq, Eq)]
pub(crate) enum SessionStatus {
    Connecting,
    Connected,
    Lost(String),
    Closing,
}

#[derive(Default)]
pub(crate) struct QueryOutput {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: u64,
    pub warnings: u64,
    pub limit: Option<usize>,
    pub elapsed: Option<Duration>,
    pub notice: Option<Notice>,
}

pub(crate) struct Session {
    pub profile: Profile,
    pub browser: Browser,
    pub status: SessionStatus,
    pub output_tab: Option<Uuid>,
    pub row_limit: usize,
    pub started: Option<Instant>,
    pub output: QueryOutput,
    cancel: Option<oneshot::Sender<()>>,
}

impl App {
    pub fn open(&mut self, profile: Profile, passphrase: Zeroizing<String>) {
        let id = profile.id;
        self.selected = Some(id);
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
        {
            if !matches!(session.status, SessionStatus::Lost(_)) {
                return;
            }
            session.profile = profile.clone();
            session.status = SessionStatus::Connecting;
            session.browser.reset();
        } else {
            self.sessions.push(Session {
                profile: profile.clone(),
                browser: Browser::default(),
                status: SessionStatus::Connecting,
                output_tab: None,
                row_limit: 10_000,
                started: None,
                output: QueryOutput::default(),
                cancel: None,
            });
        }
        self.dispatch(Command::Open(
            profile,
            PasswordInput {
                passphrase,
                ..PasswordInput::default()
            },
        ));
    }

    pub fn execute(&mut self, tab_id: Uuid, run: Run) {
        if let Some(tab) = self.editor.tabs.iter().find(|tab| tab.id == tab_id)
            && let Some(id) = tab.profile
            && let Some(session) = self
                .sessions
                .iter_mut()
                .find(|session| session.profile.id == id)
            && session.status == SessionStatus::Connected
            && session.started.is_none()
            && !session.browser.loading()
            && !tab.text.trim().is_empty()
        {
            let (send, cancel) = oneshot::channel();
            session.cancel = Some(send);
            session.started = Some(Instant::now());
            session.output = QueryOutput::default();
            session.output_tab = Some(tab_id);
            let request = SessionCommand::Execute {
                text: tab.text.clone(),
                schema: tab.schema.clone(),
                run,
                row_limit: session.row_limit,
                cancel,
            };
            self.dispatch(Command::Session(id, request));
        }
    }

    pub fn cancel(&mut self, id: Uuid) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
            && let Some(cancel) = session.cancel.take()
        {
            let _ = cancel.send(());
        }
    }

    pub fn disconnect(&mut self, id: Uuid) {
        self.cancel(id);
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
        {
            session.status = SessionStatus::Closing;
            session.browser.cancel();
            self.dispatch(Command::Session(id, SessionCommand::Disconnect));
        }
    }

    pub(super) fn update_session(&mut self, id: Uuid, event: SessionEvent) {
        if matches!(event, SessionEvent::Closed)
            || (matches!(event, SessionEvent::Lost(_))
                && self.sessions.iter().any(|session| {
                    session.profile.id == id && session.status == SessionStatus::Closing
                }))
        {
            self.sessions.retain(|session| session.profile.id != id);
            if self.selected == Some(id) {
                self.selected = None;
            }
            return;
        }
        let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
        else {
            return;
        };
        match event {
            SessionEvent::Connected if session.status != SessionStatus::Closing => {
                session.status = SessionStatus::Connected
            }
            SessionEvent::Lost(error) if session.status != SessionStatus::Closing => {
                session.status = SessionStatus::Lost(error);
                session.cancel = None;
                session.started = None;
                if session.browser.loading() {
                    session
                        .browser
                        .finish(Err("Metadata is unavailable while disconnected.".into()));
                }
            }
            SessionEvent::Metadata(result) => session.browser.finish(result),
            SessionEvent::Query(event) => match event {
                QueryEvent::Columns(columns) => {
                    session.output.columns = columns;
                    session.output.rows.clear();
                }
                QueryEvent::Rows(mut rows) => session.output.rows.append(&mut rows),
                QueryEvent::AffectedRows(affected) => session.output.affected += affected,
                QueryEvent::Warnings(warnings) => session.output.warnings += u64::from(warnings),
                QueryEvent::Limited(limit) => session.output.limit = Some(limit),
                QueryEvent::Elapsed(elapsed) => session.output.elapsed = Some(elapsed),
            },
            SessionEvent::QueryEnded { elapsed, notice } => {
                session.output.elapsed.get_or_insert(elapsed);
                session.output.notice = Some(notice);
                session.cancel = None;
                session.started = None;
            }
            _ => {}
        }
    }
}

pub(super) async fn run(
    profile: Profile,
    password: Zeroizing<String>,
    mut commands: UnboundedReceiver<SessionCommand>,
    events: EventSender,
) {
    let id = profile.id;
    let connect = tokio::select! {
        connection = MySql::connect(&profile, &password) => connection,
        _ = commands.recv() => {
            events.session(id, SessionEvent::Closed).await;
            return;
        }
    };
    drop(password);
    let mut connection = match connect {
        Ok(connection) => connection,
        Err(error) => {
            events
                .session(id, SessionEvent::Lost(error.to_string()))
                .await;
            return;
        }
    };
    events.session(id, SessionEvent::Connected).await;

    let mut keepalive = tokio::time::interval(Duration::from_secs(5));
    keepalive.reset();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(SessionCommand::Execute { text, run, schema, row_limit, cancel }) => {
                    let script = Script { statements: run.split(&text), schema, row_limit };
                    if let Some(error) = execute(id, &mut connection, &events, script, cancel).await {
                        events.session(id, SessionEvent::Lost(error)).await;
                        break;
                    }
                    keepalive.reset();
                }
                Some(SessionCommand::Metadata(request, cancel)) => {
                    let result = tokio::select! {
                        biased;
                        result = browser::load(&mut connection, request) => Some(result),
                        _ = cancel => None,
                    };
                    let result = match result {
                        Some(Ok(metadata)) => Ok(metadata),
                        Some(Err(error)) if !error.connection_lost() && !matches!(error, crate::db::ConnectError::Timeout(_)) => Err(error.to_string()),
                        result => {
                            let message = match result {
                                Some(Err(error)) => error.to_string(),
                                _ => "Metadata load canceled. The connection was closed.".into(),
                            };
                            events.session(id, SessionEvent::Lost(message)).await;
                            break;
                        }
                    };
                    events.session(id, SessionEvent::Metadata(result)).await;
                    keepalive.reset();
                }
                Some(SessionCommand::Disconnect) | None => {
                    let _ = connection.disconnect().await;
                    events.session(id, SessionEvent::Closed).await;
                    break;
                }
            },
            _ = keepalive.tick() => {
                if let Err(error) = connection.ping().await {
                    events.session(id, SessionEvent::Lost(error.to_string())).await;
                    break;
                }
            }
        }
    }
}

struct Script {
    statements: Vec<String>,
    schema: String,
    row_limit: usize,
}

async fn execute(
    id: Uuid,
    connection: &mut MySql,
    events: &EventSender,
    script: Script,
    mut canceled: oneshot::Receiver<()>,
) -> Option<String> {
    let started = Instant::now();
    let mut remaining = script.row_limit;
    let mut limited = false;
    let mut status = ("Query complete".into(), false, false);
    if script.statements.is_empty() {
        status.0 = "No SQL statement selected".into();
    } else if !script.schema.is_empty() {
        status = tokio::select! {
            result = connection.use_schema(&script.schema) => match result {
                Ok(()) => status,
                Err(error) => {
                    let lost = error.connection_lost() || matches!(error, crate::db::ConnectError::Timeout(_));
                    (error.to_string(), true, lost)
                }
            },
            _ = &mut canceled => ("Query canceled while selecting the schema. The connection was closed.".into(), false, true),
        };
    }

    if !status.1 && !status.2 {
        for sql in &script.statements {
            if !matches!(
                canceled.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ) {
                status.0 = "Query canceled".into();
                break;
            }
            let kill = connection.cancel(sql);
            let mut query = pin!(async {
                let mut result = pin!(connection.execute(sql, remaining));
                while let Some(event) = result.try_next().await? {
                    match event {
                        QueryEvent::Rows(ref rows) => remaining -= rows.len(),
                        QueryEvent::Elapsed(_) => continue,
                        QueryEvent::Limited(_) => {
                            if !limited {
                                limited = true;
                                events
                                    .session(
                                        id,
                                        SessionEvent::Query(QueryEvent::Limited(script.row_limit)),
                                    )
                                    .await;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    events.session(id, SessionEvent::Query(event)).await;
                }
                Ok::<_, crate::db::ConnectError>(())
            });
            status = tokio::select! {
                biased;
                result = &mut query => match result {
                    Ok(()) => continue,
                    Err(error) => (error.to_string(), true, error.connection_lost()),
                },
                _ = &mut canceled => {
                    let stopped = tokio::time::timeout(Duration::from_secs(5), async {
                        let outcome = kill.await?;
                        if outcome == CancelOutcome::Disconnected {
                            return Ok(outcome);
                        }
                        match query.await {
                            Err(error) if error.connection_lost() => Err(error),
                            _ => Ok(outcome),
                        }
                    }).await;
                    match stopped {
                        Ok(Ok(CancelOutcome::Interrupted)) => ("Query canceled".into(), false, false),
                        Ok(Ok(CancelOutcome::Disconnected)) => ("Query canceled. The connection was closed.".into(), false, true),
                        Ok(Err(error)) => (format!("Query canceled locally. Connection closed: {error}"), true, true),
                        Err(_) => ("Query canceled locally. The server did not confirm cancellation, so the connection was closed.".into(), true, true),
                    }
                }
            };
            break;
        }
    }

    let (text, error, lost) = status;
    let lost = lost.then(|| text.clone());
    events
        .session(
            id,
            SessionEvent::QueryEnded {
                elapsed: started.elapsed(),
                notice: Notice { text, error },
            },
        )
        .await;
    lost
}
