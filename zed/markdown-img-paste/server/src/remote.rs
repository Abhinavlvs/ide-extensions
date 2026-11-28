//! Remote images: find `http(s)` image references in a note and download them safely.

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use lsp_types::{Position, Range};

use crate::config::RemoteCfg;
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
        let Some(j) = line[from..].find("](") else {
            break;
        };
        let mut start = from + j + 2;
        start += line[start..].len() - line[start..].trim_start().len();
        let end = if line[start..].starts_with('<') {
            start += 1;
            line[start..].find('>').map(|k| start + k)
        } else {
            Some(
                line[start..]
                    .find(|c: char| c.is_whitespace() || c == ')')
                    .map_or(line.len(), |k| start + k),
            )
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

/// Byte spans of URLs in `<img ... src="url">` (not `data-src` or other attributes ending in `src`).
fn html_spans(line: &str) -> Vec<(usize, usize)> {
    let lower = line.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<img") {
        let tag = from + i;
        let tag_end = lower[tag..].find('>').map_or(line.len(), |k| tag + k);
        let mut at = tag;
        while let Some(k) = lower[at..tag_end].find("src=") {
            let attr = at + k;
            at = attr + 4;
            if !line[..attr]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
            {
                continue;
            }
            let q = attr + 4;
            if let Some(quote) = line[q..].chars().next().filter(|c| *c == '"' || *c == '\'') {
                let start = q + 1;
                if let Some(len) = line[start..].find(quote) {
                    if is_http(&line[start..start + len]) {
                        out.push((start, start + len));
                    }
                }
            }
            break;
        }
        from = tag + 4;
    }
    out
}

