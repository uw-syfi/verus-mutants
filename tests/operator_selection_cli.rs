//! `run --operator` through the real binary, with no toolchain: an operator
//! that finds mutants somewhere in the workspace is known, so a package or a
//! file where it finds none is an empty selection (`no mutants in the selected
//! files or diff`, success), while a name no package yields is refused.

use std::fs;
use std::path::Path;
use std::process::Command;

/// Package `lemmas` has a proof fn with a requires and a body (one vacuity
/// probe); package `traits` has a requires only on a bodiless trait method.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"lemmas\", \"traits\"]\nresolver = \"2\"\n",
    );
    for p in ["lemmas", "traits"] {
        write(
            &format!("{p}/Cargo.toml"),
            &format!("[package]\nname = \"{p}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
    }
    write(
        "lemmas/src/lib.rs",
        "use vstd::prelude::*;\nverus! {\nproof fn lemma_a(x: nat)\n    requires x < 3,\n{\n}\n} // verus!\n",
    );
    write(
        "traits/src/lib.rs",
        "use vstd::prelude::*;\nverus! {\npub trait Store {\n    spec fn len(&self) -> nat;\n    \
         fn put(&mut self, at: usize)\n        requires at < old(self).len(),\n    ;\n}\n} // verus!\n",
    );
    write(
        ".verus-mutants.toml",
        "[planted_features]\nprefix = \"mut-\"\n",
    );
    dir
}

fn run(root: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .arg("verus-mutants")
        .arg("run")
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), out)
}

#[test]
fn a_known_operator_with_no_mutant_in_the_selected_file_is_an_empty_selection() {
    let project = project();
    let (ok, out) = run(
        project.path(),
        &[
            "--automatic-only",
            "--operator",
            "vacuous-requires",
            "-p",
            "traits",
            "--file",
            "traits/src/lib.rs",
        ],
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("no mutants in the selected packages, files or diff"),
        "{out}"
    );
}

#[test]
fn an_operator_no_package_yields_is_refused() {
    let project = project();
    let (ok, out) = run(
        project.path(),
        &[
            "--automatic-only",
            "--operator",
            "vacuous-requirez",
            "-p",
            "traits",
            "--file",
            "traits/src/lib.rs",
        ],
    );
    assert!(!ok, "{out}");
    assert!(
        out.contains("selected automatic operators were not found: [\"vacuous-requirez\"]"),
        "{out}"
    );
}

#[test]
fn a_package_with_no_mutant_is_an_empty_selection() {
    // `traits` has no exec body to mutate and no vacuity probe: selecting it alone passes.
    let project = project();
    let (ok, out) = run(project.path(), &["--automatic-only", "-p", "traits"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("no mutants in the selected packages, files or diff"),
        "{out}"
    );
}
