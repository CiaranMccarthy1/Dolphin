use std::ops::Range;

use super::sql::Token;
use crate::db::lex::token_in_mode;

pub(super) struct Lexeme<'a> {
    pub kind: Token,
    pub text: &'a str,
    pub range: Range<usize>,
}

impl Lexeme<'_> {
    pub fn keyword(&self, word: &str) -> bool {
        self.kind == Token::Word && self.text.eq_ignore_ascii_case(word)
    }

    pub fn symbol(&self, symbol: &str) -> bool {
        self.kind == Token::Symbol && self.text == symbol
    }

    pub fn identifier(&self) -> bool {
        matches!(self.kind, Token::Word | Token::Identifier)
    }
}

pub(super) fn lex(sql: &str, escapes: bool, ansi_quotes: bool) -> impl Iterator<Item = Lexeme<'_>> {
    let bytes = sql.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        if at == bytes.len() {
            return None;
        }
        let start = at;
        let (mut kind, end, _) = token_in_mode(bytes, start, None, escapes, ansi_quotes);
        at = end;
        if matches!(kind, Token::Word | Token::Number) || bytes[start] == b'$' {
            while bytes
                .get(at)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || *b >= 128)
            {
                at += 1;
            }
            if !bytes[start..at].iter().all(u8::is_ascii_digit) {
                kind = Token::Word;
            }
        }
        Some(Lexeme {
            kind,
            text: &sql[start..at],
            range: start..at,
        })
    })
}

pub(super) fn dialect_lex(
    sql: &str,
    engine: crate::storage::Engine,
) -> impl Iterator<Item = Lexeme<'_>> {
    let mut at = 0;
    let mut mysql = lex(sql, true, false);
    std::iter::from_fn(move || {
        if engine == crate::storage::Engine::MySql {
            return mysql.next();
        }
        if at == sql.len() {
            return None;
        }
        let start = at;
        let (kind, end) = crate::db::lex::dialect_token(sql, start, engine);
        at = end;
        Some(Lexeme {
            kind,
            text: &sql[start..end],
            range: start..end,
        })
    })
}

pub(super) fn name(text: &str) -> String {
    if let Some(inner) = text.strip_prefix('`') {
        inner.strip_suffix('`').unwrap_or(inner).replace("``", "`")
    } else if let Some(inner) = text.strip_prefix('"') {
        inner
            .strip_suffix('"')
            .unwrap_or(inner)
            .replace(r#""""#, r#"""#)
    } else if let Some(inner) = text.strip_prefix('[') {
        inner.strip_suffix(']').unwrap_or(inner).to_owned()
    } else {
        text.to_owned()
    }
}

#[derive(Default)]
pub(in crate::app) struct Effects {
    pub unfiltered_write: bool,
    pub ddl: bool,
    pub schema: Option<String>,
}

pub(in crate::app) fn effects(sql: &str) -> Effects {
    let mut effects = Effects::default();
    let modes = [(true, false), (false, false), (true, true), (false, true)];
    let count = if sql.contains(['\\', '"']) {
        modes.len()
    } else {
        1
    };
    // The SQL editor permits changing sql_mode, including within a script.
    for &(escapes, ansi_quotes) in &modes[..count] {
        let tokens: Vec<_> = significant(sql, escapes, ansi_quotes);
        inspect(
            tokens
                .iter()
                .filter(|token| token.kind != Token::ExecutableComment),
            &mut effects,
        );
        if tokens
            .iter()
            .any(|token| token.kind == Token::ExecutableComment)
        {
            let expanded: Vec<_> = tokens
                .iter()
                .map(|token| {
                    if token.kind == Token::ExecutableComment {
                        let body = token
                            .text
                            .trim_start_matches("/*")
                            .trim_start_matches('M')
                            .trim_start_matches('!')
                            .trim_end_matches("*/")
                            .trim_start_matches(|c: char| c.is_ascii_digit());
                        significant(body, escapes, ansi_quotes)
                    } else {
                        Vec::new()
                    }
                })
                .collect();
            let tokens = tokens.iter().zip(&expanded).flat_map(|(token, body)| {
                std::iter::once(token)
                    .filter(|token| token.kind != Token::ExecutableComment)
                    .chain(body)
            });
            inspect(tokens, &mut effects);
        }
        if effects.unfiltered_write && effects.ddl {
            break;
        }
    }
    effects
}

pub(in crate::app) fn dialect_effects(sql: &str, engine: crate::storage::Engine) -> Effects {
    use crate::storage::Engine;
    if engine == Engine::MySql {
        return effects(sql);
    }
    let tokens: Vec<_> = dialect_lex(sql, engine)
        .filter(|token| !matches!(token.kind, Token::Space | Token::Comment))
        .collect();
    let mut effects = Effects::default();
    inspect(tokens.iter(), &mut effects);
    if tokens.first().is_some_and(|token| token.keyword("with")) {
        // Writable PostgreSQL CTEs can modify rows before the outer statement.
        effects.unfiltered_write |= engine == Engine::PostgreSql
            && tokens
                .iter()
                .any(|token| token.keyword("update") || token.keyword("delete"));
    }
    effects.ddl |= tokens
        .first()
        .is_some_and(|token| token.keyword("attach") || token.keyword("detach"));
    effects.schema = None;
    effects
}

fn significant(sql: &str, escapes: bool, ansi_quotes: bool) -> Vec<Lexeme<'_>> {
    lex(sql, escapes, ansi_quotes)
        .filter(|t| !matches!(t.kind, Token::Space | Token::Comment))
        .collect()
}

