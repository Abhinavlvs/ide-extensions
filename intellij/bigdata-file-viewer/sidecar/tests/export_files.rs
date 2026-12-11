//! `export_to_file` and `export_text`: temp file, rename, refusals, cleanup.

mod export_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::{ArrayRef, Int64Array, StringArray};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::export::{
    export_text, export_to_file, temp_file_name, ExportOptions, FileExport, Format,
    MAX_EXPORT_TEXT_BYTES, WINDOW_ROWS,
};
use bdfv_sidecar::session::Session;
use export_common::*;

const FORMATS: [Format; 4] = [
    Format::Csv,
    Format::Json,
    Format::SqlMulti,
    Format::SqlSingle,
];

/// A session over `rows` rows (`id`, `name`) in `dir/t.parquet`.
fn rows_session(dir: &tempfile::TempDir, rows: i64) -> Session {
    let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(0..rows));
    let names: ArrayRef = Arc::new(StringArray::from_iter_values(
        (0..rows).map(|i| format!("name {i}")),
    ));
    session_of(dir, &batch(vec![("id", ids), ("name", names)]))
}

fn run(s: &Session, f: Format, target: &Path, overwrite: bool) -> Result<FileExport, ViewerError> {
    export_to_file(
        s,
        f,
        &ExportOptions::default(),
        target,
        overwrite,
        7,
        &mut |_| {},
        &AtomicBool::new(false),
    )
}

/// Names in `dir` other than the source file.
fn others(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "t.parquet")
        .collect();
    v.sort();
    v
}

fn io_message(r: Result<FileExport, ViewerError>) -> String {
    match r {
        Err(ViewerError::Io(m)) => m,
        other => panic!("expected an io error, got {other:?}"),
    }
}

#[test]
fn each_format_writes_the_same_bytes_as_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 10_000);
    for f in FORMATS {
        let target = dir.path().join(format!("out-{f:?}"));
        let r = run(&s, f, &target, false).unwrap();
        let (want, n) = export_with(&s, f, &ExportOptions::default(), None).unwrap();
        let got = fs::read(&target).unwrap();
        assert_eq!(got, want, "{f:?}");
        assert_eq!(
            r,
            FileExport {
                rows: n,
                bytes: want.len() as u64
            }
        );
        assert_eq!(n, 10_000);
    }
    assert!(!others(dir.path()).iter().any(|n| n.ends_with(".tmp")));
}

#[test]
fn progress_is_non_decreasing_and_ends_at_the_row_count() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3 * WINDOW_ROWS as i64 + 5);
    let mut seen = Vec::new();
    export_to_file(
        &s,
        Format::Csv,
        &ExportOptions::default(),
        &dir.path().join("out.csv"),
        false,
        1,
        &mut |n| seen.push(n),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(seen.last(), Some(&(3 * WINDOW_ROWS as u64 + 5)));
}

#[cfg(unix)]
#[test]
fn temp_file_is_next_to_the_target_with_mode_0600_and_its_name() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 2 * WINDOW_ROWS as i64);
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("out.csv");
    let tmp = out.path().join(temp_file_name(42));
    assert_eq!(
        tmp.file_name().unwrap().to_string_lossy(),
        format!(".bdfv-export-{}-42.tmp", std::process::id())
    );
    let mut checked = false;
    export_to_file(
        &s,
        Format::Csv,
        &ExportOptions::default(),
        &target,
        false,
        42,
        &mut |_| {
            if !checked {
                let m = fs::symlink_metadata(&tmp).expect("temp file exists while writing");
                assert!(m.is_file());
                assert_eq!(m.permissions().mode() & 0o777, 0o600);
                assert!(!target.exists(), "target appears only at the rename");
                checked = true;
            }
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(checked);
    assert!(!tmp.exists());
    assert!(target.exists());
}

#[test]
fn an_existing_target_is_refused_unless_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let target = dir.path().join("out.csv");
    fs::write(&target, "keep me").unwrap();
    let m = io_message(run(&s, Format::Csv, &target, false));
    assert!(m.contains("file already exists"), "{m}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
    run(&s, Format::Csv, &target, true).unwrap();
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "id,name\n0,name 0\n1,name 1\n2,name 2\n"
    );
    assert_eq!(others(dir.path()), ["out.csv"]);
}

