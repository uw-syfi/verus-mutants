//! `list --manual-only` through the real binary: the fast anchor check. It
//! reads each manual mutant's file and refuses one whose replace text does not
//! occur the expected number of times, with no build (no toolchain needed).

use std::fs;
use std::path::Path;
use std::process::Command;

/// A one-package workspace with one manual mutant on `app/src/lib.rs`.
fn project(lib: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nmut-a = []\n",
    )
    .unwrap();
    fs::write(root.join("app/src/lib.rs"), lib).unwrap();
    fs::write(
        root.join(".verus-mutants.toml"),
        "[planted_features]\nprefix = \"mut-\"\n\n[[manual_mutant]]\nid = \"M-halt\"\nfile = \"app/src/lib.rs\"\n\
         replace = \"if halted {\"\nwith = \"if false {\"\n[manual_mutant.oracle]\nkind = \"test\"\n\
         command = [\"true\"]\n",
    )
    .unwrap();
    dir
}

fn list(root: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .arg("verus-mutants")
        .arg("list")
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), out)
}

const ONCE: &str =
    "pub fn f(halted: bool) -> u8 {\n    if halted {\n        return 1;\n    }\n    0\n}\n";

#[test]
fn list_manual_only_names_only_the_manual_mutants() {
    let project = project(ONCE);
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(ok, "{out}");
    assert!(out.contains("M-halt"), "{out}");
    assert!(!out.contains("PF-app.mut-a"), "{out}");
    assert!(out.contains("1 mutants"), "{out}");
}

#[test]
fn a_replace_text_that_no_longer_occurs_is_refused() {
    // Negative control: the code moved under the mutant (the check was split).
    let project = project(&ONCE.replace("if halted {", "if halted || false {"));
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok, "{out}");
    assert!(
        out.contains("manual mutant M-halt expected 1 occurrence(s), found 0"),
        "{out}"
    );
}

#[test]
fn a_replace_text_that_occurs_twice_is_refused() {
    // Negative control: the anchor is no longer unique.
    let project = project(&format!(
        "{ONCE}pub fn g(halted: bool) {{\n    if halted {{\n    }}\n}}\n"
    ));
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok, "{out}");
    assert!(
        out.contains("manual mutant M-halt expected 1 occurrence(s), found 2"),
        "{out}"
    );
}

#[test]
fn manual_only_conflicts_with_planted_only() {
    let project = project(ONCE);
    let (ok, out) = list(project.path(), &["--manual-only", "--planted-only"]);
    assert!(!ok, "{out}");
}
