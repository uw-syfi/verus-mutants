//! Planted controls on real `cargo verus`: the slots the runner forgets are Cargo's own. Needs `cargo verus` on PATH and
//! `VERUS_FIXTURE_VSTD`, the `vstd` dependency of that release as a TOML value; ignored without them.
//!
//! `crate-a` has three controls, `crate-b` and `crate-a-more` depend on it. `crate-a-more` has the longer name a careless
//! search would take for a slot of `crate-a`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const LIB_A: &str = r#"use vstd::prelude::*;
#[cfg(all(feature = "mutant", not(verus_keep_ghost)))]
::core::compile_error!("mut-* features are planted Verus negative controls");
pub mod imp;
pub mod site;
verus! {
/// No proof reads it, so its control survives.
#[cfg(not(all(feature = "mutant", verus_mutant = "mut-k")))]
pub const K: u8 = 1;
#[cfg(all(feature = "mutant", verus_mutant = "mut-k"))]
pub const K: u8 = 2;

#[cfg(not(all(feature = "mutant", verus_mutant = "mut-inc")))]
pub fn inc(x: u8) -> (r: u8) requires x < 255, ensures r == x + 1 { x + 1 }
#[cfg(all(feature = "mutant", verus_mutant = "mut-inc"))]
pub fn inc(x: u8) -> (r: u8) requires x < 255, ensures r == x + 1 { x }
}
"#;

/// The site of `mut-trait`: its module alone verifies, the impl in `imp` is refused here.
const SITE: &str = r#"use vstd::prelude::*;
verus! {
pub trait T {
    fn two(&self) -> (r: u8) ensures r == 2;
}
pub proof fn here() ensures 1 + 1 == 2 {}
}
"#;

const IMP: &str = r#"use vstd::prelude::*;
verus! {
pub struct S;
impl crate::site::T for S {
    fn two(&self) -> (r: u8) {
        #[cfg(not(all(feature = "mutant", verus_mutant = "mut-trait")))]
        let r = 2u8;
        #[cfg(all(feature = "mutant", verus_mutant = "mut-trait"))]
        let r = 3u8;
        r
    }
}
}
"#;

const DEPENDENT: &str = r#"use vstd::prelude::*;
const _: () = ::core::assert!(crate_a::K == 1);
verus! {
pub proof fn one() ensures 1 + 1 == 2 {}
}
"#;

const FOCUS: &str = r#"
command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg", 'verus_mutant="{control}"']
baseline_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant"]
scoped_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg",
  'verus_mutant="{control}"', "--verify-module", "{site_module}"]
[planted_features.profiles.verified]
baseline_command = ["echo", "{package}: verified before"]
"#;

const PACKAGES: [&str; 3] = ["crate-a", "crate-b", "crate-a-more"];

