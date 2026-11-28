//! The paste and import operations: gather images, process, save, build the text edit.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use lsp_types::{Range, TextEdit};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::clipboard::{self, ClipboardContent};
use crate::config::{Config, LinkPlacement, OnCollision};
use crate::insert::{build_edit, link_target, render_alt, render_link, save_dir};
use crate::naming::{NameCtx, Resolved, render_name, resolve};
use crate::process::{self, Encoded, ImageOpts, RawImage};

#[derive(Clone, Copy)]
pub enum Source {
    Clipboard,
    Path,
}

pub struct Job<'a> {
    pub cfg: &'a Config,
    pub doc: &'a str,
    pub note: &'a Path,
    pub project_root: Option<&'a Path>,
    pub range: Range,
}

struct Input {
    raw: RawImage,
}

/// Does all the work and returns the edit to apply. Nothing is written unless
/// every input decodes and encodes first.
pub fn run(job: &Job, source: Source) -> Result<TextEdit, String> {
    let cfg = job.cfg;
    let note_stem = job
        .note
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base = job.note.parent().unwrap_or_else(|| Path::new("."));

    let (inputs, placement, edit_range) = match source {
        Source::Clipboard => {
            let inputs = match clipboard::read().map_err(|e| e.to_string())? {
                ClipboardContent::Pixels(raw) => vec![Input { raw }],
                ClipboardContent::Files(paths) => paths
                    .iter()
                    .map(|p| {
                        process::load(p)
                            .map(|raw| Input { raw })
                            .map_err(|e| format!("{}: {e}", p.display()))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            };
            (inputs, cfg.link_placement, job.range)
        }
        Source::Path => {
            let (path, range) = clipboard::path_range_at(job.doc, job.range, base)
                .ok_or("no image file found at the cursor or selection")?;
            let raw = process::load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            (vec![Input { raw }], LinkPlacement::ReplaceSelection, range)
        }
    };

    let opts = ImageOpts {
        max_width: cfg.max_width,
        max_height: cfg.max_height,
        scale: cfg.scale,
        format: cfg.format,
        quality: cfg.quality,
        lossless_compress: cfg.lossless_compress,
    };
    let encoded: Vec<Encoded> = inputs
        .into_iter()
        .map(|i| process::process(i.raw, &opts).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;

    let dir = save_dir(&cfg.save_to, job.note, job.project_root, &note_stem);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    let mut links = Vec::new();
    let mut used: HashSet<PathBuf> = HashSet::new();
    for (i, enc) in encoded.iter().enumerate() {
        let ctx = NameCtx {
            now,
            note_stem: note_stem.clone(),
            counter: i as u32 + 1,
            content_hash: hex(&Sha256::digest(&enc.bytes)),
        };
        let stem = render_name(&cfg.name, &ctx, cfg.slugify);
        let cannot_use = |e: std::io::Error| format!("cannot use {}: {e}", dir.display());
        let mut resolved = resolve(&dir, &stem, enc.ext, cfg.on_collision).map_err(cannot_use)?;
        // Overwrite and skip are for files from earlier pastes; never merge images of this paste.
        let (Resolved::New(p) | Resolved::Existing(p)) = &resolved;
        if used.contains(p) {
            resolved = resolve(&dir, &stem, enc.ext, OnCollision::Suffix).map_err(cannot_use)?;
        }
        let path: PathBuf = match resolved {
            Resolved::New(p) => {
                fs::write(&p, &enc.bytes)
                    .map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                p
            }
            Resolved::Existing(p) => p,
        };
        used.insert(path.clone());
        let target = link_target(
            job.note,
            &path,
            job.project_root,
            cfg.link_path,
            cfg.url_encode,
        );
        let file_stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let alt = render_alt(&cfg.alt_text, &note_stem, &file_stem);
        links.push(render_link(&target, &alt, cfg.display_width));
    }
    Ok(build_edit(
        job.doc,
        edit_range,
        placement,
        &links.join("\n"),
    ))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
