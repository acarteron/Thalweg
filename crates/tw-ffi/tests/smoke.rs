//! Runs `smoke.c` under `cargo test`: the only test that calls the ABI from an actual C compiler,
//! against the public header and the STATIC library, the way a host does.
//!
//! No build script and no `cc` crate: cargo already builds `libtw_ffi.a` for this test, because
//! `staticlib` is one of the crate types of the library this test depends on, and it writes it
//! into `deps/`, the directory this test binary lives in. So the archive is always the one built
//! from the current sources, for the current profile and target directory. All that is left is to
//! find a C compiler; without one the test says so and passes, since the Rust tests still cover
//! the logic.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The first C compiler that answers: `$CC` if set, else `cc`, `clang`, `gcc`.
fn c_compiler() -> Option<String> {
    let candidates = std::env::var("CC")
        .ok()
        .into_iter()
        .chain(["cc", "clang", "gcc"].map(String::from));
    candidates.into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// `target/<profile>/deps/`, where this binary (`smoke-<hash>`) and the library's artifacts live.
fn deps_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("chemin du binaire de test");
    exe.parent()
        .expect("le binaire de test vit dans <profil>/deps")
        .to_path_buf()
}

#[test]
fn smoke_c_passes_against_the_static_library() {
    // Les bibliotheques systeme que la std de Rust tire dans une archive statique, par plateforme.
    let system_libs: &[&str] = if cfg!(target_os = "linux") {
        &["-lm", "-ldl", "-lpthread"]
    } else if cfg!(target_os = "macos") {
        &["-lm"]
    } else {
        println!("smoke.c: plateforme sans recette d'edition de liens, test saute");
        return;
    };
    let Some(cc) = c_compiler() else {
        println!("smoke.c: aucun compilateur C (CC, cc, clang, gcc), test saute");
        return;
    };

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let archive = deps_dir().join("libtw_ffi.a");
    assert!(
        archive.is_file(),
        "cargo aurait du construire {} avec la bibliotheque",
        archive.display()
    );
    let exe = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tw_ffi_smoke");

    // -std=c11: the header's layout assertions are only compiled from C11 on, and they are half
    // of what this test is for.
    let build = Command::new(&cc)
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg(manifest.join("tests/smoke.c"))
        .arg("-I")
        .arg(manifest.join("include"))
        .arg(&archive)
        .args(system_libs)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("lancement du compilateur C");
    assert!(
        build.status.success(),
        "smoke.c ne compile pas avec {cc}:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&exe).output().expect("lancement de smoke");
    let stdout = String::from_utf8_lossy(&run.stdout);
    println!("{stdout}");
    assert!(
        run.status.success(),
        "smoke.c a echoue:\n{stdout}\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}