fn workspace(root: &Path, commands: &str) {
    let vstd = std::env::var("VERUS_FIXTURE_VSTD").expect("VERUS_FIXTURE_VSTD");
    let manifest = |name: &str| {
        let on_a = if name == "crate-a" {
            ""
        } else {
            "crate-a = { path = \"../crate-a\" }\n"
        };
        let switch = if name == "crate-a" {
            "[features]\nmutant = []\n"
        } else {
            ""
        };
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nvstd = {vstd}\n{on_a}{switch}[package.metadata.verus]\nverify = true\n\
             [lints.rust]\nunexpected_cfgs = {{ level = \"warn\", check-cfg = [\"cfg(verus_keep_ghost)\", \
             \"cfg(verus_keep_ghost_body)\", \"cfg(verus_mutant, values(any()))\"] }}\n"
        )
    };
    let config = format!(
        "[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n{commands}[planted_features.expect]\n\
         \"PF-crate-a.mut-inc\" = \"crate-a/src/lib.rs::inc\"\n\
         \"PF-crate-a.mut-k\" = \"crate-a/src/lib.rs::inc\"\n\
         \"PF-crate-a.mut-trait\" = \"crate-a/src/site.rs::two\"\n"
    );
    let mut files = vec![
        (
            "Cargo.toml".to_owned(),
            "[workspace]\nmembers = [\"crate-*\"]\nresolver = \"2\"\n".to_owned(),
        ),
        (".verus-mutants.toml".into(), config),
        ("crate-a/src/lib.rs".into(), LIB_A.into()),
        ("crate-a/src/site.rs".into(), SITE.into()),
        ("crate-a/src/imp.rs".into(), IMP.into()),
        ("crate-b/src/lib.rs".into(), DEPENDENT.into()),
        ("crate-a-more/src/lib.rs".into(), DEPENDENT.into()),
    ];
    for name in PACKAGES {
        files.push((format!("{name}/Cargo.toml"), manifest(name)));
    }
    for (file, text) in files {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

/// `cargo ARGS` on the fixture; it must succeed.
fn cargo(root: &Path, target: &Path, args: &[&str]) -> String {
    let output = Command::new("cargo")
        .args(args)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target)
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .unwrap();
    let text = text(&output);
    assert!(output.status.success(), "cargo {args:?}: {text}");
    text
}

/// The tool on the controls `selected` of the fixture.
fn tool(root: &Path, target: &Path, selected: &[&str], args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"));
    command
        .args(["verus-mutants", "run", "--planted-only"])
        .args(args)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target);
    for control in selected {
        command.args(["--mutant", &format!("PF-crate-a.{control}")]);
    }
    command
}

/// Each control's outcome in the summary of the run whose output is `output`.
fn outcomes(root: &Path, output: &Output) -> Vec<(String, String)> {
    let summary = fs::read(root.join("target/verus-mutants/summary.json"))
        .unwrap_or_else(|error| panic!("{error}: {}", text(output)));
    let summary: serde_json::Value = serde_json::from_slice(&summary).unwrap();
    let results = summary["results"].as_array().unwrap();
    let field = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
    results
        .iter()
        .map(|r| (field(&r["mutant"]["replacement"]), field(&r["outcome"])))
        .collect()
}

fn pairs(outcomes: &[(String, String)]) -> Vec<(&str, &str)> {
    outcomes
        .iter()
        .map(|(control, outcome)| (control.as_str(), outcome.as_str()))
        .collect()
}

const INC: (&str, &str) = ("mut-inc", "killed-by-proof");
const K: (&str, &str) = ("mut-k", "survived");
const TRAIT: (&str, &str) = ("mut-trait", "killed-by-proof");

#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn controls_run_and_clean_builds_stay() {
    let dir = tempfile::tempdir().unwrap();
    let (root, target) = (dir.path().join("w"), dir.path().join("target"));
    workspace(&root, FOCUS);
    // crate-b first: it builds crate-a as a dependency, unverified, which a baseline in the clean slot would replay.
    for name in ["crate-b", "crate-a", "crate-a-more"] {
        cargo(&root, &target, &["verus", "focus", "-p", name]);
    }
    cargo(&root, &target, &["check", "-p", "crate-b"]);
    // From 0.2026.12.27 on, a crate's build for itself and its build as another's dependency take each other's place: Verus tells
    // cargo to track whether it is verified. So only the crate that was asked last is sure to be a cache hit in every release.
    let cached = |name: &str| {
        let said = cargo(&root, &target, &["verus", "focus", "-p", name]);
        let rebuilt = said.contains("Checking ") || said.contains("Compiling ");
        assert_eq!(rebuilt, said.contains("verification results"), "{said}");
        !rebuilt
    };
    cached("crate-a");
    // In the order in which they are asked after the controls.
    let others = ["crate-b", "crate-a-more"].map(|name| (name, cached(name)));
    cached("crate-a");
    assert!(cached("crate-a"), "before any control");

    // A survivor and a clean scoped run, each with a command after it.
    let output = tool(&root, &target, &[], &[]).output().unwrap();
    let log = text(&output);
    assert_eq!(pairs(&outcomes(&root, &output)), [INC, K, TRAIT], "{log}");
    assert!(!output.status.success(), "mut-k survived");
    assert!(log.contains("module site alone: Survived"), "{log}");
    let output = tool(&root, &target, &["mut-inc", "mut-trait"], &[])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(pairs(&outcomes(&root, &output)), [INC, TRAIT]);

    // Every clean build is still a cache hit, in a release where a build is good for the project and for the private copy. In one
    // where each place takes the other's away, `a_control_builds_one_crate` counts what is built.
    if others.iter().all(|(_, before)| *before) {
        for name in ["crate-a", "crate-b", "crate-a-more"] {
            assert!(cached(name), "{name}");
        }
    }
    let said = cargo(&root, &target, &["check", "-v", "-p", "crate-b"]);
    assert!(
        said.contains("Fresh crate-a ") && said.contains("Fresh crate-b "),
        "{said}"
    );

    // The leftover of a killed run: a control's build that nobody forgot. By hand the next control replays it, until 0.2026.12.27,
    // from which on cargo tracks what comes after `--` too. The tool has to be right in both.
    let by_hand = |control: &str| {
        let cfg = format!("verus_mutant=\"{control}\"");
        let output = Command::new("cargo")
            .args(["verus", "focus", "-p", "crate-a", "--features", "mutant"])
            .args(["--", "--cfg", &cfg])
            .current_dir(&root)
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .unwrap();
        (output.status.success(), text(&output))
    };
    let (passed, said) = by_hand("mut-k");
    assert!(passed && said.contains("verification results:: "), "{said}");
    let (replayed, said) = by_hand("mut-inc");
    assert_eq!(replayed, !said.contains(" verified, 1 errors"), "{said}");
    assert_eq!(
        replayed,
        !said.contains("verification results:: "),
        "{said}"
    );
    assert!(by_hand("mut-k").0);
    let verified = ["--planted-profile", "verified"];
    let output = tool(&root, &target, &["mut-inc"], &verified)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(pairs(&outcomes(&root, &output)), [INC]);

    // The build directory is elsewhere, so the slot is not found: no verdict.
    let output = tool(&root, &target, &["mut-k"], &verified)
        .env("CARGO_BUILD_BUILD_DIR", dir.path().join("elsewhere"))
        .output()
        .unwrap();
    assert!(
        text(&output).contains("left 0 slots of crate-a"),
        "{}",
        text(&output)
    );
    assert_eq!(
        pairs(&outcomes(&root, &output)),
        [("mut-k", "infrastructure-failure")]
    );

    // Two runs of the package at the same time, from two checkouts on one target directory, as CI's shards are.
    let other = dir.path().join("w2");
    workspace(&other, FOCUS);
    let start = |root: &Path, selected: &[&str]| {
        tool(root, &target, selected, &[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = start(&root, &["mut-k", "mut-trait"]);
    let second = start(&other, &["mut-inc", "mut-k"]);
    let (first, second) = (
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    );
    let logs = text(&first) + &text(&second);
    assert_eq!(pairs(&outcomes(&root, &first)), [K, TRAIT], "{logs}");
    assert_eq!(pairs(&outcomes(&other, &second)), [INC, K], "{logs}");
    assert!(
        logs.contains("waiting for another run's control of crate-a"),
        "{logs}"
    );
    // Whatever ended last, nothing fresh is left: a refused build's record is none.
    let (passed, said) = by_hand("mut-k");
    assert!(passed && said.contains("verification results:: "), "{said}");
}

/// The built-in commands, `cargo verus build`, whose slots are below `debug/`.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn the_built_in_commands_find_their_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (root, target) = (dir.path().join("w"), dir.path().join("target"));
    workspace(&root, "");
    let output = tool(&root, &target, &[], &[]).output().unwrap();
    let log = text(&output);
    assert_eq!(pairs(&outcomes(&root, &output)), [INC, K, TRAIT], "{log}");
    assert!(log.contains("planted baseline: cargo verus build -p crate-a --features mutant\n"));
}

/// A control with edits builds its own crate and nothing below it: not in the first run, whose baseline built the rest in the
/// same place, and not in a second one, which makes its private copy anew.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn a_control_builds_one_crate() {
    let dir = tempfile::tempdir().unwrap();
    let (root, target) = (dir.path().join("w"), dir.path().join("target"));
    workspace(&root, FOCUS);
    let add = |file: &str, before: &str, text: &str| {
        let old = fs::read_to_string(root.join(file)).unwrap();
        let at = old.find(before).filter(|_| !before.is_empty());
        let (head, tail) = old.split_at(at.unwrap_or(old.len()));
        fs::write(root.join(file), format!("{head}{text}{tail}")).unwrap();
    };
    add(
        "crate-b/Cargo.toml",
        "[package.metadata",
        "[features]\nmutant = []\n",
    );
    add(
        ".verus-mutants.toml",
        "",
        "[planted_features.expect.\"PF-crate-b.mut-edit\"]\nsite = \"crate-b/src/lib.rs::one\"\n\
         [[planted_features.expect.\"PF-crate-b.mut-edit\".edit]]\nfile = \"crate-b/src/lib.rs\"\n\
         replace = \"1 + 1 == 2\"\nwith = \"1 + 1 == 3\"\n",
    );
    // The project's own build is there already, as on a machine that has verified it.
    cargo(&root, &target, &["verus", "focus", "-p", "crate-b"]);
    for run in ["first", "second"] {
        let output = tool(&root, &target, &[], &["--mutant", "PF-crate-b.mut-edit"])
            .output()
            .unwrap();
        let said = text(&output);
        assert!(output.status.success(), "{run}: {said}");
        let log = root.join("target/verus-mutants/logs/PF-crate-b.mut-edit.log");
        let log = fs::read_to_string(log).unwrap();
        let built: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("Checking ") || line.contains("Compiling "))
            .collect();
        assert_eq!(
            built.len(),
            1,
            "{run} run, inside the control's time: {log}"
        );
        assert!(built[0].contains("crate-b "), "{run}: {log}");
    }
}

