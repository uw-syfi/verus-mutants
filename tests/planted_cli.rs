//! The planted-feature campaign through the real binary, with shell commands
//! standing in for Verus and rustc (no toolchain needed): what each kind of
//! build failure counts as, and the exit status of the run.

use std::fs;
use std::path::Path;
use std::process::Command;

/// A one-package workspace whose planted command prints what a build of each
/// feature would: a failed proof, a rustc type error, a clean build, or a
/// Cargo error that says nothing about the program.
fn project(features: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let mut manifest =
        String::from("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nstd = []\n");
    for feature in features {
        manifest.push_str(&format!("{feature} = []\n"));
    }
    fs::write(root.join("app/Cargo.toml"), manifest).unwrap();
    fs::write(root.join("app/src/lib.rs"), "pub fn f() {}\n").unwrap();
    let script = "case {feature} in \
         mut-proof) echo 'error: postcondition not satisfied'; echo ' --> app/src/lib.rs:1:1'; exit 1;; \
         mut-type) echo 'error[E0308]: mismatched types'; echo ' --> app/src/lib.rs:1:1'; exit 101;; \
         mut-vacuous) echo 'verification results:: 3 verified, 0 errors'; exit 0;; \
         *) echo 'error: Package `app` does not have the feature `{feature}`'; exit 101;; esac";
    fs::write(
        root.join(".verus-mutants.toml"),
        format!(
            "[planted_features]\nprefix = \"mut-\"\ncommand = [\"sh\", \"-c\", \"{}\"]\nbaseline_command = [\"true\"]\n",
            script.replace('`', "\\u0060")
        ),
    )
    .unwrap();
    dir
}

fn run(root: &Path, args: &[&str]) -> (bool, String, Vec<(String, String)>) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .arg("verus-mutants")
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let summary = root.join("target/verus-mutants/summary.json");
    let results = if summary.is_file() {
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(summary).unwrap()).unwrap();
        json["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["mutant"]["replacement"].as_str().unwrap().to_owned(),
                    r["outcome"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    (output.status.success(), stdout, results)
}

fn pairs(results: &[(String, String)]) -> Vec<(&str, &str)> {
    results
        .iter()
        .map(|(feature, outcome)| (feature.as_str(), outcome.as_str()))
        .collect()
}

#[test]
fn list_names_every_planted_feature() {
    let project = project(&["mut-proof", "mut-type"]);
    let (ok, stdout, _) = run(project.path(), &["list", "--planted-only"]);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("PF-app.mut-proof"), "{stdout}");
    assert!(stdout.contains("PF-app.mut-type"), "{stdout}");
    assert!(!stdout.contains("std"), "{stdout}");
    assert!(stdout.contains("2 mutants"), "{stdout}");
}

#[test]
fn proof_and_type_rejections_pass_the_run() {
    let project = project(&["mut-proof", "mut-type"]);
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(ok, "{stdout}");
    assert_eq!(
        pairs(&results),
        [
            ("mut-proof", "killed-by-proof"),
            ("mut-type", "killed-by-compiler")
        ]
    );
}

#[test]
fn a_planted_feature_that_builds_fails_the_run_and_is_named() {
    let project = project(&["mut-proof", "mut-vacuous"]);
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok, "{stdout}");
    assert_eq!(
        pairs(&results),
        [
            ("mut-proof", "killed-by-proof"),
            ("mut-vacuous", "survived")
        ]
    );
    assert!(
        stdout.contains("cargo feature `mut-vacuous` of app"),
        "{stdout}"
    );
}

/// Negative control for the classifier: a feature the build does not know is
/// an infrastructure failure, never a kill.
#[test]
fn an_unknown_feature_is_an_infrastructure_failure() {
    let project = project(&["mut-typo"]);
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok, "{stdout}");
    assert_eq!(pairs(&results), [("mut-typo", "infrastructure-failure")]);
    assert!(stdout.contains("does not have the feature"), "{stdout}");
}

#[test]
fn a_failing_clean_build_stops_the_run() {
    let project = project(&["mut-proof"]);
    let config = project.path().join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap().replace(
        "baseline_command = [\"true\"]",
        "baseline_command = [\"false\"]",
    );
    fs::write(&config, text).unwrap();
    let (ok, _, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok);
    assert!(results.is_empty());
}

#[test]
fn planted_only_needs_a_prefix() {
    let project = project(&["mut-proof"]);
    fs::remove_file(project.path().join(".verus-mutants.toml")).unwrap();
    let (ok, _, _) = run(project.path(), &["list", "--planted-only"]);
    assert!(!ok);
    let (ok, stdout, _) = run(
        project.path(),
        &["list", "--planted-only", "--feature-prefix", "mut-"],
    );
    assert!(ok, "{stdout}");
    assert!(stdout.contains("PF-app.mut-proof"), "{stdout}");
}

#[test]
fn package_filter_selects_and_rejects_unknown_names() {
    let project = project(&["mut-proof"]);
    let (ok, stdout, _) = run(project.path(), &["list", "--planted-only", "-p", "app"]);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("1 mutants"), "{stdout}");
    let (ok, _, _) = run(project.path(), &["list", "--planted-only", "-p", "apq"]);
    assert!(!ok, "a misspelled package must fail");
}
