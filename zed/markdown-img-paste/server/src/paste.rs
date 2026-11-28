//! The paste, import and download operations: gather images, process, save, build the text edits.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use lsp_types::{Range, TextEdit};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::clipboard::{self, ClipboardContent};
use crate::config::{Config, LinkPlacement, OnCollision};
use crate::insert::{LinkStyle, build_edit, link_target, render_alt, render_link, save_dir};
use crate::naming::{NameCtx, Resolved, next_seq, render_name, resolve, seq_affixes};
use crate::process::{self, Encoded, ImageOpts, RawImage};
use crate::remote::{self, ImageRef, RefKind};

#[derive(Clone, Copy)]
pub enum Source {
    /// Pixels, copied files or copied URLs from the clipboard.
    Clipboard,
    /// A local image path in the document.
    Path,
    /// The remote image reference at the cursor or selection.
    Url,
    /// Every remote image reference in the document.
    AllRemote,
}

pub struct Job<'a> {
    pub cfg: &'a Config,
    pub doc: &'a str,
    pub note: &'a Path,
    pub project_root: Option<&'a Path>,
    pub range: Range,
    /// Text for `{text}` in names and alt text (selection or heading), when the action has one.
    pub text: Option<&'a str>,
}

pub struct Outcome {
    pub edits: Vec<TextEdit>,
    /// Problems that did not stop the rest of the work (for example one URL out of many).
    pub warnings: Vec<String>,
}

/// Writes encoded images into the save folder and builds their links.
struct Saver<'a> {
    cfg: &'a Config,
    note: &'a Path,
    root: Option<&'a Path>,
    note_stem: String,
    dir: PathBuf,
    now: OffsetDateTime,
    used: HashSet<PathBuf>,
    text: String,
}

