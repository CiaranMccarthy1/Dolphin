use super::{Cell, Column};

#[derive(Debug)]
pub struct Inspection {
    pub(crate) engine_kind: crate::storage::Engine,
    pub(crate) editable: bool,
    pub columns: Vec<ColumnInfo>,
    pub engine: Option<String>,
    pub indexes: Vec<IndexPart>,
    pub foreign_keys: Vec<ForeignKey>,
    pub ddl: Result<String, String>,
    pub triggers: Vec<Trigger>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub sql_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub key: String,
    pub extra: String,
    pub comment: String,
    pub generation: String,
}

#[derive(Debug)]
pub struct IndexPart {
    pub name: String,
    pub unique: bool,
    pub position: u64,
    pub column: Option<String>,
    pub prefix: Option<u64>,
    pub direction: Option<String>,
    pub kind: String,
}

#[derive(Debug)]
pub struct ForeignKey {
    pub name: String,
    pub column: String,
    pub target: super::Table,
    pub target_column: String,
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Debug)]
pub struct Trigger {
    pub name: String,
    pub timing: String,
    pub event: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct PageRequest {
    pub columns: Vec<String>,
    pub limit: usize,
    pub offset: usize,
    pub filter: String,
    pub sort: Option<(String, bool)>,
    pub key: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EditContext {
    pub time_zone: String,
    pub sql_mode: String,
}

#[derive(Debug)]
pub struct DataPage {
    pub context: EditContext,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub more: bool,
}

impl Inspection {
    pub fn unique_keys(&self) -> impl Iterator<Item = Vec<&str>> {
        self.indexes
            .chunk_by(|a, b| a.name == b.name)
            .filter_map(|parts| {
                parts[0]
                    .unique
                    .then(|| parts.iter().map(|part| part.column.as_deref()).collect())?
            })
    }

    pub fn stable_key(&self) -> Vec<String> {
        self.unique_keys()
            .find(|key| {
                key.iter().all(|name| {
                    self.columns
                        .iter()
                        .any(|column| column.name == *name && !column.nullable)
                })
            })
            .map_or_else(Vec::new, |key| key.into_iter().map(str::to_owned).collect())
    }

    pub fn edit_blocker(&self) -> Option<&'static str> {
        if self.engine_kind == crate::storage::Engine::MySql
            && self.engine.as_deref() != Some("InnoDB")
        {
            Some("Read-only. Data editing requires an InnoDB table.")
        } else if !self.editable {
            Some("Read-only. This object cannot be edited.")
        } else if self.unique_keys().next().is_none() {
            Some("Read-only. Data editing requires a primary key or a unique index on columns.")
        } else {
            None
        }
    }

    pub fn row_key(&self, row: &[Cell]) -> Option<Vec<&str>> {
        self.unique_keys().find(|key| {
            key.iter().all(|name| {
                self.columns
                    .iter()
                    .position(|column| column.name == *name)
                    .and_then(|index| row.get(index))
                    .is_some_and(|cell| !matches!(cell, Cell::Null))
            })
        })
    }
}

impl ColumnInfo {
    pub fn writable(&self) -> bool {
        self.generation.is_empty()
            && !self.extra.contains("VIRTUAL GENERATED")
            && !self.extra.contains("STORED GENERATED")
            && self.extra != "IDENTITY ALWAYS"
            && !matches!(
                self.kind(),
                "geometry"
                    | "point"
                    | "linestring"
                    | "polygon"
                    | "multipoint"
                    | "multilinestring"
                    | "multipolygon"
                    | "geometrycollection"
                    | "vector"
            )
    }

    pub(super) fn kind(&self) -> &str {
        self.sql_type.split(['(', ' ']).next().unwrap_or_default()
    }

    pub fn parse_value(&self, text: &str) -> anyhow::Result<Cell> {
        super::edits::parse(self, text)
    }

    pub fn validate_value(&self, cell: &Cell) -> anyhow::Result<()> {
        super::edits::validate(self, cell)
    }
}

pub fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_quoting_doubles_each_backtick() {
        assert_eq!(quote_identifier("sch`ema"), "`sch``ema`");
        assert_eq!(quote_identifier("field.name"), "`field.name`");
        assert_eq!(quote_identifier("a``b"), "`a````b`");
    }
}
