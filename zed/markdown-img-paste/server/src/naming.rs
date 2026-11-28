//! File name templates, slugging and collision handling.

use std::io;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;
use time::macros::format_description;

use crate::config::OnCollision;

pub struct NameCtx {
    pub now: OffsetDateTime,
    pub note_stem: String,
    pub counter: u32,
    pub content_hash: String,
}

/// Expand `{timestamp}`, `{date}`, `{note}`, `{n}` and `{hash}`. Unknown tokens stay literal.
pub fn render_name(template: &str, ctx: &NameCtx, slug: bool) -> String {
    let timestamp = ctx
        .now
        .format(format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .unwrap_or_default();
    let date = ctx
        .now
        .format(format_description!("[year]-[month]-[day]"))
        .unwrap_or_default();
    let hash: String = ctx.content_hash.chars().take(8).collect();
    let out = template
        .replace("{timestamp}", &timestamp)
        .replace("{date}", &date)
        .replace("{note}", &ctx.note_stem)
        .replace("{n}", &ctx.counter.to_string())
        .replace("{hash}", &hash);
    sanitize_stem(&if slug { slugify(&out) } else { out })
}

/// A file stem must stay one path component: no separators, no leading dots, never empty.
fn sanitize_stem(s: &str) -> String {
    let flat = s.replace(['/', '\\'], "-");
    let trimmed = flat.trim_start_matches('.');
    if trimmed.is_empty() {
        "image".into()
    } else {
        trimmed.to_string()
    }
}

/// Lowercase, replace runs of non-alphanumerics with `-`, trim `-`. Empty input becomes `image`.
pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.extend(ch.to_lowercase());
        } else {
            pending_dash = true;
        }
    }
    if out.is_empty() { "image".into() } else { out }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    /// Write a file at this path (it may overwrite when the policy says so).
    New(PathBuf),
    /// A file already exists here; reuse it without writing.
    Existing(PathBuf),
}

pub fn resolve(dir: &Path, stem: &str, ext: &str, policy: OnCollision) -> io::Result<Resolved> {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.try_exists()? {
        return Ok(Resolved::New(first));
    }
    match policy {
        OnCollision::Overwrite => Ok(Resolved::New(first)),
        OnCollision::Skip => Ok(Resolved::Existing(first)),
        OnCollision::Suffix => {
            let mut n = 1u32;
            loop {
                let p = dir.join(format!("{stem}-{n}.{ext}"));
                if !p.try_exists()? {
                    return Ok(Resolved::New(p));
                }
                n += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OnCollision;
    use time::macros::datetime;

    fn ctx() -> NameCtx {
        NameCtx {
            now: datetime!(2026-11-28 14:25:01 UTC),
            note_stem: "My Note".into(),
            counter: 7,
            content_hash: "abcdef0123456789".into(),
        }
    }

    #[test]
    fn renders_tokens() {
        assert_eq!(
            render_name("{note}-{date}", &ctx(), true),
            "my-note-2026-11-28"
        );
    }

    #[test]
    fn keeps_case_when_not_slugified() {
        assert_eq!(render_name("{note}", &ctx(), false), "My Note");
    }

    #[test]
    fn timestamp_format() {
        assert_eq!(render_name("{timestamp}", &ctx(), false), "20261128-142501");
    }

    #[test]
    fn hash_is_8_hex() {
        assert_eq!(render_name("{hash}", &ctx(), false), "abcdef01");
    }

    #[test]
    fn counter_token() {
        assert_eq!(render_name("img-{n}", &ctx(), false), "img-7");
    }

    #[test]
    fn unknown_token_left_literal() {
        assert_eq!(render_name("a-{nope}", &ctx(), false), "a-{nope}");
    }

    #[test]
    fn slugify_collapses() {
        assert_eq!(slugify("Hello  World!"), "hello-world");
        assert_eq!(slugify("--Über Straße--"), "über-straße");
    }

    #[test]
    fn slugify_empty_falls_back() {
        assert_eq!(slugify("!!!"), "image");
    }

    #[test]
    fn suffix_on_collision() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), b"x").unwrap();
        assert_eq!(
            resolve(d.path(), "a", "png", OnCollision::Suffix).unwrap(),
            Resolved::New(d.path().join("a-1.png"))
        );
        std::fs::write(d.path().join("a-1.png"), b"x").unwrap();
        assert_eq!(
            resolve(d.path(), "a", "png", OnCollision::Suffix).unwrap(),
            Resolved::New(d.path().join("a-2.png"))
        );
    }

    #[test]
    fn free_name_is_new() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(d.path(), "a", "png", OnCollision::Suffix).unwrap(),
            Resolved::New(d.path().join("a.png"))
        );
    }

    #[test]
    fn overwrite_returns_same() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), b"x").unwrap();
        assert_eq!(
            resolve(d.path(), "a", "png", OnCollision::Overwrite).unwrap(),
            Resolved::New(d.path().join("a.png"))
        );
    }

    #[test]
    fn skip_returns_existing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), b"x").unwrap();
        assert_eq!(
            resolve(d.path(), "a", "png", OnCollision::Skip).unwrap(),
            Resolved::Existing(d.path().join("a.png"))
        );
    }

    #[test]
    fn separators_cannot_escape_the_folder() {
        for t in ["../../x", "/tmp/abs", "a/b", "a\\b", "..", ""] {
            let r = render_name(t, &ctx(), false);
            assert!(!r.contains('/') && !r.contains('\\'), "{r}");
            assert!(!r.starts_with('.'), "{r}");
            assert!(!r.is_empty());
            assert_eq!(std::path::Path::new(&r).components().count(), 1, "{r}");
        }
    }
}
