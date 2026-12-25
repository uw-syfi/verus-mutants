//! Cargo's fingerprint slots and the planted controls, through the real binary, with a stand-in for `cargo verus` that
//! keeps slots as Cargo does: a slot left by a build that exited 0 is fresh, and the next command with the same
//! features replays it, exit 0, nothing verified. `planted_verus_e2e.rs` runs the same on real Verus.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

/// It logs `<subcommand> <features> <module or whole> <control>` to `$RAN`, and `TWO AT ONCE` when another one runs.
/// - `mut-in-a`: refused in `a.rs::fa`, which module `a` holds;
/// - `mut-trait`: refused at the trait's ensures in `b.rs::fb`, but only while the impl in module `a` is verified;
/// - `mut-gone`: refused nowhere.
///
/// `$BROKEN`: the crate itself is refused, whatever the control.
/// `$MODE`: `replay` keeps every build fresh whatever is deleted, `elsewhere` builds in another directory, `twice`
/// leaves two slots.
const CARGO: &str = r#"#!/bin/sh
sub=$2 features=clean module=whole control=none verify=yes prev=
for a in "$@"; do
  case "$prev" in
    --cfg) control=${a#verus_mutant=\"}; control=${control%\"} ;;
    --verify-module) module=$a ;;
    --features) features=$a ;;
  esac
  [ "$a" = --no-verify ] && verify=no
  prev=$a
done
echo "$sub $features $module $control" >> "$RAN"
mkdir "$CARGO_TARGET_DIR/busy" 2>/dev/null || echo "TWO AT ONCE" >> "$RAN"
end() { rmdir "$CARGO_TARGET_DIR/busy" 2>/dev/null; exit "$1"; }
[ -z "$SLOW" ] || sleep "$SLOW"
root=$CARGO_TARGET_DIR
[ "$MODE" != elsewhere ] || root=$CARGO_TARGET_DIR/../elsewhere
[ "$sub" != focus ] || root=$root/verus-partial
hash=0123456789abcdef list='[]'
[ "$features" = clean ] || { hash=74e35847b3566e81; list='[\"mutant\"]'; }
slot=$root/debug/.fingerprint/app-$hash
record() { mkdir -p "$1"; echo hash > "$1/lib-app"; printf '{"rustc":1,"features":"%s"}' "$list" > "$1/lib-app.json"; }
refuse() {
  echo "error: postcondition not satisfied"; echo "  --> app/src/$1:1:1"
  echo "verification results:: 2 verified, 1 errors"; end 101
}
if [ -f "$slot/lib-app.json" ] || [ "$MODE" = replay ]; then record "$slot"; echo "    Finished"; end 0; fi
[ -z "$BROKEN" ] || refuse a.rs
case "$control $module" in
  "mut-in-a whole" | "mut-in-a a") refuse a.rs ;;
  "mut-trait whole" | "mut-trait a") refuse b.rs ;;
esac
record "$slot"
[ "$MODE" != twice ] || record "$CARGO_TARGET_DIR/release/.fingerprint/app-$hash"
[ "$verify" = no ] || echo "verification results:: 3 verified, 0 errors"
end 0
"#;

const CONFIG: &str = r#"[planted_features]
prefix = "mut-"
require_sites = true
command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg", 'verus_mutant="{control}"']
baseline_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant"]
scoped_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg",
  'verus_mutant="{control}"', "--verify-module", "{site_module}"]
[planted_features.profiles.verified]
baseline_command = ["echo", "{package}: verified before"]
[planted_features.profiles.built]
baseline_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--no-verify"]
[planted_features.profiles.wrapped]
baseline_command = ["env", "cargo", "verus", "focus", "-p", "{package}", "--features", "mutant"]
[planted_features.expect]
"#;

struct Project {
    dir: tempfile::TempDir,
}

struct Ran {
    ok: bool,
    text: String,
    results: Vec<(String, String)>,
}

impl Ran {
    fn of(root: &Path, output: Output) -> Ran {
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let summary = fs::read_to_string(root.join("target/verus-mutants/summary.json"));
        let summary: serde_json::Value = summary.map_or(serde_json::Value::Null, |s| {
            serde_json::from_str(&s).unwrap()
        });
        let results = summary["results"].as_array().cloned().unwrap_or_default();
        let field = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
        Ran {
            ok: output.status.success(),
            text,
            results: results
                .iter()
                .map(|r| (field(&r["mutant"]["replacement"]), field(&r["outcome"])))
                .collect(),
        }
    }