#[test]
fn the_open_source_file_is_refused_by_path_even_with_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let before = fs::read(s.source_path()).unwrap();
    // Same path, and the same file through `..`.
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    for target in [
        s.source_path().to_path_buf(),
        sub.join("..").join("t.parquet"),
    ] {
        let m = io_message(run(&s, Format::Csv, &target, true));
        assert!(m.contains("open file"), "{m}");
    }
    assert_eq!(fs::read(s.source_path()).unwrap(), before);
    assert_eq!(others(dir.path()), ["sub"]);
}

#[cfg(unix)]
#[test]
fn a_hardlink_or_symlink_to_the_source_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let before = fs::read(s.source_path()).unwrap();
    let hard = dir.path().join("hard.parquet");
    fs::hard_link(s.source_path(), &hard).unwrap();
    let m = io_message(run(&s, Format::Csv, &hard, true));
    assert!(m.contains("open file"), "{m}");
    let soft = dir.path().join("soft.parquet");
    std::os::unix::fs::symlink(s.source_path(), &soft).unwrap();
    let m = io_message(run(&s, Format::Csv, &soft, true));
    assert!(m.contains("symbolic link"), "{m}");
    assert_eq!(fs::read(s.source_path()).unwrap(), before);
    assert_eq!(others(dir.path()), ["hard.parquet", "soft.parquet"]);
}

#[cfg(unix)]
#[test]
fn a_symlink_target_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let real = dir.path().join("real.csv");
    fs::write(&real, "real").unwrap();
    let link = dir.path().join("link.csv");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let dangling = dir.path().join("dangling.csv");
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();
    for t in [&link, &dangling] {
        let m = io_message(run(&s, Format::Csv, t, true));
        assert!(m.contains("symbolic link"), "{m}");
    }
    assert_eq!(fs::read_to_string(&real).unwrap(), "real");
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!dir.path().join("nowhere").exists());
}

#[test]
fn a_directory_target_a_missing_parent_and_a_file_parent_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let m = io_message(run(&s, Format::Csv, &sub, true));
    assert!(m.contains("not a regular file"), "{m}");
    let m = io_message(run(
        &s,
        Format::Csv,
        &dir.path().join("no/such/out.csv"),
        false,
    ));
    assert!(m.contains("folder does not exist"), "{m}");
    let file = dir.path().join("file");
    fs::write(&file, "x").unwrap();
    let m = io_message(run(&s, Format::Csv, &file.join("out.csv"), false));
    assert!(m.contains("not a folder"), "{m}");
    let m = io_message(run(&s, Format::Csv, Path::new("relative.csv"), false));
    assert!(m.contains("absolute"), "{m}");
    assert_eq!(others(dir.path()), ["file", "sub"]);
    assert_eq!(fs::read_dir(&sub).unwrap().count(), 0);
}