fn inspect<'a, 'sql: 'a>(tokens: impl Iterator<Item = &'a Lexeme<'sql>>, effects: &mut Effects) {
    let mut root = Vec::new();
    let mut depth = 0usize;
    for token in tokens {
        if token.symbol(";") && depth == 0 {
            inspect_root(&root, effects);
            root.clear();
        } else if token.symbol("(") {
            depth += 1;
        } else if token.symbol(")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            root.push(token);
        }
    }
    inspect_root(&root, effects);
}

fn inspect_root(root: &[&Lexeme<'_>], effects: &mut Effects) {
    let Some(first) = root.first() else { return };
    let command = if first.keyword("with") {
        root.iter().position(|t| {
            ["select", "update", "delete", "insert", "replace"]
                .iter()
                .any(|word| t.keyword(word))
        })
    } else {
        Some(0)
    };
    let Some(command) = command else { return };
    let head = root[command];
    effects.ddl |= ["create", "alter", "drop", "rename", "truncate"]
        .iter()
        .any(|word| head.keyword(word));
    if head.keyword("use")
        && let [_, schema] = root
        && schema.identifier()
    {
        effects.schema.get_or_insert_with(|| name(schema.text));
    }
    if head.keyword("update") || head.keyword("delete") {
        let where_clause = root.iter().enumerate().skip(command + 1).any(|(i, token)| {
            token.keyword("where")
                && !root[i - 1].symbol(".")
                && !root.get(i + 1).is_some_and(|next| next.symbol("."))
        });
        effects.unfiltered_write |= !where_clause;
    }
}

pub(in crate::app) fn format_sql(
    sql: &str,
    engine: crate::storage::Engine,
) -> anyhow::Result<String> {
    anyhow::ensure!(
        engine != crate::storage::Engine::MySql
            || !lex(sql, true, false).any(|token| {
                token.keyword("delimiter")
                    && sql[..token.range.start]
                        .rsplit('\n')
                        .next()
                        .is_some_and(|line| line.trim().is_empty())
            }),
        "Formatting custom DELIMITER scripts is currently unavailable."
    );
    let formatted = sqlformat::format(
        sql,
        &sqlformat::QueryParams::None,
        &sqlformat::FormatOptions {
            dialect: if engine == crate::storage::Engine::PostgreSql {
                sqlformat::Dialect::PostgreSql
            } else {
                sqlformat::Dialect::Generic
            },
            ..Default::default()
        },
    );
    // Refuse to replace a draft if the formatter changes any non-whitespace tokens.
    anyhow::ensure!(
        format_fingerprint(sql, engine) == format_fingerprint(&formatted, engine),
        "Formatting would change SQL tokens. The draft was kept."
    );
    Ok(formatted)
}

fn format_fingerprint(source: &str, engine: crate::storage::Engine) -> Vec<(&str, bool)> {
    let mut previous: Option<Lexeme<'_>> = None;
    dialect_lex(source, engine)
        .filter(|token| token.kind != Token::Space)
        .map(|token| {
            let joined = previous.as_ref().is_some_and(|prior| {
                let word_with_argument = prior.identifier()
                    && token.symbol("(")
                    && ![
                        "in", "as", "exists", "values", "using", "over", "where", "and", "or",
                        "not",
                    ]
                    .iter()
                    .any(|keyword| prior.keyword(keyword));
                let string_prefix = prior.identifier() && token.kind == Token::String;
                let operator = |token: &Lexeme<'_>| {
                    token.kind == Token::Symbol && "<>=!:+-*/%|&^~".contains(token.text)
                };
                prior.range.end == token.range.start
                    && (word_with_argument
                        || string_prefix
                        || (operator(prior) && operator(&token)))
            });
            let value = (token.text, joined);
            previous = Some(token);
            value
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfiltered_writes_require_review() {
        let cases = [
            ("UPDATE t SET x = 1", true),
            ("delete from t order by id limit 1", true),
            ("/* WHERE x */ UPDATE t SET x = 'where'", true),
            ("UPDATE t SET x = (SELECT x FROM b WHERE id = 1)", true),
            ("DELETE a FROM a JOIN b ON a.id = b.id", true),
            (
                "WITH a AS (SELECT * FROM b WHERE id = 1) DELETE FROM t",
                true,
            ),
            ("UPDATE t SET t.where = 1", true),
            ("/*!50000 UPDATE t SET x = 1 */", true),
            ("/*M!100300 DELETE FROM t */", true),
            ("UPDATE t SET x = 1 /*!99999 WHERE x = 2 */", true),
            ("UPDATE t SET x = 'where' WHERE id = 1", false),
            ("DELETE a FROM a JOIN b ON a.id = b.id WHERE a.x = 1", false),
            (
                "WITH a AS (SELECT x FROM b) UPDATE t SET x = 2 WHERE id = 1",
                false,
            ),
            ("SELECT * FROM t FOR UPDATE", false),
            ("EXPLAIN DELETE FROM t", false),
            ("SELECT 'DELETE FROM a'; UPDATE t SET x = 1", true),
            (
                "CREATE TRIGGER z BEFORE INSERT ON t FOR EACH ROW UPDATE b SET x = 1",
                false,
            ),
        ];
        for (sql, expected) in cases {
            assert_eq!(effects(sql).unfiltered_write, expected, "{sql}");
        }
    }

    #[test]
    fn detects_schema_changes_and_preserves_format_tokens() {
        for sql in [
            "CREATE TABLE t (x INT)",
            "DROP TABLE t",
            "/* hi */ ALTER TABLE t ADD x INT",
            "/*!50000 RENAME TABLE t TO u */",
            "TRUNCATE t",
        ] {
            assert!(effects(sql).ddl, "{sql}");
        }
        assert!(!effects("SELECT 'DROP TABLE t'").ddl);
        assert_eq!(effects("USE `a``b`").schema.as_deref(), Some("a`b"));
        let formatted = format_sql(
            "SELECT id,name FROM `na``me` WHERE id=2;",
            crate::storage::Engine::MySql,
        )
        .unwrap();
        assert!(formatted.contains('\n'));
        assert!(formatted.contains("`na``me`"));
        assert!(format_sql("DELIMITER $$\nSELECT 1$$", crate::storage::Engine::MySql).is_err());
    }
}
