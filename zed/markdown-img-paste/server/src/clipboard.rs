//! Clipboard input (pixels or copied files) and image paths found in the document.

use std::path::{Path, PathBuf};

use lsp_types::{Position, Range};
use percent_encoding::percent_decode_str;

use crate::insert::{line_at, split_utf16, utf16_len};
use crate::process::RawImage;

const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "bmp", "webp"];

pub enum ClipboardContent {
    Pixels(RawImage),
    Files(Vec<PathBuf>),
    /// Copied text made only of `http(s)` URLs, one per line.
    Urls(Vec<String>),
}

#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    #[error("no image on the clipboard")]
    NoImage,
    #[error("clipboard error: {0}")]
    Other(String),
}

/// Copied files take priority over pixels.
#[cfg(not(feature = "test-clipboard"))]
pub fn read() -> Result<ClipboardContent, ClipboardError> {
    let other = |e: arboard::Error| ClipboardError::Other(e.to_string());
    let mut cb = arboard::Clipboard::new().map_err(other)?;
    if let Ok(files) = cb.get().file_list() {
        if !files.is_empty() {
            return Ok(ClipboardContent::Files(files));
        }
    }
    match cb.get_image() {
        Ok(img) => Ok(ClipboardContent::Pixels(RawImage {
            width: img.width as u32,
            height: img.height as u32,
            rgba: img.bytes.into_owned(),
        })),
        Err(arboard::Error::ContentNotAvailable) => cb
            .get_text()
            .ok()
            .and_then(|t| urls_from_text(&t))
            .map(ClipboardContent::Urls)
            .ok_or(ClipboardError::NoImage),
        Err(e) => Err(other(e)),
    }
}

/// Test double: `MIP_TEST_FILES` (':' separated paths) or `MIP_TEST_IMAGE` (one image file).
#[cfg(feature = "test-clipboard")]
pub fn read() -> Result<ClipboardContent, ClipboardError> {
    if let Ok(list) = std::env::var("MIP_TEST_FILES") {
        return Ok(ClipboardContent::Files(
            list.split(':').map(PathBuf::from).collect(),
        ));
    }
    if let Ok(t) = std::env::var("MIP_TEST_TEXT") {
        return urls_from_text(&t)
            .map(ClipboardContent::Urls)
            .ok_or(ClipboardError::NoImage);
    }
    match std::env::var("MIP_TEST_IMAGE") {
        Ok(p) => crate::process::load(Path::new(&p))
            .map(ClipboardContent::Pixels)
            .map_err(|e| ClipboardError::Other(e.to_string())),
        Err(_) => Err(ClipboardError::NoImage),
    }
}

/// `Some` when every non-empty line is a single `http(s)` URL.
pub fn urls_from_text(text: &str) -> Option<Vec<String>> {
    let urls: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let ok = !urls.is_empty()
        && urls.iter().all(|u| {
            (u.starts_with("http://") || u.starts_with("https://"))
                && !u.contains(char::is_whitespace)
        });
    ok.then_some(urls)
}

/// The image file named by the selection, or by the path under the cursor.
/// Relative paths resolve against `base` (the note's folder).
#[cfg(test)]
pub fn path_at(doc: &str, range: Range, base: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    path_at_with_home(doc, range, base, home.as_deref())
}

#[cfg(test)]
pub(crate) fn path_at_with_home(
    doc: &str,
    range: Range,
    base: &Path,
    home: Option<&Path>,
) -> Option<PathBuf> {
    path_range_at_with_home(doc, range, base, home).map(|(p, _)| p)
}

/// Like `path_at`, also returning the range of the text that named the path
/// (the selection, the quoted string including its quotes, or the token).
pub fn path_range_at(doc: &str, range: Range, base: &Path) -> Option<(PathBuf, Range)> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    path_range_at_with_home(doc, range, base, home.as_deref())
}

fn path_range_at_with_home(
    doc: &str,
    range: Range,
    base: &Path,
    home: Option<&Path>,
) -> Option<(PathBuf, Range)> {
    let line_no = range.start.line;
    let line = line_at(doc, line_no);
    let span = |s: usize, e: usize| {
        Range::new(
            Position::new(line_no, utf16_len(&line[..s])),
            Position::new(line_no, utf16_len(&line[..e])),
        )
    };
    let candidates: Vec<(String, Range)> = if range.start != range.end {
        if range.start.line != range.end.line {
            return None;
        }
        let (_, rest) = split_utf16(line, range.start.character);
        let (mid, _) = split_utf16(
            rest,
            range.end.character.saturating_sub(range.start.character),
        );
        vec![(mid.to_string(), range)]
    } else {
        let idx = split_utf16(line, range.start.character).0.len();
        let mut c = Vec::new();
        c.extend(quoted_at(line, idx).map(|(t, s, e)| (t, span(s, e))));
        c.extend(token_at(line, idx).map(|(t, s, e)| (t, span(s, e))));
        c
    };
    candidates
        .into_iter()
        .find_map(|(text, r)| resolve_candidate(&text, base, home).map(|p| (p, r)))
}