    fn pairs(&self) -> Vec<(&str, &str)> {
        self.results
            .iter()
            .map(|(control, outcome)| (control.as_str(), outcome.as_str()))
            .collect()
    }
}

/// The workspace `at` with the controls `controls`, of the three the stand-in knows.
fn workspace(at: &Path, controls: &[&str]) {
    let mut library = String::from("pub mod a;\npub mod b;\n");
    let mut config = CONFIG.to_owned();
    for control in controls {
        library.push_str(&format!(
            "#[cfg(all(feature = \"mutant\", verus_mutant = \"{control}\"))]\nconst C: () = ();\n"
        ));
        let site = if *control == "mut-trait" {
            "app/src/b.rs::fb"
        } else {
            "app/src/a.rs::fa"
        };
        config.push_str(&format!("\"PF-app.{control}\" = \"{site}\"\n"));
    }
    for (file, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n"),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nmutant = []\n",
        ),
        ("app/src/lib.rs", &library),
        ("app/src/a.rs", "pub fn fa() {}\n"),
        ("app/src/b.rs", "pub fn fb() {}\n"),
        (".verus-mutants.toml", &config),
    ] {
        let file = at.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
}

impl Project {
    fn new(controls: &[&str]) -> Project {
        let project = Project {
            dir: tempfile::tempdir().unwrap(),
        };
        workspace(&project.root(), controls);
        let cargo = project.dir.path().join("bin/cargo");
        fs::create_dir_all(cargo.parent().unwrap()).unwrap();
        fs::write(&cargo, CARGO).unwrap();
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
        project
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("w")
    }

    fn target(&self) -> PathBuf {
        self.dir.path().join("target")
    }

    fn command(&self, root: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
        let path = std::env::var("PATH").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"));
        command
            .args(["verus-mutants", "run", "--planted-only", "--manifest-path"])
            .arg(root)
            .args(args)
            .env("PATH", format!("{}/bin:{path}", self.dir.path().display()))
            .env("CARGO", std::env::var("CARGO").unwrap()) // `cargo metadata` is the real one
            .env("CARGO_TARGET_DIR", self.target())
            .env("RAN", self.dir.path().join("ran.log"))
            .envs(env.iter().copied());
        command
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Ran {
        let root = self.root();
        Ran::of(&root, self.command(&root, args, env).output().unwrap())
    }

    /// The commands the stand-in ran, without their common part.
    fn ran(&self) -> Vec<String> {
        let log = fs::read_to_string(self.dir.path().join("ran.log")).unwrap_or_default();
        log.lines()
            .map(|line| line.trim_start_matches("focus mutant ").to_owned())
            .collect()
    }

    fn slot(&self, slot: &str, features: &str) -> PathBuf {
        let slot = self.target().join(slot);
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("lib-app"), "hash").unwrap();
        let record = serde_json::json!({ "rustc": 1, "features": features });
        fs::write(slot.join("lib-app.json"), record.to_string()).unwrap();
        slot
    }
}

const MUTANT_SLOT: &str = "verus-partial/debug/.fingerprint/app-74e35847b3566e81";

fn times(directory: &Path) -> BTreeMap<PathBuf, SystemTime> {
    walkdir::WalkDir::new(directory)
        .into_iter()
        .map(|entry| entry.unwrap())
        .map(|entry| {
            let time = entry.metadata().unwrap().modified().unwrap();
            (entry.into_path(), time)
        })
        .collect()
}

