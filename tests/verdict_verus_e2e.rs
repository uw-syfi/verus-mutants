//! Every fault of `tests/fixtures/verdicts/faults.toml` on real Verus, and what the tool calls it: the class of the verdict, the
//! kind of the error it rests on, and the exit status. Needs `cargo verus` on PATH and `VERUS_FIXTURE_VSTD`.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const SETTINGS: &str = "[verification]\ntimeout_seconds = 300\nbaseline_timeout_seconds = 900\n";
const FOCUS: &str = r#"["cargo", "verus", "focus", "-p", "{package}"]"#;

fn faults() -> Vec<toml::Table> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/verdicts/faults.toml");
    let table: toml::Table = fs::read_to_string(file).unwrap().parse().unwrap();
    let all = table["fault"].as_array().unwrap().iter();
    all.map(|fault| fault.as_table().unwrap().clone()).collect()
}

fn word<'a>(fault: &'a toml::Table, key: &str) -> &'a str {
    fault.get(key).and_then(|v| v.as_str()).unwrap_or_default()
}

/// The fault as a manual mutant; `more` goes into its oracle.
fn mutant(fault: &toml::Table, more: &str) -> String {
    let text = |key: &str| toml::Value::String(word(fault, key).to_owned());
    format!(
        "\n[[manual_mutant]]\nid = {}\nfile = {}\nreplace = {}\nwith = {}\n[manual_mutant.oracle]\nkind = \"verus\"\nexpect = {}\n{more}",
        text("name"), text("file"), text("replace"), text("with"), text("site")
    )
}

fn run(project: &Path, config: &str, args: &[&str]) -> Output {
    fs::write(project.join(".verus-mutants.toml"), config).unwrap();
    Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        // What is built below the fixture stays from run to run of a test.
        .args([
            "run",
            "--manual-only",
            "--class-exit-codes",
            "--worker-root",
        ])
        .arg(project.join("target/workers"))
        .args(args)
        .current_dir(project)
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

fn summary(project: &Path) -> serde_json::Value {
    let file = project.join("target/verus-mutants/summary.json");
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

/// Each result's verdict, the kind of its evidence, and its outcome, by its id.
fn verdicts(summary: &serde_json::Value) -> BTreeMap<String, (String, String, String)> {
    let word = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    let results = summary["results"].as_array().unwrap().iter();
    results
        .map(|r| {
            let said = (
                word(&r["verdict"]),
                word(&r["evidence"]["kind"]),
                word(&r["outcome"]),
            );
            (word(&r["mutant"]["id"]), said)
        })
        .collect()
}

/// `VERUS_FIXTURE_VERIFY` is not asked here: the tool runs cargo itself, as it does for most projects.
fn project() -> tempfile::TempDir {
    common::fixture("verdicts")
}

#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn every_fault_has_its_class_by_json_and_by_text() {
    let project = project();
    let faults = faults();
    let mutants: String = faults.iter().map(|fault| mutant(fault, "")).collect();
    for structured in [true, false] {
        let config =
            format!("{SETTINGS}command = {FOCUS}\nstructured_output = {structured}\n{mutants}");
        let output = run(project.path(), &config, &[]);
        let log = text(&output);
        assert_eq!(
            output.status.code(),
            Some(10),
            "an unknown error comes first: {log}"
        );
        let said = summary(project.path());
        let got = verdicts(&said);
        assert_eq!(got.len(), faults.len(), "{log}");
        for fault in &faults {
            let (verdict, kind, _) = &got[word(fault, "name")];
            assert_eq!(
                verdict,
                word(fault, "verdict"),
                "{} json={structured}\n{log}",
                word(fault, "name")
            );
            let wanted = word(fault, "kind");
            assert!(
                wanted.is_empty() || kind == wanted,
                "{}: {kind}",
                word(fault, "name")
            );
        }
        assert_eq!(said["verdict_rule"], 3);
        let clean = &said["baselines"][0];
        assert_eq!(
            (
                clean["errors"].as_u64(),
                clean["verified"].as_u64() > Some(5)
            ),
            (Some(0), true)
        );
        // The log is a text either way.
        let kept = fs::read_to_string(
            project
                .path()
                .join("target/verus-mutants/logs/postcondition.log"),
        )
        .unwrap();
        assert!(
            kept.contains("error: postcondition not satisfied\n --> src/cases.rs:")
                && !kept.contains("\"reason\""),
            "{kept}"
        );
    }
}

#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn a_named_obligation_and_a_projects_own_message() {
    let project = project();
    let faults = faults();
    let find = |name: &str| faults.iter().find(|f| word(f, "name") == name).unwrap();
    let ask = |head: &str, fault: &str, more: &str| {
        let config = format!(
            "{SETTINGS}command = {FOCUS}\n{head}{}",
            mutant(find(fault), more)
        );
        let output = run(project.path(), &config, &["--mutant", fault]);
        let code = output.status.code().unwrap();
        assert!(![1, 2, 11, 12].contains(&code), "{}", text(&output));
        (verdicts(&summary(project.path()))[fault].0.clone(), code)
    };
    let right = "obligation = { kind = \"postcondition\", says = [\"r <= 9\"] }\n";
    assert_eq!(
        ask("", "postcondition", right),
        ("refused-by-proof".into(), 0)
    );
    for wrong in [
        "obligation = { kind = \"precondition\" }\n",
        "obligation = { says = [\"r <= 10\"] }\n",
    ] {
        assert_eq!(
            ask("", "postcondition", wrong),
            ("refused-elsewhere".into(), 4),
            "{wrong}"
        );
    }
    let own = "proof_messages = [\"the word of this project\"]\n";
    assert_eq!(ask(own, "custom", ""), ("refused-by-proof".into(), 0));
    assert_eq!(ask("", "custom", ""), ("unknown-diagnostic".into(), 10));
    assert_eq!(ask("", "limit", "").1, 7);
    assert_eq!(ask("", "harmless", "").1, 3);
    assert_eq!(ask("", "type-error", "").1, 6);
}

