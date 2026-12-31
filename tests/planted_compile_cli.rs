//! `compile`: the planted controls kept outside the source, built by the real cargo without Verus. A control that no longer
//! compiles is broken by name, also when others of its package compile with it.

use std::fs;
use std::path::Path;
use std::process::Command;

const SOURCE: &str = "#![deny(unused_variables)]\npub struct Key(());\nfn low(n: u64) -> bool {\n    n > 4\n}\n\n\
     pub fn guard(n: u64) -> bool {\n    let r = low(n);\n    r\n}\n\npub fn last() -> u64 {\n    1\n}\n";

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A control of `app`: its expected site, how it is refused, the function it edits, and what is replaced by what.
type Control<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, &'a str);

fn project(metadata: &str, controls: &[Control<'_>]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        &format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{metadata}\n[features]\nmutant = []\n"),
    );
    write(root, "app/src/lib.rs", SOURCE);
    write(
        root,
        ".verus-mutants.toml",
        "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n",
    );
    fs::create_dir(root.join("controls.d")).unwrap();
    for (name, site, by, function, replace, with) in controls {
        let table = format!("planted_features.expect.\"PF-app.{name}\"");
        write(
            root,
            &format!("controls.d/PF-app.{name}.toml"),
            &format!(
                "[{table}]\nsite = \"app/src/lib.rs::{site}\"\nby = \"{by}\"\n[[{table}.edit]]\n\
                 file = \"app/src/lib.rs\"\nfn = \"{function}\"\nreplace = '{replace}'\nwith = '{with}'\n"
            ),
        );
    }
    dir
}

fn compile(root: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "compile"])
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .env("CARGO_TARGET_DIR", root.join("build"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    (
        output.status.success(),
        text + &String::from_utf8_lossy(&output.stderr),
    )
}

/// Still compiles; the variable it leaves unused is a denied lint, which is no refusal.
const ALL: Control<'_> = (
    "mut-all",
    "guard",
    "proof",
    "guard",
    "let r = low(n);",
    "let r = true;",
);
const LAST: Control<'_> = ("mut-last", "last", "proof", "last", "1", "2");
/// Uses a function that the source no longer has.
const STALE: Control<'_> = (
    "mut-stale",
    "last",
    "proof",
    "last",
    "1",
    "renamed_since(1)",
);
/// The compiler refuses it inside its site.
const TYPED: Control<'_> = ("mut-typed", "low", "compiler", "low", "n > 4", "n");

#[test]
fn controls_of_a_package_compile_together_and_one_the_compiler_refuses_alone() {
    let dir = project("", &[ALL, LAST, TYPED]);
    for _ in 0..2 {
        // The second time cargo has built all of it before, and builds it again.
        let (ok, text) = compile(dir.path(), &[]);
        assert!(ok, "{text}");
        assert!(text.contains("app: 2 controls compile together"), "{text}");
        assert!(
            text.contains("0 of 3 control(s)") && text.contains("1 package(s), 2 build(s)"),
            "{text}"
        );
    }
    let left = fs::read_dir(dir.path().join("build/verus-mutants-sources"));
    assert_eq!(left.unwrap().count(), 0, "nothing of the copy is left");
    assert_eq!(
        fs::read_to_string(dir.path().join("app/src/lib.rs")).unwrap(),
        SOURCE
    );
}

#[test]
fn a_build_that_does_not_end_in_its_time_says_nothing_of_any_control() {
    // The compiler never comes to the end of it.
    let endless = (
        "mut-endless",
        "last",
        "proof",
        "last",
        "1",
        "{ const NEVER: u64 = loop {}; NEVER }",
    );
    for controls in [&[ALL, endless, TYPED][..], &[endless][..]] {
        let dir = project("", controls);
        let (ok, text) = compile(dir.path(), &["--build-seconds", "5"]);
        assert!(!ok, "{text}");
        assert!(text.contains("unread  app: "), "{text}");
        assert!(text.contains("did not end in 5 s"), "{text}");
        assert!(
            !text.contains("BROKEN") && !text.contains("split") && text.contains(", 1 build(s)"),
            "{text}"
        );
        let last = text.lines().last().unwrap();
        assert!(
            last.contains(&format!("{} control(s) were not read", controls.len()))
                && controls.iter().all(|c| last.contains(c.0)),
            "{text}"
        );
    }
}

