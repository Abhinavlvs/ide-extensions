#![cfg(feature = "test-clipboard")]
//! Drives the real server binary over stdio with a fake clipboard (MIP_TEST_IMAGE / MIP_TEST_FILES).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

struct Session {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next_id: i64,
    notes: Vec<Value>,
    edits: Vec<Value>,
    dir: tempfile::TempDir,
    uri: String,
}

fn png(path: &Path) {
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(path)
        .unwrap();
}

fn rng(l: u32, a: u32, b: u32) -> Value {
    json!({"start": {"line": l, "character": a}, "end": {"line": l, "character": b}})
}

impl Session {
    /// Starts with centering switched off (`align: null`), so tests that check names, paths and
    /// placement can compare plain Markdown. Use `start_raw` for the real defaults.
    fn start(env: &[(&str, &str)], options: Value, text: &str) -> Session {
        let mut opts = if options.is_null() {
            json!({})
        } else {
            options
        };
        if opts.get("align").is_none() {
            opts["align"] = Value::Null;
        }
        Self::with_uri(env, opts, None, text)
    }

    fn start_raw(env: &[(&str, &str)], options: Value, text: &str) -> Session {
        Self::with_uri(env, options, None, text)
    }

    fn with_uri(env: &[(&str, &str)], options: Value, uri: Option<&str>, text: &str) -> Session {
        let dir = tempfile::tempdir().unwrap();
        let uri = uri
            .map(String::from)
            .unwrap_or_else(|| format!("file://{}/note.md", dir.path().display()));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_markdown-img-paste-server"));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Session {
            child,
            stdin,
            out,
            next_id: 1,
            notes: vec![],
            edits: vec![],
            dir,
            uri,
        };
        let folder = format!("file://{}", s.dir.path().display());
        s.send(
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "processId": null, "capabilities": {},
            "workspaceFolders": [{"uri": folder, "name": "w"}],
            "initializationOptions": options }}),
        );
        loop {
            let m = s.recv();
            if m.get("id") == Some(&json!(0)) && m.get("method").is_none() {
                break;
            }
            s.notes.push(m);
        }
        s.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
        let uri = s.uri.clone();
        s.send(
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{
            "uri": uri, "languageId": "markdown", "version": 1, "text": text }}}),
        );
        s
    }

    fn send(&mut self, v: Value) {
        let body = v.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut len = 0usize;
        loop {
            let mut l = String::new();
            let n = self.out.read_line(&mut l).unwrap();
            assert!(n > 0, "server closed the connection");
            let l = l.trim();
            if l.is_empty() {
                break;
            }
            if let Some(v) = l.strip_prefix("Content-Length:") {
                len = v.trim().parse().unwrap();
            }
        }
        let mut buf = vec![0u8; len];
        self.out.read_exact(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.request_then(method, params, vec![])
    }

    /// Sends the request, then the extra messages straight away, then waits for the response.
    fn request_then(&mut self, method: &str, params: Value, then: Vec<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        for m in then {
            self.send(m);
        }
        loop {
            let m = self.recv();
            if m.get("method").is_some() {
                if m.get("id").is_some() {
                    if m["method"] == "workspace/applyEdit" {
                        self.edits.push(m["params"].clone());
                    }
                    self.send(json!({"jsonrpc":"2.0","id":m["id"],"result":{"applied":true}}));
                } else {
                    self.notes.push(m);
                }
                continue;
            }
            if m["id"] == json!(id) {
                return m["result"].clone();
            }
        }
    }

    fn exec(&mut self, command: &str, range: Value) {
        let uri = self.uri.clone();
        self.request(
            "workspace/executeCommand",
            json!({"command": command, "arguments": [uri, range]}),
        );
    }

    fn paste(&mut self, range: Value) {
        self.exec("markdown-img-paste.paste", range);
    }

    fn actions(&mut self, range: Value) -> Vec<Value> {
        let uri = self.uri.clone();
        let r = self.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
        );
        r.as_array().unwrap().clone()
    }

    fn titles(&mut self, range: Value) -> Vec<String> {
        self.actions(range)
            .iter()
            .map(|a| a["title"].as_str().unwrap().to_string())
            .collect()
    }

    /// Runs the action with this title the way the editor would: with the command and arguments it was offered.
    fn run_action(&mut self, title: &str, range: Value) {
        let acts = self.actions(range);
        let a = acts
            .iter()
            .find(|a| a["title"] == title)
            .unwrap_or_else(|| {
                panic!(
                    "no action {title:?} in {:?}",
                    acts.iter().map(|a| a["title"].clone()).collect::<Vec<_>>()
                )
            });
        let (cmd, args) = (
            a["command"]["command"].clone(),
            a["command"]["arguments"].clone(),
        );
        self.request(
            "workspace/executeCommand",
            json!({"command": cmd, "arguments": args}),
        );
    }

    /// Lines the server sent with window/logMessage (what Zed's language server log shows).
    fn logs(&self) -> Vec<String> {
        self.notes
            .iter()
            .filter(|n| n["method"] == "window/logMessage")
            .map(|n| n["params"]["message"].as_str().unwrap().to_string())
            .collect()
    }

    fn messages(&self) -> Vec<String> {
        self.notes
            .iter()
            .filter(|n| n["method"] == "window/showMessage")
            .map(|n| n["params"]["message"].as_str().unwrap().to_string())
            .collect()
    }

    /// (newText, range) of the single edit sent through workspace/applyEdit.
    fn edit(&self) -> (String, Value) {
        assert_eq!(
            self.edits.len(),
            1,
            "expected exactly one applyEdit, notes: {:?}",
            self.messages()
        );
        let e = &self.edits[0]["edit"]["changes"][&self.uri][0];
        (
            e["newText"].as_str().unwrap().to_string(),
            e["range"].clone(),
        )
    }

    fn files_in(&self, sub: &str) -> Vec<String> {
        match std::fs::read_dir(self.dir.path().join(sub)) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => vec![],
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn fake_image() -> (tempfile::TempDir, String) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("clip.png");
    png(&p);
    let s = p.display().to_string();
    (d, s)
}

