//! Remote images: find `http(s)` image references in a note and download them safely.

use lsp_types::{Position, Range};

use crate::insert::utf16_len;

const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "bmp", "webp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Markdown,
    Html,
    Bare,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub url: String,
    /// The URL text only (not the surrounding `![](...)` or `<img ...>`).
    pub range: Range,
    pub kind: RefKind,
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Byte spans of URLs in `![alt](url "title")` references.
fn markdown_spans(line: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find("![") {
        let open = from + i;
        from = open + 2;
        let Some(j) = line[from..].find("](") else { break };
        let mut start = from + j + 2;
        start += line[start..].len() - line[start..].trim_start().len();
        let end = if line[start..].starts_with('<') {
            start += 1;
            line[start..].find('>').map(|k| start + k)
        } else {
            Some(line[start..].find(|c: char| c.is_whitespace() || c == ')').map_or(line.len(), |k| start + k))
        };
        if let Some(end) = end {
            if end > start && is_http(&line[start..end]) {
                out.push((start, end));
            }
            from = from.max(end);
        }
    }
    out
}

/// Byte spans of URLs in `<img ... src="url">`.
fn html_spans(line: &str) -> Vec<(usize, usize)> {
    let lower = line.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<img") {
        let tag = from + i;
        let tag_end = lower[tag..].find('>').map_or(line.len(), |k| tag + k);
        if let Some(k) = lower[tag..tag_end].find("src=") {
            let q = tag + k + 4;
            if let Some(quote) = line[q..].chars().next().filter(|c| *c == '"' || *c == '\'') {
                let start = q + 1;
                if let Some(len) = line[start..].find(quote) {
                    if is_http(&line[start..start + len]) {
                        out.push((start, start + len));
                    }
                }
            }
        }
        from = tag + 4;
    }
    out
}

fn has_image_ext(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    last.rsplit_once('.').is_some_and(|(_, ext)| IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Bare `http(s)://...` URLs that end in an image extension, outside the given spans.
fn bare_spans(line: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find("http") {
        let start = from + i;
        from = start + 4;
        let boundary = line[..start].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        if !boundary || !is_http(&line[start..]) || taken.iter().any(|&(s, e)| start >= s && start < e) {
            continue;
        }
        let mut end = line[start..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>')).map_or(line.len(), |k| start + k);
        while end > start && matches!(line.as_bytes()[end - 1], b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b'\'') {
            end -= 1;
        }
        if has_image_ext(&line[start..end]) {
            out.push((start, end));
        }
        from = end.max(from);
    }
    out
}

pub fn find_image_refs(doc: &str) -> Vec<ImageRef> {
    let mut out = Vec::new();
    for (ln, raw) in doc.split('\n').enumerate() {
        let line = raw.trim_end_matches('\r');
        let md = markdown_spans(line);
        let html = html_spans(line);
        let taken: Vec<(usize, usize)> = md.iter().chain(html.iter()).copied().collect();
        let bare = bare_spans(line, &taken);
        let mut spans: Vec<(usize, usize, RefKind)> = md.into_iter().map(|(s, e)| (s, e, RefKind::Markdown)).collect();
        spans.extend(html.into_iter().map(|(s, e)| (s, e, RefKind::Html)));
        spans.extend(bare.into_iter().map(|(s, e)| (s, e, RefKind::Bare)));
        spans.sort_by_key(|s| s.0);
        let ln = ln as u32;
        for (s, e, kind) in spans {
            out.push(ImageRef {
                url: line[s..e].to_string(),
                range: Range::new(Position::new(ln, utf16_len(&line[..s])), Position::new(ln, utf16_len(&line[..e]))),
                kind,
            });
        }
    }
    out
}

/// The reference whose URL contains the cursor or overlaps the selection.
pub fn ref_at(doc: &str, range: Range) -> Option<ImageRef> {
    if range.start.line != range.end.line {
        return None;
    }
    find_image_refs(doc).into_iter().find(|r| {
        r.range.start.line == range.start.line
            && if range.start == range.end {
                r.range.start.character <= range.start.character && range.start.character <= r.range.end.character
            } else {
                range.start.character < r.range.end.character && range.end.character > r.range.start.character
            }
    })
}

#[cfg(test)]
mod ref_tests {
    use super::*;
    use lsp_types::{Position, Range};

    fn cur(l: u32, c: u32) -> Range {
        Range::new(Position::new(l, c), Position::new(l, c))
    }

    fn sel(l: u32, a: u32, b: u32) -> Range {
        Range::new(Position::new(l, a), Position::new(l, b))
    }

    fn urls(doc: &str) -> Vec<String> {
        find_image_refs(doc).into_iter().map(|r| r.url).collect()
    }

    #[test]
    fn markdown_ref_range_is_the_url() {
        let doc = "x ![alt](https://a.test/p.png) y";
        let r = &find_image_refs(doc)[0];
        assert_eq!(r.url, "https://a.test/p.png");
        assert_eq!(r.kind, RefKind::Markdown);
        assert_eq!(r.range, sel(0, 9, 29));
    }

    #[test]
    fn markdown_title_is_excluded() {
        assert_eq!(urls("![a](https://a.test/p.png \"A title\")"), vec!["https://a.test/p.png"]);
    }

    #[test]
    fn markdown_angle_brackets() {
        let doc = "![a](<https://a.test/my pic.png>)";
        let r = &find_image_refs(doc)[0];
        assert_eq!(r.url, "https://a.test/my pic.png");
        assert_eq!(r.range, sel(0, 6, 31));
    }

    #[test]
    fn extensionless_markdown_url_is_found() {
        assert_eq!(urls("![](https://images.test/photo?id=3)"), vec!["https://images.test/photo?id=3"]);
    }

    #[test]
    fn html_img_src() {
        let doc = "<img width=\"10\" src=\"https://a.test/p.jpg\" alt=\"x\">";
        let r = &find_image_refs(doc)[0];
        assert_eq!(r.url, "https://a.test/p.jpg");
        assert_eq!(r.kind, RefKind::Html);
        assert_eq!(r.range, sel(0, 21, 41));
    }

    #[test]
    fn bare_url_needs_image_extension() {
        assert_eq!(urls("see https://a.test/p.webp?x=1 and https://a.test/page"), vec!["https://a.test/p.webp?x=1"]);
        assert_eq!(find_image_refs("https://a.test/p.png.")[0].url, "https://a.test/p.png");
    }

    #[test]
    fn markdown_url_is_not_also_reported_as_bare() {
        assert_eq!(urls("![](https://a.test/p.png)").len(), 1);
    }

    #[test]
    fn non_http_is_ignored() {
        assert!(urls("![](assets/p.png) ![](ftp://a.test/p.png) ![](file:///p.png) ![](data:image/png;base64,AAAA)").is_empty());
    }

    #[test]
    fn multiple_lines_and_utf16() {
        let doc = "a\n😀 ![](https://a.test/1.png)\n![](https://a.test/2.png)";
        let r = find_image_refs(doc);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].range, sel(1, 7, 27));
        assert_eq!(r[1].range.start.line, 2);
    }

    #[test]
    fn ref_at_cursor_and_selection() {
        let doc = "![](https://a.test/p.png) tail";
        assert_eq!(ref_at(doc, cur(0, 10)).unwrap().url, "https://a.test/p.png");
        assert_eq!(ref_at(doc, sel(0, 0, 10)).map(|r| r.url), Some("https://a.test/p.png".into()));
        assert!(ref_at(doc, cur(0, 28)).is_none());
    }
}
