//! Shared golden-file check for the determinism gates. A gate compares what the code produces
//! TODAY against a reference committed in `tests/testdata/`, and it only protects anything if a
//! missing or divergent reference is a FAILURE. Rewriting the reference is therefore an explicit
//! act: run the tests with `TW_BLESS=1`, review the diff, commit it.

use std::fs;
use std::path::{Path, PathBuf};

/// The environment variable that authorises (re)writing a reference file.
pub const BLESS_VAR: &str = "TW_BLESS";

/// Path of a reference file under this crate's `tests/testdata/`.
pub fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/testdata")
        .join(name)
}

fn blessing() -> bool {
    std::env::var(BLESS_VAR).is_ok_and(|v| v == "1")
}

/// Asserts that `current` matches the reference at `path` (surrounding whitespace ignored).
///
/// - Reference present and equal: pass.
/// - `TW_BLESS=1`: write `current` as the reference (creating or replacing it) and pass.
/// - Otherwise, reference missing or different: FAIL. A gate that silently bootstrapped itself
///   would pass on a checkout that lost the file, and would write into the source tree (which a
///   read-only CI cannot do anyway).
pub fn check_or_bless(path: &Path, current: &str, what: &str) {
    if blessing() {
        fs::create_dir_all(path.parent().expect("reference path has a parent"))
            .expect("create testdata directory");
        fs::write(path, current).expect("write reference file");
        eprintln!(
            "{BLESS_VAR}=1: wrote {what} reference to {}",
            path.display()
        );
        return;
    }
    match fs::read_to_string(path) {
        Ok(reference) => assert_eq!(
            current.trim(),
            reference.trim(),
            "{what} diverged from the committed reference ({}). If the change is intentional, \
             re-run with {BLESS_VAR}=1 to rewrite it, review the diff and commit it.",
            path.display()
        ),
        Err(e) => panic!(
            "{what} reference {} is missing or unreadable ({e}). The gate refuses to bootstrap \
             itself: run with {BLESS_VAR}=1 to create it, then commit it.",
            path.display()
        ),
    }
}