/// Controls of `crate-b` whose edit stands in `crate-a`: each has the verdict that it has always had, and only the two crates that
/// hold the planted text are built for it, before the control's own time.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn a_control_with_its_edit_in_a_crate_below_builds_what_holds_it_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let (root, target) = (dir.path().join("w"), dir.path().join("target"));
    let build = "build_command = [\"cargo\", \"verus\", \"focus\", \"-p\", \"{package}\", \"--features\", \"mutant\", \"--\", \
                 \"--cfg\", 'verus_mutant=\"{control}\"', \"--no-verify\"]\n";
    workspace(
        &root,
        &FOCUS.replacen(
            "[planted_features.profiles",
            &format!("{build}[planted_features.profiles"),
            1,
        ),
    );
    let append = |file: &str, text: &str| {
        let old = fs::read_to_string(root.join(file)).unwrap();
        fs::write(root.join(file), old + text).unwrap();
    };
    append(
        "crate-a/src/lib.rs",
        "verus! {\npub open spec fn two() -> int { 2 }\n}\n",
    );
    let manifest = fs::read_to_string(root.join("crate-b/Cargo.toml")).unwrap();
    let manifest = manifest.replace(
        "[package.metadata",
        "[features]\nmutant = []\n[package.metadata",
    );
    fs::write(root.join("crate-b/Cargo.toml"), manifest).unwrap();
    append("crate-b/src/lib.rs", "pub mod reads;\npub mod still;\n");
    let module = |name: &str, what: &str| {
        format!("use vstd::prelude::*;\nverus! {{\npub proof fn {name}() ensures {what} {{}}\n}}\n")
    };
    fs::write(
        root.join("crate-b/src/reads.rs"),
        module("reads", "crate_a::two() == 2"),
    )
    .unwrap();
    fs::write(
        root.join("crate-b/src/still.rs"),
        module("still", "1 + 1 == 2"),
    )
    .unwrap();
    let controls = [
        ("mut-refused", "reads", "3"),
        ("mut-elsewhere", "still", "3"),
        ("mut-broken", "reads", "no_such_name()"),
        ("mut-harmless", "reads", "1int + 1int"),
    ];
    for (name, site, with) in controls {
        append(
            ".verus-mutants.toml",
            &format!(
                "[planted_features.expect.\"PF-crate-b.{name}\"]\nsite = \"crate-b/src/{site}.rs::{site}\"\n\
                 [[planted_features.expect.\"PF-crate-b.{name}\".edit]]\nfile = \"crate-a/src/lib.rs\"\nfn = \"two\"\n\
                 replace = \"{{ 2 }}\"\nwith = \"{{ {with} }}\"\n"
            ),
        );
    }
    let mut args = Vec::new();
    let ids: Vec<String> = controls
        .iter()
        .map(|c| format!("PF-crate-b.{}", c.0))
        .collect();
    for id in &ids {
        args.extend(["--mutant", id.as_str()]);
    }
    let output = tool(&root, &target, &[], &args).output().unwrap();
    let said = text(&output);
    assert_eq!(
        pairs(&outcomes(&root, &output)),
        [
            ("mut-broken", "killed-elsewhere"),
            ("mut-elsewhere", "killed-elsewhere"),
            ("mut-harmless", "survived"),
            ("mut-refused", "killed-by-proof"),
        ],
        "{said}"
    );
    // One that does not compile is named as that, and never as refused by a proof.
    let broken = "in crate-b/src/reads.rs::reads; refused by the compiler (crate-a/src/lib.rs";
    assert_eq!(said.matches(broken).count(), 1, "{said}");
    assert!(
        said.contains("do not compile, so no proof was asked (1, the first PF-crate-b.mut-broken)"),
        "{said}"
    );
    assert_eq!(said.matches("nothing proved: built (").count(), 3, "{said}");
    assert_eq!(
        said.matches("nothing proved: not all built: an error")
            .count(),
        1,
        "{said}"
    );
    for (name, ..) in controls.iter().filter(|c| c.0 != "mut-broken") {
        let log = root.join(format!("target/verus-mutants/logs/PF-crate-b.{name}.log"));
        let log = fs::read_to_string(log).unwrap();
        let built = log
            .lines()
            .filter(|l| l.contains("Checking ") || l.contains("Compiling "));
        assert!(
            built.clone().all(|l| l.contains("crate-b ")),
            "{name}, in its own time: {log}"
        );
    }
    // Nothing planted is left where the clean builds are: the project's own crates verify there, and none of them is built again.
    let clean = tool(&root, &target, &[], &["--mutant", "PF-crate-b.mut-refused"])
        .output()
        .unwrap();
    assert!(clean.status.success(), "{}", text(&clean));
}