#[test]
fn offers_code_action() {
    let mut s = Session::start(&[], Value::Null, "hello");
    let t = s.titles(rng(0, 0, 0));
    assert!(
        t.contains(&"Paste image from clipboard".to_string()),
        "{t:?}"
    );
}

#[test]
fn paste_writes_file_and_edits() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "hello");
    s.paste(rng(0, 5, 5));
    let (text, range) = s.edit();
    let files = s.files_in("md-assets/note");
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].starts_with("img-") && files[0].ends_with(".png"));
    assert_eq!(text, format!("\n\n![image](md-assets/note/{})", files[0]));
    assert_eq!(range, rng(0, 5, 5));
}

#[test]
fn no_image_shows_message() {
    let mut s = Session::start(&[], Value::Null, "hello");
    s.paste(rng(0, 0, 0));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("no image")),
        "{:?}",
        s.messages()
    );
}

#[test]
fn unsaved_buffer_message() {
    let (_g, img) = fake_image();
    let mut s = Session::with_uri(
        &[("MIP_TEST_IMAGE", &img)],
        Value::Null,
        Some("untitled:Untitled-1"),
        "x",
    );
    s.paste(rng(0, 0, 0));
    assert!(s.edits.is_empty());
    assert!(
        s.messages()
            .iter()
            .any(|m| m.to_lowercase().contains("save")),
        "{:?}",
        s.messages()
    );
    assert!(s.files_in("md-assets/note").is_empty());
}

#[test]
fn creates_missing_dir() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"saveTo": "a/b/c"}), "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.files_in("a/b/c").len(), 1);
    assert!(s.edit().0.starts_with("![image](a/b/c/img-"));
}

