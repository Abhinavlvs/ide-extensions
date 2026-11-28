#![cfg(feature = "test-clipboard")]
//! Drives the real server binary over stdio with a fake clipboard (MIP_TEST_IMAGE / MIP_TEST_FILES).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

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
    fn start(env: &[(&str, &str)], options: Value, text: &str) -> Session {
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
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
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

    fn titles(&mut self, range: Value) -> Vec<String> {
        let uri = self.uri.clone();
        let r = self.request(
            "textDocument/codeAction",
            json!({
            "textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
        );
        r.as_array()
            .unwrap()
            .iter()
            .map(|a| a["title"].as_str().unwrap().to_string())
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
    let files = s.files_in("assets");
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].starts_with("img-") && files[0].ends_with(".png"));
    assert_eq!(text, format!("![](assets/{})", files[0]));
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
    assert!(s.files_in("assets").is_empty());
}

#[test]
fn creates_missing_dir() {
    let (_g, img) = fake_image();
    let mut s = Session::start(&[("MIP_TEST_IMAGE", &img)], json!({"saveTo": "a/b/c"}), "");
    s.paste(rng(0, 0, 0));
    assert_eq!(s.files_in("a/b/c").len(), 1);
    assert!(s.edit().0.starts_with("![](a/b/c/img-"));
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
    assert_eq!(s.files_in("assets").len(), 1);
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
    let mut files = s.files_in("assets");
    files.sort();
    assert_eq!(files, vec!["f-1.png", "f-2.png"]);
    assert_eq!(s.edit().0, "![](assets/f-1.png)\n![](assets/f-2.png)");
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
    assert!(s.files_in("assets").is_empty());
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
    assert_eq!(text, "![](assets/imp.png)");
    assert_eq!(range, sel);
    assert_eq!(s.files_in("assets"), vec!["imp.png"]);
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
        let mut files = s.files_in("assets");
        files.sort();
        assert_eq!(files, vec!["same-1.png", "same.png"], "{policy}");
        assert_eq!(
            s.edit().0,
            "![](assets/same.png)\n![](assets/same-1.png)",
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
    assert_eq!(s.files_in("assets").len(), 1);
    assert!(!s.dir.path().join("escaped.png").exists());
}
