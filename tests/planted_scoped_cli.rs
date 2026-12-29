//! `[planted_features] scoped_command` and `--planted-profile` through the
//! real binary, with a shell script standing in for Verus: a control first
//! verifies only its expected site's module, and anything but a refusal at
//! the site there verifies the whole package, whose verdict stands.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The stand-in for Verus: `verus.sh MODULE CONTROL`, where MODULE is `whole`
/// for the whole package. It appends `MODULE CONTROL` to `ran.log`, then
/// prints what Verus would for that control:
/// - `mut-in-a`: refused in `a.rs::fa`, which module `a` holds;
/// - `mut-trait`: refused at the trait's ensures in `b.rs::fb`, but only
///   while verifying the impl in module `a` (verifying `b` alone is clean);
/// - `mut-gone`: no longer refused anywhere (a dead control);
/// - `mut-root`: refused in `lib.rs::f` (the crate root: never scoped);
/// - `mut-scoped-only`: refused at its site only under a scoped run, clean
///   when the whole package verifies (impossible for Verus; it shows that a
///   scoped refusal alone decides a pass).
const VERUS: &str = r#"m=$1 f=$2
echo "$m $f" >> "${PWD%/target/verus-mutants-sources/copy}/ran.log"
refuse() { echo "error: postcondition not satisfied"; echo "  --> $1:${2:-1}:1"; echo "verification results:: 2 verified, 1 errors"; exit 1; }
clean() {
  d=$CARGO_TARGET_DIR/verus-partial/debug/.fingerprint/app-0123456789abcdef; mkdir -p $d
  echo '{"features":"[\"mutant\"]"}' > $d/lib-app.json
  echo "verification results:: 3 verified, 0 errors"; exit 0; }
case "$f" in
  mut-in-a) { [ "$m" = whole ] || [ "$m" = a ]; } && refuse app/src/a.rs; clean ;;
  mut-trait) { [ "$m" = whole ] || [ "$m" = a ]; } && refuse app/src/b.rs; clean ;;
  mut-gone) clean ;;
  mut-root) refuse app/src/lib.rs 3 ;;
  mut-scoped-only) [ "$m" = whole ] && clean; refuse app/src/a.rs ;;
esac
echo "error: unknown control $f"; exit 101
"#;

const LIB: &str = "pub mod a;\npub mod b;\npub fn f() {}\n";

fn project(entries: &[(&str, &str)], planted: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let manifest =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nmutant = []\n";
    let mut library = String::from(LIB);
    let mut expect = String::from("[planted_features.expect]\n");
    for (control, site) in entries {
        library.push_str(&format!(
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"{control}\"))]\nconst C: () = ();\n"
        ));
        expect.push_str(&format!("\"PF-app.{control}\" = \"{site}\"\n"));
    }
    fs::write(root.join("app/Cargo.toml"), manifest).unwrap();
    fs::write(root.join("app/src/lib.rs"), library).unwrap();
    fs::write(root.join("app/src/a.rs"), "pub fn fa() {}\n").unwrap();
    fs::write(root.join("app/src/b.rs"), "pub fn fb() {}\n").unwrap();
    fs::write(root.join("verus.sh"), VERUS).unwrap();
    fs::write(
        root.join(".verus-mutants.toml"),
        format!(
            "[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n\
             baseline_command = [\"true\"]\n{planted}\n{expect}"
        ),
    )
    .unwrap();
    dir
}

const SCOPED: &str = "command = [\"sh\", \"verus.sh\", \"whole\", \"{control}\"]\n\
                      scoped_command = [\"sh\", \"verus.sh\", \"{site_module}\", \"{control}\"]";

fn run(root: &Path, args: &[&str]) -> (bool, String, Vec<(String, String)>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .arg("verus-mutants")
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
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
    let ran = fs::read_to_string(root.join("ran.log")).unwrap_or_default();
    (output.status.success(), text, results, ran)
}

fn pairs(results: &[(String, String)]) -> Vec<(&str, &str)> {
    results
        .iter()
        .map(|(feature, outcome)| (feature.as_str(), outcome.as_str()))
        .collect()
}

