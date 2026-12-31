//! What a vacuity run says while it still asks, through the real binary with shell commands standing in for Verus: a caller whose
//! clock ends the run reads the verdicts from these lines.

use std::fs;
use std::path::Path;
use std::process::Command;

/// `settled.rs` has two probes, both refused; one of the two in `half.rs` is over the solver's limit, and is refused when it is asked
/// again; the one in `holds.rs` verifies, though its function is in the build.
const FILES: [(&str, &str); 4] = [
    ("lib.rs", "pub mod half;\npub mod holds;\npub mod settled;\n"),
    ("settled.rs", "verus! {\nproof fn one(x: int)\n    requires x > 1,\n{\n}\n\nproof fn two(x: int)\n    requires x > 2,\n{\n}\n}\n"),
    ("half.rs", "verus! {\nproof fn quick(x: int)\n    requires x > 3,\n{\n}\n\nproof fn slow(x: int)\n    requires x > 4,\n{\n}\n}\n"),
    ("holds.rs", "verus! {\nproof fn no_such(x: int)\n    requires x > 5, x < 5,\n{\n}\n}\n"),
];

/// Refuses every planted assertion at its place, but for `slow` (over the limit) and `no_such` (verified). A name that is not there
/// is an error wherever it stands.
const VERIFY: &str = r#"
for f in settled half holds; do
  grep -n verus_mutants_no_such_function app/src/$f.rs | while IFS=: read -r n text; do
    echo "error[E0425]: cannot find function \`verus_mutants_no_such_function\` in this scope"; echo " --> app/src/$f.rs:$n:1"
  done
done
fn=""
for f in settled half holds; do
  awk -v f=app/src/$f.rs '
    match($0, /fn [a-z_]+/) { fn = substr($0, RSTART + 3, RLENGTH - 3); at = NR; col = RSTART }
    (i = index($0, "assert(false)")) {
      if (fn == "slow" && ENVIRON["AGAIN"] == "") printf "error: Resource limit (rlimit) exceeded\n --> %s:%d:%d\n", f, at, col
      else if (fn != "no_such") printf "error: assertion failed\n --> %s:%d:%d\n", f, NR, i
    }' app/src/$f.rs
done
echo 'verification results:: 1 verified, 1 errors'; exit 1
"#;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The workspace with `FILES`, whose Verus is [`VERIFY`].
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write(root, "app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[package.metadata.verus]\nverify = true\n");
    for (file, text) in FILES {
        write(root, &format!("app/src/{file}"), text);
    }
    let sh = |script: &str| {
        toml::Value::from(vec!["sh", "-c", script, "x", "--verify-module", "{module}"]).to_string()
    };
    write(
        root,
        ".verus-mutants.toml",
        &format!(
            "[verification]\ncommand = [\"true\"]\nbaseline_command = [\"true\"]\nvacuity_command = {}\nvacuity_retry_command = {}\n",
            sh(VERIFY),
            sh(&format!("export AGAIN=1; {VERIFY}"))
        ),
    );
    dir
}

#[test]
fn a_file_that_is_settled_is_said_before_the_others_are_asked_again_and_once() {
    let dir = workspace();
    let root = dir.path();
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args([
            "verus-mutants",
            "run",
            "--automatic-only",
            "--operator",
            "vacuous-requires",
            "--manifest-path",
        ])
        .arg(root)
        .env("CARGO_TARGET_DIR", root.join("build"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("worker ")).collect();
    let at = |what: &str| {
        let found: Vec<usize> = (0..lines.len())
            .filter(|&i| lines[i].contains(what))
            .collect();
        assert_eq!(found.len(), 1, "one line with {what:?}: {said}");
        found[0]
    };
    let again = at("over the solver's limit: asked once more");
    let settled = at("vacuity batch: 2 probe(s) in app/src/settled.rs");
    assert!(
        settled < at(" one: KilledByProof") && at(" one: KilledByProof") < again,
        "{said}"
    );
    assert!(
        settled < at(" two: KilledByProof") && at(" two: KilledByProof") < again,
        "{said}"
    );
    // One probe of this file is settled, and is not said before its file is.
    let half = at("vacuity batch: 2 probe(s) in app/src/half.rs");
    assert!(
        again < half && half < at(" quick: KilledByProof") && half < at(" slow: KilledByProof"),
        "{said}"
    );
    // One that verified is no verdict before the build has been asked for its function.
    assert!(
        again < at("vacuity batch: 1 probe(s) in app/src/holds.rs"),
        "{said}"
    );
    assert!(again < at(" no_such: Vacuous"), "{said}");
}

/// A run over named files reads these alone: one beside them that does not parse is not its business. An entry of
/// `vacuity_before_reveals` that names no probe stops it all the same.
#[test]
fn a_run_over_named_files_reads_no_other() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "app/src/lib.rs",
        "pub mod broken;\npub mod half;\npub mod holds;\npub mod settled;\n",
    );
    write(root, "app/src/broken.rs", "fn a() -> {\n}\n");
    let run = |files: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
            .args(["verus-mutants", "run", "--automatic-only"])
            .args(["--operator", "vacuous-requires", "--manifest-path"])
            .arg(root)
            .args(files.iter().flat_map(|f| ["--file", f]))
            .env("CARGO_TARGET_DIR", root.join("build"))
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (ok, said) = run(&["app/src/settled.rs"]);
    assert!(ok, "{said}");
    assert!(said.contains(" one: KilledByProof") && said.contains(" two: KilledByProof"));
    assert!(
        !said.contains("not read") && !said.contains("quick"),
        "{said}"
    );
    let (_, whole) = run(&[]);
    assert!(
        whole.contains("not read: app/src/broken.rs") && whole.contains(" quick: "),
        "{whole}"
    );
    let config = root.join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text + "vacuity_before_reveals = [\"app/src/half.rs::gone\"]\n",
    )
    .unwrap();
    let (ok, said) = run(&["app/src/settled.rs"]);
    assert!(!ok && said.contains("app/src/half.rs::gone"), "{said}");
}