#[test]
fn a_late_sql_error_leaves_no_temp_file_and_no_target() {
    let dir = tempfile::tempdir().unwrap();
    // The NUL is several windows in, after output was already written.
    let n = 3 * WINDOW_ROWS + 10;
    let names: ArrayRef = Arc::new(StringArray::from_iter_values((0..n).map(|i| {
        if i == n - 1 {
            "bad\0cell".to_string()
        } else {
            format!("n{i}")
        }
    })));
    let s = session_of(&dir, &batch(vec![("name", names)]));
    let target = dir.path().join("out.sql");
    let mut windows = 0;
    let r = export_to_file(
        &s,
        Format::SqlMulti,
        &ExportOptions::default(),
        &target,
        false,
        3,
        &mut |_| windows += 1,
        &AtomicBool::new(false),
    );
    let m = io_message(r);
    assert!(m.contains("NUL"), "{m}");
    assert!(windows >= 3, "the error came after {windows} windows");
    assert!(others(dir.path()).is_empty(), "{:?}", others(dir.path()));
    // An existing target with overwrite is left as it was too.
    fs::write(&target, "old").unwrap();
    let r = export_to_file(
        &s,
        Format::SqlSingle,
        &ExportOptions::default(),
        &target,
        true,
        4,
        &mut |_| {},
        &AtomicBool::new(false),
    );
    assert!(io_message(r).contains("NUL"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    assert_eq!(others(dir.path()), ["out.sql"]);
}

#[test]
fn cancel_mid_export_leaves_no_temp_file_and_no_target() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 5 * WINDOW_ROWS as i64);
    for (f, overwrite) in [(Format::Csv, false), (Format::Json, true)] {
        let target = dir.path().join("out");
        if overwrite {
            fs::write(&target, "old").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut seen = 0;
        let r = export_to_file(
            &s,
            f,
            &ExportOptions::default(),
            &target,
            overwrite,
            5,
            &mut |n| {
                seen = n;
                cancel.store(true, Ordering::Relaxed);
            },
            &cancel,
        );
        assert_eq!(r, Err(ViewerError::Cancelled));
        // The first window is one row (windows are sized from the bytes per row).
        assert_eq!(seen, 1, "cancelled after the first window");
        if overwrite {
            assert_eq!(fs::read_to_string(&target).unwrap(), "old");
            fs::remove_file(&target).unwrap();
        }
        assert!(others(dir.path()).is_empty(), "{:?}", others(dir.path()));
    }
}

#[test]
fn cancel_before_start_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let r = export_to_file(
        &s,
        Format::Csv,
        &ExportOptions::default(),
        &dir.path().join("out.csv"),
        false,
        1,
        &mut |_| {},
        &AtomicBool::new(true),
    );
    assert_eq!(r, Err(ViewerError::Cancelled));
    assert!(others(dir.path()).is_empty());
}

#[test]
fn invalid_options_are_refused_before_any_file_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let opts = ExportOptions {
        transpose: true,
        ..ExportOptions::default()
    };
    let r = export_to_file(
        &s,
        Format::Json,
        &opts,
        &dir.path().join("out.json"),
        false,
        1,
        &mut |_| {},
        &AtomicBool::new(false),
    );
    assert!(io_message(r).contains("only valid for csv"));
    assert!(others(dir.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn a_read_only_directory_gives_a_readable_io_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let ro: PathBuf = dir.path().join("ro");
    fs::create_dir(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let r = run(&s, Format::Csv, &ro.join("out.csv"), false);
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    let m = io_message(r);
    assert!(m.contains("cannot create a file in"), "{m}");
    assert!(m.to_lowercase().contains("permission denied"), "{m}");
    assert_eq!(fs::read_dir(&ro).unwrap().count(), 0);
}

#[test]
fn export_text_caps_rows_and_bytes_and_says_when_it_did() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 100);
    let o = ExportOptions::default();
    let never = AtomicBool::new(false);
    let full = String::from_utf8(export_with(&s, Format::Csv, &o, None).unwrap().0).unwrap();
    assert_eq!(
        export_text(&s, Format::Csv, &o, None, None, &never).unwrap(),
        (full.clone(), false)
    );
    let (ten, t) = export_text(&s, Format::Csv, &o, Some(10), None, &never).unwrap();
    assert!(t);
    assert_eq!(ten.lines().count(), 11);
    assert!(full.starts_with(&ten));
    // Exactly the full size is not truncated; one byte less is.
    let len = full.len();
    assert_eq!(
        export_text(&s, Format::Csv, &o, None, Some(len), &never).unwrap(),
        (full.clone(), false)
    );
    let (cut, t) = export_text(&s, Format::Csv, &o, None, Some(len - 1), &never).unwrap();
    assert!(t);
    assert_eq!(cut, full[..len - 1]);
    assert_eq!(
        export_text(&s, Format::Csv, &o, None, Some(0), &never),
        Err(ViewerError::Io(format!(
            "max_bytes must be between 1 and {MAX_EXPORT_TEXT_BYTES}"
        )))
    );
}

