use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token {
    Comment,
    ExecutableComment,
    String,
    Identifier,
    Word,
    Number,
    Space,
    Symbol,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Continuation {
    Comment,
    Quote(u8),
}

pub(crate) fn token(
    bytes: &[u8],
    at: usize,
    continuation: Option<Continuation>,
) -> (Token, usize, Option<Continuation>) {
    use Token::*;
    let block = |start: usize, kind| {
        if let Some(end) = bytes[start..].windows(2).position(|w| w == b"*/") {
            (kind, start + end + 2, None)
        } else {
            (kind, bytes.len(), Some(Continuation::Comment))
        }
    };
    let quoted = |mut end: usize, quote| {
        let kind = if quote == b'`' { Identifier } else { String };
        while end < bytes.len() {
            let b = bytes[end];
            end += 1;
            // shortcut: Use MySQL's default escapes until the editor tracks session SQL modes.
            if b == b'\\' && quote != b'`' {
                end = (end + 1).min(bytes.len());
            } else if b == quote {
                if bytes.get(end) != Some(&quote) {
                    return (kind, end, None);
                }
                end += 1;
            }
        }
        (kind, end, Some(Continuation::Quote(quote)))
    };
    if let Some(continuation) = continuation {
        return match continuation {
            Continuation::Comment => block(at, Comment),
            Continuation::Quote(quote) => quoted(at, quote),
        };
    }

    let rest = &bytes[at..];
    let first = rest[0];
    let until_line = || at + rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    match first {
        b'#' => (Comment, until_line(), None),
        b'-' if rest.starts_with(b"--") && rest.get(2).is_none_or(|b| *b <= b' ' || *b == 127) => {
            (Comment, until_line(), None)
        }
        b'/' if rest.starts_with(b"/*") => {
            let kind = if rest.starts_with(b"/*!") || rest.starts_with(b"/*M!") {
                ExecutableComment
            } else {
                Comment
            };
            block(at + 2, kind)
        }
        b'\'' | b'"' | b'`' => quoted(at + 1, first),
        b if b.is_ascii_whitespace() => (Space, at + 1, None),
        b if b.is_ascii_digit() => (Number, at + 1, None),
        b if b.is_ascii_alphabetic() || b == b'_' || b >= 128 => (Word, at + 1, None),
        _ => (Symbol, at + 1, None),
    }
}

pub(crate) struct Statement<'a> {
    delimiter: &'a str,
    pub sql: Range<usize>,
    end: usize,
}

fn scan<'a>(sql: &'a str, mut delimiter: &'a str) -> (Vec<Statement<'a>>, &'a str) {
    let bytes = sql.as_bytes();
    let mut statements = Vec::new();
    let mut at = 0;
    let mut start = 0;
    let mut code = false;
    let mut line_start = true;
    while at < bytes.len() {
        let rest = &bytes[at..];
        if !code
            && line_start
            && rest
                .get(..9)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"delimiter"))
            && rest.get(9).is_some_and(u8::is_ascii_whitespace)
        {
            let end = at + rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            let mut fields = sql[at + 9..end].split_ascii_whitespace();
            if let Some(value) = fields.next()
                && fields.next().is_none()
            {
                delimiter = value;
                at = end;
                start = end;
                continue;
            }
        }
        if rest.starts_with(delimiter.as_bytes()) {
            let end = at + delimiter.len();
            if code {
                statements.push(Statement {
                    delimiter,
                    sql: start..at,
                    end,
                });
            }
            start = end;
            at = end;
            code = false;
            line_start = false;
            continue;
        }
        let (kind, end, _) = token(bytes, at, None);
        match kind {
            Token::Space => line_start |= bytes[at] == b'\n',
            Token::Comment => {
                if bytes[at..end].contains(&b'\n') {
                    line_start = false;
                } else {
                    line_start &= bytes.get(end) == Some(&b'\n');
                }
            }
            _ => {
                code = true;
                line_start = false;
            }
        }
        at = end;
    }
    if code {
        statements.push(Statement {
            delimiter,
            sql: start..bytes.len(),
            end: bytes.len(),
        });
    }
    (statements, delimiter)
}

fn statements(sql: &str) -> Vec<Statement<'_>> {
    scan(sql, ";").0
}

pub(super) fn at_cursor(sql: &str, cursor: usize) -> Option<(&str, &str)> {
    let statements = statements(sql);
    let at = statements.partition_point(|statement| statement.end <= cursor);
    let statement = statements.get(at).or_else(|| statements.last())?;
    Some((sql[statement.sql.clone()].trim(), statement.delimiter))
}

