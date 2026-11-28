//! Text taken from the note to name an image: the selection, or the heading above the cursor.

use lsp_types::Range;

use crate::insert::{line_at, split_utf16};

/// The selected text when it is on one line and not blank.
pub fn selected_text(doc: &str, range: Range) -> Option<String> {
    if range.start == range.end || range.start.line != range.end.line {
        return None;
    }
    let line = line_at(doc, range.start.line);
    let (_, rest) = split_utf16(line, range.start.character);
    let (mid, _) = split_utf16(
        rest,
        range.end.character.saturating_sub(range.start.character),
    );
    let t = mid.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The text of the nearest ATX heading (`# Title`) at or above `line`, ignoring fenced code.
pub fn heading_above(doc: &str, line: u32) -> Option<String> {
    let mut found = None;
    let mut fence: Option<char> = None;
    for (i, raw) in doc.split('\n').enumerate() {
        if i as u32 > line {
            break;
        }
        let l = raw.trim_end_matches('\r');
        let t = l.trim_start();
        if let Some(m) = t.chars().next().filter(|c| matches!(c, '`' | '~')) {
            if t.starts_with(&m.to_string().repeat(3)) {
                fence = match fence {
                    None => Some(m),
                    Some(open) if open == m => None,
                    other => other,
                };
                continue;
            }
        }
        if fence.is_none() {
            if let Some(h) = parse_heading(l) {
                found = Some(h);
            }
        }
    }
    found
}

fn parse_heading(l: &str) -> Option<String> {
    let t = l.trim_start();
    if l.len() - t.len() > 3 {
        return None;
    }
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &t[hashes..];
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = rest.trim();
    // A closing run of `#` only counts when it follows a space.
    if let Some(idx) = text.rfind(' ') {
        if text[idx + 1..].chars().all(|c| c == '#') {
            text = text[..idx].trim_end();
        }
    }
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};

    fn sel(l: u32, a: u32, b: u32) -> Range {
        Range::new(Position::new(l, a), Position::new(l, b))
    }

    #[test]
    fn selected_text_single_line() {
        assert_eq!(
            selected_text("hello world", sel(0, 6, 11)),
            Some("world".into())
        );
        assert_eq!(selected_text("hello world", sel(0, 3, 3)), None);
        assert_eq!(selected_text("a   b", sel(0, 1, 4)), None);
        assert_eq!(selected_text("😀 name", sel(0, 3, 7)), Some("name".into()));
        let multi = Range::new(Position::new(0, 0), Position::new(1, 1));
        assert_eq!(selected_text("ab\ncd", multi), None);
    }

    #[test]
    fn heading_above_finds_the_nearest() {
        let doc = "# Title\ntext\n## Feed publishing ##\nbody\n";
        assert_eq!(heading_above(doc, 3), Some("Feed publishing".into()));
        assert_eq!(heading_above(doc, 2), Some("Feed publishing".into()));
        assert_eq!(heading_above(doc, 1), Some("Title".into()));
        assert_eq!(heading_above("no heading\nhere", 1), None);
    }

    #[test]
    fn heading_rules() {
        assert_eq!(heading_above("#nospace\nx", 1), None);
        assert_eq!(heading_above("####### seven\nx", 1), None);
        assert_eq!(
            heading_above("   ### Indented\nx", 1),
            Some("Indented".into())
        );
        assert_eq!(
            heading_above("# A\n```\n# not a heading\n```\nx", 4),
            Some("A".into())
        );
        assert_eq!(heading_above("# A\r\ntext\r\n", 1), Some("A".into()));
    }
}