#[cfg(unix)]
#[test]
fn unwritable_dir_message() {
    use std::os::unix::fs::PermissionsExt;
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"saveTo": "ro/sub"}), "");
    let ro = s.dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    s.paste(rng(0, 0, 0));
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(s.edits.is_empty());
    assert!(!s.messages().is_empty());
}

#[test]
fn bad_config_message_then_defaults() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"scale": 5}), "");
    s.paste(rng(0, 0, 0));
    assert!(
        s.messages().iter().any(|m| m.contains("scale")),
        "{:?}",
        s.messages()
    );
    assert_eq!(s.files_in("md-assets/note").len(), 1);
}

#[test]
fn settings_are_applied() {
    let (_g, img) = fake_image();
    let opts = json!({"name": "shot-{n}", "format": "jpeg", "saveTo": "same", "altText": "{note}"});
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], opts, "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![note](shot-1.jpg)");
    assert!(s.dir.path().join("shot-1.jpg").is_file());
}

#[test]
fn paste_copied_files() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a.png"), d.path().join("b.png"));
    png(&a);
    png(&b);
    let list = format!("{}:{}", a.display(), b.display());
    let mut s = Session::start(&[("MIP_TEST_FILES", &list)], json!({"name": "f-{n}"}), "");
    s.paste(rng(0, 0, 0));
    let mut files = s.files_in("md-assets/note");
    files.sort();
    assert_eq!(files, vec!["f-1.png", "f-2.png"]);
    assert_eq!(
        s.edit().0,
        "![image](md-assets/note/f-1.png)\n![image](md-assets/note/f-2.png)"
    );
}

#[test]
fn unsupported_file_message() {
    let d = tempfile::tempdir().unwrap();
    let pdf = d.path().join("x.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let list = pdf.display().to_string();
    let mut s = Session::start(&[("MIP_TEST_FILES", &list)], Value::Null, "");
    s.paste(rng(0, 0, 0));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("pdf")),
        "{:?}",
        s.messages()
    );
    assert!(s.files_in("md-assets/note").is_empty());
}

fn doc_with_path(path: &str) -> (String, usize) {
    (format!("see {path} ok"), path.chars().count())
}

#[test]
fn import_path_replaces_selection() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("pic.png");
    png(&p);
    let path = p.display().to_string();
    let (doc, len) = doc_with_path(&path);
    let mut s = Session::start(&[], json!({"name": "imp"}), &doc);
    let sel = rng(0, 4, 4 + len as u32);
    assert!(
        s.titles(sel.clone())
            .contains(&"Import image from path".to_string())
    );
    s.exec("markdown-img-paste.importPath", sel.clone());
    let (text, range) = s.edit();
    assert_eq!(text, "![image](md-assets/note/imp.png)");
    assert_eq!(range, sel);
    assert_eq!(s.files_in("md-assets/note"), vec!["imp.png"]);
    assert!(p.is_file(), "source must be kept");
}

#[test]
fn import_path_cursor_uses_token_range() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("pic.png");
    png(&p);
    let path = p.display().to_string();
    let (doc, len) = doc_with_path(&path);
    let mut s = Session::start(&[], json!({"name": "imp"}), &doc);
    s.exec("markdown-img-paste.importPath", rng(0, 8, 8));
    assert_eq!(s.edit().1, rng(0, 4, 4 + len as u32));
}

#[test]
fn import_path_not_offered_for_text() {
    let mut s = Session::start(&[], Value::Null, "plain text");
    let t = s.titles(rng(0, 2, 2));
    assert!(!t.contains(&"Import image from path".to_string()), "{t:?}");
}

#[test]
fn same_name_siblings_in_one_paste_are_all_kept() {
    for policy in ["overwrite", "skip"] {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.png"), d.path().join("b.png"));
        png(&a);
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255]))
            .save(&b)
            .unwrap();
        let list = format!("{}:{}", a.display(), b.display());
        let mut s = Session::start(
            &[("MIP_TEST_FILES", &list)],
            json!({"name": "same", "onCollision": policy}),
            "",
        );
        s.paste(rng(0, 0, 0));
        let mut files = s.files_in("md-assets/note");
        files.sort();
        assert_eq!(files, vec!["same-1.png", "same.png"], "{policy}");
        assert_eq!(
            s.edit().0,
            "![image](md-assets/note/same.png)\n![image](md-assets/note/same-1.png)",
            "{policy}"
        );
    }
}