/// What `compile` says of the controls `edits` of `crate-a`, each its name, how it is refused, its site, and what is replaced by what in `src/ghost.rs`.
fn compiled(edits: &[(&str, &str, &str, &str, &str)], args: &[&str]) -> (bool, String) {
    const GHOST: &str = "use vstd::prelude::*;\nverus! {\npub struct Way { pub steps: nat }\npub open spec fn long(w: Way) -> bool { w.steps > 3 }\n\
                         pub proof fn all_long(w: Way) requires long(w), ensures w.steps > 2 { }\npub fn go(x: u8) -> (r: u8) ensures r == x {\n    proof { assert(1 + 1 == 2); }\n    x\n}\n}\n";
    let dir = tempfile::tempdir().unwrap();
    let (root, target) = (dir.path().join("w"), dir.path().join("target"));
    workspace(&root, FOCUS);
    fs::write(root.join("crate-a/src/lib.rs"), "pub mod ghost;\n").unwrap();
    fs::remove_file(root.join("crate-a/src/site.rs")).unwrap();
    fs::remove_file(root.join("crate-a/src/imp.rs")).unwrap();
    fs::write(root.join("crate-a/src/ghost.rs"), GHOST).unwrap();
    let config =
        "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n";
    fs::write(root.join(".verus-mutants.toml"), config).unwrap();
    fs::create_dir(root.join("controls.d")).unwrap();
    for (name, by, site, replace, with) in edits {
        let table = format!("planted_features.expect.\"PF-crate-a.{name}\"");
        let entry = format!(
            "[{table}]\nsite = \"crate-a/src/ghost.rs::{site}\"\nby = \"{by}\"\n[[{table}.edit]]\n\
             file = \"crate-a/src/ghost.rs\"\nfn = \"{site}\"\nreplace = '{replace}'\nwith = '{with}'\n"
        );
        fs::write(
            root.join(format!("controls.d/PF-crate-a.{name}.toml")),
            entry,
        )
        .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "compile"])
        .args(args)
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    (output.status.success(), text(&output))
}

