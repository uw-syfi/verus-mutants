//! `plain` through the real binary: which files it takes, what it refuses, and
//! what each edit's suites say, with a shell script for a test suite.

use std::fs;
use std::path::Path;
use std::process::Command;

const INVENTORY: &str = "[ast.rules.tcb]\ninclude = [\"a/src/**\", \"b/src/lib.rs\"]\nexclude = [\"a/src/proved.rs\"]\n";

const CONFIG: &str = r#"
[plain_code]
inventory = "lint/tcb.toml"
inventory_table = "ast.rules.tcb"
edits = 40

[[plain_code.group]]
name = "a"
share = 3
files = ["a/src/**", "a/src/only_proofs.rs"]
suites = ["unit"]

[[plain_code.group]]
name = "judge"
share = 1
files = ["tool/src/lib.rs"]
suites = ["unit"]
outside_inventory = true

[plain_code.suites.unit]
command = ["sh", "suite.sh"]
build = ["sh", "-c", "touch prepared"]
timeout_seconds = 3
baseline_timeout_seconds = 20
"#;

/// Notices an edit of `limit`; does not compile when `width` is edited; hangs when `spin` is; every other edit passes.
const SUITE: &str = r#"
echo "running 2 tests"
grep -q 'spin() -> bool { true }' a/src/lib.rs || sleep 30
grep -q 'width: u32 = 4' a/src/lib.rs || { echo 'error: could not compile `a`'; exit 101; }
grep -q 'x < 9' a/src/lib.rs || { echo 'test limit ... FAILED'; echo; echo 'test result: FAILED. 1 passed; 1 failed'; exit 101; }
echo "test result: ok. 2 passed; 0 failed"
"#;

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"tool\"]\nresolver = \"2\"\n",
    );
    for name in ["a", "b", "tool"] {
        write(
            root,
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
    }
    write(
        root,
        "a/src/lib.rs",
        "mod proved;\nmod only_proofs;\n#[cfg(test)]\nmod tests;\nuse vstd::prelude::*;\n\
         const width: u32 = 4;\n\
         pub fn limit(x: u32) -> bool { x < 9 }\n\
         pub fn spin() -> bool { true }\n\
         pub fn unseen() -> u32 { 5 }\n\
         pub fn binds(x: Option<u32>) { if let Some(_) = x {} }\n\
         #[cfg(verus_keep_ghost)]\nfn ghost_only() -> u32 { 6 }\n\
         #[cfg(test)]\nmod inline { fn check() -> u32 { 7 } }\n\
         verus! {\nfn proved_here() -> u32 { 8 }\n\
         #[verifier::external_body]\nfn vendor_call() -> u32 { 9 }\n\
         #[verifier::external_body]\nproof fn axiom_like() { let x = 1; }\n}\n",
    );
    write(root, "a/src/proved.rs", "fn left_out() -> u32 { 1 }\n");
    write(
        root,
        "a/src/only_proofs.rs",
        "verus! {\nfn p() -> u32 { 1 }\n}\n",
    );
    write(root, "a/src/tests.rs", "fn in_a_test_file() -> u32 { 2 }\n");
    write(root, "b/src/lib.rs", "pub fn new_code() -> u32 { 3 }\n");
    write(root, "tool/src/lib.rs", "pub fn judge() -> u32 { 4 }\n");
    write(root, "lint/tcb.toml", INVENTORY);
    write(root, "suite.sh", SUITE);
    write(root, ".verus-mutants.toml", CONFIG);
    dir
}

fn plain(root: &Path, args: &[&str]) -> (bool, String) {
    let (ok, out, err) = plain_streams(root, args);
    (ok, out + &err)
}

fn plain_streams(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "plain", "--manifest-path"])
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (
        output.status.success(),
        text(&output.stdout),
        text(&output.stderr),
    )
}

fn results(root: &Path) -> Vec<(String, String)> {
    let text = fs::read(root.join("target/verus-mutants/plain.json")).unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&text).unwrap();
    let mut results: Vec<_> = summary["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| {
            let of = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
            (
                of(&result["edit"]["mutant"]["function"]),
                of(&result["verdict"]),
            )
        })
        .collect();
    results.sort();
    results.dedup();
    results
}

#[test]
fn each_edit_of_plain_code_gets_the_verdict_its_tests_gave() {
    let project = project();
    let (ok, out) = plain(project.path(), &[]);
    assert!(ok, "a report, no gate: {out}");
    let expected = [
        ("judge", "survived"),
        ("limit", "killed"),
        ("spin", "timed-out"),
        ("unseen", "survived"),
        ("width", "did-not-compile"),
    ];
    // Nothing inside `verus!`, in test code, in an excluded file or behind a cfg of the verifier.
    assert_eq!(
        results(project.path()),
        expected.map(|(f, v)| (f.to_owned(), v.to_owned())),
        "{out}"
    );
    assert!(out.contains("Ran and passed: unit (2 tests)."), "{out}");
    assert!(
        out.contains("WARNING: inventory file b/src/lib.rs: in no group"),
        "{out}"
    );
    assert!(
        out.contains("No edit possible in a/src/only_proofs.rs"),
        "{out}"
    );
    assert!(
        out.contains("not in the build the tests run (1): a/src/tests.rs."),
        "{out}"
    );
    // The tree the edits were made in is as it was.
    let kept = fs::read_to_string(project.path().join("a/src/lib.rs")).unwrap();
    assert!(kept.contains("x < 9") && kept.contains("width: u32 = 4"));
}

