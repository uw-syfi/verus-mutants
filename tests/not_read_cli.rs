//! Which files a vacuity selection reads, and what `--select-only` leaves alone, through the real binary: nothing is built.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A workspace whose crate `app` has this file beside a `lib.rs` that names it and has one probe.
fn workspace(file: &str, text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write(root, "app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[package.metadata.verus]\nverify = true\n");
    write(
        root,
        "app/src/lib.rs",
        &format!(
            "pub mod {file};\nverus! {{\nproof fn two(x: int)\n    requires x > 2,\n{{\n}}\n}}\n"
        ),
    );
    write(root, &format!("app/src/{file}.rs"), text);
    dir
}

fn select(root: &Path, file: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args([
            "verus-mutants",
            "run",
            "--automatic-only",
            "--operator",
            "vacuous-requires",
            "--select-only",
            "--file",
            &format!("app/src/{file}.rs"),
            "--manifest-path",
        ])
        .arg(root)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Plain Rust may name a field or a variable as Verus names a mode: the file is Rust, and its `verus!` has a probe.
#[test]
fn a_file_with_a_verus_word_for_a_name_is_read() {
    let dir = workspace(
        "graph",
        "pub struct Graph {\n    exec: u64,\n}\n\nimpl Graph {\n    pub fn open(&self) -> u64 {\n        let exec = self.exec;\n        exec\n    }\n}\n\nverus! {\nproof fn one(x: int)\n    requires x > 1,\n{\n}\n}\n",
    );
    let output = select(dir.path(), "graph");
    let (said, errors) = (text(&output.stdout), text(&output.stderr));
    assert!(output.status.success(), "{errors}");
    assert_eq!(said.trim(), "1 mutant(s) selected, none run", "{errors}");
    assert!(!errors.contains("not read"), "{errors}");
}

/// Neither text parses in any way: its place is said. A question about another file does not read it.
#[test]
fn a_file_that_does_not_parse_is_named() {
    for (source, place) in [
        (
            "verus! {\nproof fn one(x: int)\n    requires x > > 1,\n{\n}\n}\n",
            "line 3, ",
        ),
        ("fn a() -> {\n}\n\nverus! {\n}\n", "line 1, "),
    ] {
        let dir = workspace("broken", source);
        let output = select(dir.path(), "broken");
        let errors = text(&output.stderr);
        assert!(output.status.success(), "{errors}");
        assert!(
            errors
                .lines()
                .any(|l| l.starts_with(&format!("warning: not read: app/src/broken.rs: {place}"))),
            "{errors}"
        );
        assert_eq!(
            text(&output.stdout).trim(),
            "no mutants in the selected packages, files or diff"
        );
        let other = select(dir.path(), "lib");
        assert!(other.status.success());
        assert_eq!(text(&other.stdout).trim(), "1 mutant(s) selected, none run");
        assert!(!text(&other.stderr).contains("not read"));
    }
}

/// A question about the selection leaves the last run's verdicts where they stand, and makes no folder.
#[test]
fn select_only_writes_nothing() {
    let dir = workspace("empty", "pub fn f() {}\n");
    let output = select(dir.path(), "empty");
    assert_eq!(
        text(&output.stdout).trim(),
        "no mutants in the selected packages, files or diff",
        "{}",
        text(&output.stderr)
    );
    assert!(!dir.path().join("target").exists());
    let summary = "target/verus-mutants/summary.json";
    write(dir.path(), summary, "an earlier run's");
    assert!(select(dir.path(), "empty").status.success());
    assert_eq!(
        fs::read_to_string(dir.path().join(summary)).unwrap(),
        "an earlier run's"
    );
}