fn quoted_at(line: &str, idx: usize) -> Option<(String, usize, usize)> {
    let quotes: Vec<(usize, char)> = line
        .char_indices()
        .filter(|(_, c)| *c == '"' || *c == '\'')
        .collect();
    let mut i = 0;
    while i < quotes.len() {
        let (open, q) = quotes[i];
        if let Some(j) = (i + 1..quotes.len()).find(|&j| quotes[j].1 == q) {
            let close = quotes[j].0;
            if open < idx && idx <= close {
                return Some((line[open + 1..close].to_string(), open, close + 1));
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    None
}

fn token_at(line: &str, idx: usize) -> Option<(String, usize, usize)> {
    let mut start: Option<usize> = None;
    let mut prev_backslash = false;
    let mut tokens: Vec<(usize, usize)> = Vec::new();
    for (i, ch) in line.char_indices() {
        let is_break = ch.is_whitespace() && !prev_backslash;
        match (is_break, start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                tokens.push((s, i));
                start = None;
            }
            _ => {}
        }
        prev_backslash = ch == '\\';
    }
    if let Some(s) = start {
        tokens.push((s, line.len()));
    }
    tokens
        .into_iter()
        .find(|&(s, e)| s <= idx && idx <= e)
        .map(|(s, e)| (line[s..e].to_string(), s, e))
}

fn resolve_candidate(raw: &str, base: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let mut s = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'))
        .to_string();
    if let Some(rest) = s.strip_prefix("file://") {
        s = percent_decode_str(rest).decode_utf8().ok()?.into_owned();
    }
    s = s.replace("\\ ", " ");
    let path = if let Some(rest) = s.strip_prefix("~/") {
        home?.join(rest)
    } else {
        let p = PathBuf::from(&s);
        if p.is_absolute() { p } else { base.join(p) }
    };
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    (IMAGE_EXTS.contains(&ext.as_str()) && path.is_file()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};
    use std::path::Path;

    fn cur(l: u32, c: u32) -> Range {
        Range::new(Position::new(l, c), Position::new(l, c))
    }

    fn sel(l: u32, a: u32, b: u32) -> Range {
        Range::new(Position::new(l, a), Position::new(l, b))
    }

    fn touch(dir: &Path, name: &str) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
        p
    }

    #[test]
    fn selection_absolute_path() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "a.png");
        let doc = format!("see {} now", img.display());
        let start = 4u32;
        let end = start + img.display().to_string().chars().count() as u32;
        assert_eq!(path_at(&doc, sel(0, start, end), d.path()), Some(img));
    }

    #[test]
    fn cursor_inside_token() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "pic.jpg");
        let doc = format!("x {} y", img.display());
        assert_eq!(path_at(&doc, cur(0, 8), d.path()), Some(img));
    }

    #[test]
    fn quoted_path_with_spaces() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "my pics/a b.png");
        let doc = format!("open \"{}\" ok", img.display());
        assert_eq!(path_at(&doc, cur(0, 10), d.path()), Some(img));
    }

    #[test]
    fn file_url_with_escapes() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "a b.png");
        let doc = format!("file://{}", img.display().to_string().replace(' ', "%20"));
        assert_eq!(path_at(&doc, cur(0, 12), d.path()), Some(img));
    }

    #[test]
    fn backslash_escaped_spaces() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "a b.png");
        let doc = img.display().to_string().replace(' ', "\\ ");
        assert_eq!(path_at(&doc, cur(0, 3), d.path()), Some(img));
    }

    #[test]
    fn home_expansion() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "h.png");
        assert_eq!(
            path_at_with_home("~/h.png", cur(0, 2), Path::new("/nowhere"), Some(d.path())),
            Some(img)
        );
    }

    #[test]
    fn relative_to_base() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "assets/r.png");
        assert_eq!(path_at("assets/r.png", cur(0, 1), d.path()), Some(img));
    }

    #[test]
    fn non_image_is_none() {
        let d = tempfile::tempdir().unwrap();
        let f = touch(d.path(), "a.txt");
        assert_eq!(path_at(&f.display().to_string(), cur(0, 3), d.path()), None);
    }

    #[test]
    fn missing_file_is_none() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(path_at("nope.png", cur(0, 2), d.path()), None);
    }

    #[test]
    fn utf16_column_after_emoji() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "e.png");
        let doc = format!("😀 {}", img.display());
        assert_eq!(path_at(&doc, cur(0, 5), d.path()), Some(img));
    }

    #[test]
    fn multiline_selection_is_none() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "a.png");
        let r = Range::new(Position::new(0, 0), Position::new(1, 1));
        assert_eq!(path_at("a.png\nb", r, d.path()), None);
    }

    #[test]
    fn range_covers_quotes() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "q q.png");
        let quoted = format!("\"{}\"", img.display());
        let doc = format!("open {quoted} ok");
        let (p, r) = path_range_at(&doc, cur(0, 8), d.path()).unwrap();
        assert_eq!(p, img);
        assert_eq!(r, sel(0, 5, 5 + quoted.chars().count() as u32));
    }

    #[test]
    fn range_covers_token() {
        let d = tempfile::tempdir().unwrap();
        let img = touch(d.path(), "t.png");
        let text = img.display().to_string();
        let doc = format!("😀 {text} z");
        let (_, r) = path_range_at(&doc, cur(0, 6), d.path()).unwrap();
        assert_eq!(r, sel(0, 3, 3 + text.chars().count() as u32));
    }

    #[test]
    fn range_of_selection_is_the_selection() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "s.png");
        let (_, r) = path_range_at("s.png", sel(0, 0, 5), d.path()).unwrap();
        assert_eq!(r, sel(0, 0, 5));
    }

    #[test]
    fn urls_from_text_accepts_only_http_lines() {
        assert_eq!(
            urls_from_text("https://a.test/x.png\n  http://b.test/y \n"),
            Some(vec![
                "https://a.test/x.png".into(),
                "http://b.test/y".into()
            ])
        );
        assert_eq!(urls_from_text("https://a.test/x.png and more"), None);
        assert_eq!(urls_from_text("see https://a.test/x.png"), None);
        assert_eq!(urls_from_text("ftp://a.test/x.png"), None);
        assert_eq!(urls_from_text("  \n"), None);
    }
}
