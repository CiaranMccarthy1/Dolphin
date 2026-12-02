use std::collections::HashMap;

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{ConnectError, DbBackend};

pub(crate) use crate::db::{Catalog, Object, ObjectKind, Table, TableColumn};

use super::sessions::{SessionCommand, SessionStatus};
use super::{App, Command};

pub(crate) enum Load {
    Catalog,
    Columns(Table),
}

pub(crate) enum Metadata {
    Catalog(Catalog),
    Columns(Table, Vec<TableColumn>),
}

#[derive(Default)]
pub(crate) struct Browser {
    pub catalog: Option<Catalog>,
    pub columns: HashMap<Table, Vec<TableColumn>>,
    pub revision: u64,
    pub error: Option<String>,
    cancel: Option<oneshot::Sender<()>>,
    pub canceling: bool,
}

impl Browser {
    pub fn loading(&self) -> bool {
        self.cancel.is_some() || self.canceling
    }

    pub fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
            self.canceling = true;
        }
    }

    pub(super) fn finish(&mut self, result: Result<Metadata, String>) {
        self.cancel = None;
        self.canceling = false;
        match result {
            Ok(Metadata::Catalog(catalog)) => {
                self.catalog = Some(catalog);
                self.columns.clear();
                self.revision += 1;
            }
            Ok(Metadata::Columns(table, columns)) => {
                self.columns.insert(table, columns);
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            revision: self.revision + 1,
            ..Self::default()
        };
    }
}

impl App {
    pub fn load_metadata(&mut self, id: Uuid, request: Load) {
        if let Some(session) = self.sessions.iter_mut().find(|s| s.profile.id == id)
            && session.status == SessionStatus::Connected
            && session.started.is_none()
            && !session.browser.loading()
        {
            let (send, cancel) = oneshot::channel();
            session.browser.cancel = Some(send);
            session.browser.error = None;
            self.dispatch(Command::Session(
                id,
                SessionCommand::Metadata(request, cancel),
            ));
        }
    }
}

pub(super) async fn load(
    backend: &mut impl DbBackend<ConnectionError = ConnectError>,
    request: Load,
) -> Result<Metadata, ConnectError> {
    match request {
        Load::Catalog => backend.catalog().await.map(Metadata::Catalog),
        Load::Columns(table) => {
            let columns = backend.columns(&table).await?;
            Ok(Metadata::Columns(table, columns))
        }
    }
}