#[test]
fn name_template_cannot_write_outside_save_folder() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        json!({"name": "../escaped", "slugify": false}),
        "",
    );
    s.paste(rng(0, 0, 0));
    assert_eq!(s.files_in("md-assets/note").len(), 1);
    assert!(!s.dir.path().join("escaped.png").exists());
}

/// Tiny HTTP server: routes are (path, status, body). Returns the base URL and the list of requested paths.
fn http_server(routes: Vec<(&'static str, u16, Vec<u8>)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let hits = Arc::new(Mutex::new(Vec::new()));
    let h = hits.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut buf = [0u8; 4096];
            let n = c.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            h.lock().unwrap().push(path.clone());
            let (status, body) = routes
                .iter()
                .find(|r| r.0 == path)
                .map(|r| (r.1, r.2.clone()))
                .unwrap_or((404, vec![]));
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = c.write_all(head.as_bytes());
            let _ = c.write_all(&body);
        }
    });
    (base, hits)
}

fn png_bytes(rgb: [u8; 3]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 8, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn remote_opts(extra: Value) -> Value {
    let mut o = json!({"name": "dl", "remote": {"allowPrivateHosts": true}});
    for (k, v) in extra.as_object().unwrap() {
        o[k] = v.clone();
    }
    o
}

impl Session {
    fn all_edits(&self) -> Vec<Value> {
        self.edits
            .iter()
            .flat_map(|e| {
                e["edit"]["changes"][&self.uri]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect()
    }
}

#[test]
fn download_url_replaces_only_the_markdown_url() {
    let (base, _) = http_server(vec![("/a.png", 200, png_bytes([1, 2, 3]))]);
    let doc = format!("![alt]({base}/a.png \"title\")");
    let start = "![alt](".len() as u32;
    let end = start + format!("{base}/a.png").len() as u32;
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    assert!(
        s.titles(rng(0, start + 2, start + 2))
            .contains(&"Download image from URL".to_string())
    );
    s.exec(
        "markdown-img-paste.downloadUrl",
        rng(0, start + 2, start + 2),
    );
    let (text, range) = s.edit();
    assert_eq!(text, "md-assets/note/dl.png");
    assert_eq!(range, rng(0, start, end));
    assert_eq!(s.files_in("md-assets/note"), vec!["dl.png"]);
}

#[test]
fn download_bare_url_becomes_a_full_link() {
    let (base, _) = http_server(vec![("/a.png", 200, png_bytes([1, 2, 3]))]);
    let doc = format!("see {base}/a.png ok");
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    s.exec("markdown-img-paste.downloadUrl", rng(0, 8, 8));
    assert_eq!(s.edit().0, "![image](md-assets/note/dl.png)");
}

#[test]
fn localize_all_fetches_each_url_once_and_reports_failures() {
    let (base, hits) = http_server(vec![
        ("/a.png", 200, png_bytes([1, 0, 0])),
        ("/b.png", 200, png_bytes([0, 1, 0])),
    ]);
    let doc = format!(
        "![]({base}/a.png)\n![x]({base}/a.png)\n<img src=\"{base}/b.png\" width=\"5\">\n![]({base}/missing.png)\n"
    );
    let mut s = Session::start(&[], remote_opts(json!({"name": "r-{n}"})), &doc);
    s.exec("markdown-img-paste.localizeAll", rng(0, 0, 0));
    let edits = s.all_edits();
    assert_eq!(edits.len(), 3, "{edits:?}");
    let mut files = s.files_in("md-assets/note");
    files.sort();
    assert_eq!(files, vec!["r-1.png", "r-2.png"]);
    let a_hits = hits
        .lock()
        .unwrap()
        .iter()
        .filter(|p| *p == "/a.png")
        .count();
    assert_eq!(a_hits, 1, "same URL must be fetched once");
    assert!(
        s.messages().iter().any(|m| m.contains("missing.png")),
        "{:?}",
        s.messages()
    );
    assert!(
        edits
            .iter()
            .all(|e| e["newText"] == "md-assets/note/r-1.png"
                || e["newText"] == "md-assets/note/r-2.png")
    );
}

#[test]
fn localize_all_with_nothing_to_do_says_so() {
    let mut s = Session::start(&[], remote_opts(json!({})), "plain text\n![](local.png)");
    s.exec("markdown-img-paste.localizeAll", rng(0, 0, 0));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("no remote images")),
        "{:?}",
        s.messages()
    );
}

#[test]
fn paste_copied_url_downloads_it() {
    let (base, _) = http_server(vec![("/a.png", 200, png_bytes([9, 9, 9]))]);
    let url = format!("{base}/a.png");
    let mut s = Session::start(&[("MIP_TEST_TEXT", &url)], remote_opts(json!({})), "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/dl.png)");
    assert_eq!(s.files_in("md-assets/note"), vec!["dl.png"]);
}

#[test]
fn copied_text_that_is_not_a_url_is_no_image() {
    let mut s = Session::start(
        &[("MIP_TEST_TEXT", "just some words")],
        remote_opts(json!({})),
        "",
    );
    s.paste(rng(0, 0, 0));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("no image")),
        "{:?}",
        s.messages()
    );
}

