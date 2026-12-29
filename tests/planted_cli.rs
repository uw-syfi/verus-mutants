//! The planted-control campaign through the real binary, with shell commands
//! standing in for Verus and rustc (no toolchain needed): what each kind of
//! build failure counts as, and the exit status of the run.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The library of `app`: `functions`, then one item per control.
fn library(functions: &str, controls: &[&str]) -> String {
    let mut text = functions.to_owned();
    for (at, control) in controls.iter().enumerate() {
        text.push_str(&format!(
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"{control}\"))]\nconst C{at}: () = ();\n"
        ));
    }
    text
}

/// A one-package workspace whose planted command prints what a build of each
/// control would: a failed proof, a rustc type error, a clean build (which
/// leaves the slot Cargo would), or a Cargo error that says nothing about the
/// program.
fn project(controls: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nstd = []\nmutant = []\n",
    )
    .unwrap();
    fs::write(
        root.join("app/src/lib.rs"),
        library("pub fn f() {}\n", controls),
    )
    .unwrap();
    let script = "case {control} in \
         mut-proof) echo 'error: postcondition not satisfied'; echo ' --> app/src/lib.rs:1:1'; echo 'verification results:: 2 verified, 1 errors'; exit 1;; \
         mut-type) echo 'error[E0308]: mismatched types'; echo ' --> app/src/lib.rs:1:1'; exit 101;; \
         mut-vacuous) d=$CARGO_TARGET_DIR/debug/.fingerprint/app-0123456789abcdef; mkdir -p $d; \
           printf '%s' '{\\\"features\\\":\\\"[\\\\\\\"mutant\\\\\\\"]\\\"}' > $d/lib-app.json; \
           echo 'verification results:: 3 verified, 0 errors'; exit 0;; \
         *) echo 'error: Package `app` does not have the feature `mutant`'; exit 101;; esac";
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
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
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
fn list_names_every_planted_control() {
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
fn a_control_that_builds_fails_the_run_and_is_named() {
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
    assert!(stdout.contains("control `mut-vacuous` of app"), "{stdout}");
}

/// Negative control for the classifier: a build Cargo refuses to start is
/// an infrastructure failure, never a kill.
#[test]
fn a_cargo_error_is_an_infrastructure_failure() {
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

/// Adds `[planted_features.expect]` entries (and `require_sites`) to the
/// project's config: a site string, or an inline table given as `{ ... }`.
/// The fixture's `mut-proof` is refused at `app/src/lib.rs:1`, inside `fn f`;
/// `mut-type` at the same line, by the compiler.
fn expect(project: &tempfile::TempDir, require_sites: bool, entries: &[(&str, &str)]) {
    let config = project.path().join(".verus-mutants.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    if require_sites {
        text = text.replace(
            "prefix = \"mut-\"",
            "prefix = \"mut-\"\nrequire_sites = true",
        );
    }
    text.push_str("\n[planted_features.expect]\n");
    for (id, site) in entries {
        if site.starts_with('{') {
            text.push_str(&format!("\"{id}\" = {site}\n"));
        } else {
            text.push_str(&format!("\"{id}\" = \"{site}\"\n"));
        }
    }
    fs::write(&config, text).unwrap();
}

#[test]
fn a_refusal_at_the_expected_site_passes_the_run() {
    let project = project(&["mut-proof", "mut-type"]);
    expect(
        &project,
        true,
        &[
            ("PF-app.mut-proof", "app/src/lib.rs::f"),
            (
                "PF-app.mut-type",
                r#"{ site = "app/src/lib.rs::f", by = "compiler" }"#,
            ),
        ],
    );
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

/// A control that no run can build is refused before one starts: Cargo ends such a run, and with it the job's other controls.
#[test]
fn a_control_in_a_package_without_the_commands_feature_is_refused_by_list() {
    let project = project(&["mut-proof"]);
    let config = project.path().join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap();
    let with = |command: &str| {
        let line = format!("baseline_command = {command}");
        fs::write(
            &config,
            text.replace("baseline_command = [\"true\"]", &line),
        )
        .unwrap();
        run(project.path(), &["list", "--planted-only"])
    };
    let (ok, stdout, _) = with(r#"["true", "--features", "mutant"]"#);
    assert!(ok, "{stdout}");
    let (ok, stdout, _) = with(r#"["true", "--", "--features", "other"]"#);
    assert!(ok, "the words behind `--` are not Cargo's: {stdout}");
    for command in [
        r#"["true", "--features", "mutant,other"]"#,
        r#"["true", "--features=other"]"#,
    ] {
        let (ok, stdout, _) = with(command);
        assert!(!ok, "{stdout}");
        assert!(stdout.contains("planted control PF-app.mut-proof can never run: its package app has no feature `other`"), "{stdout}");
    }
}

/// The planted test of the site check: a control rigged to be refused at
/// another site than the one it declares must fail the run and be named.
#[test]
fn a_control_refused_away_from_its_site_fails_the_run_and_is_named() {
    let project = project(&["mut-proof"]);
    fs::write(
        project.path().join("app/src/lib.rs"),
        library("pub fn f() {}\n\npub fn g() {}\n", &["mut-proof"]),
    )
    .unwrap();
    expect(&project, true, &[("PF-app.mut-proof", "app/src/lib.rs::g")]);
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok, "{stdout}");
    assert_eq!(pairs(&results), [("mut-proof", "killed-elsewhere")]);
    assert!(stdout.contains("app/src/lib.rs:1 in fn f"), "{stdout}");
    assert!(
        stdout.contains("expected a refusal in app/src/lib.rs::g"),
        "{stdout}"
    );
}

/// The planted test of the refusal kind: a control that must be refused by
/// verification but no longer type-checks (its error inside the expected
/// function) must fail the run and be named, as must a capability control
/// declared compiler-refused that only a proof refuses.
#[test]
fn a_control_refused_by_the_wrong_check_fails_the_run_and_is_named() {
    let project = project(&["mut-proof", "mut-type"]);
    expect(
        &project,
        true,
        &[
            (
                "PF-app.mut-proof",
                r#"{ site = "app/src/lib.rs::f", by = "compiler" }"#,
            ),
            ("PF-app.mut-type", "app/src/lib.rs::f"),
        ],
    );
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok, "{stdout}");
    assert_eq!(
        pairs(&results),
        [
            ("mut-proof", "killed-elsewhere"),
            ("mut-type", "killed-elsewhere")
        ]
    );
    assert!(
        stdout.contains(
            "expected a refusal by verification in app/src/lib.rs::f; refused by the compiler"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "expected a refusal by the compiler in app/src/lib.rs::f; refused by verification"
        ),
        "{stdout}"
    );
}

/// A misspelled key or value in an entry is reported as such.
#[test]
fn a_misspelled_entry_names_the_mistake() {
    for (entry, want) in [
        (
            r#"{ site = "app/src/lib.rs::f", by = "compile" }"#,
            "unknown variant `compile`",
        ),
        (r#"{ sit = "app/src/lib.rs::f" }"#, "unknown field `sit`"),
    ] {
        let project = project(&["mut-proof"]);
        expect(&project, false, &[("PF-app.mut-proof", entry)]);
        let (ok, stdout, _) = run(project.path(), &["list", "--planted-only"]);
        assert!(!ok && stdout.contains(want), "{entry}: {stdout}");
    }
}

#[test]
fn require_sites_refuses_a_control_without_a_site_and_a_stale_entry() {
    let missing = project(&["mut-proof", "mut-type"]);
    expect(&missing, true, &[("PF-app.mut-proof", "app/src/lib.rs::f")]);
    let (ok, stdout, results) = run(missing.path(), &["run", "--planted-only"]);
    assert!(!ok && results.is_empty(), "{stdout}");
    assert!(
        stdout.contains("PF-app.mut-type has no expect entry"),
        "{stdout}"
    );
    let stale = project(&["mut-proof"]);
    expect(
        &stale,
        false,
        &[
            ("PF-app.mut-proof", "app/src/lib.rs::f"),
            ("PF-app.mut-gone", "app/src/lib.rs::f"),
        ],
    );
    let (ok, stdout, _) = run(stale.path(), &["list", "--planted-only"]);
    assert!(
        !ok && stdout.contains("PF-app.mut-gone names no planted control"),
        "{stdout}"
    );
    let malformed = project(&["mut-proof"]);
    expect(
        &malformed,
        false,
        &[("PF-app.mut-proof", "no-function-here")],
    );
    let (ok, stdout, _) = run(malformed.path(), &["list", "--planted-only"]);
    assert!(
        !ok && stdout.contains("is not `path.rs::function`"),
        "{stdout}"
    );
    let unknown_fn = project(&["mut-proof"]);
    expect(
        &unknown_fn,
        false,
        &[("PF-app.mut-proof", "app/src/lib.rs::nowhere")],
    );
    let (ok, stdout, _) = run(unknown_fn.path(), &["list", "--planted-only"]);
    assert!(
        !ok && stdout.contains("no function `nowhere`"),
        "a site naming no function is refused before any build: {stdout}"
    );
}

/// Each control's entry in its own file under an `include` directory: the run
/// reads them as one table, so a control refused at its site passes and a
/// control refused elsewhere fails, as with entries in the main file; a second
/// file for one control stops discovery.
#[test]
fn included_entries_act_as_the_main_table() {
    let project = project(&["mut-proof", "mut-type"]);
    let config = project.path().join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap().replace(
        "prefix = \"mut-\"",
        "prefix = \"mut-\"\nrequire_sites = true",
    );
    fs::write(&config, format!("include = [\"controls.d\"]\n{text}")).unwrap();
    let dir = project.path().join("controls.d");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("PF-app.mut-proof.toml"),
        "[planted_features.expect]\n\"PF-app.mut-proof\" = \"app/src/lib.rs::f\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("PF-app.mut-type.toml"),
        "[planted_features.expect]\n\"PF-app.mut-type\" = { site = \"app/src/lib.rs::f\", by = \"compiler\" }\n",
    )
    .unwrap();
    let (ok, stdout, _) = run(project.path(), &["list", "--planted-only"]);
    assert!(ok && stdout.contains("2 mutants"), "{stdout}");
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(ok, "{stdout}");
    assert_eq!(
        pairs(&results),
        [
            ("mut-proof", "killed-by-proof"),
            ("mut-type", "killed-by-compiler")
        ]
    );

    fs::write(
        dir.join("PF-app.mut-type.toml"),
        "[planted_features.expect]\n\"PF-app.mut-type\" = \"app/src/lib.rs::f\"\n",
    )
    .unwrap();
    let (ok, stdout, results) = run(project.path(), &["run", "--planted-only"]);
    assert!(!ok, "{stdout}");
    assert_eq!(
        pairs(&results),
        [
            ("mut-proof", "killed-by-proof"),
            ("mut-type", "killed-elsewhere")
        ]
    );

    fs::create_dir(project.path().join("more.d")).unwrap();
    fs::copy(
        dir.join("PF-app.mut-type.toml"),
        project.path().join("more.d/PF-app.mut-type.toml"),
    )
    .unwrap();
    let text = fs::read_to_string(&config).unwrap().replacen(
        "include = [\"controls.d\"]",
        "include = [\"controls.d\", \"more.d\"]",
        1,
    );
    fs::write(&config, text).unwrap();
    let (ok, stdout, _) = run(project.path(), &["list", "--planted-only"]);
    assert!(
        !ok && stdout.contains("control PF-app.mut-type is defined twice"),
        "{stdout}"
    );
}
