//! What `list` takes for a planted control and what it refuses, through the real binary on a small workspace.

use std::fs;
use std::path::Path;
use std::process::Command;

const ONE: &str = "#[cfg(all(feature = \"mutant\", verus_mutant = \"mut-one\"))]\npub fn f() {}\n";
const APP: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nmutant = []\n";
const BASE: &str = "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// `app` has the control `mut-one` in a module, with its file; `base` has none.
fn workspace(changes: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut files = vec![
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"base\"]\nresolver = \"2\"\n",
        ),
        ("app/Cargo.toml", APP),
        ("app/src/lib.rs", "pub mod a;\n"),
        ("app/src/a.rs", ONE),
        ("base/Cargo.toml", BASE),
        ("base/src/lib.rs", "pub fn f() {}\n"),
        (
            ".verus-mutants.toml",
            "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n",
        ),
        (
            "controls.d/PF-app.mut-one.toml",
            "[planted_features.expect]\n\"PF-app.mut-one\" = \"app/src/a.rs::f\"\n",
        ),
    ];
    for (file, text) in changes {
        files.retain(|(name, _)| name != file);
        files.push((file, text));
    }
    for (file, text) in files.iter().filter(|(_, text)| !text.is_empty()) {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    dir
}

fn list(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "list", "--planted-only"])
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// What `list` says of the workspace with `changes`; it must refuse it.
fn refused(changes: &[(&str, &str)]) -> String {
    let dir = workspace(changes);
    let (ok, stdout, stderr) = list(dir.path(), &["--json"]);
    assert!(!ok && stdout.is_empty(), "{changes:?}: {stdout}{stderr}");
    stderr
}

