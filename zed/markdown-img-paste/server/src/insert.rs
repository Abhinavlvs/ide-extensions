//! Where images are saved, how they are linked, and the text edit that inserts the link.

use std::path::{Component, Path, PathBuf};

use lsp_types::{Position, Range, TextEdit};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::config::{Align, DisplayWidth, LinkPath, LinkPlacement, Padding};

const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

fn parent_dir(note: &Path) -> &Path {
    note.parent().unwrap_or_else(|| Path::new("."))
}

/// Resolve the `saveTo` setting. `same` is the note's folder, `@/x` is relative to the
/// project root, an absolute path is used as is, anything else is relative to the note.
pub fn save_dir(spec: &str, note: &Path, project_root: Option<&Path>, note_stem: &str) -> PathBuf {
    let note_dir = parent_dir(note);
    let spec = spec.replace("{note}", note_stem);
    if spec.is_empty() || spec == "same" {
        return note_dir.to_path_buf();
    }
    if let Some(rest) = spec.strip_prefix("@/") {
        return project_root.unwrap_or(note_dir).join(rest);
    }
    let p = Path::new(&spec);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        note_dir.join(p)
    }
}

fn norm(p: &Path) -> Vec<Component<'_>> {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

fn segments(from_dir: &Path, to: &Path) -> Vec<String> {
    let (a, b) = (norm(from_dir), norm(to));
    let common = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let mut out: Vec<String> = vec!["..".to_string(); a.len() - common];
    out.extend(
        b[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    out
}

/// The path written inside the link.
pub fn link_target(
    note: &Path,
    image: &Path,
    project_root: Option<&Path>,
    mode: LinkPath,
    url_encode: bool,
) -> String {
    let (mut segs, prefix) = match (
        mode,
        project_root.and_then(|r| image.strip_prefix(r).ok().map(|rel| (r, rel))),
    ) {
        (LinkPath::RootRelative, Some((root, _))) => (segments(root, image), "/"),
        _ => (segments(parent_dir(note), image), ""),
    };
    if url_encode {
        segs = segs
            .iter()
            .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
            .collect();
    }
    format!("{prefix}{}", segs.join("/"))
}

/// How an image is shown: width, alignment and side margins. Anything set means HTML.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkStyle {
    pub width: Option<DisplayWidth>,
    pub align: Option<Align>,
    pub pad_left: u32,
    pub pad_right: u32,
}

/// A Markdown image, or an HTML `<img>` when a display width, alignment or side margin is set.
/// `center` wraps the image in `<p align="center">`; the other alignments use the `align` attribute.
pub fn render_link(target: &str, alt: &str, style: &LinkStyle) -> String {
    if style.width.is_none() && style.align.is_none() && style.pad_left == 0 && style.pad_right == 0
    {
        return format!("![{}]({target})", alt.replace(']', "\\]"));
    }
    let mut img = format!(
        "<img src=\"{target}\" alt=\"{}\"",
        alt.replace('"', "&quot;")
    );
    match style.width {
        Some(DisplayWidth::Px(w)) => img.push_str(&format!(" width=\"{w}\"")),
        Some(DisplayWidth::Percent(p)) => img.push_str(&format!(" width=\"{p}%\"")),
        None => {}
    }
    let mut margins = Vec::new();
    if style.pad_left > 0 {
        margins.push(format!("margin-left:{}px", style.pad_left));
    }
    if style.pad_right > 0 {
        margins.push(format!("margin-right:{}px", style.pad_right));
    }
    if !margins.is_empty() {
        img.push_str(&format!(" style=\"{}\"", margins.join(";")));
    }
    match style.align {
        Some(Align::Center) => return format!("<p align=\"center\">{img}></p>"),
        Some(a) => img.push_str(&format!(" align=\"{}\"", a.as_str())),
        None => {}
    }
    img.push('>');
    img
}

pub fn render_alt(template: &str, note_stem: &str, file_stem: &str, text: &str) -> String {
    template
        .replace("{note}", note_stem)
        .replace("{file}", file_stem)
        .replace("{text}", text)
}

pub(crate) fn line_at(doc: &str, line: u32) -> &str {
    doc.split('\n')
        .nth(line as usize)
        .unwrap_or("")
        .trim_end_matches('\r')
}

pub(crate) fn split_utf16(s: &str, col: u32) -> (&str, &str) {
    let mut units = 0u32;
    for (i, ch) in s.char_indices() {
        if units >= col {
            return s.split_at(i);
        }
        units += ch.len_utf16() as u32;
    }
    (s, "")
}

pub(crate) fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

fn is_blank(l: &str) -> bool {
    l.trim().is_empty()
}

/// Blank lines directly above `line`, or `None` when there is no text above at all.
fn blanks_above(lines: &[&str], line: usize) -> Option<u32> {
    let mut gap = 0;
    for l in lines[..line.min(lines.len())].iter().rev() {
        if is_blank(l) {
            gap += 1;
        } else {
            return Some(gap);
        }
    }
    None
}

/// Blank lines directly below `line`, or `None` when there is no text below at all.
fn blanks_below(lines: &[&str], line: usize) -> Option<u32> {
    let mut gap = 0;
    for l in lines.iter().skip(line + 1) {
        if is_blank(l) {
            gap += 1;
        } else {
            return Some(gap);
        }
    }
    None
}

/// Newlines to put before and after the link. An image that ends up alone on its line gets
/// `pad.top` / `pad.bottom` blank lines against neighbouring text (existing blank lines count).
/// An image in the middle of a sentence is left inline unless `force_own_line` is set.
fn surround(
    doc: &str,
    start: Position,
    end: Position,
    force_own_line: bool,
    pad: &Padding,
) -> (String, String) {
    let before = split_utf16(line_at(doc, start.line), start.character).0;
    let after = split_utf16(line_at(doc, end.line), end.character).1;
    let (before_blank, after_blank) = (is_blank(before), is_blank(after));
    if !(force_own_line || (before_blank && after_blank)) {
        return (String::new(), String::new());
    }
    let lines: Vec<&str> = doc.split('\n').collect();
    let nl = |n: u32| "\n".repeat(n as usize);
    let pre = if !before_blank {
        nl(1 + pad.top)
    } else {
        blanks_above(&lines, start.line as usize)
            .map_or(String::new(), |g| nl(pad.top.saturating_sub(g)))
    };
    let post = if !after_blank {
        nl(1 + pad.bottom)
    } else {
        blanks_below(&lines, end.line as usize)
            .map_or(String::new(), |g| nl(pad.bottom.saturating_sub(g)))
    };
    (pre, post)
}

pub fn build_edit(
    doc: &str,
    range: Range,
    placement: LinkPlacement,
    link: &str,
    pad: &Padding,
) -> TextEdit {
    let start = range.start;
    match placement {
        LinkPlacement::EndOfFile => {
            let last_idx = doc.split('\n').count() as u32 - 1;
            let last = doc.rsplit('\n').next().unwrap_or("");
            let pos = Position::new(last_idx, utf16_len(last));
            let text = if doc.is_empty() {
                format!("{link}\n")
            } else {
                let trailing = doc
                    .chars()
                    .rev()
                    .take_while(|c| matches!(c, '\n' | '\r'))
                    .filter(|c| *c == '\n')
                    .count() as u32;
                format!(
                    "{}{link}\n",
                    "\n".repeat((pad.top + 1).saturating_sub(trailing) as usize)
                )
            };
            TextEdit::new(Range::new(pos, pos), text)
        }
        LinkPlacement::ReplaceSelection => {
            let (pre, post) = surround(doc, start, range.end, false, pad);
            TextEdit::new(range, format!("{pre}{link}{post}"))
        }
        LinkPlacement::Cursor | LinkPlacement::OwnLine => {
            let (pre, post) = surround(doc, start, start, placement == LinkPlacement::OwnLine, pad);
            TextEdit::new(Range::new(start, start), format!("{pre}{link}{post}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Padding;
    use crate::config::{Align, DisplayWidth, LinkPath, LinkPlacement};
    use lsp_types::{Position, Range};
    use std::path::Path;

    fn rl(t: &str, a: &str, w: Option<DisplayWidth>, al: Option<Align>) -> String {
        render_link(
            t,
            a,
            &LinkStyle {
                width: w,
                align: al,
                ..Default::default()
            },
        )
    }

    fn pad(top: u32, bottom: u32) -> Padding {
        Padding {
            top,
            bottom,
            left: 0,
            right: 0,
        }
    }

    /// Edit with no blank-line padding.
    fn be(doc: &str, range: Range, placement: LinkPlacement, link: &str) -> lsp_types::TextEdit {
        build_edit(doc, range, placement, link, &pad(0, 0))
    }

    fn bp(doc: &str, range: Range, placement: LinkPlacement, top: u32, bottom: u32) -> String {
        build_edit(doc, range, placement, "L", &pad(top, bottom)).new_text
    }

    fn at(l: u32, c: u32) -> Range {
        Range::new(Position::new(l, c), Position::new(l, c))
    }

    #[test]
    fn save_dir_variants() {
        let note = Path::new("/p/docs/a.md");
        let root = Some(Path::new("/p"));
        assert_eq!(
            save_dir("assets", note, root, "a"),
            Path::new("/p/docs/assets")
        );
        assert_eq!(save_dir("same", note, root, "a"), Path::new("/p/docs"));
        assert_eq!(
            save_dir("{note}.assets", note, root, "a"),
            Path::new("/p/docs/a.assets")
        );
        assert_eq!(save_dir("/tmp/img", note, root, "a"), Path::new("/tmp/img"));
        assert_eq!(
            save_dir("@/images", note, root, "a"),
            Path::new("/p/images")
        );
    }

    #[test]
    fn relative_link() {
        let t = link_target(
            Path::new("/p/docs/a.md"),
            Path::new("/p/docs/assets/x.png"),
            Some(Path::new("/p")),
            LinkPath::Relative,
            true,
        );
        assert_eq!(t, "assets/x.png");
    }

    #[test]
    fn parent_relative_link() {
        let t = link_target(
            Path::new("/p/docs/a.md"),
            Path::new("/p/img/x.png"),
            Some(Path::new("/p")),
            LinkPath::Relative,
            true,
        );
        assert_eq!(t, "../img/x.png");
    }

    #[test]
    fn root_relative_link() {
        let t = link_target(
            Path::new("/p/docs/a.md"),
            Path::new("/p/docs/assets/x.png"),
            Some(Path::new("/p")),
            LinkPath::RootRelative,
            true,
        );
        assert_eq!(t, "/docs/assets/x.png");
    }

    #[test]
    fn root_relative_without_root_falls_back() {
        let t = link_target(
            Path::new("/p/docs/a.md"),
            Path::new("/p/docs/assets/x.png"),
            None,
            LinkPath::RootRelative,
            true,
        );
        assert_eq!(t, "assets/x.png");
    }

    #[test]
    fn url_encodes_spaces_and_unicode() {
        let t = link_target(
            Path::new("/p/my note.md"),
            Path::new("/p/my note.assets/é x.png"),
            None,
            LinkPath::Relative,
            true,
        );
        assert_eq!(t, "my%20note.assets/%C3%A9%20x.png");
    }

    #[test]
    fn no_encode_when_disabled() {
        let t = link_target(
            Path::new("/p/a.md"),
            Path::new("/p/my img.png"),
            None,
            LinkPath::Relative,
            false,
        );
        assert_eq!(t, "my img.png");
    }

    #[test]
    fn markdown_link() {
        assert_eq!(rl("a/x.png", "cat", None, None), "![cat](a/x.png)");
    }

    #[test]
    fn html_when_display_width() {
        assert_eq!(
            rl("x.png", "cat", Some(DisplayWidth::Px(400)), None),
            "<img src=\"x.png\" alt=\"cat\" width=\"400\">"
        );
    }

    #[test]
    fn alt_is_escaped() {
        assert_eq!(rl("x.png", "a]b", None, None), "![a\\]b](x.png)");
        assert!(rl("x.png", "a\"b", Some(DisplayWidth::Px(10)), None).contains("alt=\"a&quot;b\""));
    }

    #[test]
    fn alt_template() {
        assert_eq!(
            render_alt("{note}: {file}", "notes", "img-1", ""),
            "notes: img-1"
        );
    }

    #[test]
    fn edit_at_cursor() {
        let e = be("hello", at(0, 5), LinkPlacement::Cursor, "L");
        assert_eq!(e.range, at(0, 5));
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn cursor_placement_does_not_replace_selection() {
        let sel = Range::new(Position::new(0, 1), Position::new(0, 4));
        let e = be("hello", sel, LinkPlacement::Cursor, "L");
        assert_eq!(e.range, at(0, 1));
    }

    #[test]
    fn edit_own_line_mid_text() {
        let e = be("ab cd", at(0, 3), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn edit_own_line_on_empty_line() {
        let e = be("a\n\nb", at(1, 0), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn edit_own_line_end_of_text_only_prefix() {
        let e = be("ab", at(0, 2), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "\nL");
    }

    #[test]
    fn edit_replace_selection() {
        let sel = Range::new(Position::new(0, 1), Position::new(0, 4));
        let e = be("hello", sel, LinkPlacement::ReplaceSelection, "L");
        assert_eq!(e.range, sel);
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn edit_end_of_file() {
        let e = be("a\nb", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 1));
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn edit_end_of_file_with_trailing_newline() {
        let e = be("a\n", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 0));
        assert_eq!(e.new_text, "L\n");
    }

    #[test]
    fn end_of_file_counts_utf16() {
        let e = be("a\n😀", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 2));
    }

    #[test]
    fn utf16_positions() {
        // "a😀b": cursor after the emoji is UTF-16 column 3. Text follows, so a newline goes after the link.
        let e = be("a😀b", at(0, 3), LinkPlacement::OwnLine, "L");
        assert_eq!(e.range, at(0, 3));
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn crlf_does_not_count_as_text() {
        let e = be("a\r\n\r\nb", at(1, 0), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn html_percent_width() {
        assert_eq!(
            rl("x.png", "c", Some(DisplayWidth::Percent(50)), None),
            "<img src=\"x.png\" alt=\"c\" width=\"50%\">"
        );
    }

    #[test]
    fn html_align_attribute() {
        for (a, name) in [
            (Align::Left, "left"),
            (Align::Right, "right"),
            (Align::Top, "top"),
            (Align::Middle, "middle"),
            (Align::Bottom, "bottom"),
        ] {
            assert_eq!(
                rl("x.png", "c", None, Some(a)),
                format!("<img src=\"x.png\" alt=\"c\" align=\"{name}\">")
            );
        }
    }

    #[test]
    fn centered_is_wrapped_in_a_paragraph() {
        assert_eq!(
            rl("x.png", "c", None, Some(Align::Center)),
            "<p align=\"center\"><img src=\"x.png\" alt=\"c\"></p>"
        );
        assert_eq!(
            rl(
                "x.png",
                "c",
                Some(DisplayWidth::Percent(50)),
                Some(Align::Center)
            ),
            "<p align=\"center\"><img src=\"x.png\" alt=\"c\" width=\"50%\"></p>"
        );
    }

    #[test]
    fn width_and_align_together() {
        assert_eq!(
            rl("x.png", "c", Some(DisplayWidth::Px(300)), Some(Align::Left)),
            "<img src=\"x.png\" alt=\"c\" width=\"300\" align=\"left\">"
        );
    }

    #[test]
    fn side_padding_uses_inline_margins() {
        let s = |l, r| LinkStyle {
            pad_left: l,
            pad_right: r,
            ..Default::default()
        };
        assert_eq!(
            render_link("x.png", "c", &s(8, 0)),
            "<img src=\"x.png\" alt=\"c\" style=\"margin-left:8px\">"
        );
        assert_eq!(
            render_link("x.png", "c", &s(0, 6)),
            "<img src=\"x.png\" alt=\"c\" style=\"margin-right:6px\">"
        );
        assert_eq!(
            render_link("x.png", "c", &s(8, 6)),
            "<img src=\"x.png\" alt=\"c\" style=\"margin-left:8px;margin-right:6px\">"
        );
        assert_eq!(render_link("x.png", "c", &s(0, 0)), "![c](x.png)");
    }

    #[test]
    fn blank_line_above_when_pasting_right_under_text() {
        assert_eq!(bp("text\n", at(1, 0), LinkPlacement::Cursor, 1, 1), "\nL");
    }

    #[test]
    fn blank_lines_on_both_sides_between_paragraphs() {
        assert_eq!(
            bp("text\n\nmore", at(1, 0), LinkPlacement::Cursor, 1, 1),
            "\nL\n"
        );
    }

    #[test]
    fn existing_blank_lines_are_not_doubled() {
        assert_eq!(
            bp("text\n\n\nmore", at(2, 0), LinkPlacement::Cursor, 1, 1),
            "L\n"
        );
        assert_eq!(
            bp("text\n\n\n\nmore", at(2, 0), LinkPlacement::Cursor, 1, 1),
            "L"
        );
    }

    #[test]
    fn no_padding_against_nothing() {
        assert_eq!(bp("", at(0, 0), LinkPlacement::Cursor, 1, 1), "L");
        assert_eq!(bp("\n\ntext", at(0, 0), LinkPlacement::Cursor, 1, 1), "L");
        assert_eq!(
            bp("text\n", at(1, 0), LinkPlacement::Cursor, 3, 3),
            "\n\n\nL"
        );
    }

    #[test]
    fn inline_pastes_are_left_inline() {
        assert_eq!(bp("ab cd", at(0, 3), LinkPlacement::Cursor, 1, 1), "L");
    }

    #[test]
    fn own_line_adds_blank_lines_around_a_split_line() {
        assert_eq!(
            bp("ab cd", at(0, 3), LinkPlacement::OwnLine, 1, 1),
            "\n\nL\n\n"
        );
        assert_eq!(bp("ab cd", at(0, 3), LinkPlacement::OwnLine, 0, 0), "\nL\n");
    }

    #[test]
    fn end_of_file_padding() {
        let e = |doc: &str| bp(doc, at(0, 0), LinkPlacement::EndOfFile, 1, 1);
        assert_eq!(e("a"), "\n\nL\n");
        assert_eq!(e("a\n"), "\nL\n");
        assert_eq!(e("a\n\n"), "L\n");
        assert_eq!(e(""), "L\n");
    }

    #[test]
    fn replacing_a_whole_line_pads_but_a_partial_selection_stays_inline() {
        let whole = Range::new(Position::new(1, 0), Position::new(1, 4));
        assert_eq!(
            bp("x\nname\ny", whole, LinkPlacement::ReplaceSelection, 1, 1),
            "\nL\n"
        );
        let part = Range::new(Position::new(0, 4), Position::new(0, 8));
        assert_eq!(
            bp("see name now", part, LinkPlacement::ReplaceSelection, 1, 1),
            "L"
        );
    }

    #[test]
    fn crlf_documents_count_blank_lines_too() {
        assert_eq!(
            bp(
                "text\r\n\r\n\r\nmore",
                at(2, 0),
                LinkPlacement::Cursor,
                1,
                1
            ),
            "L\n"
        );
    }
}
