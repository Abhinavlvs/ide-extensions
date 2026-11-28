//! LSP plumbing: capabilities, document tracking, code actions and command execution.

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    ApplyWorkspaceEditParams, CodeAction, CodeActionOrCommand, CodeActionParams,
    CodeActionProviderCapability, Command, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, ExecuteCommandOptions, ExecuteCommandParams, LogMessageParams,
    MessageType, Range, ServerCapabilities, ShowMessageParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, Uri, WorkspaceEdit,
};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use crate::clipboard;
use crate::config::{Config, LinkPlacement};
use crate::named;
use crate::paste::{self, Job, Source};
use crate::remote;

const PASTE: &str = "markdown-img-paste.paste";
const IMPORT: &str = "markdown-img-paste.importPath";
const DOWNLOAD: &str = "markdown-img-paste.downloadUrl";
const LOCALIZE: &str = "markdown-img-paste.localizeAll";
const PRESET: &str = "markdown-img-paste.pastePreset";
const NAMED: &str = "markdown-img-paste.pasteNamed";
const HEADING: &str = "markdown-img-paste.pasteHeading";

struct State {
    cfg: Config,
    roots: Vec<PathBuf>,
    docs: HashMap<String, String>,
    /// Last version the editor sent for each open document.
    versions: HashMap<String, i32>,
    /// Messages read while an action was running; handled by the main loop afterwards.
    backlog: VecDeque<Message>,
    next_id: i32,
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    Some(PathBuf::from(
        percent_decode_str(rest).decode_utf8().ok()?.into_owned(),
    ))
}