#[test]
fn url_that_is_not_an_image_is_rejected() {
    let (base, _) = http_server(vec![("/page.png", 200, b"<html>hi</html>".to_vec())]);
    let doc = format!("{base}/page.png");
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    s.exec("markdown-img-paste.downloadUrl", rng(0, 3, 3));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("not an image")),
        "{:?}",
        s.messages()
    );
    assert!(s.files_in("md-assets/note").is_empty());
}

#[test]
fn loopback_is_blocked_unless_allowed() {
    let (base, hits) = http_server(vec![("/a.png", 200, png_bytes([1, 2, 3]))]);
    let doc = format!("{base}/a.png");
    let mut s = Session::start(&[], json!({"name": "dl"}), &doc);
    s.exec("markdown-img-paste.downloadUrl", rng(0, 3, 3));
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("private")),
        "{:?}",
        s.messages()
    );
    assert!(
        hits.lock().unwrap().is_empty(),
        "the server must never be contacted"
    );
}

#[test]
fn download_not_offered_without_a_url() {
    let mut s = Session::start(&[], remote_opts(json!({})), "plain ![](local.png)");
    let t = s.titles(rng(0, 3, 3));
    assert!(!t.contains(&"Download image from URL".to_string()), "{t:?}");
    assert!(
        !t.contains(&"Localize all remote images".to_string()),
        "{t:?}"
    );
}

#[test]
fn default_names_are_sequential() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    for n in 1..=3 {
        s.edits.clear();
        s.paste(rng(0, 0, 0));
        assert_eq!(
            s.edit().0,
            format!("![image](md-assets/note/img-{n:04}.png)")
        );
    }
    let mut files = s.files_in("md-assets/note");
    files.sort();
    assert_eq!(files, vec!["img-0001.png", "img-0002.png", "img-0003.png"]);
}

#[test]
fn sequence_continues_after_existing_files_of_any_type() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    std::fs::create_dir_all(s.dir.path().join("md-assets/note")).unwrap();
    std::fs::write(s.dir.path().join("md-assets/note/img-0022.jpg"), b"x").unwrap();
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0023.png)");
}

#[test]
fn copied_files_get_consecutive_numbers_in_order() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a.png"), d.path().join("b.png"));
    png(&a);
    png(&b);
    let list = format!("{}:{}", a.display(), b.display());
    let mut s = Session::start(&[("MIP_TEST_FILES", &list)], Value::Null, "");
    s.paste(rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "![image](md-assets/note/img-0001.png)\n![image](md-assets/note/img-0002.png)"
    );
}