#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn an_old_name_in_ghost_code_is_seen_by_verus_and_not_by_plain_cargo() {
    let field = ("mut-field", "proof", "long", "w.steps > 3", "w.calls > 3");
    let old = "all_far(Way { steps: 4 });";
    let lemma = ("mut-lemma", "proof", "go", "assert(1 + 1 == 2);", old);
    let good = (
        "mut-good",
        "proof",
        "all_long",
        "requires long(w)",
        "requires true",
    );
    let (ok, text) = compiled(&[field, lemma, good], &[]);
    assert!(ok, "plain cargo sees no ghost code: {text}");
    let (ok, text) = compiled(&[field, lemma, good], &["--ghost"]);
    assert!(
        !ok && text.contains("BROKEN  PF-crate-a.mut-field")
            && text.contains("BROKEN  PF-crate-a.mut-lemma")
            && text.contains("Verus without its proofs: 2 of 3 control(s)"),
        "{text}"
    );
    // A control that a proof refuses compiles, for no proof is asked.
    let (ok, text) = compiled(&[good], &["--ghost"]);
    assert!(ok && text.contains("ok      PF-crate-a.mut-good"), "{text}");
}

#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn verus_has_to_refuse_what_the_compiler_must() {
    let call = "all_long(Way { steps: 4 });";
    let mode = (
        "mut-mode",
        "compiler",
        "go",
        "proof { assert(1 + 1 == 2); }",
        call,
    );
    let takes = ("mut-takes", "compiler", "go", "1 + 1 == 2", "1 + 1 == 3");
    let (ok, text) = compiled(&[mode, takes], &["--ghost"]);
    assert!(
        !ok && text.contains("ok      PF-crate-a.mut-mode")
            && text.contains("BROKEN  PF-crate-a.mut-takes")
            && text.contains("Verus takes it too"),
        "{text}"
    );
}