#[test]
fn export_text_cuts_at_a_character_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let names: ArrayRef = Arc::new(StringArray::from(vec!["ééé"]));
    let s = session_of(&dir, &batch(vec![("n", names)]));
    let o = ExportOptions::default();
    // "n\n" then "é" is two bytes: a cap of 3 cannot keep half of it.
    let (t, cut) =
        export_text(&s, Format::Csv, &o, None, Some(3), &AtomicBool::new(false)).unwrap();
    assert!(cut);
    assert_eq!(t, "n\n");
}

#[test]
fn export_text_is_cancellable() {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    assert_eq!(
        export_text(
            &s,
            Format::Csv,
            &ExportOptions::default(),
            None,
            None,
            &AtomicBool::new(true)
        ),
        Err(ViewerError::Cancelled)
    );
}

#[test]
fn export_text_sql_nul_is_a_typed_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let names: ArrayRef = Arc::new(StringArray::from(vec!["a\0b"]));
    let s = session_of(&dir, &batch(vec![("n", names)]));
    let r = export_text(
        &s,
        Format::SqlSingle,
        &ExportOptions::default(),
        None,
        None,
        &AtomicBool::new(false),
    );
    assert!(
        matches!(r, Err(ViewerError::Io(ref m)) if m.contains("NUL")),
        "{r:?}"
    );
}

#[test]
fn a_case_alias_of_the_source_is_refused_on_a_case_insensitive_file_system() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("probe.txt"), "x").unwrap();
    let insensitive = dir.path().join("PROBE.TXT").exists();
    fs::remove_file(dir.path().join("probe.txt")).unwrap();
    if !insensitive {
        eprintln!("skipped: the temp dir file system is case-sensitive");
        return;
    }
    let s = rows_session(&dir, 3);
    let before = fs::read(s.source_path()).unwrap();
    let alias = dir.path().join("T.PARQUET");
    let m = io_message(run(&s, Format::Csv, &alias, true));
    assert!(m.contains("open file"), "{m}");
    assert_eq!(fs::read(s.source_path()).unwrap(), before);
    assert!(others(dir.path()).is_empty(), "{:?}", others(dir.path()));
}

/// Plants `entry` at the temp path of request 7 with `plant`, then checks the
/// export fails, leaves the entry and `victim` alone and writes no target.
fn planted_temp_is_left_alone(plant: impl FnOnce(&Path, &Path)) {
    let dir = tempfile::tempdir().unwrap();
    let s = rows_session(&dir, 3);
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, "precious").unwrap();
    let tmp = dir.path().join(temp_file_name(7));
    plant(&tmp, &victim);
    let target = dir.path().join("out.csv");
    let m = io_message(run(&s, Format::Csv, &target, false));
    assert!(
        m.contains(&tmp.display().to_string()),
        "names the temp path: {m}"
    );
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert!(
        fs::symlink_metadata(&tmp).is_ok(),
        "the guard must not delete an entry it did not create"
    );
    assert!(!target.exists());
}

#[test]
fn a_stale_temp_file_is_an_error_naming_it_and_is_kept() {
    planted_temp_is_left_alone(|tmp, _| fs::write(tmp, "stale").unwrap());
}

#[cfg(unix)]
#[test]
fn a_symlink_planted_at_the_temp_path_is_never_followed() {
    planted_temp_is_left_alone(|tmp, victim| std::os::unix::fs::symlink(victim, tmp).unwrap());
}
