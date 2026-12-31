//! `run --operator` through the real binary, with no toolchain: an operator
//! that finds mutants somewhere in the workspace is known, so a package or a
//! file where it finds none is an empty selection (`no mutants in the selected
//! files or diff`, success), while a name no package yields is refused.

use std::fs;
use std::path::Path;
use std::process::Command;

/// Package `lemmas` has a proof fn with a requires and a body (one vacuity
/// probe); package `trusted` has a requires only on a function that Verus is told not to read.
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
        "[workspace]\nmembers = [\"lemmas\", \"trusted\"]\nresolver = \"2\"\n",
    );
    for p in ["lemmas", "trusted"] {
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
        "trusted/src/lib.rs",
        "use vstd::prelude::*;\nverus! {\n#[verifier::external_body]\n\
         pub fn put(at: usize)\n    requires at < 3,\n{\n}\n} // verus!\n",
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
            "trusted",
            "--file",
            "trusted/src/lib.rs",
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
            "trusted",
            "--file",
            "trusted/src/lib.rs",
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
    // `trusted` has no exec body to mutate and no vacuity probe: selecting it alone passes.
    let project = project();
    let (ok, out) = run(project.path(), &["--automatic-only", "-p", "trusted"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("no mutants in the selected packages, files or diff"),
        "{out}"
    );
}

/// The edits of a package are looked for in it alone: a file of another one that does not parse is not its business. A
/// name that no operator has is refused as before.
#[test]
fn the_edits_of_a_package_are_looked_for_in_it_alone() {
    let project = project();
    fs::write(
        project.path().join("lemmas/src/lib.rs"),
        "use vstd::prelude::*;\nverus! {\nfn f(x: u32) -> u32 {\n    if x < 3 { 1 } else { 2 }\n}\n} // verus!\n",
    )
    .unwrap();
    fs::write(
        project.path().join("trusted/src/lib.rs"),
        "verus! {\n}\nfn a() -> {\n}\n",
    )
    .unwrap();
    let select = |args: &[&str]| {
        let all = [&["--automatic-only", "--select-only"], args].concat();
        run(project.path(), &all)
    };
    let (ok, alone) = select(&["-p", "lemmas"]);
    assert!(ok && !alone.contains("not read"), "{alone}");
    let (ok, all) = select(&[]);
    assert!(ok && all.contains("not read: trusted/src/lib.rs"), "{all}");
    let count = |said: &str| {
        let line = said.lines().find(|l| l.contains(" selected, none run"));
        line.expect("a count").to_owned()
    };
    assert_eq!(count(&alone), count(&all), "the other package has no edit");
    let (ok, said) = select(&["-p", "lemmas", "--operator", "no-such"]);
    assert!(!ok && said.contains("no-such"), "{said}");
}

/// An operator that finds its edits in another package alone is known: for this one it is an empty selection, not a
/// name that nobody has.
#[test]
fn an_operator_that_another_package_has_is_known() {
    let project = project();
    fs::write(
        project.path().join("lemmas/src/lib.rs"),
        "use vstd::prelude::*;\nverus! {\nfn f(x: u32) -> u32 {\n    if x < 3 { 1 } else { 2 }\n}\n} // verus!\n",
    )
    .unwrap();
    let select = |package: &str| {
        let operator = "replace-relational-operator";
        run(
            project.path(),
            &[
                "--automatic-only",
                "--select-only",
                "--operator",
                operator,
                "-p",
                package,
            ],
        )
    };
    let (ok, said) = select("lemmas");
    assert!(ok && said.contains(" selected, none run"), "{said}");
    let (ok, said) = select("trusted");
    assert!(
        ok && said.contains("no mutants in the selected packages, files or diff"),
        "{said}"
    );
}