/// A survivor and a clean scoped run each leave a fresh slot, which the next command must not replay. No source file and
/// no other slot changes.
#[test]
fn every_command_after_an_exit_0_builds_again() {
    let project = Project::new(&["mut-gone", "mut-in-a", "mut-trait"]);
    let clean = [
        project.slot("debug/.fingerprint/app-0123456789abcdef", "[]"),
        project.slot(
            "verus-partial/debug/.fingerprint/app-0123456789abcdef",
            "[]",
        ),
        project.slot(
            "verus-partial/debug/.fingerprint/app-more-0123456789abcdef",
            "[\"mutant\"]",
        ),
    ];
    let before: Vec<_> = clean.iter().map(|slot| times(slot)).collect();
    let sources = times(&project.root().join("app"));
    let ran = project.run(&[], &[]);
    assert!(!ran.ok, "mut-gone survives: {}", ran.text);
    assert_eq!(
        ran.pairs(),
        [
            ("mut-gone", "survived"),
            ("mut-in-a", "killed-by-proof"),
            ("mut-trait", "killed-by-proof"),
        ],
        "{}",
        ran.text
    );
    assert_eq!(
        project.ran(),
        [
            "whole none",
            "a mut-gone",
            "whole mut-gone",
            "a mut-in-a",
            "b mut-trait",
            "whole mut-trait",
        ]
    );
    let after: Vec<_> = clean.iter().map(|slot| times(slot)).collect();
    assert_eq!(before, after);
    assert_eq!(sources, times(&project.root().join("app")));
    assert!(!project.target().join(MUTANT_SLOT).exists());
    for line in [
        "planted app: mut-gone\n",
        "planted baseline: cargo verus focus -p app --features mutant\n",
    ] {
        assert!(ran.text.contains(line), "{}", ran.text);
    }
}

/// A run killed between its command's exit and the deletion leaves a fresh slot.
#[test]
fn the_slot_a_killed_run_left_is_forgotten_first() {
    for profile in [&[] as &[&str], &["--planted-profile", "verified"]] {
        let project = Project::new(&["mut-in-a"]);
        project.slot(MUTANT_SLOT, "[\"mutant\"]");
        let ran = project.run(profile, &[]);
        assert!(ran.ok, "{}", ran.text);
        assert_eq!(ran.pairs(), [("mut-in-a", "killed-by-proof")]);
    }
}

/// `--baseline-only` builds the clean package anew, whatever an earlier build left, and runs no control; a broken package, an
/// exit 0 that verified nothing and a package without a control fail it.
#[test]
fn baseline_only_runs_the_baseline_and_no_control() {
    let only = ["--baseline-only", "-p", "app"];
    let project = Project::new(&["mut-gone", "mut-in-a"]);
    project.slot(MUTANT_SLOT, "[\"mutant\"]");
    let ran = project.run(&only, &[]);
    assert!(ran.ok, "{}", ran.text);
    assert_eq!(project.ran(), ["whole none"]);
    for line in [
        "planted baseline: cargo verus focus -p app --features mutant\n",
        "planted app: baseline passed (",
    ] {
        assert!(ran.text.contains(line), "{}", ran.text);
    }
    assert!(!project.target().join(MUTANT_SLOT).exists());

    project.slot(MUTANT_SLOT, "[\"mutant\"]");
    for (env, why) in [
        (("BROKEN", "1"), "baseline failed: cargo verus focus"),
        (
            ("MODE", "replay"),
            "without a `verification results::` line",
        ),
    ] {
        let ran = project.run(&only, &[env]);
        assert!(!ran.ok && ran.text.contains(why), "{}", ran.text);
        assert!(!ran.text.contains("baseline passed"), "{}", ran.text);
    }

    let project = Project::new(&[]);
    let ran = project.run(&only, &[]);
    assert!(
        !ran.ok && ran.text.contains("no planted control in [\"app\"]"),
        "{}",
        ran.text
    );
    assert!(project.ran().is_empty());
    let ran = project.run(&["--baseline-only"], &[]);
    assert!(!ran.ok && ran.text.contains("--package"), "{}", ran.text);
}

/// Negative control: a baseline that wraps cargo builds too, so a broken crate does not pass on an old build.
#[test]
fn a_wrapped_baseline_does_not_replay_an_old_build() {
    let wrapped = ["--planted-profile", "wrapped"];
    let project = Project::new(&["mut-in-a"]);
    project.slot(MUTANT_SLOT, "[\"mutant\"]");
    let ran = project.run(&wrapped, &[("BROKEN", "1")]);
    assert!(!ran.ok && ran.results.is_empty(), "{}", ran.text);
    assert!(
        ran.text.contains("baseline failed: env cargo"),
        "{}",
        ran.text
    );
    let ran = project.run(&wrapped, &[]);
    assert!(ran.ok, "{}", ran.text);
    assert_eq!(ran.pairs(), [("mut-in-a", "killed-by-proof")]);
}