pub(super) fn selected(sql: &str, range: Range<usize>) -> (Vec<String>, &str) {
    let delimiter = if range.start == 0 {
        ";"
    } else {
        scan(&sql[..range.start], ";").1
    };
    let text = &sql[range];
    (
        scan(text, delimiter)
            .0
            .into_iter()
            .map(|statement| text[statement.sql].trim().to_owned())
            .collect(),
        delimiter,
    )
}

pub(crate) fn char_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(at, _)| at)
}

pub(crate) fn bracket_pair(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let is_bracket = |b: &u8| b"()[]{}".contains(b);
    let target = cursor
        .checked_sub(1)
        .filter(|&at| bytes.get(at).is_some_and(is_bracket))
        .or_else(|| bytes.get(cursor).is_some_and(is_bracket).then_some(cursor))?;
    let mut stack = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let (kind, end, _) = token(bytes, at, None);
        if kind == Token::Symbol {
            match bytes[at] {
                b'(' | b'[' | b'{' => stack.push(at),
                b')' | b']' | b'}' => {
                    let opening = match bytes[at] {
                        b')' => b'(',
                        b']' => b'[',
                        _ => b'{',
                    };
                    if let Some(start) = stack.pop()
                        && bytes[start] == opening
                        && (start == target || at == target)
                    {
                        return Some((start, at));
                    }
                }
                _ => {}
            }
        }
        if end > target && !stack.contains(&target) {
            break;
        }
        at = end;
    }
    None
}

