use std::borrow::Cow;

use crate::app::results::{Cell, cell_text, hex};

pub(super) fn preview(cell: &Cell) -> (Cow<'_, str>, bool) {
    match cell {
        Cell::Bytes(bytes) => {
            let shown = bytes.len().min(12);
            let mut display = hex(&bytes[..shown]);
            if shown < bytes.len() {
                display.push('…');
            }
            (display.into(), true)
        }
        Cell::Json(text) => (clip(text, 80).0, true),
        _ => {
            let text = cell_text(cell, usize::MAX).unwrap_or_default();
            let (display, detailed) = clip(&text, 80);
            if detailed {
                (Cow::Owned(display.into_owned()), true)
            } else {
                (text, false)
            }
        }
    }
}

fn clip(text: &str, chars: usize) -> (Cow<'_, str>, bool) {
    let end = text.char_indices().nth(chars).map(|(i, _)| i);
    let prefix = &text[..end.unwrap_or(text.len())];
    if end.is_some() || prefix.contains(['\n', '\r', '\t']) {
        let mut preview = prefix
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t");
        if end.is_some() {
            preview.push('…');
        }
        (preview.into(), true)
    } else {
        (prefix.into(), false)
    }
}

pub(super) fn detail(cell: &Cell) -> (String, bool) {
    const LIMIT: usize = 16_384;
    if let Cell::Bytes(bytes) = cell {
        let shown = bytes.len().min(LIMIT / 2);
        return (hex(&bytes[..shown]), shown < bytes.len());
    }
    let text = cell_text(cell, usize::MAX).unwrap_or_default();
    let pretty = if matches!(cell, Cell::Json(_)) && text.len() <= LIMIT {
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
    } else {
        None
    };
    let value = pretty.as_deref().unwrap_or(&text);
    let at = value.floor_char_boundary(value.len().min(LIMIT));
    (value[..at].to_owned(), at < value.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_every_cell_type() {
        let cases = [
            (Cell::Null, "NULL", false),
            (Cell::Int(-123), "-123", false),
            (Cell::UInt(u64::MAX), "18446744073709551615", false),
            (Cell::Float(1.25), "1.25", false),
            (Cell::Decimal("1000.0005".into()), "1000.0005", false),
            (Cell::Text("text 🐬".into()), "text 🐬", false),
            (Cell::Bytes(vec![0, 0xBF, 0xFF]), "0x00BFFF", true),
            (Cell::Date("2024-01-02".into()), "2024-01-02", false),
            (
                Cell::DateTime("2024-01-02 12:34:56".into()),
                "2024-01-02 12:34:56",
                false,
            ),
            (Cell::Time("-38:59:00".into()), "-38:59:00", false),
            (Cell::Json("{\"a\":1}".into()), "{\"a\":1}", true),
        ];
        for (cell, text, detailed) in cases {
            assert_eq!(preview(&cell), (Cow::Borrowed(text), detailed), "{cell:?}");
        }
        let text = Cell::Text("é".repeat(90));
        assert_eq!(preview(&text).0, format!("{}…", "é".repeat(80)));
        assert_eq!(preview(&Cell::Text("a\t\nb\r".into())).0, "a\\t\\nb\\r");
        assert_eq!(
            detail(&Cell::Json("{\"a\":1}".into())).0,
            "{\n  \"a\": 1\n}"
        );
        assert!(detail(&Cell::Bytes(vec![0; 20_000])).1);
    }
}