/// `crate-b` holds only while `crate-a`'s `K` is 1, and a control of `crate-a` that compiles makes it 2: a planted build that is taken for a clean one
/// makes the good control of `crate-b` broken.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn a_planted_crate_is_clean_again_for_the_crate_above_it() {
    let below = (
        "crate-a",
        "inc",
        "pub const K: u8 = 1;",
        "pub const K: u8 = 2;",
    );
    let above = ("crate-b", "one", "1 + 1 == 2", "1 + 1 == 3");
    for args in [&["--ghost"][..], &[]] {
        for runs in [
            &[&["crate-a", "crate-b"][..]][..],
            &[&["crate-a"], &["crate-b"]],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (root, target) = (dir.path().join("w"), dir.path().join("target"));
            workspace(&root, FOCUS);
            let lib = "use vstd::prelude::*;\nverus! {\npub const K: u8 = 1;\n\
                       pub fn inc(x: u8) -> (r: u8) requires x < 255, ensures r == x + 1 { x + 1 }\n}\n";
            fs::write(root.join("crate-a/src/lib.rs"), lib).unwrap();
            fs::remove_file(root.join("crate-a/src/site.rs")).unwrap();
            fs::remove_file(root.join("crate-a/src/imp.rs")).unwrap();
            let above_it = root.join("crate-b/Cargo.toml");
            let manifest = fs::read_to_string(&above_it).unwrap();
            let manifest = manifest.replacen(
                "[package.metadata",
                "[features]\nmutant = []\n[package.metadata",
                1,
            );
            fs::write(&above_it, manifest).unwrap();
            let config = "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n";
            fs::write(root.join(".verus-mutants.toml"), config).unwrap();
            fs::create_dir(root.join("controls.d")).unwrap();
            for (package, site, replace, with) in [below, above] {
                let table = format!("planted_features.expect.\"PF-{package}.mut-it\"");
                let entry = format!(
                    "[{table}]\nsite = \"{package}/src/lib.rs::{site}\"\n[[{table}.edit]]\nfile = \"{package}/src/lib.rs\"\n\
                     replace = '{replace}'\nwith = '{with}'\n"
                );
                fs::write(
                    root.join(format!("controls.d/PF-{package}.mut-it.toml")),
                    entry,
                )
                .unwrap();
            }
            for run in runs {
                let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"));
                command.args(["verus-mutants", "compile"]).args(args);
                for package in *run {
                    command.args(["--mutant", &format!("PF-{package}.mut-it")]);
                }
                let output = command
                    .current_dir(&root)
                    .env("CARGO_TARGET_DIR", &target)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{args:?} {runs:?} {run:?}: {}",
                    text(&output)
                );
            }
        }
    }
}
