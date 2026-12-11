//! Mutation test: flip, zero, fill and truncate bytes of every fixture and
//! check the reader returns a typed error or succeeds, never panics or hangs.
//!
//! `BDFV_FUZZ_ITERS` sets mutations per fixture (default 40). The heavy
//! variant, `mutation_heavy`, is `#[ignore]` and runs 2,000 per fixture.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::limits::PAGE_BUDGET_BYTES;
use bdfv_sidecar::session::Session;
use bdfv_sidecar::sort::Dir;
use bdfv_sidecar::testsupport::{fixture, Rng, ALL};

const LIMIT: Duration = Duration::from_secs(30);

fn mutate(src: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut b = src.to_vec();
    match rng.below(5) {
        0 => b.truncate(rng.below(b.len())),
        1 => {
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
        }
        2 => {
            let i = rng.below(b.len());
            let n = (1 + rng.below(16)).min(b.len() - i);
            b[i..i + n].fill(0);
        }
        3 => {
            let i = rng.below(b.len());
            let n = (1 + rng.below(16)).min(b.len() - i);
            b[i..i + n].fill(0xFF);
        }
        _ => {
            // Damage the tail (footer / last block) specifically.
            let n = b.len().min(64);
            let i = b.len() - 1 - rng.below(n);
            b[i] = rng.next_u64() as u8;
        }
    }
    b
}

/// Opens, pages, sorts every column and loads everything. Any typed error is fine.
fn exercise(path: &Path) -> Result<(), ViewerError> {
    let never = AtomicBool::new(false);
    let mut s = Session::open(path, 5_000, &never)?;
    let _ = s.try_page(0, 100, PAGE_BUDGET_BYTES);
    for (name, _) in s.info().columns {
        s.sort(Some((&name, Dir::Asc)))?;
        let _ = s.try_page(0, 100, PAGE_BUDGET_BYTES);
        s.sort(Some((&name, Dir::Desc)))?;
        let _ = s.try_page(3, 100, PAGE_BUDGET_BYTES);
    }
    s.sort(None)?;
    s.load_all(100_000, &never)?;
    let _ = s.try_page(0, 100, PAGE_BUDGET_BYTES);
    Ok(())
}

fn run_case(path: std::path::PathBuf) -> Result<(), ViewerError> {
    let (tx, rx) = mpsc::channel();
    let h = std::thread::spawn(move || {
        let _ = tx.send(exercise(&path));
    });
    match rx.recv_timeout(LIMIT) {
        Ok(r) => {
            h.join().expect("worker panicked");
            r
        }
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("no result within {LIMIT:?}: hang"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let e = h.join().expect_err("worker ended without a result");
            panic!("reader panicked: {e:?}");
        }
    }
}

/// Mutates every fixture `iters` times. Returns how many cases succeeded and,
/// per `(extension, error kind)`, how many failed with that typed error.
fn mutate_all(iters: usize) -> (usize, BTreeMap<(String, &'static str), usize>) {
    let dir = tempfile::tempdir().unwrap();
    // The last input is kept here so a panic or hang can be reproduced; the
    // directory is removed when the run succeeds.
    let repro = std::env::temp_dir().join(format!("bdfv-mut-{}", std::process::id()));
    std::fs::create_dir_all(&repro).unwrap();
    let (mut ok, mut errs) = (0, BTreeMap::new());
    for (n, name) in ALL.iter().enumerate() {
        let src = std::fs::read(fixture(name)).unwrap();
        let ext = Path::new(name).extension().unwrap().to_str().unwrap();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((n as u64 + 1) * 0x1234_5679));
        for i in 0..iters {
            let bytes = mutate(&src, &mut rng);
            let path = dir.path().join(format!("m.{ext}"));
            std::fs::write(&path, &bytes).unwrap();
            std::fs::write(repro.join(format!("last.{ext}")), &bytes).unwrap();
            match run_case(path.clone()) {
                Ok(()) => ok += 1,
                Err(ViewerError::Cancelled) => panic!("{name} #{i}: spurious Cancelled"),
                Err(e) => *errs.entry((ext.to_string(), e.kind())).or_insert(0) += 1,
            }
        }
    }
    let _ = std::fs::remove_dir_all(&repro);
    (ok, errs)
}

#[test]
fn mutated_fixtures_give_typed_errors_never_panics_or_hangs() {
    let iters = std::env::var("BDFV_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let (ok, errs) = mutate_all(iters);
    eprintln!("mutation: {ok} succeeded, errors {errs:?}");
    // Damage must be detected as a typed `corrupt` in both formats, not only
    // somewhere overall.
    for ext in ["parquet", "avro"] {
        let corrupt = errs
            .get(&(ext.to_string(), "corrupt"))
            .copied()
            .unwrap_or(0);
        assert!(
            corrupt > 0,
            "no {ext} mutation was reported as corrupt: {errs:?}"
        );
    }
}

#[test]
#[ignore = "2,000 mutations per fixture; run with --ignored"]
fn mutation_heavy() {
    let (ok, errs) = mutate_all(2_000);
    eprintln!("heavy mutation: {ok} succeeded, errors {errs:?}");
}

#[test]
fn every_truncation_of_small_fixtures_is_a_typed_error_or_success() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "flat.parquet",
        "flat.avro",
        "nullable.avro",
        "logical.parquet",
    ] {
        let src = std::fs::read(fixture(name)).unwrap();
        let ext = Path::new(name).extension().unwrap().to_str().unwrap();
        for len in (0..src.len()).step_by(7) {
            let path = dir.path().join(format!("t.{ext}"));
            std::fs::write(&path, &src[..len]).unwrap();
            let r = run_case(path);
            assert!(
                !matches!(r, Err(ViewerError::Cancelled)),
                "{name} cut at {len}"
            );
        }
    }
}

/// Regression: a flipped bit in the footer of logical.parquet made the
/// parquet crate panic ("column start and length should not be negative").
/// The reader now reports `Corrupt` instead of unwinding.
#[test]
fn parquet_footer_that_makes_the_decoder_panic_is_corrupt() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/negative-column-offset.parquet");
    let r = run_case(p);
    assert!(matches!(r, Err(ViewerError::Corrupt(_))), "{r:?}");
}

#[test]
fn guard_turns_a_panic_into_corrupt() {
    let r: Result<(), _> = bdfv_sidecar::reader::guard(|| panic!("boom"));
    match r {
        Err(ViewerError::Corrupt(m)) => assert!(m.contains("boom"), "{m}"),
        other => panic!("{other:?}"),
    }
    let r: Result<(), _> = bdfv_sidecar::reader::guard(|| std::panic::panic_any(7u8));
    assert!(matches!(r, Err(ViewerError::Corrupt(_))));
    assert_eq!(bdfv_sidecar::reader::guard(|| Ok(5)), Ok(5));
}

#[test]
fn panic_payloads_are_described() {
    use bdfv_sidecar::reader::panic_message;
    assert_eq!(panic_message(&"static text"), "static text");
    assert_eq!(panic_message(&String::from("owned")), "owned");
    assert_eq!(panic_message(&7u8), "unexpected failure");
}

/// The caught panic is logged on stderr (never stdout) and the reply is `corrupt`.
#[test]
fn a_caught_decoder_panic_is_logged_to_stderr() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/negative-column-offset.parquet");
    let mut child = Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let line = serde_json::json!({"id": 1, "cmd": "open", "path": p.to_str().unwrap()});
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("reader panicked, reporting corrupt"),
        "{stderr}"
    );
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout[5..]).unwrap();
    assert_eq!(reply["error"]["kind"], "corrupt", "{reply}");
}
