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
    /// Number substituted for `{seq}`; see `next_seq`.
    pub seq: u32,
    /// Text for `{text}` (a selection or heading); empty for plain pastes.
    pub text: String,
}

const SEQ_MARKER: &str = "zzseqzz";

fn render_with(template: &str, ctx: &NameCtx, slug: bool, seq_text: &str) -> String {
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
        .replace("{hash}", &hash)
        .replace("{seq}", seq_text)
        .replace("{text}", &ctx.text);
    sanitize_stem(&if slug { slugify(&out) } else { out })
}

/// Expand `{seq}` (4 digits, zero padded), `{timestamp}`, `{date}`, `{note}`, `{n}` and `{hash}`.
/// Unknown tokens stay literal. The result is always a single safe path component.
pub fn render_name(template: &str, ctx: &NameCtx, slug: bool) -> String {
    render_with(template, ctx, slug, &format!("{:04}", ctx.seq))
}

/// The text before and after `{seq}` in the final name, or `None` when the template has no
/// single `{seq}`. Used to find the highest number already in the folder.
pub fn seq_affixes(template: &str, ctx: &NameCtx, slug: bool) -> Option<(String, String)> {
    let rendered = render_with(template, ctx, slug, SEQ_MARKER);
    if rendered.matches(SEQ_MARKER).count() != 1 {
        return None;
    }
    let (before, after) = rendered.split_once(SEQ_MARKER)?;
    Some((before.to_string(), after.to_string()))
}

/// One more than the highest number found in file names `<prefix><digits><suffix>.<ext>` in `dir`,
/// whatever the extension. Starts at 1 when there are none or the folder does not exist.
pub fn next_seq(dir: &Path, prefix: &str, suffix: &str) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 1;
    };
    let highest = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.path().file_stem()?.to_string_lossy().into_owned();
            let digits = name.strip_prefix(prefix)?.strip_suffix(suffix)?.to_string();
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            digits.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    highest.saturating_add(1)
}

/// Lowercase, replace runs of non-alphanumerics with `-`, trim `-`. Empty input becomes `image`.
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
            seq: 22,
            text: "Feed Publishing!".into(),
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

    #[test]
    fn seq_is_zero_padded_to_four_digits() {
        let mut c = ctx();
        for (n, want) in [
            (1, "img-0001"),
            (22, "img-0022"),
            (111, "img-0111"),
            (9999, "img-9999"),
            (10000, "img-10000"),
        ] {
            c.seq = n;
            assert_eq!(render_name("img-{seq}", &c, true), want);
        }
    }

    #[test]
    fn seq_affixes_split_the_rendered_name() {
        assert_eq!(
            seq_affixes("img-{seq}", &ctx(), true),
            Some(("img-".into(), "".into()))
        );
        assert_eq!(
            seq_affixes("{note}-{seq}-x", &ctx(), true),
            Some(("my-note-".into(), "-x".into()))
        );
        assert_eq!(seq_affixes("img-{timestamp}", &ctx(), true), None);
        assert_eq!(seq_affixes("{seq}-{seq}", &ctx(), true), None);
    }

    #[test]
    fn next_seq_continues_from_the_highest_number() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(next_seq(d.path(), "img-", ""), 1);
        for f in [
            "img-0001.png",
            "img-0022.jpg",
            "img-0003.webp",
            "other.png",
            "img-abc.png",
            "img-0004x.png",
            "ximg-0500.png",
        ] {
            std::fs::write(d.path().join(f), b"x").unwrap();
        }
        assert_eq!(next_seq(d.path(), "img-", ""), 23);
    }

    #[test]
    fn next_seq_missing_dir_starts_at_one() {
        assert_eq!(
            next_seq(std::path::Path::new("/definitely/not/here"), "img-", ""),
            1
        );
    }

    #[test]
    fn next_seq_respects_suffix() {
        let d = tempfile::tempdir().unwrap();
        for f in ["a-0007-z.png", "a-0009.png"] {
            std::fs::write(d.path().join(f), b"x").unwrap();
        }
        assert_eq!(next_seq(d.path(), "a-", "-z"), 8);
    }

    #[test]
    fn text_token() {
        assert_eq!(render_name("{text}-x", &ctx(), true), "feed-publishing-x");
        assert_eq!(render_name("{text}", &ctx(), false), "Feed Publishing!");
    }

    #[test]
    fn text_token_cannot_escape_the_folder() {
        let mut c = ctx();
        c.text = "../../etc/passwd".into();
        let r = render_name("{text}", &c, false);
        assert!(!r.contains('/') && !r.starts_with('.'), "{r}");
    }
}