impl<'a> Saver<'a> {
    fn new(job: &Job<'a>) -> Self {
        let note_stem = job
            .note
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Saver {
            cfg: job.cfg,
            note: job.note,
            root: job.project_root,
            dir: save_dir(&job.cfg.save_to, job.note, job.project_root, &note_stem),
            note_stem,
            now: OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc()),
            used: HashSet::new(),
            text: job.text.unwrap_or_default().to_string(),
        }
    }

    fn save(&mut self, enc: &Encoded, counter: u32) -> Result<PathBuf, String> {
        let dir = &self.dir;
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let mut ctx = NameCtx {
            now: self.now,
            note_stem: self.note_stem.clone(),
            counter,
            content_hash: hex(&Sha256::digest(&enc.bytes)),
            seq: 1,
            text: self.text.clone(),
        };
        if let Some((prefix, suffix)) = seq_affixes(&self.cfg.name, &ctx, self.cfg.slugify) {
            ctx.seq = next_seq(dir, &prefix, &suffix);
        }
        let stem = render_name(&self.cfg.name, &ctx, self.cfg.slugify);
        let cannot_use = |e: std::io::Error| format!("cannot use {}: {e}", dir.display());
        let mut resolved =
            resolve(dir, &stem, enc.ext, self.cfg.on_collision).map_err(cannot_use)?;
        // Overwrite and skip are for files from earlier pastes; never merge images of this paste.
        let (Resolved::New(p) | Resolved::Existing(p)) = &resolved;
        if self.used.contains(p) {
            resolved = resolve(dir, &stem, enc.ext, OnCollision::Suffix).map_err(cannot_use)?;
        }
        let path = match resolved {
            Resolved::New(p) => {
                fs::write(&p, &enc.bytes)
                    .map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                p
            }
            Resolved::Existing(p) => p,
        };
        self.used.insert(path.clone());
        Ok(path)
    }

    fn target(&self, path: &Path) -> String {
        link_target(
            self.note,
            path,
            self.root,
            self.cfg.link_path,
            self.cfg.url_encode,
        )
    }

    fn link(&self, path: &Path) -> String {
        let file_stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let alt = render_alt(&self.cfg.alt_text, &self.note_stem, &file_stem, &self.text);
        render_link(
            &self.target(path),
            &alt,
            &LinkStyle {
                width: self.cfg.display_width,
                align: self.cfg.align,
                pad_left: self.cfg.padding.left,
                pad_right: self.cfg.padding.right,
            },
        )
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn encode(cfg: &Config, raw: RawImage) -> Result<Encoded, String> {
    let opts = ImageOpts {
        max_width: cfg.max_width,
        max_height: cfg.max_height,
        scale: cfg.scale,
        format: cfg.format,
        quality: cfg.quality,
        lossless_compress: cfg.lossless_compress,
    };
    process::process(raw, &opts).map_err(|e| e.to_string())
}

fn download(cfg: &Config, url: &str) -> Result<RawImage, String> {
    let bytes = remote::fetch(url, &cfg.remote).map_err(|e| format!("{url}: {e}"))?;
    process::decode(&bytes).map_err(|e| format!("{url}: {e}"))
}

/// Does all the work and returns the edits to apply. Nothing is written unless
/// every input decodes and encodes first (except for `AllRemote`, which keeps going).
pub fn run(job: &Job, source: Source) -> Result<Outcome, String> {
    let cfg = job.cfg;
    let base = job.note.parent().unwrap_or_else(|| Path::new("."));
    match source {
        Source::Clipboard => {
            let inputs = match clipboard::read().map_err(|e| e.to_string())? {
                ClipboardContent::Pixels(raw) => vec![raw],
                ClipboardContent::Files(paths) => paths
                    .iter()
                    .map(|p| process::load(p).map_err(|e| format!("{}: {e}", p.display())))
                    .collect::<Result<Vec<_>, _>>()?,
                ClipboardContent::Urls(urls) => urls
                    .iter()
                    .map(|u| download(cfg, u))
                    .collect::<Result<Vec<_>, _>>()?,
            };
            link_edit(job, inputs, cfg.link_placement, job.range)
        }
        Source::Path => {
            let (path, range) = clipboard::path_range_at(job.doc, job.range, base)
                .ok_or("no image file found at the cursor or selection")?;
            let raw = process::load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            link_edit(job, vec![raw], LinkPlacement::ReplaceSelection, range)
        }
        Source::Url => {
            let r = remote::ref_at(job.doc, job.range)
                .ok_or("no image URL found at the cursor or selection")?;
            let enc = encode(cfg, download(cfg, &r.url)?)?;
            let mut saver = Saver::new(job);
            let path = saver.save(&enc, 1)?;
            Ok(Outcome {
                edits: vec![ref_edit(&saver, &r, &path)],
                warnings: vec![],
            })
        }
        Source::AllRemote => all_remote(job),
    }
}

fn link_edit(
    job: &Job,
    inputs: Vec<RawImage>,
    placement: LinkPlacement,
    range: Range,
) -> Result<Outcome, String> {
    let encoded: Vec<Encoded> = inputs
        .into_iter()
        .map(|raw| encode(job.cfg, raw))
        .collect::<Result<_, _>>()?;
    let mut saver = Saver::new(job);
    let mut links = Vec::new();
    for (i, enc) in encoded.iter().enumerate() {
        let path = saver.save(enc, i as u32 + 1)?;
        links.push(saver.link(&path));
    }
    let edit = build_edit(
        job.doc,
        range,
        placement,
        &links.join("\n"),
        &job.cfg.padding,
    );
    Ok(Outcome {
        edits: vec![edit],
        warnings: vec![],
    })
}

/// A reference keeps its alt text, title and size: only the URL changes. A bare URL becomes a full link.
fn ref_edit(saver: &Saver, r: &ImageRef, path: &Path) -> TextEdit {
    let text = match r.kind {
        RefKind::Bare => saver.link(path),
        RefKind::Markdown | RefKind::Html => saver.target(path),
    };
    TextEdit::new(r.range, text)
}

fn all_remote(job: &Job) -> Result<Outcome, String> {
    let refs = remote::find_image_refs(job.doc);
    if refs.is_empty() {
        return Err("no remote images found in this file".into());
    }
    let mut saver = Saver::new(job);
    let mut saved: HashMap<String, PathBuf> = HashMap::new();
    let mut failed: HashSet<String> = HashSet::new();
    let mut warnings = Vec::new();
    let mut counter = 0;
    for r in &refs {
        if saved.contains_key(&r.url) || failed.contains(&r.url) {
            continue;
        }
        counter += 1;
        let result = download(job.cfg, &r.url)
            .and_then(|raw| encode(job.cfg, raw))
            .and_then(|enc| saver.save(&enc, counter));
        match result {
            Ok(p) => {
                saved.insert(r.url.clone(), p);
            }
            Err(e) => {
                failed.insert(r.url.clone());
                warnings.push(e);
            }
        }
    }
    if saved.is_empty() {
        return Err(summarize(&warnings));
    }
    let edits = refs
        .iter()
        .filter_map(|r| saved.get(&r.url).map(|p| ref_edit(&saver, r, p)))
        .collect();
    Ok(Outcome { edits, warnings })
}

/// At most three problems, then a count.
pub fn summarize(items: &[String]) -> String {
    let mut s = items.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    if items.len() > 3 {
        s.push_str(&format!(" (and {} more)", items.len() - 3));
    }
    s
}
