//! `[planted_features] scoped_command` and `--planted-profile` through the
//! real binary, with a shell script standing in for Verus: a control first
//! verifies only its expected site's module, and anything but a refusal at
//! the site there verifies the whole package, whose verdict stands.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The stand-in for Verus: `verus.sh MODULE FEATURE`, where MODULE is `whole`
/// for the whole package. It appends `MODULE FEATURE` to `ran.log`, then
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
echo "$m $f" >> ran.log
refuse() { echo "error: postcondition not satisfied"; echo "  --> $1:${2:-1}:1"; exit 1; }
clean() { echo "verification results:: 3 verified, 0 errors"; exit 0; }
case "$f" in
  mut-in-a) { [ "$m" = whole ] || [ "$m" = a ]; } && refuse app/src/a.rs; clean ;;
  mut-trait) { [ "$m" = whole ] || [ "$m" = a ]; } && refuse app/src/b.rs; clean ;;
  mut-gone) clean ;;
  mut-root) refuse app/src/lib.rs 3 ;;
  mut-scoped-only) [ "$m" = whole ] && clean; refuse app/src/a.rs ;;
esac
echo "error: unknown feature $f"; exit 101
"#;

fn project(entries: &[(&str, &str)], planted: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let mut manifest = String::from(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\n",
    );
    let mut expect = String::from("[planted_features.expect]\n");
    for (feature, site) in entries {
        manifest.push_str(&format!("{feature} = []\n"));
        expect.push_str(&format!("\"PF-app.{feature}\" = \"{site}\"\n"));
    }
    fs::write(root.join("app/Cargo.toml"), manifest).unwrap();
    fs::write(
        root.join("app/src/lib.rs"),
        "pub mod a;\npub mod b;\npub fn f() {}\n",
    )
    .unwrap();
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

const SCOPED: &str = "command = [\"sh\", \"verus.sh\", \"whole\", \"{feature}\"]\n\
                      scoped_command = [\"sh\", \"verus.sh\", \"{site_module}\", \"{feature}\"]";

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
    // The scoped build succeeded, so Cargo may replay it as fresh: the site's
    // file gets a new mtime before the whole-package run.
    let site = p.path().join("app/src/a.rs");
    let old = set_old_mtime(&site);
    let (ok, text, results, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert_eq!(pairs(&results), [("mut-gone", "survived")]);
    assert_eq!(ran, "a mut-gone\nwhole mut-gone\n");
    assert!(fs::metadata(&site).unwrap().modified().unwrap() > old);
    assert_eq!(fs::read_to_string(&site).unwrap(), "pub fn fa() {}\n");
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

const PROFILE: &str = "command = [\"sh\", \"verus.sh\", \"whole\", \"{feature}\"]\n\
    [planted_features.profiles.fast]\n\
    command = [\"sh\", \"verus.sh\", \"whole\", \"{feature}\"]\n\
    scoped_command = [\"sh\", \"verus.sh\", \"{site_module}\", \"{feature}\"]";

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

fn set_old_mtime(path: &Path) -> std::time::SystemTime {
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::options()
        .append(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    old
}

/// `rebuild_baseline`: the crate root gets a new mtime (content unchanged)
/// before the package's baseline, so a build that left the package fresh
/// without verifying it cannot stand for the baseline.
#[test]
fn rebuild_baseline_touches_the_crate_root_only_when_set() {
    for (rebuild, moved) in [(true, true), (false, false)] {
        let p = project(
            &[("mut-root", "app/src/lib.rs::f")],
            &format!("{SCOPED}\nrebuild_baseline = {rebuild}"),
        );
        let lib = p.path().join("app/src/lib.rs");
        let old = set_old_mtime(&lib);
        let (ok, text, _, _) = run(p.path(), &["run", "--planted-only"]);
        assert!(ok, "{text}");
        assert_eq!(
            fs::metadata(&lib).unwrap().modified().unwrap() > old,
            moved,
            "{text}"
        );
        assert_eq!(
            fs::read_to_string(&lib).unwrap(),
            "pub mod a;\npub mod b;\npub fn f() {}\n"
        );
    }
}

/// Negative control: with no crate root to touch, the run fails before any
/// build instead of trusting a baseline that might not have run.
#[test]
fn rebuild_baseline_without_a_crate_root_fails() {
    let p = project(
        &[("mut-in-a", "app/src/a.rs::fa")],
        &format!("{SCOPED}\nrebuild_baseline = true"),
    );
    fs::rename(
        p.path().join("app/src/lib.rs"),
        p.path().join("app/src/root.rs"),
    )
    .unwrap();
    fs::write(
        p.path().join("app/Cargo.toml"),
        fs::read_to_string(p.path().join("app/Cargo.toml")).unwrap()
            + "\n[lib]\npath = \"src/root.rs\"\n",
    )
    .unwrap();
    let (ok, text, _, ran) = run(p.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert!(text.contains("has no src/lib.rs or src/main.rs"), "{text}");
    assert!(ran.is_empty(), "{text}");
}