fn delayed_png_server(delay: std::time::Duration) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf);
            std::thread::sleep(delay);
            let body = png_bytes([1, 2, 3]);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = c.write_all(head.as_bytes());
            let _ = c.write_all(&body);
        }
    });
    base
}

#[test]
fn edit_is_dropped_when_the_note_changed_during_a_download() {
    let base = delayed_png_server(std::time::Duration::from_millis(600));
    let doc = format!("{base}/a.png");
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    let uri = s.uri.clone();
    let edit_during_download = json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{
        "textDocument": {"uri": uri, "version": 2},
        "contentChanges": [{"text": format!("typed {doc}")}]}});
    s.request_then(
        "workspace/executeCommand",
        json!({"command": "markdown-img-paste.downloadUrl", "arguments": [uri, rng(0, 3, 3)]}),
        vec![edit_during_download],
    );
    assert!(s.edits.is_empty(), "stale edit must not be sent");
    assert!(
        s.messages().iter().any(|m| m.contains("changed")),
        "{:?}",
        s.messages()
    );
}

#[test]
fn edit_is_sent_when_the_note_did_not_change() {
    let base = delayed_png_server(std::time::Duration::from_millis(100));
    let doc = format!("{base}/a.png");
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    s.exec("markdown-img-paste.downloadUrl", rng(0, 3, 3));
    assert_eq!(s.edits.len(), 1);
}

#[test]
fn localize_all_leaves_links_and_code_alone() {
    let (base, _) = http_server(vec![
        ("/t.png", 200, png_bytes([1, 0, 0])),
        ("/full.png", 200, png_bytes([2, 0, 0])),
        ("/logo.png", 200, png_bytes([3, 0, 0])),
        ("/code.png", 200, png_bytes([4, 0, 0])),
    ]);
    let doc = format!(
        "[![t]({base}/t.png)]({base}/full.png)\n[logo]: {base}/logo.png\n```\n![]({base}/code.png)\n```\n"
    );
    let mut s = Session::start(&[], remote_opts(json!({})), &doc);
    s.exec("markdown-img-paste.localizeAll", rng(0, 0, 0));
    let edits = s.all_edits();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert_eq!(edits[0]["newText"], "md-assets/note/dl.png");
}

#[test]
fn preset_actions_are_offered() {
    let mut s = Session::start(&[], Value::Null, "");
    let t = s.titles(rng(0, 0, 0));
    for want in [
        "Paste image: 25% width",
        "Paste image: 50% width",
        "Paste image: centered",
        "Paste image: float left",
        "Paste image: float right",
    ] {
        assert!(t.contains(&want.to_string()), "{t:?}");
    }
}

#[test]
fn centered_preset_wraps_the_image() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.run_action("Paste image: centered", rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "<p align=\"center\"><img src=\"md-assets/note/img-0001.png\" alt=\"image\"></p>"
    );
}

#[test]
fn float_left_preset_sets_width_and_align() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.run_action("Paste image: float left", rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "<img src=\"md-assets/note/img-0001.png\" alt=\"image\" width=\"50%\" align=\"left\">"
    );
}

#[test]
fn user_presets_can_resize_the_file_and_style_the_link() {
    let (_g, img) = fake_image();
    let opts = json!({"builtinPresets": false, "presets": [{"title": "Tiny", "maxWidth": 4, "displayWidth": "10%", "name": "tiny"}]});
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], opts, "");
    let t = s.titles(rng(0, 0, 0));
    assert!(
        t.contains(&"Paste image: Tiny".to_string())
            && !t.contains(&"Paste image: centered".to_string()),
        "{t:?}"
    );
    s.run_action("Paste image: Tiny", rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "<img src=\"md-assets/note/tiny.png\" alt=\"image\" width=\"10%\">"
    );
    let saved = image::open(s.dir.path().join("md-assets/note/tiny.png")).unwrap();
    assert_eq!(saved.width(), 4);
}