/// `list` checks the entries of `vacuity_before_reveals`, although it lists no vacuity probe: also with `--planted-only`
/// and with `--manual-only`, the two forms a project's checks call.
#[test]
fn a_stale_entry_of_the_reveal_list_is_refused_by_the_command() {
    let lemma = "verus! {\nproof fn lemma_r(x: nat)\n    requires p(x),\n{\n    reveal(p);\n}\n}\n";
    let config = |file: &str| {
        format!(
            "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n\
             [verification]\nvacuity_before_reveals = [\"base/src/{file}.rs::lemma_r\"]\n"
        )
    };
    let run = |file: &str, form: &str| {
        let config = config(file);
        let dir = workspace(&[
            ("base/src/lib.rs", "pub mod old;\npub mod new;\n"),
            ("base/src/old.rs", "pub fn stays() {}\n"),
            ("base/src/new.rs", lemma),
            (".verus-mutants.toml", &config),
        ]);
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
            .args(["verus-mutants", "list", form, "--manifest-path"])
            .arg(dir.path())
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    for form in ["--planted-only", "--manual-only"] {
        let (ok, stderr) = run("new", form);
        assert!(ok, "{form}: {stderr}");
        let (ok, stderr) = run("old", form);
        assert!(
            !ok && stderr.contains("base/src/old.rs::lemma_r"),
            "{form}: {stderr}"
        );
    }
}

/// The fields llm-eq reads (`plain_check.rs`, `mutate_shard.py`, `main_verus_plan.py`), and the command.
#[test]
fn the_json_of_a_control() {
    let dir = workspace(&[]);
    let (ok, stdout, stderr) = list(dir.path(), &["--json"]);
    assert!(ok, "{stderr}");
    let listed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let [control] = listed.as_array().unwrap().as_slice() else {
        panic!("{stdout}");
    };
    for (field, value) in [
        ("id", "PF-app.mut-one"),
        ("campaign", "planted"),
        ("operator", "planted-feature"),
        ("package", "app"),
        ("file", "app/Cargo.toml"),
        ("original", ""),
        ("replacement", "mut-one"),
    ] {
        assert_eq!(control[field], value, "{field}");
    }
    let oracle = &control["oracle"];
    assert_eq!(oracle["expected_pattern"], "app/src/a.rs::f");
    assert_eq!(oracle["refused_by"], "proof");
    let command = [
        "cargo",
        "verus",
        "build",
        "-p",
        "{package}",
        "--features",
        "mutant",
        "--",
        "--cfg",
        "verus_mutant=\"{control}\"",
    ];
    assert_eq!(oracle["command"], serde_json::json!(command));
}

/// A project's own `cfg_key`: its controls are read and asked for by that name, and without the key none is found, which
/// the entry of the lost control reports.
#[test]
fn a_project_names_its_own_cfg() {
    let source = ONE.replace("verus_mutant", "own_mut");
    let config =
        "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n";
    let keyed = format!("{config}cfg_key = \"own_mut\"\n");
    let dir = workspace(&[("app/src/a.rs", &source), (".verus-mutants.toml", &keyed)]);
    let (ok, stdout, stderr) = list(dir.path(), &["--json"]);
    assert!(ok, "{stderr}");
    let controls: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let controls = controls.as_array().unwrap();
    assert_eq!(controls.len(), 1);
    let command = controls[0]["oracle"]["command"].as_array().unwrap();
    assert_eq!(command.last().unwrap(), "own_mut=\"{control}\"");

    let dir = workspace(&[("app/src/a.rs", &source), (".verus-mutants.toml", config)]);
    let (ok, stdout, stderr) = list(dir.path(), &[]);
    assert!(!ok && stderr.contains("PF-app.mut-one"), "{stdout}{stderr}");
}

/// Comments, strings, other cfgs, build output and other packages' files are no use of the cfg; several places of one
/// name are one control.
#[test]
fn what_does_not_count() {
    let dir = workspace(&[
        ("app/src/lib.rs", "//! `#[cfg(verus_mutant)]`\npub mod a;\npub mod b;\n#[cfg(not(verus_mutant_check))] const S: &str = \"verus_mutant\";\n"),
        ("app/src/b.rs", "#[cfg(not(all(feature = \"mutant\", verus_mutant = \"mut-one\")))]\npub fn f() {}\n"),
        ("app/tests/t.rs", "// verus_mutant\nconst S: &str = \"verus_mutant\";\n"),
        ("app/target/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n"),
        ("app/target/debug/build/x.rs", "#[cfg(verus_mutant)] fn f() {}\n"),
        ("app/nested/Cargo.toml", "[package]\nname = \"nested\"\nversion = \"0.1.0\"\n[workspace]\n"),
        ("app/nested/src/lib.rs", "#[cfg(verus_mutant)] fn f() {}\n"),
    ]);
    let (ok, stdout, stderr) = list(dir.path(), &[]);
    assert!(ok && stdout.contains("1 mutants"), "{stdout}{stderr}");
}

#[test]
fn another_form_is_refused_at_its_line() {
    for (attribute, why) in [
        ("#[cfg(verus_mutant)]", "has no value"),
        (
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"no-prefix\"))]",
            "names no control",
        ),
        (
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"\"))]",
            "names no control",
        ),
        (
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"mut_x\"))]",
            "names no control",
        ),
        ("#[cfg(verus_mutant = \"mut-one\")]", "must be written all("),
        (
            "#[cfg(not(verus_mutant = \"mut-one\"))]",
            "must be written all(",
        ),
        (
            "#[cfg(any(feature = \"mutant\", verus_mutant = \"mut-one\"))]",
            "must be written all(",
        ),
        (
            "#[cfg_attr(verus_mutant = \"mut-one\", inline)]",
            "must be written all(",
        ),
        (
            "const _: bool = cfg!(verus_mutant = \"mut-one\");",
            "must be written all(",
        ),
    ] {
        let said = refused(&[(
            "app/src/a.rs",
            &format!("{ONE}{attribute}\npub fn g() {{}}\n"),
        )]);
        assert!(said.contains("app/src/a.rs:3: `verus_mutant` "), "{said}");
        assert!(said.contains(why), "{attribute}: {said}");
    }
}

/// No control run compiles a test, an example, a benchmark, a binary or a file nobody mounts.
#[test]
fn a_control_outside_the_library_is_refused() {
    for file in [
        "app/tests/t.rs",
        "app/examples/e.rs",
        "app/benches/b.rs",
        "app/src/main.rs",
        "app/src/stray.rs",
    ] {
        let said = refused(&[(file, &format!("{ONE}fn main() {{}}\n"))]);
        let want = format!("{file}:1: a control outside the library of app");
        assert!(said.contains(&want), "{said}");
    }
}

#[test]
fn a_control_in_a_package_without_the_switch_is_refused() {
    let said = refused(&[("base/src/lib.rs", ONE)]);
    assert!(
        said.contains("base/src/lib.rs:1: a control, but package base has no `mutant = []`"),
        "{said}"
    );
    // The switch may turn nothing else on.
    let more = APP.replace("mutant = []", "std = []\nmutant = [\"std\"]");
    let said = refused(&[("app/Cargo.toml", &more)]);
    assert!(said.contains("package app has no `mutant = []`"), "{said}");
}

#[test]
fn a_name_and_its_file_come_together() {
    let two = ONE.replace("mut-one", "mut-two");
    let said = refused(&[("app/src/a.rs", &format!("{ONE}{two}"))]);
    assert!(
        said.contains("planted control PF-app.mut-two has no expect entry")
            && said.contains("controls.d/PF-app.mut-two.toml is missing"),
        "{said}"
    );
    let said = refused(&[("app/src/a.rs", "pub fn f() {}\n")]);
    assert!(
        said.contains("expect entry PF-app.mut-one names no planted control")
            && said.contains("(controls.d/PF-app.mut-one.toml)"),
        "{said}"
    );
    // The name is in the source, but in another crate's.
    let said = refused(&[
        ("app/src/a.rs", "pub fn f() {}\n"),
        ("base/src/lib.rs", ONE),
        (
            "base/Cargo.toml",
            &format!("{BASE}[features]\nmutant = []\n"),
        ),
    ]);
    assert!(
        said.contains("expect entry PF-app.mut-one names no planted control")
            && said.contains("planted control PF-base.mut-one has no expect entry"),
        "{said}"
    );
}

/// A Cargo feature of the older form is no control.
#[test]
fn a_cargo_feature_is_no_control() {
    let manifest = APP.replace("mutant = []", "mutant = []\nmut-old = []");
    let dir = workspace(&[("app/Cargo.toml", &manifest)]);
    let (ok, stdout, stderr) = list(dir.path(), &[]);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("mut-one") && !stdout.contains("mut-old"),
        "{stdout}"
    );
}