/// A source that does not verify by itself, and a solver that dies: no verdict, and none of an earlier run is left.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn without_a_clean_baseline_there_is_no_verdict() {
    let project = project();
    let faults = faults();
    let config = format!("{SETTINGS}command = {FOCUS}\n{}", mutant(&faults[0], ""));
    let args = ["--mutant", "postcondition"];
    assert_eq!(run(project.path(), &config, &args).status.code(), Some(0));
    let cases = project.path().join("src/cases.rs");
    let clean = fs::read_to_string(&cases).unwrap();
    fs::write(&cases, clean.replace("assert(x > 2)", "assert(x > 4)")).unwrap();
    let output = run(project.path(), &config, &args);
    assert_eq!(output.status.code(), Some(12), "{}", text(&output));
    assert!(
        text(&output).contains("error: assertion failed"),
        "{}",
        text(&output)
    );
    assert!(!project
        .path()
        .join("target/verus-mutants/summary.json")
        .exists());
}

/// The solver dies only while the fault stands: Verus panics after a baseline that passed.
#[test]
#[ignore = "needs cargo verus and VERUS_FIXTURE_VSTD"]
fn a_solver_that_dies_is_a_crash() {
    let project = project();
    let dead = project.path().join("dead-solver");
    fs::write(&dead, "#!/bin/sh\nexit 3\n").unwrap();
    let asked = "chmod +x dead-solver; if grep -q 'else { 10 }' src/cases.rs; then export VERUS_Z3_PATH=$PWD/dead-solver; fi; exec cargo verus focus -p verdicts";
    let config = format!(
        "{SETTINGS}command = [\"sh\", \"-c\", \"{asked}\"]\n{}",
        mutant(&faults()[0], "")
    );
    let output = run(project.path(), &config, &["--mutant", "postcondition"]);
    let log = text(&output);
    assert_eq!(output.status.code(), Some(8), "{log}");
    assert_eq!(
        verdicts(&summary(project.path()))["postcondition"].0,
        "crashed",
        "{log}"
    );
}