fn has_image_ext(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    last.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Bare `http(s)://...` URLs that end in an image extension, outside the given spans.
fn bare_spans(line: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find("http") {
        let start = from + i;
        from = start + 4;
        // A bare URL stands alone: preceded by whitespace or the start of the line, and not the
        // target of a `[label]: url` reference definition.
        let boundary = line[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
            && !line[..start].trim_end().ends_with("]:");
        if !boundary
            || !is_http(&line[start..])
            || taken.iter().any(|&(s, e)| start >= s && start < e)
        {
            continue;
        }
        let mut end = line[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
            .map_or(line.len(), |k| start + k);
        while end > start
            && matches!(
                line.as_bytes()[end - 1],
                b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b'\''
            )
        {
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
    let mut fence: Option<char> = None;
    for (ln, raw) in doc.split('\n').enumerate() {
        let line = raw.trim_end_matches('\r');
        let marker = line
            .trim_start()
            .chars()
            .next()
            .filter(|c| matches!(c, '`' | '~'));
        if let Some(m) = marker.filter(|m| line.trim_start().starts_with(&m.to_string().repeat(3)))
        {
            fence = match fence {
                None => Some(m),
                Some(open) if open == m => None,
                other => other,
            };
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let md = markdown_spans(line);
        let html = html_spans(line);
        let taken: Vec<(usize, usize)> = md.iter().chain(html.iter()).copied().collect();
        let bare = bare_spans(line, &taken);
        let mut spans: Vec<(usize, usize, RefKind)> = md
            .into_iter()
            .map(|(s, e)| (s, e, RefKind::Markdown))
            .collect();
        spans.extend(html.into_iter().map(|(s, e)| (s, e, RefKind::Html)));
        spans.extend(bare.into_iter().map(|(s, e)| (s, e, RefKind::Bare)));
        spans.sort_by_key(|s| s.0);
        let ln = ln as u32;
        let mut last_end = 0;
        for (s, e, kind) in spans {
            if s < last_end {
                continue; // overlapping edits are not allowed in one WorkspaceEdit
            }
            last_end = e;
            out.push(ImageRef {
                url: line[s..e].to_string(),
                range: Range::new(
                    Position::new(ln, utf16_len(&line[..s])),
                    Position::new(ln, utf16_len(&line[..e])),
                ),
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
                r.range.start.character <= range.start.character
                    && range.start.character <= r.range.end.character
            } else {
                range.start.character < r.range.end.character
                    && range.end.character > r.range.start.character
            }
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error("only http and https URLs can be downloaded")]
    NotHttp,
    #[error("the server answered HTTP {0}")]
    Status(u16),
    #[error("the image is larger than the {0} byte limit")]
    TooLarge(u64),
    #[error("{0}")]
    Network(String),
}

fn public_v4(v: Ipv4Addr) -> bool {
    let o = v.octets();
    let cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
    let benchmarking = o[0] == 198 && (o[1] & 0xfe) == 18;
    let ietf = o[0] == 192 && o[1] == 0 && o[2] == 0;
    !(v.is_loopback()
        || v.is_private()
        || v.is_link_local()
        || v.is_unspecified()
        || v.is_broadcast()
        || v.is_multicast()
        || o[0] == 0
        || cgnat
        || benchmarking
        || ietf)
}

/// False for loopback, private, link-local (cloud metadata), CGNAT, multicast and unspecified addresses.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => public_v4(v),
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return public_v4(m);
            }
            let s = v.segments();
            if s[0] == 0x64 && s[1] == 0xff9b {
                // NAT64 embeds an IPv4 address in the last 32 bits.
                return public_v4(Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    s[6] as u8,
                    (s[7] >> 8) as u8,
                    s[7] as u8,
                ));
            }
            !(v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Resolver that only returns public addresses. Because the connection uses its answer,
/// redirects and DNS rebinding cannot reach internal hosts.
struct PublicOnly {
    allow_private: bool,
}

impl ureq::Resolver for PublicOnly {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let all: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
        let ok: Vec<SocketAddr> = if self.allow_private {
            all
        } else {
            all.into_iter().filter(|a| is_public_ip(a.ip())).collect()
        };
        if ok.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "blocked: the host is a private, loopback or link-local address (see remote.allowPrivateHosts)",
            ));
        }
        Ok(ok)
    }
}

/// Download `url` with the limits in `cfg`. Returns the raw body; the caller checks it is an image.
pub fn fetch(url: &str, cfg: &RemoteCfg) -> Result<Vec<u8>, RemoteError> {
    if !is_http(url) {
        return Err(RemoteError::NotHttp);
    }
    let agent = ureq::AgentBuilder::new()
        .resolver(PublicOnly {
            allow_private: cfg.allow_private,
        })
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .redirects(5)
        .user_agent("markdown-img-paste")
        .build();
    let resp = match agent.get(url).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(RemoteError::Status(code)),
        Err(e) => return Err(RemoteError::Network(e.to_string())),
    };
    if resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > cfg.max_bytes)
    {
        return Err(RemoteError::TooLarge(cfg.max_bytes));
    }
    let mut body = Vec::new();
    resp.into_reader()
        .take(cfg.max_bytes + 1)
        .read_to_end(&mut body)
        .map_err(|e| RemoteError::Network(e.to_string()))?;
    if body.len() as u64 > cfg.max_bytes {
        return Err(RemoteError::TooLarge(cfg.max_bytes));
    }
    Ok(body)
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
        assert_eq!(
            urls("![a](https://a.test/p.png \"A title\")"),
            vec!["https://a.test/p.png"]
        );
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
        assert_eq!(
            urls("![](https://images.test/photo?id=3)"),
            vec!["https://images.test/photo?id=3"]
        );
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
        assert_eq!(
            urls("see https://a.test/p.webp?x=1 and https://a.test/page"),
            vec!["https://a.test/p.webp?x=1"]
        );
        assert_eq!(
            find_image_refs("https://a.test/p.png.")[0].url,
            "https://a.test/p.png"
        );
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
        assert_eq!(
            ref_at(doc, sel(0, 0, 10)).map(|r| r.url),
            Some("https://a.test/p.png".into())
        );
        assert!(ref_at(doc, cur(0, 28)).is_none());
    }

    #[test]
    fn linked_thumbnail_only_reports_the_inner_image() {
        assert_eq!(
            urls("[![thumb](https://a.test/t.png)](https://a.test/full.png)"),
            vec!["https://a.test/t.png"]
        );
    }

    #[test]
    fn plain_links_to_images_are_not_refs() {
        assert!(urls("[full size](https://a.test/big.png)").is_empty());
        assert!(urls("<a href=\"https://a.test/x.png\">x</a>").is_empty());
        assert!(urls("<https://a.test/x.png>").is_empty());
    }

    #[test]
    fn reference_definitions_are_not_refs() {
        assert!(urls("[logo]: https://a.test/logo.png").is_empty());
        assert!(urls("  [Logo 2]:   https://a.test/logo.png \"t\"").is_empty());
    }

    #[test]
    fn data_src_is_not_src() {
        assert!(urls("<img data-src=\"https://a.test/x.png\" src=\"local.png\">").is_empty());
        assert_eq!(
            urls("<img src=\"https://a.test/x.png\" data-src=\"https://a.test/y.png\">"),
            vec!["https://a.test/x.png"]
        );
    }

    #[test]
    fn code_fences_are_skipped() {
        let doc = "```\n![](https://a.test/in.png)\n```\n![](https://a.test/out.png)\n~~~md\n![](https://a.test/in2.png)\n~~~";
        assert_eq!(urls(doc), vec!["https://a.test/out.png"]);
    }

    #[test]
    fn refs_never_overlap() {
        for doc in [
            "![x](https://a.test/<imgsrc=\"https://b.test/x.png\">)",
            "<img src=\"https://a.test/<img src='https://b.test/x.png'>\">",
            "![](https://a.test/x.png) https://a.test/x.png ![](https://a.test/y.png)",
        ] {
            let mut refs = find_image_refs(doc);
            refs.sort_by_key(|r| (r.range.start.line, r.range.start.character));
            for w in refs.windows(2) {
                assert!(w[0].range.end <= w[1].range.start, "{doc}: {:?}", refs);
            }
        }
    }
}

