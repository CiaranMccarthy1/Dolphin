use super::{Cell, Column};

#[derive(Debug)]
pub struct Inspection {
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexPart>,
    pub foreign_keys: Vec<ForeignKey>,
    pub ddl: Result<String, String>,
    pub triggers: Vec<Trigger>,
}

#[derive(Debug)]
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
    pub limit: usize,
    pub offset: usize,
    pub filter: String,
    pub sort: Option<(String, bool)>,
    pub key: Vec<String>,
}

#[derive(Debug)]
pub struct DataPage {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub more: bool,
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
