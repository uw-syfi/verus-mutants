//! `list --none-new-inside REF` through the real binary, in a small git repository whose project is not at its top: which
//! controls in the source are refused as new, and which are not.

use std::fs;
use std::path::Path;
use std::process::Command;

const LIB: &str = "ws/app/src/lib.rs";
const A: &str = "ws/app/src/a.rs";

/// The code `code` behind the cfg of the control `name`.
fn cfg(name: &str, code: &str) -> String {
    format!("#[cfg(all(feature = \"mutant\", verus_mutant = \"{name}\"))]\n{code}\n")
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The entry of `name` in `package`, with its site in `file`.
fn entry(root: &Path, package: &str, name: &str, site: &str, edits: &str) {
    write(
        root,
        &format!("ws/controls.d/PF-{package}.{name}.toml"),
        &format!("[planted_features.expect.\"PF-{package}.{name}\"]\nsite = \"{site}\"\n{edits}"),
    );
}

fn git(root: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(who)
        .args(args)
        .output();
    let output = output.unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(root: &Path) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(root, &["rev-parse", "HEAD"])
}

fn a_with(planted: &str) -> String {
    format!("pub fn guard(n: u64) -> bool {{\n    let r = n > 4;\n{planted}    r\n}}\n")
}

/// The packages `app`, with the control `mut-one` in `a.rs`, and `other`, with none.
fn project() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"other\"]\nresolver = \"2\"\n",
    );
    for package in ["app", "other"] {
        write(
            root,
            &format!("ws/{package}/Cargo.toml"),
            &format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nmutant = []\n"),
        );
    }
    write(root, LIB, "pub mod a;\npub fn last() {}\n");
    write(root, "ws/other/src/lib.rs", "pub fn guard() {}\n");
    write(root, A, &a_with(&cfg("mut-one", "    let r = true;")));
    write(
        root,
        "ws/.verus-mutants.toml",
        "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n",
    );
    entry(root, "app", "mut-one", "app/src/a.rs::guard", "");
    git(root, &["init", "-q"]);
    let base = commit(root);
    (dir, base)
}

