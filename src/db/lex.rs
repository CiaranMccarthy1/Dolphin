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
    token_in_mode(bytes, at, continuation, true, false)
}

pub(crate) fn token_in_mode(
    bytes: &[u8],
    at: usize,
    continuation: Option<Continuation>,
    backslash_escapes: bool,
    ansi_quotes: bool,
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
        let kind = if quote == b'`' || (quote == b'"' && ansi_quotes) {
            Identifier
        } else {
            String
        };
        while end < bytes.len() {
            let b = bytes[end];
            end += 1;
            if b == b'\\' && kind == String && backslash_escapes {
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

pub(crate) fn dialect_token(
    sql: &str,
    at: usize,
    engine: crate::storage::Engine,
) -> (Token, usize) {
    use crate::storage::Engine;
    let bytes = sql.as_bytes();
    let rest = &bytes[at..];
    match rest {
        [b'#', ..] => return (Token::Symbol, at + 1),
        [b'-', b'-', ..] => {
            return (
                Token::Comment,
                at + rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len()),
            );
        }
        [b'[', ..] if engine == Engine::Sqlite => {
            return (
                Token::Identifier,
                rest.iter()
                    .position(|&b| b == b']')
                    .map_or(bytes.len(), |end| at + end + 1),
            );
        }
        [b'/', b'*', ..] if engine == Engine::PostgreSql => {
            let mut end = at + 2;
            let mut depth = 1;
            while end + 1 < bytes.len() {
                match &bytes[end..end + 2] {
                    b"/*" => {
                        depth += 1;
                        end += 2;
                    }
                    b"*/" => {
                        depth -= 1;
                        end += 2;
                        if depth == 0 {
                            return (Token::Comment, end);
                        }
                    }
                    _ => end += 1,
                }
            }
            return (Token::Comment, bytes.len());
        }
        [b'$', ..] if engine == Engine::PostgreSql => {
            if let Some(end) = rest[1..]
                .iter()
                .position(|&b| b != b'_' && !b.is_ascii_alphanumeric() && b < 128)
                && rest[end + 1] == b'$'
                && !rest[1].is_ascii_digit()
            {
                let tag = &sql[at..at + end + 2];
                let body = at + tag.len();
                return (
                    Token::String,
                    sql[body..]
                        .find(tag)
                        .map_or(bytes.len(), |end| body + end + tag.len()),
                );
            }
        }
        [b'e' | b'E', b'\'', ..] if engine == Engine::PostgreSql => {
            let (_, end, _) = token_in_mode(bytes, at + 1, None, true, true);
            return (Token::String, end);
        }
        [b'`', ..] if engine == Engine::PostgreSql => return (Token::Symbol, at + 1),
        _ => {}
    }
    let (mut kind, mut end, _) = token_in_mode(bytes, at, None, false, true);
    if kind == Token::ExecutableComment {
        kind = Token::Comment;
    }
    if matches!(kind, Token::Word | Token::Number) {
        while bytes
            .get(end)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || *b >= 128)
        {
            end += 1;
        }
    }
    (kind, end)
}
