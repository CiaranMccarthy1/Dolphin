use std::time::Instant;

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{ConnectError, DataPage, DbBackend};

pub(crate) use crate::db::{Inspection, PageRequest};

use super::browser::Table;
use super::results::{ResultSet, Sort};
use super::sessions::SessionCommand;
use super::{App, Command};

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
}

pub(crate) struct Page {
    pub id: Uuid,
    pub request: PageRequest,
    pub result: ResultSet,
    pub more: bool,
}

pub(crate) enum Request {
    Info,
    Page(PageRequest),
}

pub(crate) enum Response {
    Info(Inspection),
    Page(Page),
}

pub(crate) struct Loading {
    pub tab: Uuid,
    pub data: bool,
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
            });
            let index = self.inspectors.len() - 1;
            &mut self.inspectors[index]
        };
        let id = tab.id;
        self.active_inspector = Some(id);
        self.selected = Some(profile);
        if select_rows {
            tab.pane = Pane::Data;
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
        let data = matches!(request, Request::Page(_));
        if data {
            tab.data_error = None;
        } else {
            tab.info_error = None;
        }
        let (send, cancel) = oneshot::channel();
        session.inspector = Some(Loading {
            tab: id,
            started: Instant::now(),
            data,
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
        let key = self.inspection.as_ref().map_or_else(Vec::new, |info| {
            let primary = info.indexes.iter().any(|part| part.name == "PRIMARY");
            let name = if primary {
                Some("PRIMARY")
            } else {
                info.indexes
                    .iter()
                    .find(|index| {
                        index.unique
                            && info
                                .indexes
                                .iter()
                                .filter(|part| part.name == index.name)
                                .all(|part| {
                                    part.prefix.is_none()
                                        && part.column.as_ref().is_some_and(|name| {
                                            info.columns.iter().any(|column| {
                                                column.name == *name && !column.nullable
                                            })
                                        })
                                })
                    })
                    .map(|index| index.name.as_str())
            };
            info.indexes
                .iter()
                .filter(|part| Some(part.name.as_str()) == name)
                .filter_map(|part| part.column.clone())
                .collect()
        });
        PageRequest {
            limit: self.size,
            offset: 0,
            filter: self.filter.clone(),
            sort: self
                .page
                .as_ref()
                .and_then(|page| page.request.sort.clone()),
            key,
        }
    }

    pub fn finish(&mut self, data: bool, result: Result<Response, String>) {
        match result {
            Ok(Response::Info(inspection)) => self.inspection = Some(inspection),
            Ok(Response::Page(page)) => self.page = Some(page),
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
        Request::Info => backend.inspect(table).await.map(Response::Info),
        Request::Page(request) => {
            let DataPage {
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
            Ok(Response::Page(Page {
                id: Uuid::new_v4(),
                result: ResultSet::from_page(columns, rows, sort),
                request,
                more,
            }))
        }
    }
}