#[test]
fn preset_index_out_of_range_is_reported() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    let uri = s.uri.clone();
    s.request(
        "workspace/executeCommand",
        json!({"command": "markdown-img-paste.pastePreset", "arguments": [uri, rng(0, 0, 0), 99]}),
    );
    assert!(s.edits.is_empty());
    assert!(
        s.messages().iter().any(|m| m.contains("preset")),
        "{:?}",
        s.messages()
    );
}

#[test]
fn named_from_selection_names_and_replaces_the_selection() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "Feed Publishing");
    let sel = rng(0, 0, 15);
    assert!(
        s.titles(sel.clone())
            .contains(&"Paste image named from selection".to_string())
    );
    assert!(
        !s.titles(rng(0, 3, 3))
            .contains(&"Paste image named from selection".to_string())
    );
    s.run_action("Paste image named from selection", sel.clone());
    let (text, range) = s.edit();
    assert_eq!(
        text,
        "![Feed Publishing](md-assets/note/feed-publishing.png)"
    );
    assert_eq!(range, sel);
    assert_eq!(s.files_in("md-assets/note"), vec!["feed-publishing.png"]);
}

#[test]
fn naming_twice_with_the_same_text_never_overwrites() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "Feed");
    for _ in 0..2 {
        s.edits.clear();
        s.run_action("Paste image named from selection", rng(0, 0, 4));
    }
    let mut files = s.files_in("md-assets/note");
    files.sort();
    assert_eq!(files, vec!["feed-1.png", "feed.png"]);
}

#[test]
fn named_template_setting_is_used() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        json!({"namedTemplate": "{text}-{seq}"}),
        "Feed",
    );
    s.run_action("Paste image named from selection", rng(0, 0, 4));
    assert_eq!(s.files_in("md-assets/note"), vec!["feed-0001.png"]);
}

#[test]
fn named_from_heading_uses_the_heading_above() {
    let (_g, img) = fake_image();
    let doc = "# Intro\ntext\n## Feed Publishing\nbody\n";
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, doc);
    assert!(
        s.titles(rng(3, 0, 0))
            .contains(&"Paste image named from heading".to_string())
    );
    s.run_action("Paste image named from heading", rng(3, 0, 0));
    let (text, range) = s.edit();
    assert_eq!(
        text,
        "\n![Feed Publishing](md-assets/note/feed-publishing.png)\n\n"
    );
    assert_eq!(range, rng(3, 0, 0));
}

#[test]
fn heading_action_not_offered_without_a_heading() {
    let mut s = Session::start(&[], Value::Null, "just text");
    assert!(
        !s.titles(rng(0, 2, 2))
            .contains(&"Paste image named from heading".to_string())
    );
}

#[test]
fn naming_commands_without_text_explain_what_to_do() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "plain");
    s.exec("markdown-img-paste.pasteNamed", rng(0, 1, 1));
    s.exec("markdown-img-paste.pasteHeading", rng(0, 1, 1));
    assert!(s.edits.is_empty());
    let m = s.messages();
    assert!(
        m.iter().any(|m| m.to_lowercase().contains("select")),
        "{m:?}"
    );
    assert!(
        m.iter().any(|m| m.to_lowercase().contains("heading")),
        "{m:?}"
    );
}

#[test]
fn default_padding_keeps_the_image_off_the_line_above() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        Value::Null,
        "chronological order.\n",
    );
    s.paste(rng(1, 0, 0));
    assert_eq!(s.edit().0, "\n![image](md-assets/note/img-0001.png)");
}

#[test]
fn padding_can_be_turned_off_or_widened() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"padding": 0}), "text\n");
    s.paste(rng(1, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0001.png)");
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        json!({"padding": {"top": 2, "bottom": 2}}),
        "text\n\nmore",
    );
    s.paste(rng(1, 0, 0));
    assert_eq!(s.edit().0, "\n\n![image](md-assets/note/img-0001.png)\n\n");
}

