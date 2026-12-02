use std::ops::Range;

pub(crate) fn indentation(text: &str, cursor: usize) -> &str {
    let line = text[..cursor].rsplit('\n').next().unwrap_or_default();
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

pub(crate) fn find(text: &str, needle: &str, cursor: usize) -> Option<Range<usize>> {
    if needle.is_empty() {
        return None;
    }
    let at = text[cursor..]
        .find(needle)
        .map(|offset| cursor + offset)
        .or_else(|| text.find(needle))?;
    Some(at..at + needle.len())
}

pub(crate) fn toggle_comment(text: &mut String, selection: Range<usize>) -> Range<usize> {
    let start = text[..selection.start].rfind('\n').map_or(0, |at| at + 1);
    let last = if selection.start < selection.end && text.as_bytes()[selection.end - 1] == b'\n' {
        selection.end - 1
    } else {
        selection.end
    };
    let end = text[last..].find('\n').map_or(text.len(), |at| last + at);
    let lines = &text[start..end];
    let uncomment = lines.split('\n').all(|line| {
        let line = line.trim_start_matches([' ', '\t']);
        line.is_empty() || line == "--" || line.starts_with("-- ") || line.starts_with("--\t")
    }) && !lines.trim().is_empty();
    let mut changed = String::new();
    let mut cursor = selection.start;
    for (index, line) in lines.split('\n').enumerate() {
        if index > 0 {
            changed.push('\n');
        }
        let body = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - body.len();
        changed.push_str(&line[..indent]);
        if uncomment {
            let removed = if body == "--" {
                2
            } else if body.starts_with("--") {
                3
            } else {
                0
            };
            changed.push_str(&body[removed..]);
            if index == 0 {
                cursor -= cursor.saturating_sub(start + indent).min(removed);
            }
        } else {
            changed.push_str("-- ");
            changed.push_str(body);
            if index == 0 && cursor >= start + indent {
                cursor += 3;
            }
        }
    }
    let new_end = start + changed.len();
    text.replace_range(start..end, &changed);
    if selection.is_empty() {
        cursor..cursor
    } else {
        start..new_end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_edits_preserve_unicode_and_line_boundaries() {
        let mut text = "  SELECT 'é'\n\tFROM t\nWHERE 1".to_owned();
        let end = text.find("WHERE").unwrap();
        let selection = toggle_comment(&mut text, 0..end);
        assert_eq!(text, "  -- SELECT 'é'\n\t-- FROM t\nWHERE 1");
        toggle_comment(&mut text, selection);
        assert_eq!(text, "  SELECT 'é'\n\tFROM t\nWHERE 1");
        assert_eq!(indentation(&text, text.find("FROM").unwrap() + 2), "\t");
        assert_eq!(find(&text, "é", text.len()), Some(10..12));
    }
}
