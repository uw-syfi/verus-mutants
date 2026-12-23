//! `list --manual-only` through the real binary: the fast anchor check. It
//! reads each manual mutant's file and refuses one whose replace text does not
//! occur the expected number of times, with no build (no toolchain needed).

use std::fs;
use std::path::Path;
use std::process::Command;

/// A one-package workspace with one manual mutant on `app/src/lib.rs`.
fn project(lib: &str) -> tempfile::TempDir {
    project_with(lib, "")
}

/// The same workspace with `extra` appended to the manual mutant (keys of
/// `[[manual_mutant]]`, before its oracle) and `oracle` replacing its oracle.
fn project_with(lib: &str, extra: &str) -> tempfile::TempDir {
    project_full(lib, extra, "kind = \"test\"\ncommand = [\"true\"]\n")
}

fn project_full(lib: &str, extra: &str, oracle: &str) -> tempfile::TempDir {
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
        format!(
            "[planted_features]\nprefix = \"mut-\"\n\n[[manual_mutant]]\nid = \"M-halt\"\nfile = \"app/src/lib.rs\"\n\
         replace = \"if halted {{\"\nwith = \"if false {{\"\n{extra}[manual_mutant.oracle]\n{oracle}"
        ),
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

#[test]
fn a_replace_text_matches_across_line_breaks_and_comments() {
    // The find text is one line; rustfmt and a comment split it in the file.
    let split = "pub fn f(halted: bool) -> u8 {\n    if halted\n        // why\n    {\n        return 1;\n    }\n    0\n}\n";
    let project = project(split);
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(ok, "{out}");
    assert!(out.contains("M-halt"), "{out}");
}

#[test]
fn fn_confines_the_match_to_that_function() {
    let two = format!("{ONCE}pub fn g(halted: bool) {{\n    if halted {{\n    }}\n}}\n");
    // The same text in f and in g: naming g picks its one occurrence.
    let project = project_with(&two, "fn = \"g\"\n");
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(ok, "{out}");
    // Negative control: the text occurs only outside the named function.
    let elsewhere = format!("{ONCE}pub fn g() {{}}\n");
    let project = project_with(&elsewhere, "fn = \"app/src/lib.rs::g\"\n");
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok, "{out}");
    assert!(
        out.contains(
            "manual mutant M-halt expected 1 occurrence(s) in fn g, found 0; outside it at line 2"
        ),
        "{out}"
    );
    let project = project_with(ONCE, "fn = \"missing\"\n");
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(
        !ok && out.contains("names fn missing: no function `missing`"),
        "{out}"
    );
    let project = project_with(ONCE, "fn = \"app/src/other.rs::f\"\n");
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok && out.contains("names another file"), "{out}");
}

#[test]
fn expect_is_checked_before_any_build() {
    let verus = |expect: &str| format!("kind = \"verus\"\nexpect = \"{expect}\"\n");
    let project = project_full(ONCE, "", &verus("app/src/lib.rs::f"));
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(ok, "{out}");
    // Negative controls: a site naming no function, a site that is not
    // path.rs::function, an expect on a test oracle, and a misspelled key.
    let project = project_full(ONCE, "", &verus("app/src/lib.rs::nowhere"));
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok && out.contains("no function `nowhere`"), "{out}");
    let project = project_full(ONCE, "", &verus("f"));
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok && out.contains("is not path.rs::function"), "{out}");
    let project = project_full(
        ONCE,
        "",
        "kind = \"test\"\nexpect = \"app/src/lib.rs::f\"\ncommand = [\"true\"]\n",
    );
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(
        !ok && out.contains("expect needs oracle kind = \"verus\""),
        "{out}"
    );
    let project = project_full(
        ONCE,
        "",
        "kind = \"verus\"\nexpcet = \"app/src/lib.rs::f\"\n",
    );
    let (ok, out) = list(project.path(), &["--manual-only"]);
    assert!(!ok && out.contains("unknown field `expcet`"), "{out}");
}
