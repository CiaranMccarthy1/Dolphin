use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ObjectKind {
    Table,
    View,
    Routine,
    Trigger,
    Event,
}

impl ObjectKind {
    pub const ALL: [Self; 5] = [
        Self::Table,
        Self::View,
        Self::Routine,
        Self::Trigger,
        Self::Event,
    ];

    pub fn has_columns(self) -> bool {
        matches!(self, Self::Table | Self::View)
    }
}

#[derive(Debug)]
pub struct Object {
    pub name: String,
    pub kind: ObjectKind,
    pub estimated_rows: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub schemas: BTreeMap<String, Vec<Object>>,
    pub limited: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Table {
    pub schema: String,
    pub name: String,
}

#[derive(Debug)]
pub struct TableColumn {
    pub name: String,
    pub sql_type: String,
    pub primary: bool,
    pub foreign: bool,
    pub indexed: bool,
}