#[test]
fn an_unnamed_file_is_silent_only_with_a_reason() {
    let project = project();
    let entry =
        "\n[[plain_code.unsampled]]\nfiles = [\"b/src/lib.rs\"]\nreason = \"nothing opens it\"\n";
    write(
        project.path(),
        ".verus-mutants.toml",
        &(CONFIG.to_owned() + entry),
    );
    let (ok, out) = plain(project.path(), &["--group", "judge"]);
    assert!(ok && !out.contains("WARNING"), "{out}");
}

#[test]
fn a_config_that_no_longer_fits_the_tree_is_refused() {
    let project = project();
    for (from, to, why) in [
        ("tool/src/lib.rs", "tool/src/gone.rs", "names no file"),
        (
            "outside_inventory = true",
            "",
            "names no file of the inventory",
        ),
        ("tool/src/lib.rs", "a/src/lib.rs", "is named by"),
        (
            "ast.rules.tcb\"",
            "ast.rules.other\"",
            "has no [ast.rules.other]",
        ),
        (
            "suites = [\"unit\"]",
            "suites = [\"units\"]",
            "no command for suite units",
        ),
        (
            "a/src/**",
            "a/src/proved.rs",
            "names no file of the inventory",
        ),
    ] {
        assert!(CONFIG.contains(from), "{from}");
        write(
            project.path(),
            ".verus-mutants.toml",
            &CONFIG.replace(from, to),
        );
        let (ok, out) = plain(project.path(), &["--list"]);
        assert!(!ok && out.contains(why), "{from} -> {to}: {out}");
    }
}

#[test]
fn a_suite_that_fails_on_the_clean_tree_judges_nothing() {
    let project = project();
    write(project.path(), "suite.sh", "echo 'running 0 tests'\n");
    let (ok, out) = plain(project.path(), &[]);
    assert!(!ok && out.contains("cannot judge an edit"), "{out}");
}

#[test]
fn the_shards_are_the_run_and_their_reports_merge() {
    let project = project();
    let whole = plain_streams(project.path(), &["--list", "--seed", "s"]).1;
    let ids = |text: &str| -> Vec<String> {
        let edits: serde_json::Value = serde_json::from_str(text).unwrap();
        let edits = edits.as_array().unwrap();
        edits
            .iter()
            .map(|edit| edit["mutant"]["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let mut parts = Vec::new();
    for shard in ["1/2", "2/2"] {
        let args = ["--list", "--seed", "s", "--shard", shard];
        parts.extend(ids(&plain_streams(project.path(), &args).1));
    }
    let mut all = ids(&whole);
    all.sort();
    parts.sort();
    assert_eq!(parts, all);

    let mut files = Vec::new();
    for group in ["a", "judge"] {
        assert!(plain(project.path(), &["--group", group, "--seed", "s"]).0);
        let kept = project.path().join(format!("{group}.json"));
        fs::copy(
            project.path().join("target/verus-mutants/plain.json"),
            &kept,
        )
        .unwrap();
        files.push(kept.display().to_string());
    }
    let (ok, out) = plain(project.path(), &["--merge", &files[0], &files[1]]);
    assert!(
        ok && out.contains("| a | ") && out.contains("| judge | 1 | 0 | 1 |"),
        "{out}"
    );
}

#[test]
fn a_group_whose_share_comes_to_no_edit_says_so() {
    let project = project();
    let (ok, out) = plain(project.path(), &["--edits", "1"]);
    assert!(ok && out.contains("| judge | 0 | 0 | 0 |"), "{out}");
}

#[test]
fn a_run_out_of_time_reports_its_edits_as_not_run() {
    let project = project();
    let (ok, out) = plain(project.path(), &["--deadline-seconds", "0"]);
    assert!(
        ok && out.contains("WARNING: group a: no edit was judged"),
        "{out}"
    );
    // So does one whose clean run alone takes the time.
    let slow = "[ -e built ] || { touch built; sleep 30; }\n".to_owned() + SUITE;
    write(project.path(), "suite.sh", &slow);
    let (ok, out) = plain(project.path(), &["--deadline-seconds", "2"]);
    assert!(
        ok && out.contains("WARNING: group a: no edit was judged"),
        "{out}"
    );
}

#[test]
fn edits_none_of_which_had_its_tests_run_fail_the_run() {
    let project = project();
    let broken = "grep -q 'x < 9' a/src/lib.rs && grep -q '{ 5 }' a/src/lib.rs && \
                  grep -q 'bool { true }' a/src/lib.rs && grep -q '= 4' a/src/lib.rs || exit 1\n";
    write(project.path(), "suite.sh", &(broken.to_owned() + SUITE));
    let (ok, out) = plain(project.path(), &["--group", "a"]);
    assert!(!ok && out.contains("no edit had its tests run"), "{out}");
}

#[test]
fn a_group_can_take_the_bodies_verus_is_told_not_to_read() {
    let project = project();
    let config = CONFIG.replace("share = 3\n", "share = 3\nexternal_bodies = true\n");
    write(project.path(), ".verus-mutants.toml", &config);
    let (ok, out, _) = plain_streams(project.path(), &["--list", "--group", "a"]);
    assert!(ok && out.contains("\"vendor_call\""), "{out}");
    assert!(!out.contains("proved_here") && !out.contains("axiom_like"));
}
