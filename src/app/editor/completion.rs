use std::collections::HashSet;
use std::ops::Range;

use super::intelligence::{Lexeme, name};
use super::sql::{Token, completion_range};
use crate::app::browser::{Browser, Load, Table};
use crate::app::library::Snippet;
use crate::storage::Engine;

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "CROSS JOIN",
    "ON",
    "AS",
    "DISTINCT",
    "AND",
    "OR",
    "NOT",
    "IN",
    "EXISTS",
    "BETWEEN",
    "LIKE",
    "IS NULL",
    "GROUP BY",
    "HAVING",
    "ORDER BY",
    "LIMIT",
    "OFFSET",
    "ASC",
    "DESC",
    "UNION",
    "UNION ALL",
    "WITH",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "TRUNCATE TABLE",
    "SHOW",
    "DESCRIBE",
    "EXPLAIN",
    "USE",
    "START TRANSACTION",
    "COMMIT",
    "ROLLBACK",
];
const FUNCTIONS: &[&str] = &[
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "IFNULL",
    "NULLIF",
    "CONCAT",
    "SUBSTRING",
    "CHAR_LENGTH",
    "LOWER",
    "UPPER",
    "TRIM",
    "ROUND",
    "ABS",
    "NOW",
    "CURRENT_DATE",
    "DATE_FORMAT",
    "CAST",
    "JSON_EXTRACT",
    "JSON_OBJECT",
    "ROW_NUMBER",
];
const ALIAS_END: &[&str] = &[
    "where",
    "on",
    "using",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "full",
    "straight_join",
    "cross",
    "natural",
    "order",
    "group",
    "having",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "window",
    "partition",
    "set",
    "values",
    "returning",
    "for",
    "lock",
    "into",
    "use",
    "force",
    "ignore",
    "as",
    "select",
    "from",
];
const MAX_ITEMS: usize = 14;
// shortcut: Skip completion in very large drafts until the editor shares an incremental token index.
const MAX_DRAFT_BYTES: usize = 128 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Position {
    Table,
    Schema,
    Expression,
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    schema: Option<String>,
    table: String,
    alias: Option<String>,
}

impl Source {
    fn table(&self, schema: &str) -> Table {
        Table {
            schema: self.schema.as_deref().unwrap_or(schema).into(),
            name: self.table.clone(),
        }
    }