#[test]
fn a_refusal_at_the_site_within_its_module_passes_without_the_whole_package() {
    let p = project(&[("mut-in-a", "app/src/a.rs::fa")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(pairs(&results), [("mut-in-a", "killed-by-proof")]);
    assert_eq!(ran, "a mut-in-a\n");
    assert!(
        text.contains("refused at its site within module a"),
        "{text}"
    );
}

/// The refusal belongs to another module (a trait's ensures checked at an
/// impl elsewhere): the scoped run misses it, the whole package finds it.
#[test]
fn a_refusal_checked_in_another_module_falls_back_to_the_whole_package() {
    let p = project(&[("mut-trait", "app/src/b.rs::fb")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(pairs(&results), [("mut-trait", "killed-by-proof")]);
    assert_eq!(ran, "b mut-trait\nwhole mut-trait\n");
    assert!(
        text.contains("module b alone: Survived") && text.contains("verifying the whole package"),
        "{text}"
    );
}

/// Negative control: a dead control is never passed by the scoped run; it
/// fails after the whole package also builds.
#[test]
fn a_control_refused_nowhere_still_fails() {
    let p = project(&[("mut-gone", "app/src/a.rs::fa")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert_eq!(pairs(&results), [("mut-gone", "survived")]);
    assert_eq!(ran, "a mut-gone\nwhole mut-gone\n");
}

/// Negative control: a refusal outside the site under the scoped run does not
/// pass either; the whole package decides (here: refused elsewhere, a failure).
#[test]
fn a_scoped_refusal_away_from_the_site_falls_back_and_fails() {
    let p = project(&[("mut-trait", "app/src/a.rs::fa")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert_eq!(pairs(&results), [("mut-trait", "killed-elsewhere")]);
    assert_eq!(ran, "a mut-trait\nwhole mut-trait\n");
}

#[test]
fn a_crate_root_site_runs_the_whole_package_only() {
    let p = project(&[("mut-root", "app/src/lib.rs::f")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(pairs(&results), [("mut-root", "killed-by-proof")]);
    assert_eq!(ran, "whole mut-root\n");
}

/// The scoped run's refusal at the site decides the pass by itself (with
/// Verus a whole-package run reports the same refusal); the whole package is
/// not re-run to confirm it.
#[test]
fn a_scoped_refusal_at_the_site_is_not_rerun() {
    let p = project(&[("mut-scoped-only", "app/src/a.rs::fa")], SCOPED);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(pairs(&results), [("mut-scoped-only", "killed-by-proof")]);
    assert_eq!(ran, "a mut-scoped-only\n");
}

const PROFILE: &str = "command = [\"sh\", \"verus.sh\", \"whole\", \"{control}\"]\n\
    [planted_features.profiles.fast]\n\
    command = [\"sh\", \"verus.sh\", \"whole\", \"{control}\"]\n\
    scoped_command = [\"sh\", \"verus.sh\", \"{site_module}\", \"{control}\"]";

#[test]
fn a_profile_replaces_the_commands_only_when_named() {
    let plain = project(&[("mut-in-a", "app/src/a.rs::fa")], PROFILE);
    let (ok, text, _, ran) = run(plain.path(), &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(ran, "whole mut-in-a\n");
    let fast = project(&[("mut-in-a", "app/src/a.rs::fa")], PROFILE);
    let (ok, text, _, ran) = run(
        fast.path(),
        &["run", "--planted-only", "--planted-profile", "fast"],
    );
    assert!(ok, "{text}");
    assert_eq!(ran, "a mut-in-a\n");
}

/// Negative control: an unknown profile is an error, not the default commands.
#[test]
fn an_unknown_profile_fails_before_any_build() {
    let p = project(&[("mut-in-a", "app/src/a.rs::fa")], PROFILE);
    let (ok, text, results, ran) = run(
        p.path(),
        &["run", "--planted-only", "--planted-profile", "fsat"],
    );
    assert!(!ok, "{text}");
    assert!(text.contains("--planted-profile fsat"), "{text}");
    assert!(results.is_empty() && ran.is_empty(), "{text}");
}

/// Negative control: a profile key the tool does not know is refused, so a
/// misspelled `scoped_command` cannot silently leave scoping off.
#[test]
fn a_misspelled_profile_key_is_refused() {
    let p = project(
        &[("mut-in-a", "app/src/a.rs::fa")],
        "command = [\"true\"]\n[planted_features.profiles.fast]\nscope_command = [\"true\"]",
    );
    let (ok, text, _, ran) = run(
        p.path(),
        &["run", "--planted-only", "--planted-profile", "fast"],
    );
    assert!(!ok, "{text}");
    assert!(text.contains("scope_command"), "{text}");
    assert!(ran.is_empty(), "{text}");
}

/// Negative control: a profile of the older form would leave every control off.
#[test]
fn a_command_with_a_feature_per_control_is_refused() {
    let p = project(
        &[("mut-in-a", "app/src/a.rs::fa")],
        "[planted_features.profiles.old]\ncommand = [\"cargo\", \"verus\", \"focus\", \"--features\", \"{feature}\"]",
    );
    let (ok, text, _, _) = run(p.path(), &["list", "--planted-only"]);
    assert!(
        !ok && text.contains("a control is no Cargo feature"),
        "{text}"
    );
}