#[test]
fn side_padding_writes_html_margins() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        json!({"padding": {"left": 8, "right": 8}}),
        "",
    );
    s.paste(rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "<img src=\"md-assets/note/img-0001.png\" alt=\"image\" style=\"margin-left:8px;margin-right:8px\">"
    );
}

#[test]
fn default_puts_the_image_on_its_own_line_after_text() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        Value::Null,
        "chronological order.",
    );
    s.paste(rng(0, 20, 20));
    assert_eq!(s.edit().0, "\n\n![image](md-assets/note/img-0001.png)");
}

#[test]
fn default_splits_a_sentence_and_pads_both_sides() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "see here now");
    s.paste(rng(0, 8, 8));
    assert_eq!(s.edit().0, "\n\n![image](md-assets/note/img-0001.png)\n\n");
}

#[test]
fn cursor_placement_still_available_for_inline_images() {
    let (_g, img) = fake_image();
    let mut s = Session::start(
        &[("MIP_TEST_IMAGE", &img)],
        json!({"linkPlacement": "cursor"}),
        "see here now",
    );
    s.paste(rng(0, 4, 4));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0001.png)");
}

#[test]
fn alt_text_defaults_to_image_and_can_be_emptied() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0001.png)");
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"altText": ""}), "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![](md-assets/note/img-0001.png)");
}

#[test]
fn startup_and_settings_are_logged() {
    let mut s = Session::start(&[], json!({"format": "webp"}), "x");
    s.titles(rng(0, 0, 0));
    let logs = s.logs();
    assert!(
        logs.iter()
            .any(|l| l.contains("started") && l.contains("webp")),
        "{logs:?}"
    );
}

#[test]
fn code_action_requests_are_logged_with_position() {
    let mut s = Session::start(&[], Value::Null, "a\nb");
    s.titles(rng(1, 0, 0));
    let logs = s.logs();
    assert!(
        logs.iter()
            .any(|l| l.contains("codeAction") && l.contains("1:0") && l.contains("offered")),
        "{logs:?}"
    );
}

#[test]
fn command_runs_are_logged_with_the_outcome() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.paste(rng(0, 0, 0));
    let logs = s.logs();
    assert!(
        logs.iter()
            .any(|l| l.contains("markdown-img-paste.paste") && l.contains("1 edit")),
        "{logs:?}"
    );
}

#[test]
fn failures_are_logged_too() {
    let mut s = Session::start(&[], Value::Null, "");
    s.paste(rng(0, 0, 0));
    let logs = s.logs();
    assert!(
        logs.iter()
            .any(|l| l.contains("failed") && l.contains("no image")),
        "{logs:?}"
    );
}

#[test]
fn bad_settings_are_logged() {
    let mut s = Session::start(&[], json!({"scale": 5}), "");
    s.titles(rng(0, 0, 0));
    assert!(
        s.logs().iter().any(|l| l.contains("scale")),
        "{:?}",
        s.logs()
    );
}

#[test]
fn default_is_a_centered_image() {
    let (_g, img) = fake_image();
    let mut s = Session::start_raw(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.paste(rng(0, 0, 0));
    assert_eq!(
        s.edit().0,
        "<p align=\"center\"><img src=\"md-assets/note/img-0001.png\" alt=\"image\"></p>"
    );
}

#[test]
fn align_null_gives_plain_markdown() {
    let (_g, img) = fake_image();
    let mut s = Session::start_raw(&[("MIP_TEST_IMAGE", &img)], json!({"align": null}), "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0001.png)");
}

#[test]
fn plain_markdown_preset_gives_a_previewable_image() {
    let (_g, img) = fake_image();
    let mut s = Session::start_raw(&[("MIP_TEST_IMAGE", &img)], Value::Null, "");
    s.run_action("Paste image: plain Markdown", rng(0, 0, 0));
    assert_eq!(s.edit().0, "![image](md-assets/note/img-0001.png)");
}
