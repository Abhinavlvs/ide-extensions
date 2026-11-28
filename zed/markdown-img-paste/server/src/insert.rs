//! Where images are saved, how they are linked, and the text edit that inserts the link.

use std::path::{Component, Path, PathBuf};

use lsp_types::{Position, Range, TextEdit};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::config::{Align, DisplayWidth, LinkPath, LinkPlacement};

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

/// A Markdown image, or an HTML `<img>` when a display width or alignment is set.
/// `center` wraps the image in `<p align="center">`; the other alignments use the `align` attribute.
pub fn render_link(
    target: &str,
    alt: &str,
    width: Option<DisplayWidth>,
    align: Option<Align>,
) -> String {
    if width.is_none() && align.is_none() {
        return format!("![{}]({target})", alt.replace(']', "\\]"));
    }
    let mut img = format!(
        "<img src=\"{target}\" alt=\"{}\"",
        alt.replace('"', "&quot;")
    );
    match width {
        Some(DisplayWidth::Px(w)) => img.push_str(&format!(" width=\"{w}\"")),
        Some(DisplayWidth::Percent(p)) => img.push_str(&format!(" width=\"{p}%\"")),
        None => {}
    }
    match align {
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

pub fn build_edit(doc: &str, range: Range, placement: LinkPlacement, link: &str) -> TextEdit {
    let start = range.start;
    match placement {
        LinkPlacement::Cursor => TextEdit::new(Range::new(start, start), link.to_string()),
        LinkPlacement::ReplaceSelection => TextEdit::new(range, link.to_string()),
        LinkPlacement::OwnLine => {
            let (before, after) = split_utf16(line_at(doc, start.line), start.character);
            let pre = if before.trim().is_empty() { "" } else { "\n" };
            let post = if after.trim().is_empty() { "" } else { "\n" };
            TextEdit::new(Range::new(start, start), format!("{pre}{link}{post}"))
        }
        LinkPlacement::EndOfFile => {
            let last_idx = doc.split('\n').count() as u32 - 1;
            let last = doc.rsplit('\n').next().unwrap_or("");
            let pos = Position::new(last_idx, utf16_len(last));
            let text = if doc.is_empty() || doc.ends_with('\n') {
                format!("{link}\n")
            } else {
                format!("\n{link}\n")
            };
            TextEdit::new(Range::new(pos, pos), text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Align, DisplayWidth, LinkPath, LinkPlacement};
    use lsp_types::{Position, Range};
    use std::path::Path;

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
        assert_eq!(render_link("a/x.png", "cat", None, None), "![cat](a/x.png)");
    }

    #[test]
    fn html_when_display_width() {
        assert_eq!(
            render_link("x.png", "cat", Some(DisplayWidth::Px(400)), None),
            "<img src=\"x.png\" alt=\"cat\" width=\"400\">"
        );
    }

    #[test]
    fn alt_is_escaped() {
        assert_eq!(render_link("x.png", "a]b", None, None), "![a\\]b](x.png)");
        assert!(
            render_link("x.png", "a\"b", Some(DisplayWidth::Px(10)), None)
                .contains("alt=\"a&quot;b\"")
        );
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
        let e = build_edit("hello", at(0, 5), LinkPlacement::Cursor, "L");
        assert_eq!(e.range, at(0, 5));
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn cursor_placement_does_not_replace_selection() {
        let sel = Range::new(Position::new(0, 1), Position::new(0, 4));
        let e = build_edit("hello", sel, LinkPlacement::Cursor, "L");
        assert_eq!(e.range, at(0, 1));
    }

    #[test]
    fn edit_own_line_mid_text() {
        let e = build_edit("ab cd", at(0, 3), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn edit_own_line_on_empty_line() {
        let e = build_edit("a\n\nb", at(1, 0), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn edit_own_line_end_of_text_only_prefix() {
        let e = build_edit("ab", at(0, 2), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "\nL");
    }

    #[test]
    fn edit_replace_selection() {
        let sel = Range::new(Position::new(0, 1), Position::new(0, 4));
        let e = build_edit("hello", sel, LinkPlacement::ReplaceSelection, "L");
        assert_eq!(e.range, sel);
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn edit_end_of_file() {
        let e = build_edit("a\nb", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 1));
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn edit_end_of_file_with_trailing_newline() {
        let e = build_edit("a\n", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 0));
        assert_eq!(e.new_text, "L\n");
    }

    #[test]
    fn end_of_file_counts_utf16() {
        let e = build_edit("a\n😀", at(0, 0), LinkPlacement::EndOfFile, "L");
        assert_eq!(e.range, at(1, 2));
    }

    #[test]
    fn utf16_positions() {
        // "a😀b": cursor after the emoji is UTF-16 column 3. Text follows, so a newline goes after the link.
        let e = build_edit("a😀b", at(0, 3), LinkPlacement::OwnLine, "L");
        assert_eq!(e.range, at(0, 3));
        assert_eq!(e.new_text, "\nL\n");
    }

    #[test]
    fn crlf_does_not_count_as_text() {
        let e = build_edit("a\r\n\r\nb", at(1, 0), LinkPlacement::OwnLine, "L");
        assert_eq!(e.new_text, "L");
    }

    #[test]
    fn html_percent_width() {
        assert_eq!(
            render_link("x.png", "c", Some(DisplayWidth::Percent(50)), None),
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
                render_link("x.png", "c", None, Some(a)),
                format!("<img src=\"x.png\" alt=\"c\" align=\"{name}\">")
            );
        }
    }

    #[test]
    fn centered_is_wrapped_in_a_paragraph() {
        assert_eq!(
            render_link("x.png", "c", None, Some(Align::Center)),
            "<p align=\"center\"><img src=\"x.png\" alt=\"c\"></p>"
        );
        assert_eq!(
            render_link(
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
            render_link("x.png", "c", Some(DisplayWidth::Px(300)), Some(Align::Left)),
            "<img src=\"x.png\" alt=\"c\" width=\"300\" align=\"left\">"
        );
    }
}