fn list(root: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "list", "--planted-only", "--manifest-path"])
        .arg(root.join("ws"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[track_caller]
fn passes(root: &Path, base: &str) {
    let (ok, text) = list(root, &["--none-new-inside", base]);
    assert!(ok, "{text}");
}

/// Refused with each of `words`, and by this option alone: `list` without it passes.
#[track_caller]
fn refused(root: &Path, base: &str, words: &[&str]) {
    let (ok, text) = list(root, &[]);
    assert!(ok, "refused by list alone: {text}");
    let (ok, text) = list(root, &["--none-new-inside", base]);
    assert!(!ok);
    for word in words {
        assert!(text.contains(word), "no {word:?} in: {text}");
    }
}

#[test]
fn a_new_control_is_refused_with_the_way_out() {
    let (dir, base) = project();
    let root = dir.path();
    passes(root, &base);
    let two = cfg("mut-one", "    let r = true;") + &cfg("mut-two", "    let r = false;");
    write(root, A, &a_with(&two));
    entry(root, "app", "mut-two", "app/src/a.rs::guard", "");
    let words = [
        "1 place(s)",
        "ws/app/src/a.rs:5: mut-two",
        "controls.d/PF-app.mut-two.toml",
        "[[planted_features.expect.\"PF-app.mut-two\".edit]]",
        "convert-planted --mutant PF-app.mut-two",
    ];
    refused(root, &base, &words);
    // Committed or not is the same, and what REF's branch did since does not count.
    commit(root);
    refused(root, &base, &words);
    // The command that the text names is the way out.
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args([
            "verus-mutants",
            "convert-planted",
            "--mutant",
            "PF-app.mut-two",
            "--manifest-path",
        ])
        .arg(root.join("ws"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    passes(root, &base);
}

#[test]
fn a_new_file_another_package_and_a_second_place_are_refused() {
    let (dir, base) = project();
    let root = dir.path();
    write(root, LIB, "pub mod a;\npub mod b;\npub fn last() {}\n");
    write(root, "ws/app/src/b.rs", &cfg("mut-two", "pub fn f() {}"));
    entry(root, "app", "mut-two", "app/src/b.rs::f", "");
    refused(root, &base, &["ws/app/src/b.rs:1: mut-two"]);

    let (dir, base) = project();
    let root = dir.path();
    // The same code under the same name, in another package: one place more.
    write(
        root,
        "ws/other/src/lib.rs",
        &a_with(&cfg("mut-one", "    let r = true;")),
    );
    entry(root, "other", "mut-one", "other/src/lib.rs::guard", "");
    refused(root, &base, &["1 place(s)", "mut-one"]);

    let (dir, base) = project();
    let root = dir.path();
    write(
        root,
        LIB,
        &("pub mod a;\n".to_owned() + &cfg("mut-one", "pub fn last() {}")),
    );
    refused(root, &base, &["ws/app/src/lib.rs:2: mut-one"]);
}

#[test]
fn every_accepted_spelling_and_a_mounted_file_count() {
    let on = "all(feature = \"mutant\", verus_mutant = \"mut-two\")";
    for code in [
        format!("#[cfg_attr({on}, inline)]\npub fn f() {{}}\n"),
        format!("#[cfg_attr(unix, inline, cfg({on}))]\npub fn f() {{}}\n"),
        format!("#[cfg(not(any({on})))]\npub fn f() {{}}\n"),
        format!("pub fn f() -> bool {{ cfg!({on}) }}\n"),
        format!("macro_rules! m {{ () => {{ #[cfg({on})] fn g() {{}} }} }}\npub fn f() {{}}\n"),
    ] {
        let (dir, base) = project();
        let root = dir.path();
        // No `.rs` file, and outside the package.
        write(
            root,
            LIB,
            "pub mod a;\n#[path = \"../../../b.inc\"]\npub mod b;\n",
        );
        write(root, "b.inc", &code);
        entry(root, "app", "mut-two", "app/src/a.rs::guard", "");
        refused(root, &base, &["b.inc:1: mut-two"]);
    }
}

/// What the count does not see is no control: `list` itself refuses it, with or without the option.
#[test]
fn what_hides_from_the_count_is_refused_by_list() {
    for (code, why) in [
        ("#[cfg(verus_mutant = \"mut-two\")]\npub fn f() {}\n", "must be written all("),
        ("#[cfg(feature = \"mut-two\")]\npub fn f() {}\n", "names no planted control"),
        ("include!(\"c.inc\");\n", "names no planted control"),
        (
            "macro_rules! m { ($n:literal) => { #[cfg(all(feature = \"mutant\", verus_mutant = $n))] fn g() {} } }\nm!(\"mut-two\");\n",
            "names no control",
        ),
    ] {
        let (dir, _) = project();
        let root = dir.path();
        write(root, LIB, "pub mod a;\npub mod b;\n");
        write(root, "ws/app/src/b.rs", code);
        write(root, "ws/app/src/c.inc", &cfg("mut-two", "pub fn f() {}"));
        entry(root, "app", "mut-two", "app/src/a.rs::guard", "");
        let (ok, text) = list(root, &[]);
        assert!(!ok && text.contains(why), "{code}: {text}");
    }
}

#[test]
fn a_moved_an_edited_and_a_renamed_control_pass() {
    // To another file and package, under its name.
    let (dir, base) = project();
    let root = dir.path();
    write(root, A, &a_with(""));
    write(
        root,
        "ws/other/src/lib.rs",
        &a_with(&cfg("mut-one", "    let r = n > 0;")),
    );
    fs::remove_file(root.join("ws/controls.d/PF-app.mut-one.toml")).unwrap();
    entry(root, "other", "mut-one", "other/src/lib.rs::guard", "");
    passes(root, &base);

    // Renamed one for one, with the same code.
    let (dir, base) = project();
    let root = dir.path();
    write(root, A, &a_with(&cfg("mut-first", "    let r = true;")));
    fs::remove_file(root.join("ws/controls.d/PF-app.mut-one.toml")).unwrap();
    entry(root, "app", "mut-first", "app/src/a.rs::guard", "");
    passes(root, &base);
    // Another name and other code is another control.
    write(root, A, &a_with(&cfg("mut-first", "    let r = false;")));
    refused(root, &base, &["mut-first"]);
}

const OUTSIDE: &str = "[[planted_features.expect.\"PF-app.mut-one\".edit]]\nfile = \"app/src/a.rs\"\nfn = \"guard\"\n\
     replace = \"let r = n > 4;\"\nwith = \"let r = true;\"\n";

#[test]
fn a_control_that_leaves_the_source_passes_and_makes_no_room() {
    let (dir, base) = project();
    let root = dir.path();
    write(root, A, &a_with(""));
    entry(root, "app", "mut-one", "app/src/a.rs::guard", OUTSIDE);
    passes(root, &base);
    // The same code under a new name, and the old name in another package.
    write(root, A, &a_with(&cfg("mut-two", "    let r = true;")));
    entry(root, "app", "mut-two", "app/src/a.rs::guard", "");
    refused(root, &base, &["mut-two"]);
    write(root, A, &a_with(""));
    fs::remove_file(root.join("ws/controls.d/PF-app.mut-two.toml")).unwrap();
    write(
        root,
        "ws/other/src/lib.rs",
        &a_with(&cfg("mut-one", "    let r = true;")),
    );
    entry(root, "other", "mut-one", "other/src/lib.rs::guard", "");
    refused(root, &base, &["ws/other/src/lib.rs:3: mut-one"]);
}

#[test]
fn a_file_put_back_as_it_was_passes() {
    let (dir, _) = project();
    let root = dir.path();
    let old = fs::read_to_string(root.join(A)).unwrap();
    write(root, A, &a_with(""));
    entry(root, "app", "mut-one", "app/src/a.rs::guard", OUTSIDE);
    let base = commit(root);
    write(root, A, &old);
    entry(root, "app", "mut-one", "app/src/a.rs::guard", "");
    passes(root, &base);
    // Not when anything else in it is new.
    write(root, A, &(old + "pub fn more() {}\n"));
    refused(root, &base, &["mut-one"]);
}

#[test]
fn a_ref_that_is_no_commit_is_an_error() {
    let (dir, _) = project();
    let (ok, text) = list(dir.path(), &["--none-new-inside", "nowhere"]);
    assert!(!ok && text.contains("nowhere"), "{text}");
}