#[cfg(test)]
mod fetch_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{IpAddr, TcpListener};
    use std::time::Duration;

    fn cfg() -> RemoteCfg {
        RemoteCfg {
            max_bytes: 1000,
            timeout_secs: 5,
            allow_private: true,
        }
    }

    /// Serves one connection with `response`, optionally sleeping before answering.
    fn serve_once(response: Vec<u8>, delay: Duration) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                let mut buf = [0u8; 2048];
                let _ = c.read(&mut buf);
                std::thread::sleep(delay);
                let _ = c.write_all(&response);
            }
        });
        format!("http://127.0.0.1:{port}/img.png")
    }

    fn ok(body: &[u8]) -> Vec<u8> {
        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn fetch_returns_body() {
        let url = serve_once(ok(b"hello"), Duration::ZERO);
        assert_eq!(fetch(&url, &cfg()).unwrap(), b"hello");
    }

    #[test]
    fn loopback_is_blocked_by_default() {
        let url = serve_once(ok(b"hello"), Duration::ZERO);
        let e = fetch(
            &url,
            &RemoteCfg {
                allow_private: false,
                ..cfg()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("private"), "{e}");
    }

    #[test]
    fn too_big_is_rejected() {
        let url = serve_once(ok(&[7u8; 50]), Duration::ZERO);
        let e = fetch(
            &url,
            &RemoteCfg {
                max_bytes: 10,
                ..cfg()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("larger"), "{e}");
    }

    #[test]
    fn too_big_without_content_length_is_rejected() {
        let mut r = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        r.extend_from_slice(&[7u8; 50]);
        let url = serve_once(r, Duration::ZERO);
        let e = fetch(
            &url,
            &RemoteCfg {
                max_bytes: 10,
                ..cfg()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("larger"), "{e}");
    }

    #[test]
    fn http_error_status_is_reported() {
        let url = serve_once(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            Duration::ZERO,
        );
        let e = fetch(&url, &cfg()).unwrap_err();
        assert!(e.to_string().contains("404"), "{e}");
    }

    #[test]
    fn slow_server_times_out() {
        let url = serve_once(ok(b"late"), Duration::from_secs(4));
        let started = std::time::Instant::now();
        let e = fetch(
            &url,
            &RemoteCfg {
                timeout_secs: 1,
                ..cfg()
            },
        );
        assert!(e.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn only_http_and_https() {
        for u in [
            "file:///etc/passwd",
            "ftp://a.test/x.png",
            "data:image/png;base64,AA",
            "javascript:1",
        ] {
            let e = fetch(u, &cfg()).unwrap_err();
            assert!(e.to_string().contains("http"), "{u}: {e}");
        }
    }

    #[test]
    fn public_ip_table() {
        let public = [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "100.63.255.255",
            "2606:4700:4700::1111",
        ];
        let private = [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ];
        for ip in public {
            assert!(
                is_public_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be public"
            );
        }
        for ip in private {
            assert!(
                !is_public_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be blocked"
            );
        }
    }
}
