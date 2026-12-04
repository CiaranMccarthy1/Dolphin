use std::collections::{BTreeMap, HashMap};

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{ConnectError, DIAGRAM_KEYS_LIMIT, DbBackend, SchemaForeignKeys};

pub(crate) use crate::db::{Catalog, Object, ObjectKind, Table, TableColumn};

use super::sessions::SessionCommand;
use super::{App, Command};

pub(crate) enum Load {
    Catalog,
    Columns(Table),
    Diagram {
        schema: String,
        tables: Vec<String>,
        limited: bool,
    },
}

pub(crate) enum Metadata {
    Catalog(Catalog),
    Columns(Table, Vec<TableColumn>),
    Diagram(Diagram),
}

const DIAGRAM_TABLE_LIMIT: usize = 256;

pub(crate) struct Diagram {
    pub schema: String,
    pub tables: Vec<Table>,
    pub relationships: Vec<Relationship>,
    pub limited: bool,
}

pub(crate) struct Relationship {
    pub from: usize,
    pub to: usize,
    pub name: String,
    pub pairs: Vec<(String, String)>,
}

impl Diagram {
    fn build(
        schema: String,
        tables: Vec<String>,
        keys: SchemaForeignKeys,
        limited: bool,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            keys.len() <= DIAGRAM_KEYS_LIMIT,
            "This schema exceeds the diagram limit of {DIAGRAM_KEYS_LIMIT} foreign-key column pairs."
        );
        let mut nodes = BTreeMap::new();
        let mut tables: Vec<_> = tables
            .into_iter()
            .map(|name| Table {
                schema: schema.clone(),
                name,
            })
            .collect();
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        for (index, table) in tables.iter().enumerate() {
            nodes.insert((table.schema.clone(), table.name.clone()), index);
        }
        let mut relationships = BTreeMap::<_, Vec<_>>::new();
        for (table, key) in keys {
            let Some(&from) = nodes.get(&(schema.clone(), table)) else {
                continue;
            };
            let to = *nodes
                .entry((key.target.schema.clone(), key.target.name.clone()))
                .or_insert_with(|| {
                    tables.push(key.target);
                    tables.len() - 1
                });
            relationships
                .entry((from, to, key.name))
                .or_default()
                .push((key.column, key.target_column));
        }
        anyhow::ensure!(
            tables.len() <= DIAGRAM_TABLE_LIMIT,
            "This diagram exceeds the limit of {DIAGRAM_TABLE_LIMIT} tables including referenced tables."
        );
        let relationships = relationships
            .into_iter()
            .map(|((from, to, name), pairs)| Relationship {
                from,
                to,
                name,
                pairs,
            })
            .collect();
        Ok(Self {
            schema,
            tables,
            relationships,
            limited,
        })
    }
}

#[derive(Default)]
pub(crate) struct Browser {
    pub catalog: Option<Catalog>,
    pub columns: HashMap<Table, Vec<TableColumn>>,
    pub revision: u64,
    pub error: Option<String>,
    pub diagram: Option<(String, Result<Diagram, String>)>,
    loading_diagram: Option<String>,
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
        let diagram = self.loading_diagram.take();
        match result {
            Ok(Metadata::Catalog(catalog)) => {
                self.catalog = Some(catalog);
                self.columns.clear();
                self.diagram = None;
                self.revision += 1;
            }
            Ok(Metadata::Columns(table, columns)) => {
                self.columns.insert(table, columns);
            }
            Ok(Metadata::Diagram(diagram)) => {
                self.diagram = Some((diagram.schema.clone(), Ok(diagram)));
            }
            Err(error) => match diagram {
                Some(schema) => self.diagram = Some((schema, Err(error))),
                None => self.error = Some(error),
            },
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
            && session.idle()
        {
            let (send, cancel) = oneshot::channel();
            session.browser.cancel = Some(send);
            session.browser.error = None;
            if let Load::Diagram { schema, .. } = &request {
                session.browser.loading_diagram = Some(schema.clone());
            }
            self.dispatch(Command::Session(
                id,
                SessionCommand::Metadata(request, cancel),
            ));
        }
    }
}

impl Browser {
    pub fn diagram_request(&self, schema: &str) -> Option<Load> {
        let catalog = self.catalog.as_ref()?;
        let tables = catalog
            .schemas
            .get(schema)?
            .iter()
            .filter(|object| object.kind == ObjectKind::Table)
            .map(|object| object.name.clone())
            .collect();
        Some(Load::Diagram {
            schema: schema.into(),
            tables,
            limited: catalog.limited,
        })
    }
}

pub(super) async fn load(
    backend: &mut impl DbBackend<ConnectionError = ConnectError>,
    request: Load,
) -> Result<Metadata, ConnectError> {
    match request {
        Load::Catalog => backend.catalog().await.map(Metadata::Catalog),
        Load::Diagram {
            schema,
            tables,
            limited,
        } => {
            if tables.len() > DIAGRAM_TABLE_LIMIT {
                return Err(anyhow::anyhow!(
                    "This schema exceeds the diagram limit of {DIAGRAM_TABLE_LIMIT} tables."
                )
                .into());
            }
            let keys = backend.schema_foreign_keys(&schema).await?;
            Ok(Metadata::Diagram(Diagram::build(
                schema, tables, keys, limited,
            )?))
        }
        Load::Columns(table) => {
            let columns = backend.columns(&table).await?;
            Ok(Metadata::Columns(table, columns))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::ForeignKey;

    use super::*;

    #[test]
    fn diagram_keeps_isolated_tables_and_groups_ordered_keys() {
        let local = |name| Table {
            schema: "local".into(),
            name,
        };
        let external = Table {
            schema: "other".into(),
            name: "child".into(),
        };
        let key = |name: &str, column: &str, target: Table, reference: &str| {
            (
                "child".into(),
                ForeignKey {
                    name: name.into(),
                    column: column.into(),
                    target,
                    target_column: reference.into(),
                    on_update: "NO ACTION".into(),
                    on_delete: "NO ACTION".into(),
                },
            )
        };
        let diagram = Diagram::build(
            "local".into(),
            vec!["isolated".into(), "child".into()],
            vec![
                key("composite", "b", external.clone(), "second"),
                key("composite", "a", external.clone(), "first"),
                key("self", "id", local("child".into()), "parent_id"),
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            diagram.tables,
            [local("child".into()), local("isolated".into()), external]
        );
        assert_eq!(diagram.relationships.len(), 2);
        let edge = &diagram.relationships[0];
        assert_eq!((edge.from, edge.to), (0, 0));
        let edge = &diagram.relationships[1];
        assert_eq!((edge.from, edge.to), (0, 2));
        assert_eq!(
            edge.pairs,
            [("b".into(), "second".into()), ("a".into(), "first".into())]
        );
    }
}
