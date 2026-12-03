use std::time::Instant;

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{ConnectError, DataPage, DbBackend, EditContext, EditPlan};

pub(crate) use crate::db::{Inspection, PageRequest};

use super::browser::Table;
use super::edits::Edits;
use super::results::{ResultSet, Sort};
use super::sessions::SessionCommand;
use super::{App, Command, Notice};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pane {
    Columns,
    Indexes,
    ForeignKeys,
    Ddl,
    Triggers,
    Data,
}

pub(crate) struct Inspector {
    pub id: Uuid,
    pub profile: Uuid,
    pub table: Table,
    pub pane: Pane,
    pub inspection: Option<Inspection>,
    pub info_error: Option<String>,
    pub data_error: Option<String>,
    pub size: usize,
    pub filter: String,
    pub page: Option<Page>,
    pub edits: Edits,
    pub reload: Option<PageRequest>,
}

pub(crate) struct Page {
    pub id: Uuid,
    pub request: PageRequest,
    pub context: EditContext,
    pub result: ResultSet,
    pub more: bool,
}

pub(crate) enum Request {
    Info,
    Page(PageRequest),
    Apply(EditPlan),
}

pub(crate) enum Response {
    Info(Inspection),
    Page(Box<Page>),
    Applied(Result<usize, ConnectError>),
}

pub(crate) struct Loading {
    pub tab: Uuid,
    pub data: bool,
    pub applying: bool,
    pub started: Instant,
    pub cancel: Option<oneshot::Sender<()>>,
}

impl App {
    pub fn open_inspector(&mut self, profile: Uuid, table: Table, select_rows: bool) {
        let index = self
            .inspectors
            .iter()
            .position(|tab| tab.profile == profile && tab.table == table);
        let tab = if let Some(index) = index {
            &mut self.inspectors[index]
        } else {
            self.inspectors.push(Inspector {
                id: Uuid::new_v4(),
                profile,
                table,
                pane: Pane::Columns,
                inspection: None,
                info_error: None,
                data_error: None,
                size: 100,
                filter: String::new(),
                page: None,
                edits: Edits::default(),
                reload: None,
            });
            let index = self.inspectors.len() - 1;
            &mut self.inspectors[index]
        };
        let id = tab.id;
        self.active_inspector = Some(id);
        self.selected = Some(profile);
        if select_rows {
            tab.pane = Pane::Data;
            if tab.edits.pending() {
                return;
            }
            tab.reload = None;
            tab.size = 1000;
            tab.filter.clear();
            tab.page = None;
            tab.data_error = None;
            // Supersede an earlier request for this tab without interrupting the connection.
            if let Some(loading) = self
                .sessions
                .iter_mut()
                .filter_map(|s| s.inspector.as_mut())
                .find(|loading| loading.tab == id && loading.data)
            {
                loading.tab = Uuid::nil();
            }
        }
    }

    pub fn load_inspector(&mut self, id: Uuid, request: Request) {
        let Some(tab) = self.inspectors.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == tab.profile && session.idle())
        else {
            return;
        };
        let applying = matches!(request, Request::Apply(_));
        let data = !matches!(request, Request::Info);
        if !applying && tab.edits.pending() {
            return;
        }
        if applying {
            tab.edits.notice = None;
        } else if data {
            tab.data_error = None;
            tab.reload = None;
        } else {
            tab.info_error = None;
        }
        let (send, cancel) = oneshot::channel();
        session.inspector = Some(Loading {
            tab: id,
            started: Instant::now(),
            data,
            applying,
            cancel: Some(send),
        });
        let table = tab.table.clone();
        let profile = tab.profile;
        self.dispatch(Command::Session(
            profile,
            SessionCommand::Inspect(table, request, cancel),
        ));
    }
}

impl Inspector {
    pub fn page_request(&self) -> PageRequest {
        PageRequest {
            columns: self.inspection.as_ref().map_or_else(Vec::new, |info| {
                info.columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect()
            }),
            limit: self.size,
            offset: 0,
            filter: self.filter.clone(),
            sort: self
                .page
                .as_ref()
                .and_then(|page| page.request.sort.clone()),
            key: self
                .inspection
                .as_ref()
                .map_or_else(Vec::new, Inspection::stable_key),
        }
    }

    pub fn finish(&mut self, data: bool, result: Result<Response, String>) {
        match result {
            Ok(Response::Info(inspection)) => self.inspection = Some(inspection),
            Ok(Response::Page(page)) => self.page = Some(*page),
            Ok(Response::Applied(result)) => {
                let clear =
                    result.is_ok() || matches!(result, Err(ConnectError::EditOutcomeUnknown(_)));
                if clear {
                    self.edits.discard();
                    self.reload = self.page.take().map(|page| page.request);
                }
                self.edits.notice = Some(match result {
                    Ok(count) => Notice {
                        text: format!("Applied {count} staged changes."),
                        error: false,
                    },
                    Err(error) => Notice {
                        text: error.to_string(),
                        error: true,
                    },
                });
            }
            Err(error) if data => self.data_error = Some(error),
            Err(error) => self.info_error = Some(error),
        }
    }
}

pub(super) async fn load(
    backend: &mut impl DbBackend<ConnectionError = ConnectError>,
    table: &Table,
    request: Request,
) -> Result<Response, ConnectError> {
    match request {
        Request::Apply(_) => Err(anyhow::anyhow!("Write request reached the read worker.").into()),
        Request::Info => backend.inspect(table).await.map(Response::Info),
        Request::Page(request) => {
            let DataPage {
                context,
                columns,
                rows,
                more,
            } = backend.page(table, &request).await?;
            let sort = request.sort.as_ref().and_then(|(name, descending)| {
                let column = columns.iter().position(|column| column.name == *name)?;
                Some(Sort {
                    column,
                    descending: *descending,
                })
            });
            Ok(Response::Page(Box::new(Page {
                id: Uuid::new_v4(),
                result: ResultSet::from_page(columns, rows, sort),
                request,
                context,
                more,
            })))
        }
    }
}