#[test]
fn a_control_that_no_longer_compiles_is_broken_by_name() {
    let dir = project("", &[ALL, STALE, TYPED]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(!ok && text.contains("BROKEN  PF-app.mut-stale"), "{text}");
    assert!(
        text.contains("renamed_since") && text.contains("1 of 3 control(s)"),
        "{text}"
    );
    assert!(
        text.contains("ok      PF-app.mut-all") && text.contains("ok      PF-app.mut-typed"),
        "{text}"
    );
    let (ok, text) = compile(
        dir.path(),
        &["--mutant", "PF-app.mut-all", "--mutant", "PF-app.mut-typed"],
    );
    assert!(ok && text.contains("0 of 2 control(s)"), "{text}");
}

#[test]
fn every_control_with_an_error_in_its_own_text_is_named_from_one_build() {
    let (_, site, by, function, replace, _) = STALE;
    let gone = ("mut-gone", "low", "proof", "low", "n > 4", "n > lost()");
    let typed = ("mut-ill", site, by, function, replace, "true");
    let dir = project("", &[ALL, gone, typed]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(!ok && text.contains("2 of 3 control(s)"), "{text}");
    for says in [
        "BROKEN  PF-app.mut-gone\n        error[E0425]: cannot find function `lost` in this scope (app/src/lib.rs:4:",
        "BROKEN  PF-app.mut-ill\n        error[E0308]: mismatched types (app/src/lib.rs:13:",
        "ok      PF-app.mut-all",
    ] {
        assert!(text.contains(says), "{says}: {text}");
    }
    // One build says both, and one is for the rest.
    assert!(
        !text.contains("split") && text.contains("2 build(s)"),
        "{text}"
    );
}

#[test]
fn broken_controls_of_one_body_beside_a_changed_head_take_a_build_each() {
    let guard = |name, replace, with| (name, "guard", "proof", "guard", replace, with);
    let one = guard("mut-one", "let r =", "let r = gone() &&");
    let two = guard("mut-two", "low(n);", "low(n) || lost();");
    let low = ("mut-low", "low", "proof", "low", "n > 4", "n > 5");
    // What the rest of the crate sees is changed too.
    let (from, to) = ("fn last()", "fn last<T>()");
    let head = ("mut-head", "last", "proof", "last", from, to);
    let dir = project("", &[low, LAST, one, two, head]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(!ok && text.contains("2 of 5 control(s)"), "{text}");
    for says in [
        "apart   app: 2 of 5 controls hold an error that another one can have made: 2 build(s) for them (",
        "BROKEN  PF-app.mut-one\n        error[E0425]: cannot find function `gone`",
        "BROKEN  PF-app.mut-two\n        error[E0425]: cannot find function `lost`",
        "ok      app: 3 controls compile together (",
    ] {
        assert!(text.contains(says), "{says}: {text}");
    }
    // All five, each of the two, and the others.
    assert!(
        !text.contains("split") && text.contains("4 build(s)"),
        "{text}"
    );
}

#[test]
fn packages_are_built_together_first_and_asked_in_the_callers_order() {
    let dir = project("", &[LAST]);
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"below\", \"other\"]\nresolver = \"2\"\n",
    );
    for (name, needs) in [
        ("below", ""),
        ("other", "below = { path = \"../below\" }\n"),
    ] {
        let head =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        write(
            root,
            &format!("{name}/Cargo.toml"),
            &format!("{head}[features]\nmutant = []\n[dependencies]\n{needs}"),
        );
        write(
            root,
            &format!("{name}/src/lib.rs"),
            "pub fn one() -> u64 {\n    1\n}\n",
        );
    }
    let table = "planted_features.expect.\"PF-other.mut-one\"";
    write(
        root,
        "controls.d/PF-other.mut-one.toml",
        &format!("[{table}]\nsite = \"other/src/lib.rs::one\"\n[[{table}.edit]]\nfile = \"other/src/lib.rs\"\nfn = \"one\"\nreplace = '1'\nwith = 'below::gone()'\n"),
    );
    let file = root.join("answered");
    let mut args = vec!["--answered", file.to_str().unwrap()];
    args.extend([
        "--mutant",
        "PF-other.mut-one",
        "--mutant",
        "PF-app.mut-last",
    ]);
    let (ok, text) = compile(root, &args);
    let at = |says: &str| text.find(says).unwrap_or_else(|| panic!("{says}: {text}"));
    assert!(!ok, "{text}");
    let order = [
        "first   2 packages together as they are (",
        "BROKEN  PF-other.mut-one",
        "ok      PF-app.mut-last",
    ];
    assert!(
        order.windows(2).all(|two| at(two[0]) < at(two[1])),
        "{text}"
    );
    let named = fs::read_to_string(file).unwrap();
    assert_eq!(named, "PF-other.mut-one\nPF-app.mut-last\n");
    // One package has nobody to wait beside.
    let (ok, text) = compile(root, &["--mutant", "PF-app.mut-last"]);
    assert!(ok && !text.contains("first "), "{text}");
}

#[test]
fn what_one_control_does_to_another_is_no_finding() {
    // Another one of the same body gives a name that this one says another type.
    let shadows = (
        "mut-shadows",
        "guard",
        "proof",
        "guard",
        "let r",
        "let n = 1u8; let r",
    );
    let says = (
        "mut-says",
        "guard",
        "proof",
        "guard",
        "low(n)",
        "low(n + 1)",
    );
    let dir = project("", &[says, shadows]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(
        !ok && text.contains("ok      PF-app.mut-says")
            && text.contains("BROKEN  PF-app.mut-shadows"),
        "{text}"
    );
    // Another one changes the head of a function that this one calls.
    let head = (
        "mut-head",
        "low",
        "proof",
        "low",
        "n: u64",
        "n: u64, _m: u64",
    );
    let calls = (
        "mut-calls",
        "guard",
        "proof",
        "guard",
        "low(n)",
        "low(n + 1)",
    );
    let dir = project("", &[calls, head]);
    let (_, text) = compile(dir.path(), &[]);
    assert!(
        text.contains("ok      PF-app.mut-calls")
            && text.contains("apart   app: 1 of 2 controls hold an error"),
        "{text}"
    );
}

#[test]
fn edits_of_two_controls_that_overlap_are_no_finding() {
    let other = (
        "mut-other",
        "guard",
        "proof",
        "guard",
        "low(n)",
        "n > 3 || low(n)",
    );
    let dir = project("", &[ALL, LAST, other]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(
        ok && text.contains("app: 2 controls compile together")
            && text.contains("ok      PF-app.mut-other")
            && !text.contains("split")
            && text.contains("2 build(s)"),
        "{text}"
    );
}

#[test]
fn a_refusal_by_the_compiler_counts_where_the_entry_says_it_only() {
    // Refused inside its site, but a proof must refuse it.
    let (name, site, _, function, replace, with) = TYPED;
    let dir = project("", &[(name, site, "proof", function, replace, with)]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(!ok && text.contains("where a proof must"), "{text}");
    // Refused somewhere else.
    let dir = project("", &[(name, "last", "compiler", function, replace, with)]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(
        !ok && text.contains("no error lies there") && text.contains("in fn low"),
        "{text}"
    );
}

#[test]
fn a_name_that_is_not_there_is_no_refusal_by_the_compiler() {
    let (_, site, _, function, replace, with) = STALE;
    let gone = ("mut-gone", site, "compiler", function, replace, with);
    let dir = project("", &[TYPED, gone]);
    let (ok, text) = compile(dir.path(), &[]);
    assert!(
        !ok && text.contains("BROKEN  PF-app.mut-gone")
            && text.contains("a name that is not there")
            && text.contains("ok      PF-app.mut-typed"),
        "{text}"
    );
    // An entry that says those words means them.
    let file = dir.path().join("controls.d/PF-app.mut-gone.toml");
    let entry = fs::read_to_string(&file).unwrap();
    let entry = entry.replacen(
        "by = \"compiler\"\n",
        "by = \"compiler\"\nobligation = { says = [\"cannot find function `renamed_since`\"] }\n",
        1,
    );
    fs::write(&file, entry).unwrap();
    let (ok, text) = compile(dir.path(), &[]);
    assert!(ok && text.contains("ok      PF-app.mut-gone"), "{text}");
}

#[test]
fn a_control_that_compiles_is_refused_by_nobody_where_verus_checks_nothing() {
    let compiles = ("mut-mode", "last", "compiler", "last", "1", "2");
    let (ok, text) = compile(project("", &[compiles]).path(), &[]);
    assert!(ok, "Verus's own checks may refuse it: {text}");
    let off = "\n[package.metadata.verus]\nverify = false\n";
    let (ok, text) = compile(project(off, &[compiles]).path(), &[]);
    assert!(!ok && text.contains("nothing refuses it"), "{text}");
}

#[test]
fn a_name_that_is_no_control_outside_the_source_and_a_build_that_says_nothing_are_errors() {
    let dir = project("", &[ALL]);
    let (ok, text) = compile(dir.path(), &["--mutant", "PF-app.mut-al"]);
    assert!(
        !ok && text.contains("no controls kept outside the source"),
        "{text}"
    );
    let (ok, text) = compile(dir.path(), &["-p", "ap"]);
    assert!(!ok && text.contains("not workspace packages"), "{text}");
    // Cargo fails before it reads any source.
    write(
        dir.path(),
        "app/build.rs",
        "fn main() {\n    std::process::exit(3);\n}\n",
    );
    let (ok, text) = compile(dir.path(), &["--mutant", "PF-app.mut-all"]);
    assert!(
        !ok && text.contains("failed without an error in a source file")
            && text.contains("BROKEN  PF-app.mut-all"),
        "{text}"
    );
}

#[test]
fn a_control_that_is_named_is_found_without_the_others() {
    // The place that this one replaces is gone from the source.
    let lost = ("mut-lost", "last", "proof", "last", "gone()", "2");
    let dir = project("", &[ALL, lost]);
    let (ok, text) = compile(dir.path(), &["--mutant", "PF-app.mut-all"]);
    assert!(ok && text.contains("0 of 1 control(s)"), "{text}");
    for args in [&["--mutant", "PF-app.mut-lost"][..], &[]] {
        let (ok, text) = compile(dir.path(), args);
        assert!(!ok && text.contains("PF-app.mut-lost"), "{text}");
        assert!(!text.contains("build(s)"), "no build before: {text}");
    }
}