pub(crate) fn keyword(word: &str) -> bool {
    const KEYWORDS: &str = "ADD ALL ALTER ANALYZE AND AS ASC BEGIN BETWEEN BY CALL CASE CHECK COLUMN COMMIT CONSTRAINT CREATE CROSS DATABASE DECLARE DEFAULT DELETE DELIMITER DESC DISTINCT DROP ELSE END EVENT EXISTS EXPLAIN FALSE FOR FOREIGN FROM FULL FUNCTION GRANT GROUP HAVING IF IN INDEX INNER INSERT INTO IS JOIN KEY LEFT LIKE LIMIT LOCK NOT NULL OFFSET ON OR ORDER OUTER PRIMARY PROCEDURE REFERENCES RENAME REPLACE RETURN RETURNS REVOKE RIGHT ROLLBACK SELECT SET SHOW START TABLE THEN TRIGGER TRUE TRUNCATE UNION UNIQUE UNLOCK UPDATE USE USING VALUES VIEW WHEN WHERE WHILE WITH";
    KEYWORDS
        .split_ascii_whitespace()
        .any(|keyword| keyword.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mysql_scripts() {
        let cases: &[(&str, &[&str])] = &[
            ("", &[]),
            (" \t\r\n ", &[]),
            (";", &[]),
            (";;;  ;", &[]),
            ("SELECT 1", &["SELECT 1"]),
            ("  SELECT 1; ", &["SELECT 1"]),
            ("SELECT 1;;SELECT 2;", &["SELECT 1", "SELECT 2"]),
            ("SELECT 1;\r\nSELECT 2", &["SELECT 1", "SELECT 2"]),
            ("SELECT 'a;b'; SELECT 2", &["SELECT 'a;b'", "SELECT 2"]),
            ("SELECT \"a;b\"; SELECT 2", &["SELECT \"a;b\"", "SELECT 2"]),
            ("SELECT `a;b`; SELECT 2", &["SELECT `a;b`", "SELECT 2"]),
            ("SELECT 'a'';b';SELECT 2", &["SELECT 'a'';b'", "SELECT 2"]),
            (
                "SELECT \"a\"\";b\";SELECT 2",
                &["SELECT \"a\"\";b\"", "SELECT 2"],
            ),
            ("SELECT `a``;b`; SELECT 2", &["SELECT `a``;b`", "SELECT 2"]),
            (
                r"SELECT 'a\';b'; SELECT 2",
                &[r"SELECT 'a\';b'", "SELECT 2"],
            ),
            (
                r#"SELECT "a\";b"; SELECT 2"#,
                &[r#"SELECT "a\";b""#, "SELECT 2"],
            ),
            (r"SELECT 'a\\'; SELECT 2", &[r"SELECT 'a\\'", "SELECT 2"]),
            (
                "SELECT 'unterminated; SELECT 2",
                &["SELECT 'unterminated; SELECT 2"],
            ),
            ("# ;\n-- ;\n/* ; */", &[]),
            ("SELECT 1 # ;\n; SELECT 2", &["SELECT 1 # ;", "SELECT 2"]),
            (
                "-- ;\r\nSELECT 1; SELECT 2",
                &["-- ;\r\nSELECT 1", "SELECT 2"],
            ),
            ("SELECT 1--2;SELECT 3", &["SELECT 1--2", "SELECT 3"]),
            ("SELECT 1--\t;\n;SELECT 2", &["SELECT 1--\t;", "SELECT 2"]),
            (
                "/* lead ; */ SELECT 1; /* trailing ; */",
                &["/* lead ; */ SELECT 1"],
            ),
            (
                "SELECT /* in ; */ 1; SELECT 2",
                &["SELECT /* in ; */ 1", "SELECT 2"],
            ),
            ("SELECT 1 /* unterminated;", &["SELECT 1 /* unterminated;"]),
            (
                "/*!40101 SET NAMES utf8mb4 */;",
                &["/*!40101 SET NAMES utf8mb4 */"],
            ),
            ("/*M!100100 SELECT 1 */;", &["/*M!100100 SELECT 1 */"]),
            ("/*+ SELECT ; */;", &[]),
            (
                "SELECT 'Ó Dálaigh 🐬;'; SELECT `é`",
                &["SELECT 'Ó Dálaigh 🐬;'", "SELECT `é`"],
            ),
            ("DELIMITER $$\nSELECT 1$$", &["SELECT 1"]),
            (
                "delimiter //\r\nSELECT 1//\r\ndElImItEr ;\r\nSELECT 2;",
                &["SELECT 1", "SELECT 2"],
            ),
            ("\tDELIMITER $$ \nSELECT 1$$\nDELIMITER ;", &["SELECT 1"]),
            (
                "# setup\nDELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\nCALL p();",
                &[
                    "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                    "CALL p()",
                ],
            ),
            (
                "DELIMITER $$\nSELECT '$$', `$$`, \"$$\"$$",
                &["SELECT '$$', `$$`, \"$$\""],
            ),
            (
                "DELIMITER $$\nSELECT 1 /* $$ */$$\n# $$\nSELECT 2$$",
                &["SELECT 1 /* $$ */", "# $$\nSELECT 2"],
            ),
            ("DELIMITER $$\nfoo$$bar$$", &["foo", "bar"]),
            (
                "DELIMITER ;;\nSELECT 1;;;SELECT 2;;",
                &["SELECT 1", ";SELECT 2"],
            ),
            (
                "delimiter 🐬\nSELECT '🐬'🐬\nSELECT 2🐬",
                &["SELECT '🐬'", "SELECT 2"],
            ),
            (
                "SELECT 1;\n-- DELIMITER $$\nSELECT 2;",
                &["SELECT 1", "-- DELIMITER $$\nSELECT 2"],
            ),
            (
                "SELECT 'x\nDELIMITER $$\ny'; SELECT 2",
                &["SELECT 'x\nDELIMITER $$\ny'", "SELECT 2"],
            ),
            ("DELIMITER $$\nSELECT 1", &["SELECT 1"]),
        ];
        for (text, expected) in cases {
            let actual: Vec<_> = statements(text)
                .into_iter()
                .map(|stmt| text[stmt.sql].trim())
                .collect();
            assert_eq!(actual, *expected, "input {text:?}");
        }
    }

    #[test]
    fn selects_statements_and_inherits_the_delimiter() {
        let text = "SELECT 'é';\nSELECT 2;\n";
        assert_eq!(at_cursor(text, 0), Some(("SELECT 'é'", ";")));
        assert_eq!(
            at_cursor(text, text.find(';').unwrap()),
            Some(("SELECT 'é'", ";"))
        );
        assert_eq!(
            at_cursor(text, text.find('2').unwrap()),
            Some(("SELECT 2", ";"))
        );
        assert_eq!(at_cursor(text, text.len()), Some(("SELECT 2", ";")));
        assert_eq!(char_byte("é🐬x", 2), 6);
        let text = "DELIMITER $$\nSELECT 1$$ SELECT 2$$";
        let start = text.find("SELECT 1").unwrap();
        assert_eq!(
            selected(text, start..text.len()).0,
            ["SELECT 1", "SELECT 2"]
        );
    }

    #[test]
    fn bracket_pairs_skip_quotes_and_comments() {
        let text = "SELECT (')', /*(*/ (3))";
        let left = text.find('(').unwrap();
        assert_eq!(bracket_pair(text, left + 1), Some((left, text.len() - 1)));
        assert_eq!(bracket_pair(text, left + 3), None);
        assert_eq!(bracket_pair("([)]", 1), None);
    }
}