fn capabilities() -> Value {
    serde_json::to_value(ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        execute_command_provider: Some(ExecuteCommandOptions {
            commands: vec![
                PASTE.into(),
                IMPORT.into(),
                DOWNLOAD.into(),
                LOCALIZE.into(),
                PRESET.into(),
                NAMED.into(),
                HEADING.into(),
            ],
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap_or(Value::Null)
}

pub fn serve(conn: &Connection) -> Result<(), Box<dyn Error + Sync + Send>> {
    let (id, params) = conn.initialize_start()?;
    let options = params
        .get("initializationOptions")
        .cloned()
        .unwrap_or(Value::Null);
    let mut roots: Vec<PathBuf> = params["workspaceFolders"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| f["uri"].as_str().and_then(uri_to_path))
                .collect()
        })
        .unwrap_or_default();
    if roots.is_empty() {
        roots.extend(params["rootUri"].as_str().and_then(uri_to_path));
    }
    let (cfg, config_error) = match Config::from_value(&options) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e.to_string())),
    };
    conn.initialize_finish(
        id,
        json!({"capabilities": capabilities(), "serverInfo": {"name": "markdown-img-paste"}}),
    )?;
    log(
        conn,
        format!(
            "started; folders: {roots:?}; format {}, placement {:?}, presets {}",
            format!("{:?}", cfg.format).to_lowercase(),
            cfg.link_placement,
            cfg.presets.len()
        ),
    );
    if let Some(e) = &config_error {
        log(conn, format!("settings error: {e}; using defaults"));
    }
    if let Some(e) = config_error {
        show(
            conn,
            format!("markdown-img-paste: {e}. Using default settings."),
        );
    }

    let mut st = State {
        cfg,
        roots,
        docs: HashMap::new(),
        versions: HashMap::new(),
        backlog: VecDeque::new(),
        next_id: 1,
    };
    loop {
        let msg = match st.backlog.pop_front() {
            Some(m) => m,
            None => match conn.receiver.recv() {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        match msg {
            Message::Request(req) => {
                if conn.handle_shutdown(&req)? {
                    return Ok(());
                }
                on_request(conn, &mut st, req);
            }
            Message::Notification(n) => on_notification(&mut st, n),
            Message::Response(r) => {
                let applied = r
                    .response_result
                    .as_ref()
                    .map(|v| v["applied"] != json!(false))
                    .unwrap_or(false);
                if !applied {
                    show(
                        conn,
                        "markdown-img-paste: the editor did not apply the change".into(),
                    );
                }
            }
        }
    }
    Ok(())
}

/// Written to the editor's language server log (window/logMessage).
fn log(conn: &Connection, message: String) {
    let params = LogMessageParams {
        typ: MessageType::LOG,
        message: format!("markdown-img-paste: {message}"),
    };
    let _ = conn.sender.send(Message::Notification(Notification::new(
        "window/logMessage".into(),
        params,
    )));
}

fn show(conn: &Connection, message: String) {
    show_as(conn, MessageType::ERROR, message);
}

fn show_as(conn: &Connection, typ: MessageType, message: String) {
    let params = ShowMessageParams { typ, message };
    let _ = conn.sender.send(Message::Notification(Notification::new(
        "window/showMessage".into(),
        params,
    )));
}

fn on_notification(st: &mut State, n: Notification) {
    match n.method.as_str() {
        "textDocument/didOpen" => {
            if let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(n.params) {
                let uri = p.text_document.uri.as_str().to_string();
                st.versions.insert(uri.clone(), p.text_document.version);
                st.docs.insert(uri, p.text_document.text);
            }
        }
        "textDocument/didChange" => {
            if let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(n.params) {
                if let Some(c) = p.content_changes.into_iter().next_back() {
                    let uri = p.text_document.uri.as_str().to_string();
                    st.versions.insert(uri.clone(), p.text_document.version);
                    st.docs.insert(uri, c.text);
                }
            }
        }
        "textDocument/didClose" => {
            if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(n.params) {
                st.docs.remove(p.text_document.uri.as_str());
                st.versions.remove(p.text_document.uri.as_str());
            }
        }
        _ => {}
    }
}

fn on_request(conn: &Connection, st: &mut State, req: Request) {
    let Request { id, method, params } = req;
    let result: Result<Value, String> = match method.as_str() {
        "textDocument/codeAction" => {
            let at = code_action_position(&params);
            let r = code_actions(st, params);
            if let Ok(v) = &r {
                let n = v.as_array().map_or(0, |a| a.len());
                log(conn, format!("codeAction at {at}: offered {n} actions"));
            }
            r
        }
        "workspace/executeCommand" => {
            execute(conn, st, params);
            Ok(Value::Null)
        }
        other => {
            let resp = Response::new_err(
                id,
                ErrorCode::MethodNotFound as i32,
                format!("unhandled method {other}"),
            );
            let _ = conn.sender.send(Message::Response(resp));
            return;
        }
    };
    let resp = match result {
        Ok(v) => Response::new_ok(id, v),
        Err(e) => Response::new_err(id, ErrorCode::InvalidParams as i32, e),
    };
    let _ = conn.sender.send(Message::Response(resp));
}

fn code_action_position(params: &Value) -> String {
    let uri = params["textDocument"]["uri"].as_str().unwrap_or("?");
    let file = uri.rsplit('/').next().unwrap_or(uri);
    let (l, c) = (
        params["range"]["start"]["line"].as_u64().unwrap_or(0),
        params["range"]["start"]["character"].as_u64().unwrap_or(0),
    );
    format!("{file} {l}:{c}")
}

fn action(title: &str, command: &str, uri: &str, range: Range) -> CodeActionOrCommand {
    action_with(title, command, uri, range, vec![])
}

fn action_with(
    title: &str,
    command: &str,
    uri: &str,
    range: Range,
    extra: Vec<Value>,
) -> CodeActionOrCommand {
    let mut arguments = vec![json!(uri), json!(range)];
    arguments.extend(extra);
    CodeActionOrCommand::CodeAction(CodeAction {
        title: title.into(),
        command: Some(Command {
            title: title.into(),
            command: command.into(),
            arguments: Some(arguments),
        }),
        ..Default::default()
    })
}

fn code_actions(st: &State, params: Value) -> Result<Value, String> {
    let p: CodeActionParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
    let uri = p.text_document.uri.as_str();
    let mut out = vec![action("Paste image from clipboard", PASTE, uri, p.range)];
    for (i, preset) in st.cfg.presets.iter().enumerate() {
        let title = format!("Paste image: {}", preset.title);
        out.push(action_with(&title, PRESET, uri, p.range, vec![json!(i)]));
    }
    if let Some(doc) = st.docs.get(uri) {
        if named::selected_text(doc, p.range).is_some() {
            out.push(action(
                "Paste image named from selection",
                NAMED,
                uri,
                p.range,
            ));
        }
        if named::heading_above(doc, p.range.start.line).is_some() {
            out.push(action(
                "Paste image named from heading",
                HEADING,
                uri,
                p.range,
            ));
        }
    }
    if let (Some(note), Some(doc)) = (uri_to_path(uri), st.docs.get(uri)) {
        let base = note.parent().unwrap_or_else(|| Path::new("."));
        if clipboard::path_range_at(doc, p.range, base).is_some() {
            out.push(action("Import image from path", IMPORT, uri, p.range));
        }
    }
    if let Some(doc) = st.docs.get(uri) {
        if remote::ref_at(doc, p.range).is_some() {
            out.push(action("Download image from URL", DOWNLOAD, uri, p.range));
        }
        if !remote::find_image_refs(doc).is_empty() {
            out.push(action("Localize all remote images", LOCALIZE, uri, p.range));
        }
    }
    serde_json::to_value(out).map_err(|e| e.to_string())
}

/// Read what the editor sent while an action was running. Notifications (edits) are applied
/// now; everything else waits in the backlog for the main loop.
fn absorb_pending(conn: &Connection, st: &mut State) {
    for m in conn.receiver.try_iter() {
        match m {
            Message::Notification(n) => on_notification(st, n),
            other => st.backlog.push_back(other),
        }
    }
}

fn execute(conn: &Connection, st: &mut State, params: Value) {
    let command = params["command"].as_str().unwrap_or("?").to_string();
    let started_version = serde_json::from_value::<ExecuteCommandParams>(params.clone())
        .ok()
        .and_then(|p| {
            p.arguments
                .first()
                .and_then(Value::as_str)
                .map(String::from)
        })
        .and_then(|uri| st.versions.get(&uri).copied());
    let result = (|| -> Result<(String, paste::Outcome), String> {
        let p: ExecuteCommandParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
        let source = match p.command.as_str() {
            PASTE => Source::Clipboard,
            IMPORT => Source::Path,
            DOWNLOAD => Source::Url,
            LOCALIZE => Source::AllRemote,
            PRESET | NAMED | HEADING => Source::Clipboard,
            other => return Err(format!("unknown command {other}")),
        };
        let uri = p
            .arguments
            .first()
            .and_then(Value::as_str)
            .ok_or("missing document uri")?
            .to_string();
        let range: Range =
            serde_json::from_value(p.arguments.get(1).cloned().unwrap_or(Value::Null))
                .map_err(|e| format!("bad range: {e}"))?;
        let note = uri_to_path(&uri)
            .ok_or("Save the file first: an unsaved buffer has no folder to put the image in")?;
        let doc = st.docs.get(&uri).ok_or("document is not open")?;
        let root = st
            .roots
            .iter()
            .filter(|r| note.starts_with(r))
            .max_by_key(|r| r.as_os_str().len());
        // Presets and the naming actions run the normal paste with adjusted settings.
        let mut text: Option<String> = None;
        let adjusted: Option<Config> = match p.command.as_str() {
            PRESET => {
                let idx = p
                    .arguments
                    .get(2)
                    .and_then(Value::as_u64)
                    .map(|i| i as usize);
                let preset = idx
                    .and_then(|i| st.cfg.presets.get(i))
                    .ok_or("that preset no longer exists; reopen the code actions menu")?;
                Some(st.cfg.with_preset(preset))
            }
            NAMED => {
                text = Some(
                    named::selected_text(doc, range)
                        .ok_or("select the text to use as the image name first")?,
                );
                let mut c = st.cfg.clone();
                c.name = c.named_template.clone();
                c.link_placement = LinkPlacement::ReplaceSelection;
                Some(c)
            }
            HEADING => {
                text = Some(
                    named::heading_above(doc, range.start.line)
                        .ok_or("no heading found above the cursor")?,
                );
                let mut c = st.cfg.clone();
                c.name = c.named_template.clone();
                Some(c)
            }
            _ => None,
        };
        let cfg = match adjusted {
            Some(mut c) => {
                // The selection or heading is the alt text unless a custom template was set.
                if text.is_some() && (c.alt_text.is_empty() || c.alt_text == "image") {
                    c.alt_text = "{text}".into();
                }
                c
            }
            None => st.cfg.clone(),
        };
        let job = Job {
            cfg: &cfg,
            doc,
            note: &note,
            project_root: root.map(|r| r.as_path()),
            range,
            text: text.as_deref(),
        };
        paste::run(&job, source).map(|out| (uri, out))
    })();
    match result {
        Ok((uri, out)) => {
            log(
                conn,
                format!(
                    "{command}: {} edit(s), {} warning(s)",
                    out.edits.len(),
                    out.warnings.len()
                ),
            );
            absorb_pending(conn, st);
            if st.versions.get(&uri).copied() != started_version {
                return show(
                    conn,
                    "Paste image: the note changed while the image was being processed, so nothing was inserted. Run the action again.".into(),
                );
            }
            let Ok(key) = Uri::from_str(&uri) else {
                return show(conn, format!("markdown-img-paste: bad document uri {uri}"));
            };
            if !out.warnings.is_empty() {
                let n = out.warnings.len();
                let msg = format!(
                    "{n} image(s) were not downloaded: {}",
                    paste::summarize(&out.warnings)
                );
                show_as(conn, MessageType::WARNING, msg);
            }
            let params = ApplyWorkspaceEditParams {
                label: Some("Paste image".into()),
                edit: WorkspaceEdit {
                    changes: Some(HashMap::from([(key, out.edits)])),
                    ..Default::default()
                },
            };
            let id = RequestId::from(st.next_id);
            st.next_id += 1;
            let _ = conn.sender.send(Message::Request(Request::new(
                id,
                "workspace/applyEdit".into(),
                params,
            )));
        }
        Err(e) => {
            log(conn, format!("{command}: failed: {e}"));
            show(conn, format!("Paste image: {e}"));
        }
    }
}