/// Negative control: an exit 0 that verified nothing is no verdict, for a baseline and for a control. The control's
/// whole-package run does not follow.
#[test]
fn an_exit_0_without_a_results_line_is_an_infrastructure_failure() {
    let replay = [("MODE", "replay")];
    let project = Project::new(&["mut-in-a"]);
    let ran = project.run(&[], &replay);
    let why = "without a `verification results::` line";
    assert!(!ran.ok && ran.results.is_empty(), "{}", ran.text);
    assert!(
        ran.text.contains("planted baseline of app") && ran.text.contains(why),
        "{}",
        ran.text
    );

    let project = Project::new(&["mut-in-a"]);
    let ran = project.run(&["--planted-profile", "verified"], &replay);
    assert!(!ran.ok && ran.text.contains(why), "{}", ran.text);
    assert_eq!(ran.pairs(), [("mut-in-a", "infrastructure-failure")]);
    assert_eq!(project.ran(), ["a mut-in-a"]);
}

/// Negative control: a build that is not where it is looked for, or not alone there, is no verdict.
#[test]
fn an_exit_0_that_left_no_slot_or_two_is_an_infrastructure_failure() {
    for (mode, why) in [
        ("elsewhere", "left 0 slots of app"),
        ("twice", "left 2 slots of app"),
    ] {
        let project = Project::new(&["mut-gone"]);
        let ran = project.run(&[], &[("MODE", mode)]);
        assert!(!ran.ok && ran.results.is_empty(), "{}", ran.text);
        assert!(ran.text.contains(why), "{mode}: {}", ran.text);
        let project = Project::new(&["mut-gone"]);
        let ran = project.run(&["--planted-profile", "verified"], &[("MODE", mode)]);
        assert!(!ran.ok && ran.text.contains(why), "{mode}: {}", ran.text);
        assert_eq!(ran.pairs(), [("mut-gone", "infrastructure-failure")]);
        assert_eq!(project.target().join(MUTANT_SLOT).exists(), mode == "twice");
    }
}

/// A baseline that only builds needs no results line, and its slot is forgotten too.
#[test]
fn a_baseline_that_only_builds_is_forgotten() {
    let project = Project::new(&["mut-in-a"]);
    let ran = project.run(&["--planted-profile", "built"], &[]);
    assert!(ran.ok, "{}", ran.text);
    assert_eq!(ran.pairs(), [("mut-in-a", "killed-by-proof")]);
}

/// Two runs of one package on one target directory, from two checkouts as CI's shards are: one command at a time, and
/// neither replays the other's.
#[test]
fn two_runs_of_a_package_at_the_same_time_take_turns() {
    let project = Project::new(&["mut-gone", "mut-trait"]);
    let other = project.dir.path().join("w2");
    workspace(&other, &["mut-gone", "mut-in-a"]);
    let slow = [("SLOW", "0.3")];
    let quiet = |mut command: Command| {
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = quiet(project.command(&project.root(), &[], &slow));
    let second = quiet(project.command(&other, &[], &slow));
    let first = Ran::of(&project.root(), first.wait_with_output().unwrap());
    let second = Ran::of(&other, second.wait_with_output().unwrap());
    assert_eq!(
        first.pairs(),
        [("mut-gone", "survived"), ("mut-trait", "killed-by-proof")],
        "{}",
        first.text
    );
    assert_eq!(
        second.pairs(),
        [("mut-gone", "survived"), ("mut-in-a", "killed-by-proof")],
        "{}",
        second.text
    );
    let ran = project.ran();
    assert_eq!(ran.len(), 9, "{ran:?}");
    assert!(!ran.contains(&"TWO AT ONCE".to_owned()), "{ran:?}");
    let waited = "waiting for another run's control of app";
    assert!(first.text.contains(waited) || second.text.contains(waited));
}

/// The slots are looked for where Cargo builds, also when a Cargo config file says so.
#[test]
fn the_target_directory_is_cargos() {
    let project = Project::new(&["mut-gone"]);
    let config = project.root().join(".cargo/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(config, "[build]\ntarget-dir = \"../configured\"\n").unwrap();
    let root = project.root();
    let mut command = project.command(&root, &[], &[]);
    let ran = Ran::of(
        &root,
        command.env_remove("CARGO_TARGET_DIR").output().unwrap(),
    );
    assert_eq!(ran.pairs(), [("mut-gone", "survived")], "{}", ran.text);
    let locked = |at: &str| {
        let lock = project
            .dir
            .path()
            .join(at)
            .join(".verus-mutants-slot-app.lock");
        lock.is_file()
    };
    assert!(locked("configured") && !locked("target") && !locked("w/target"));
}
