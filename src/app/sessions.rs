use std::pin::pin;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use tokio::sync::{
    mpsc::{UnboundedReceiver, UnboundedSender},
    oneshot, watch,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::db::{CancelOutcome, DbBackend, MySql, PageLimit, PostgreSql, QueryEvent, Sqlite};

use super::browser::{self, Browser, Load, Metadata};
use super::editor::{Run, intelligence};
use super::inspector::{self, Loading};
use super::library::{HistoryEntry, Outcome};
use super::results::{MAX_ROWS, QueryOutput};
use super::{App, Command, EventSender, Notice, PasswordInput, Profile};

pub(crate) enum SessionCommand {
    Execute {
        text: String,
        run: Run,
        schema: String,
        safe_updates: bool,
        pages: watch::Sender<PageLimit>,
        cancel: oneshot::Receiver<()>,
    },
    Metadata(Load, oneshot::Receiver<()>),
    Inspect(browser::Table, inspector::Request, oneshot::Receiver<()>),
    Disconnect,
}

pub(super) enum SessionEvent {
    Connected(String),
    Lost(String),
    Closed,
    Query(QueryEvent),
    Review(Review),
    Schema(String),
    CatalogChanged,
    Metadata(Result<Metadata, String>),
    Inspected(Result<inspector::Response, String>),
    QueryEnded { elapsed: Duration, notice: Notice },
}

pub(crate) struct Review {
    pub count: usize,
    pub statements: Vec<String>,
    pub decision: oneshot::Sender<bool>,
}

#[derive(PartialEq, Eq)]
pub(crate) enum SessionStatus {
    Connecting,
    Connected,
    Lost(String),
    Closing,
}

pub(crate) struct Session {
    pub profile: Profile,
    pub browser: Browser,
    pub schema: String,
    pub version: Option<String>,
    pub review: Option<Review>,
    pub inspector: Option<Loading>,
    pub status: SessionStatus,
    pub output_tab: Option<Uuid>,
    pub row_limit: Option<usize>,
    page_size: usize,
    pub started: Option<Instant>,
    pub paused: bool,
    pub output: QueryOutput,
    cancel: Option<oneshot::Sender<()>>,
    pages: Option<watch::Sender<PageLimit>>,
}

impl Session {
    pub fn idle(&self) -> bool {
        self.status == SessionStatus::Connected
            && self.started.is_none()
            && !self.browser.loading()
            && self.inspector.is_none()
    }
}

impl App {
    pub fn open(&mut self, profile: Profile, passphrase: Zeroizing<String>) {
        let id = profile.id;
        let default_schema = if profile.engine == crate::storage::Engine::Sqlite {
            "main".to_owned()
        } else {
            profile.schema.clone()
        };
        self.selected = Some(id);
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
        {
            if !matches!(session.status, SessionStatus::Lost(_)) {
                return;
            }
            session.schema = default_schema;
            session.version = None;
            session.profile = profile.clone();
            session.status = SessionStatus::Connecting;
            session.browser.reset();
        } else {
            self.sessions.push(Session {
                profile: profile.clone(),
                browser: Browser::default(),
                schema: default_schema,
                version: None,
                review: None,
                inspector: None,
                status: SessionStatus::Connecting,
                output_tab: None,
                row_limit: None,
                page_size: self.editor.preferences.row_limit,
                started: None,
                paused: false,
                pages: None,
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
            && session.idle()
            && !tab.text.trim().is_empty()
        {
            let (send, cancel) = oneshot::channel();
            session.cancel = Some(send);
            session.started = Some(Instant::now());
            session.output = QueryOutput {
                id: Uuid::new_v4(),
                ..QueryOutput::default()
            };
            session.paused = false;
            session.page_size = session
                .row_limit
                .unwrap_or(self.editor.preferences.row_limit);
            let (pages, _) = watch::channel(PageLimit {
                rows: session.page_size,
                drain: false,
            });
            session.pages = Some(pages.clone());
            session.output_tab = Some(tab_id);
            let request = SessionCommand::Execute {
                text: tab.text.clone(),
                schema: if session.profile.engine == crate::storage::Engine::Sqlite {
                    session.schema.clone()
                } else {
                    tab.schema.clone()
                },
                safe_updates: !self.editor.skip_safe_updates,
                run,
                pages,
                cancel,
            };
            self.dispatch(Command::Session(id, request));
        }
    }

    pub fn advance_result(&mut self, id: Uuid, drain: bool) {
        if let Some(session) = self.sessions.iter_mut().find(|s| s.profile.id == id)
            && session.paused
            && let Some(pages) = &session.pages
            && (drain || pages.borrow().rows < MAX_ROWS)
        {
            pages.send_modify(|page| {
                if drain {
                    page.drain = true;
                } else {
                    page.rows = (page.rows + session.page_size).min(MAX_ROWS);
                }
            });
            session.paused = false;
            if !drain {
                session.output.limit = None;
            }
        }
    }

    pub fn cancel(&mut self, id: Uuid) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
        {
            if let Some(cancel) = session
                .cancel
                .take()
                .or_else(|| session.inspector.as_mut()?.cancel.take())
            {
                let _ = cancel.send(());
            } else {
                session.browser.cancel();
            }
        }
    }

    pub fn answer_review(&mut self, id: Uuid, approved: bool) {
        if let Some(review) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == id)
            .and_then(|session| session.review.take())
        {
            let _ = review.decision.send(approved);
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
            SessionEvent::Connected(version) if session.status != SessionStatus::Closing => {
                session.version = Some(version);
                session.status = SessionStatus::Connected;
            }
            SessionEvent::Lost(error) if session.status != SessionStatus::Closing => {
                if let Some(loading) = session.inspector.take()
                    && let Some(tab) = self.inspectors.iter_mut().find(|tab| tab.id == loading.tab)
                {
                    tab.finish(loading.data, Err(error.clone()));
                }
                session.status = SessionStatus::Lost(error);
                session.cancel = None;
                session.review = None;
                session.started = None;
                session.paused = false;
                session.pages = None;
                if session.browser.loading() {
                    session
                        .browser
                        .finish(Err("Metadata is unavailable while disconnected.".into()));
                }
            }
            SessionEvent::Metadata(result) => session.browser.finish(result),
            SessionEvent::Review(review) if session.status == SessionStatus::Connected => {
                session.review = Some(review)
            }
            SessionEvent::Schema(schema) => session.schema = schema,
            SessionEvent::CatalogChanged => session.browser.reset(),
            SessionEvent::Inspected(result) => {
                if let Some(loading) = session.inspector.take()
                    && let Some(tab) = self.inspectors.iter_mut().find(|tab| tab.id == loading.tab)
                {
                    tab.finish(loading.data, result);
                }
            }
            SessionEvent::Query(event) => {
                if matches!(event, QueryEvent::Limited(_)) {
                    session.paused = session
                        .pages
                        .as_ref()
                        .is_some_and(|pages| !pages.borrow().drain);
                }
                session.output.receive(event);
            }
            SessionEvent::QueryEnded { elapsed, notice } => {
                session.output.elapsed.get_or_insert(elapsed);
                session.output.notice = Some(notice);
                session.cancel = None;
                session.review = None;
                session.started = None;
                session.paused = false;
                session.pages = None;
            }
            _ => {}
        }
    }
}

pub(super) async fn run(
    profile: Profile,
    password: Zeroizing<String>,
    commands: UnboundedReceiver<SessionCommand>,
    events: EventSender,
    history: UnboundedSender<HistoryEntry>,
) {
    use crate::storage::Engine;

    match profile.engine {
        Engine::MySql => run_backend::<MySql>(profile, password, commands, events, history).await,
        Engine::PostgreSql => {
            run_backend::<PostgreSql>(profile, password, commands, events, history).await
        }
        Engine::Sqlite => run_backend::<Sqlite>(profile, password, commands, events, history).await,
    }
}

async fn run_backend<B: DbBackend<ConnectionError = crate::db::ConnectError>>(
    profile: Profile,
    password: Zeroizing<String>,
    mut commands: UnboundedReceiver<SessionCommand>,
    events: EventSender,
    history: UnboundedSender<HistoryEntry>,
) {
    let id = profile.id;
    let connect = tokio::select! {
        connection = async {
            let mut connection = B::connect(&profile, &password).await?;
            let version = connection.server_version().await?;
            Ok::<_, crate::db::ConnectError>((connection, version))
        } => connection,
        _ = commands.recv() => {
            events.session(id, SessionEvent::Closed).await;
            return;
        }
    };
    drop(password);
    let (mut connection, version) = match connect {
        Ok(connection) => connection,
        Err(error) => {
            events
                .session(id, SessionEvent::Lost(error.to_string()))
                .await;
            return;
        }
    };
    events.session(id, SessionEvent::Connected(version)).await;

    let mut keepalive = tokio::time::interval(Duration::from_secs(5));
    keepalive.reset();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(SessionCommand::Execute { text, run, schema, safe_updates, pages, mut cancel }) => {
                    let (statements, source) = run.prepare(&text, profile.engine);
                    let effects: Vec<_> = statements.iter().map(|sql| intelligence::dialect_effects(sql, profile.engine)).collect();
                    if safe_updates && effects.iter().any(|effect| effect.unfiltered_write) {
                        let (decision, reply) = oneshot::channel();
                        let count = effects.iter().filter(|effect| effect.unfiltered_write).count();
                        let samples = effects.iter().zip(&statements).filter(|(effect, _)| effect.unfiltered_write)
                            .take(20).map(|(_, sql)| {
                                let end = sql.floor_char_boundary(sql.len().min(500));
                                let mut sample = sql[..end].to_owned();
                                if end < sql.len() {
                                    sample.push('…');
                                }
                                sample
                            }).collect();
                        events.session(id, SessionEvent::Review(Review { count, statements: samples, decision })).await;
                        let approved = tokio::select! {
                            biased;
                            _ = &mut cancel => false,
                            approved = reply => approved.unwrap_or(false),
                        };
                        if !approved {
                            events.session(id, SessionEvent::QueryEnded {
                                elapsed: Duration::ZERO,
                                notice: Notice { text: "Execution canceled before any statement ran.".into(), error: false },
                            }).await;
                            keepalive.reset();
                            continue;
                        }
                    }
                    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    let summary = execute(id, &mut connection, &events, Script {
                        statements: &statements,
                        effects: &effects,
                        schema: &schema,
                        pages,
                    }, cancel).await;
                    let Execution { elapsed, rows, notice, canceled, lost } = summary;
                    if !statements.is_empty() {
                        let outcome = if canceled {
                            Outcome::Canceled(notice.text.clone())
                        } else if notice.error {
                            Outcome::Error(notice.text.clone())
                        } else {
                            Outcome::Success
                        };
                        let _ = history.send(HistoryEntry {
                            id: Uuid::new_v4(),
                            timestamp,
                            profile: id,
                            connection: profile.name.clone(),
                            schema,
                            sql: Some(source),
                            elapsed_ms: elapsed.as_millis().try_into().unwrap_or(u64::MAX),
                            rows,
                            outcome,
                        });
                    }
                    let lost = lost.then(|| notice.text.clone());
                    events.session(id, SessionEvent::QueryEnded { elapsed, notice }).await;
                    if let Some(error) = lost {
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
                Some(SessionCommand::Inspect(table, request, cancel)) => {
                    if let inspector::Request::Apply(plan) = request {
                        let outcome = connection.apply_edits(plan, cancel).await;
                        events.session(id, SessionEvent::Inspected(Ok(inspector::Response::Applied(outcome)))).await;
                        keepalive.reset();
                        continue;
                    }
                    let result = tokio::select! {
                        biased;
                        result = inspector::load(&mut connection, &table, request) => Some(result),
                        _ = cancel => None,
                    };
                    let result = match result {
                        Some(Ok(response)) => Ok(response),
                        Some(Err(error)) if !error.connection_lost() && !matches!(error, crate::db::ConnectError::Timeout(_)) => Err(error.to_string()),
                        result => {
                            let message = match result {
                                Some(Err(error)) => error.to_string(),
                                _ => "Table inspection canceled. The connection was closed.".into(),
                            };
                            // Start disconnect before dropping Conn so the driver won't drain it in the background.
                            let _ = tokio::time::timeout(Duration::from_millis(100), connection.disconnect()).await;
                            events.session(id, SessionEvent::Lost(message)).await;
                            break;
                        }
                    };
                    events.session(id, SessionEvent::Inspected(result)).await;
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

struct Script<'a> {
    statements: &'a [String],
    effects: &'a [intelligence::Effects],
    schema: &'a str,
    pages: watch::Sender<PageLimit>,
}

struct Execution {
    elapsed: Duration,
    rows: u64,
    notice: Notice,
    canceled: bool,
    lost: bool,
}

async fn execute(
    id: Uuid,
    connection: &mut impl DbBackend<ConnectionError = crate::db::ConnectError>,
    events: &EventSender,
    script: Script<'_>,
    mut canceled: oneshot::Receiver<()>,
) -> Execution {
    let started = Instant::now();
    let mut retained = 0;
    let mut affected: u64 = 0;
    let mut canceled_query = false;
    let mut pages = script.pages.subscribe();
    let mut status = ("Query complete".into(), false, false);
    if script.statements.is_empty() {
        status.0 = "No SQL statement selected".into();
    } else if !script.schema.is_empty() {
        status = tokio::select! {
            result = connection.use_schema(script.schema) => match result {
                Ok(()) => {
                    events.session(id, SessionEvent::Schema(script.schema.to_owned())).await;
                    status
                }
                Err(error) => {
                    let lost = error.connection_lost() || matches!(error, crate::db::ConnectError::Timeout(_));
                    (error.to_string(), true, lost)
                }
            },
            _ = &mut canceled => {
                canceled_query = true;
                ("Query canceled while selecting the schema. The connection was closed.".into(), false, true)
            },
        };
    }

    if !status.1 && !status.2 {
        for (sql, effects) in script.statements.iter().zip(script.effects) {
            if !matches!(
                canceled.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ) {
                canceled_query = true;
                status.0 = "Query canceled".into();
                break;
            }
            let outcome = {
                let kill = connection.cancel(sql);
                let mut query = pin!(async {
                    let mut result = pin!(connection.execute_paged(sql, retained, &mut pages));
                    while let Some(event) = result.try_next().await? {
                        match event {
                            QueryEvent::Rows(ref rows) => retained += rows.len(),
                            QueryEvent::AffectedRows(rows) => {
                                affected = affected.saturating_add(rows)
                            }
                            QueryEvent::Elapsed(_) => continue,
                            _ => {}
                        }
                        events.session(id, SessionEvent::Query(event)).await;
                    }
                    Ok::<_, crate::db::ConnectError>(())
                });
                tokio::select! {
                    biased;
                    result = &mut query => match result {
                        Ok(()) => {
                            if effects.ddl {
                                events.session(id, SessionEvent::CatalogChanged).await;
                            }
                            if let Some(schema) = &effects.schema {
                                events.session(id, SessionEvent::Schema(schema.clone())).await;
                            }
                            None
                        }
                        Err(error) => Some((error.to_string(), true, error.connection_lost())),
                    },
                    _ = &mut canceled => {
                        canceled_query = true;
                        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
                            let outcome = kill.await?;
                            if outcome == CancelOutcome::Disconnected {
                                return Ok(outcome);
                            }
                            script.pages.send_modify(|page| page.drain = true);
                            match query.await {
                                Err(error) if error.connection_lost() => Err(error),
                                _ => Ok(outcome),
                            }
                        }).await;
                        Some(match stopped {
                            Ok(Ok(CancelOutcome::Interrupted)) => ("Query canceled".into(), false, false),
                            Ok(Ok(CancelOutcome::Disconnected)) => ("Query canceled. The connection was closed.".into(), false, true),
                            Ok(Err(error)) => (format!("Query canceled locally. Connection closed: {error}"), true, true),
                            Err(_) => ("Query canceled locally. The server did not confirm cancellation, so the connection was closed.".into(), true, true),
                        })
                    }
                }
            };
            connection.finish_query();
            let Some(outcome) = outcome else { continue };
            status = outcome;
            if effects.ddl {
                events.session(id, SessionEvent::CatalogChanged).await;
            }
            break;
        }
    }

    let (text, error, lost) = status;
    Execution {
        elapsed: started.elapsed(),
        rows: affected.saturating_add(retained as u64),
        notice: Notice { text, error },
        canceled: canceled_query,
        lost,
    }
}