    fn matches(&self, qualifier: &str) -> bool {
        self.alias
            .as_deref()
            .unwrap_or(&self.table)
            .eq_ignore_ascii_case(qualifier)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Context {
    pub replace: Range<usize>,
    pub prefix: String,
    qualifiers: Vec<String>,
    position: Position,
    sources: Vec<Source>,
    leading: bool,
    engine: Engine,
}

impl Context {
    pub fn automatic(&self) -> bool {
        !self.qualifiers.is_empty() || !self.prefix.is_empty()
    }
}

pub(crate) fn context(text: &str, cursor: usize, engine: Engine) -> Option<Context> {
    if text.len() > MAX_DRAFT_BYTES || !text.is_char_boundary(cursor) {
        return None;
    }
    let range = if engine == Engine::MySql {
        completion_range(text, cursor)
    } else {
        let ranges = super::sql::dialect_ranges(text, engine);
        let at = ranges.partition_point(|range| range.end < cursor);
        ranges
            .get(at)
            .cloned()
            .unwrap_or_else(|| ranges.last().map_or(0, |range| range.end)..text.len())
    };
    if cursor < range.start || cursor > range.end {
        return None;
    }
    let offset = range.start;
    let sql = &text[range];
    let cursor = cursor - offset;
    let mut tokens = Vec::new();
    for token in super::intelligence::dialect_lex(sql, engine) {
        let opaque = matches!(
            token.kind,
            Token::String | Token::Comment | Token::ExecutableComment
        );
        if opaque && token.range.start < cursor && cursor <= token.range.end {
            let after_quote = token.kind == Token::String
                && cursor == token.range.end
                && token.text.len() > 1
                && token.text.as_bytes().last() == token.text.as_bytes().first();
            if !after_quote {
                return None;
            }
        }
        if !matches!(
            token.kind,
            Token::Space | Token::Comment | Token::ExecutableComment
        ) {
            tokens.push(token);
        }
    }
    let end_before = tokens.partition_point(|token| token.range.end <= cursor);
    let at = tokens
        .get(end_before)
        .filter(|token| token.identifier() && token.range.contains(&cursor))
        .map(|_| end_before)
        .or_else(|| {
            end_before
                .checked_sub(1)
                .filter(|i| tokens[*i].identifier() && tokens[*i].range.end == cursor)
        });
    let active = at.map(|idx| &tokens[idx]);
    let before = at.unwrap_or(end_before);
    let (replace, prefix) = active.map_or((cursor..cursor, String::new()), |token| {
        (token.range.clone(), name(&sql[token.range.start..cursor]))
    });

    let mut base = before;
    let mut qualifiers = Vec::new();
    while base >= 2 && tokens[base - 1].symbol(".") && tokens[base - 2].identifier() {
        if qualifiers.len() == 2 {
            return None;
        }
        qualifiers.insert(0, name(tokens[base - 2].text));
        base -= 2;
    }
    let (scopes, enclosing) = scopes(&tokens, before);
    let visible = enclosing.iter().copied().collect::<HashSet<_>>();
    let mut sources = Vec::new();
    let mut in_from = HashSet::new();
    for (i, token) in tokens.iter().enumerate() {
        let scope = scopes[i];
        if !visible.contains(&scope) {
            continue;
        }
        let from = token.keyword("from");
        let starts = from
            || token.keyword("join")
            || token.keyword("straight_join")
            || (i == 0 && token.keyword("update"))
            || token.keyword("into");
        if from {
            in_from.insert(scope);
        } else if ["where", "group", "order", "having", "limit", "union", "set"]
            .iter()
            .any(|word| token.keyword(word))
        {
            in_from.remove(&scope);
        }
        if (starts || (token.symbol(",") && in_from.contains(&scope)))
            && let Some(source) = read_source(&tokens[i + 1..])
        {
            sources.push((scope, source));
        }
    }

    let prior = base.checked_sub(1).and_then(|i| tokens.get(i));
    let position = if prior.is_some_and(|t| t.keyword("use")) {
        Position::Schema
    } else if prior.is_some_and(|t| {
        [
            "from",
            "join",
            "straight_join",
            "update",
            "into",
            "table",
            "describe",
            "desc",
        ]
        .iter()
        .any(|word| t.keyword(word))
    }) || prior.is_some_and(|t| t.symbol(","))
        && tokens[..base.saturating_sub(1)]
            .iter()
            .zip(&scopes)
            .rev()
            .filter(|(_, scope)| Some(**scope) == enclosing.last().copied())
            .find(|(t, _)| {
                [
                    "from", "join", "select", "where", "having", "order", "group", "set",
                ]
                .iter()
                .any(|word| t.keyword(word))
            })
            .is_some_and(|(t, _)| t.keyword("from") || t.keyword("join"))
    {
        Position::Table
    } else {
        Position::Expression
    };
    // Visit inner sources first so a local alias shadows an outer alias.
    let mut sources: Vec<_> = enclosing
        .into_iter()
        .rev()
        .flat_map(|scope| {
            sources
                .iter()
                .filter(move |(source_scope, _)| *source_scope == scope)
                .map(|(_, source)| source)
        })
        .map(|source| Source {
            schema: source.schema.clone(),
            table: source.table.clone(),
            alias: source.alias.clone(),
        })
        .collect();
    let ctes = cte_names(&tokens);
    sources.retain(|source| {
        source.schema.is_some()
            || !ctes
                .iter()
                .any(|cte| cte.eq_ignore_ascii_case(&source.table))
    });
    Some(Context {
        replace: (replace.start + offset)..(replace.end + offset),
        prefix,
        qualifiers,
        position,
        sources,
        leading: before == 0,
        engine,
    })
}

fn scopes(tokens: &[Lexeme<'_>], cursor: usize) -> (Vec<usize>, Vec<usize>) {
    let mut stack = vec![0];
    let mut at_cursor = None;
    let map = tokens
        .iter()
        .enumerate()
        .map(|(i, token)| {
            if i == cursor {
                at_cursor = Some(stack.clone());
            }
            let current = *stack.last().unwrap_or(&0);
            if token.symbol("(") {
                stack.push(i + 1);
            } else if token.symbol(")") && stack.len() > 1 {
                stack.pop();
            }
            current
        })
        .collect();
    (map, at_cursor.unwrap_or(stack))
}

fn read_source(tokens: &[Lexeme<'_>]) -> Option<Source> {
    let first = tokens
        .first()
        .filter(|token| token.identifier() && !ALIAS_END.iter().any(|word| token.keyword(word)))?;
    let qualified = tokens.get(1).is_some_and(|token| token.symbol("."));
    let (schema, table, tail) = if qualified {
        let table = tokens.get(2).filter(|token| token.identifier())?;
        (Some(name(first.text)), name(table.text), &tokens[3..])
    } else {
        (None, name(first.text), &tokens[1..])
    };
    let alias = if tail.first().is_some_and(|token| token.keyword("as")) {
        tail.get(1)
    } else {
        tail.first()
    }
    .filter(|token| token.identifier() && !ALIAS_END.iter().any(|word| token.keyword(word)))
    .map(|token| name(token.text));
    Some(Source {
        schema,
        table,
        alias,
    })
}

fn cte_names(tokens: &[Lexeme<'_>]) -> Vec<String> {
    if !tokens.first().is_some_and(|token| token.keyword("with")) {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut depth = 0usize;
    let mut expect_name = true;
    for token in &tokens[1..] {
        if expect_name && depth == 0 && token.identifier() && !token.keyword("recursive") {
            names.push(name(token.text));
            expect_name = false;
        }
        if token.symbol("(") {
            depth += 1;
        } else if token.symbol(")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            if token.symbol(",") {
                expect_name = true;
            } else if ["select", "insert", "update", "delete"]
                .iter()
                .any(|word| token.keyword(word))
            {
                break;
            }
        }
    }
    names
}

pub(crate) struct Suggestion {
    pub name: String,
    pub detail: String,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct Matches {
    pub items: Vec<Suggestion>,
    pub load: Option<Load>,
}

pub(crate) fn suggestions(
    context: &Context,
    schema: &str,
    metadata: Option<&Browser>,
    snippets: &[Snippet],
) -> Matches {
    let mut matches = Matches::default();
    let prefix = context.prefix.to_lowercase();
    let mut seen = HashSet::new();
    let mut add = |name: &str, detail: &str, text: &dyn Fn() -> String| {
        if matches.items.len() < MAX_ITEMS
            && name.to_lowercase().starts_with(&prefix)
            && seen.insert(name.to_lowercase())
        {
            matches.items.push(Suggestion {
                name: name.into(),
                detail: detail.into(),
                text: text(),
            });
        }
    };
    if let Some(metadata) = metadata {
        let catalog = metadata.catalog.as_ref();
        let scoped_table = resolve_table(context, schema, metadata);
        if (context.position == Position::Table
            || context.position == Position::Schema
            || scoped_table.is_none())
            && context.qualifiers.len() <= 1
        {
            if let Some(catalog) = catalog {
                if context.qualifiers.is_empty() {
                    for name in catalog.schemas.keys() {
                        if context.position == Position::Schema {
                            add(name, "schema", &|| context.engine.quote(name));
                        } else if context.position != Position::Expression || !prefix.is_empty() {
                            add(name, "schema", &|| {
                                format!("{}.", context.engine.quote(name))
                            });
                        }
                    }
                }
                if context.position != Position::Schema {
                    let schema = context.qualifiers.first().map_or(schema, String::as_str);
                    if let Some(objects) = catalog.schemas.get(schema) {
                        for object in objects.iter().filter(|object| object.kind.has_columns()) {
                            add(
                                &object.name,
                                if object.kind == crate::app::browser::ObjectKind::View {
                                    "view"
                                } else {
                                    "table"
                                },
                                &|| context.engine.quote(&object.name),
                            );
                        }
                    }
                }
            } else if context.position != Position::Expression
                || !context.qualifiers.is_empty()
                || context.sources.is_empty()
            {
                matches.load = Some(Load::Catalog);
            }
        }
        if context.position == Position::Expression {
            let tables: Vec<_> = if context.qualifiers.is_empty() {
                context
                    .sources
                    .iter()
                    .map(|source| source.table(schema))
                    .collect()
            } else {
                scoped_table.into_iter().collect()
            };
            for table in tables.into_iter().take(16) {
                if table.schema.is_empty() {
                    continue;
                }
                if let Some(columns) = metadata.columns.get(&table) {
                    for column in columns {
                        add(&column.name, &column.sql_type, &|| {
                            context.engine.quote(&column.name)
                        });
                    }
                } else if matches.load.is_none() {
                    matches.load = Some(Load::Columns(table));
                }
            }
        }
    }
    if context.qualifiers.is_empty() && context.position == Position::Expression {
        if context.leading {
            add("sel", "SELECT * FROM", &|| "SELECT * FROM ".into());
            for snippet in snippets {
                add(&snippet.name, "snippet", &|| snippet.sql.clone());
            }
        }
        for word in KEYWORDS {
            add(word, "keyword", &|| format!("{word} "));
        }
        for function in FUNCTIONS {
            add(function, "function", &|| format!("{function}("));
        }
    }
    matches
}

fn resolve_table(context: &Context, schema: &str, metadata: &Browser) -> Option<Table> {
    if context.position != Position::Expression {
        return None;
    }
    match context.qualifiers.as_slice() {
        [qualifier] => {
            if let Some(source) = context
                .sources
                .iter()
                .find(|source| source.matches(qualifier))
            {
                return Some(source.table(schema));
            }
            metadata
                .catalog
                .as_ref()?
                .schemas
                .get(schema)?
                .iter()
                .find(|object| object.kind.has_columns() && object.name == *qualifier)
                .map(|object| Table {
                    schema: schema.into(),
                    name: object.name.clone(),
                })
        }
        [schema, table] => Some(Table {
            schema: schema.clone(),
            name: table.clone(),
        }),
        _ => None,
    }
}

pub(crate) fn column_hint(
    text: &str,
    cursor: usize,
    engine: Engine,
    schema: &str,
    metadata: &Browser,
) -> Option<(String, String)> {
    let context = context(text, cursor, engine)?;
    let column = name(&text[context.replace.clone()]);
    if column.is_empty() || context.position != Position::Expression {
        return None;
    }
    let mut candidates = if context.qualifiers.is_empty() {
        context
            .sources
            .iter()
            .map(|source| source.table(schema))
            .collect::<Vec<_>>()
    } else {
        vec![resolve_table(&context, schema, metadata)?]
    }
    .into_iter()
    .filter_map(|table| {
        let match_ = metadata
            .columns
            .get(&table)?
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(&column))?;
        Some((
            format!("{}.{}", table.name, match_.name),
            match_.sql_type.clone(),
        ))
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::browser::{Catalog, Object, ObjectKind, TableColumn};

    fn marked(text: &str) -> (String, usize) {
        let at = text.find('|').unwrap();
        (text.replacen('|', "", 1), at)
    }

    #[test]
    fn completion_contexts() {
        use Position::*;
        let cases = [
            ("SEL|", Expression, "SEL", &[][..]),
            ("SELECT |", Expression, "", &[]),
            ("SELECT COU|", Expression, "COU", &[]),
            ("SELECT é|té FROM employees", Expression, "é", &[]),
            ("SELECT e.| FROM employees e", Expression, "", &["e"]),
            ("SELECT e.id| FROM employees AS e", Expression, "id", &["e"]),
            ("SELECT e.|id FROM employees AS e", Expression, "", &["e"]),
            (
                "SELECT `e.e`.`na|me` FROM t AS `e.e`",
                Expression,
                "na",
                &["e.e"],
            ),
            ("SELECT db.t.co| FROM db.t", Expression, "co", &["db", "t"]),
            ("SELECT * FROM |", Table, "", &[]),
            ("SELECT * FROM hr.em|", Table, "em", &["hr"]),
            ("SELECT * FROM hr.|", Table, "", &["hr"]),
            ("SELECT * FROM t JOIN au|", Table, "au", &[]),
            ("SELECT * FROM t, au|", Table, "au", &[]),
            ("SELECT x, au| FROM t", Expression, "au", &[]),
            ("SELECT * FROM t WHERE x IN (1, au|)", Expression, "au", &[]),
            ("SELECT * FROM t WHERE au|", Expression, "au", &[]),
            ("SELECT * FROM t JOIN u AS u ON u.|", Expression, "", &["u"]),
            ("UPDATE emp|", Table, "emp", &[]),
            ("UPDATE t SET x = va|", Expression, "va", &[]),
            ("DELETE FROM aud|", Table, "aud", &[]),
            ("INSERT INTO cl|", Table, "cl", &[]),
            ("ALTER TABLE cl|", Table, "cl", &[]),
            ("USE hr|", Schema, "hr", &[]),
            ("SELECT 1;\nSEL|", Expression, "SEL", &[]),
            ("SELECT 1;\n|", Expression, "", &[]),
            ("SELECT /* x */ e.| FROM t e", Expression, "", &["e"]),
            ("SELECT (`quoted` + va|) FROM t", Expression, "va", &[]),
        ];
        for (sql, position, prefix, qualifiers) in cases {
            let (text, at) = marked(sql);
            let result = context(&text, at, Engine::MySql).unwrap();
            assert_eq!(result.position, position, "{sql}");
            assert_eq!(result.prefix, prefix, "{sql}");
            assert_eq!(result.qualifiers, qualifiers, "{sql}");
        }
        for sql in [
            "-- SEL|",
            "# SEL|",
            "SELECT /* SEL| */ 1",
            "SELECT 'se|l'",
            "SELECT \"se|l\"",
        ] {
            let (text, at) = marked(sql);
            assert!(context(&text, at, Engine::MySql).is_none(), "{sql}");
        }
    }

    fn metadata() -> Browser {
        let mut browser = Browser::default();
        browser.catalog = Some(Catalog {
            schemas: [(
                "hr".into(),
                vec![
                    Object {
                        name: "employees".into(),
                        kind: ObjectKind::Table,
                        estimated_rows: None,
                    },
                    Object {
                        name: "teams".into(),
                        kind: ObjectKind::View,
                        estimated_rows: None,
                    },
                    Object {
                        name: "test_fn".into(),
                        kind: ObjectKind::Routine,
                        estimated_rows: None,
                    },
                ],
            )]
            .into(),
            limited: false,
        });
        for (table, column, kind) in [
            ("employees", "last_name", "varchar(80)"),
            ("teams", "lead_id", "bigint"),
        ] {
            browser.columns.insert(
                Table {
                    schema: "hr".into(),
                    name: table.into(),
                },
                vec![TableColumn {
                    name: column.into(),
                    sql_type: kind.into(),
                    primary: false,
                    foreign: false,
                    indexed: false,
                }],
            );
        }
        browser
    }

    #[test]
    fn matches_aliases_and_excludes_other_scopes() {
        let metadata = metadata();
        let cases = [
            (
                "SELECT e.| FROM employees AS e JOIN teams t",
                vec!["last_name"],
            ),
            (
                "SELECT e.la| FROM employees e JOIN teams t",
                vec!["last_name"],
            ),
            ("SELECT E.| FROM hr.employees e", vec!["last_name"]),
            ("SELECT t.| FROM employees e, teams t", vec!["lead_id"]),
            ("SELECT hr.employees.| FROM hr.employees", vec!["last_name"]),
            ("SELECT employees.| FROM employees", vec!["last_name"]),
            (
                "SELECT e.| FROM employees e WHERE EXISTS (SELECT 1 FROM teams e)",
                vec!["last_name"],
            ),
            (
                "SELECT (SELECT e.| FROM teams e) FROM employees e",
                vec!["lead_id"],
            ),
            (
                "SELECT e.| FROM employees e; SELECT last_name FROM teams e",
                vec!["last_name"],
            ),
            ("SELECT * FROM hr.t|", vec!["teams"]),
            ("SELECT * FROM hr.test|", vec![]),
            ("USE h|", vec!["hr"]),
        ];
        for (sql, expected) in cases {
            let (text, at) = marked(sql);
            let result = suggestions(
                &context(&text, at, Engine::MySql).unwrap(),
                "hr",
                Some(&metadata),
                &[],
            );
            assert_eq!(
                result
                    .items
                    .iter()
                    .map(|item| item.name.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{sql}"
            );
        }
        let (text, at) = marked("SELECT e.last_|name FROM employees e");
        let ctx = context(&text, at, Engine::MySql).unwrap();
        assert_eq!(&text[ctx.replace], "last_name");
        assert_eq!(
            column_hint(&text, at, Engine::MySql, "hr", &metadata),
            Some(("employees.last_name".into(), "varchar(80)".into()))
        );
        let (text, at) = marked("SEL|");
        let suggestions = suggestions(&context(&text, at, Engine::MySql).unwrap(), "", None, &[]);
        assert!(
            suggestions
                .items
                .iter()
                .any(|item| item.name == "sel" && item.text == "SELECT * FROM ")
        );
        assert!(suggestions.items.iter().any(|item| item.name == "SELECT"));
    }

    #[test]
    fn uncached_alias_requests_its_table() {
        let (text, at) = marked("SELECT e.| FROM hr.employees AS e");
        let browser = Browser::default();
        let found = suggestions(
            &context(&text, at, Engine::MySql).unwrap(),
            "",
            Some(&browser),
            &[],
        );
        assert!(
            matches!(found.load, Some(Load::Columns(table)) if table.schema == "hr" && table.name == "employees")
        );
    }
}
