//! The verdicts through the real binary, with a shell script standing in for Verus: each class in `summary.json`, the exit status
//! with and without `--class-exit-codes`, the clean runs, a summary that is left from an earlier run, and `replay`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// `verus.sh`: what Verus says of `src/lib.rs`, by the number that `checked` returns. 1 is the clean source.
const VERUS: &str = r#"
at() { echo "error: $1"; echo " --> src/lib.rs:$2:5"; echo; }
end() { echo "verification results:: 3 verified, $1 errors"; echo 'error: could not compile `app` (lib) due to 1 previous error'; exit 101; }
[ -z "$BROKEN" ] || { at "assertion failed" 6; end 1; }
case $(sed -n 's/^    \([0-9]*\) \/\/ here$/\1/p' src/lib.rs) in
  1) [ -n "$SILENT" ] || echo "verification results:: 4 verified, 0 errors"; exit 0 ;;
  2) at "postcondition not satisfied" 2; end 1 ;;
  3) echo "verification results:: 4 verified, 0 errors"; exit 0 ;;
  4) at "assertion failed" 6; end 1 ;;
  5) echo "error[E0308]: mismatched types"; echo " --> src/lib.rs:2:5"; exit 101 ;;
  6) at "function body check: resource limit (rlimit) exceeded; consider rerunning with \`--profile\` for more details" 2; end 1 ;;
  7) at "postcondition not satisfied" 2; echo "thread 'rustc' panicked at rust_verify/src/verifier.rs:1:1:"; exit 101 ;;
  8) at "postcondition not satisfied" 2; exit 101 ;;
  9) at "a sentence of tomorrow" 2; end 1 ;;
  10) echo "error: no such command"; exit 1 ;;
esac
"#;

/// The number, its verdict, its outcome and its exit status by class.
const FAULTS: &[(&str, &str, &str, i32)] = &[
    ("2", "refused-by-proof", "killed-by-proof", 0),
    ("3", "survived", "survived", 3),
    ("4", "refused-elsewhere", "killed-elsewhere", 4),
    ("5", "invalid", "invalid", 6),
    ("6", "inconclusive", "timeout", 7),
    ("7", "crashed", "infrastructure-failure", 8),
    ("8", "incomplete", "infrastructure-failure", 9),
    ("9", "unknown-diagnostic", "infrastructure-failure", 10),
    ("10", "tool-failure", "infrastructure-failure", 11),
];

fn project(more: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[package.metadata.verus]\nverify = true\n",
    );
    write(
        "src/lib.rs",
        "fn checked() -> u8 {\n    1 // here\n}\n\nfn other() -> u8 {\n    0\n}\n",
    );
    write("verus.sh", VERUS);
    let mutants: String = FAULTS
        .iter()
        .map(|(number, ..)| {
            format!(
                "[[manual_mutant]]\nid = \"M-{number}\"\nfile = \"src/lib.rs\"\nfn = \"checked\"\nreplace = \"1\"\nwith = \"{number}\"\n\
                 [manual_mutant.oracle]\nkind = \"verus\"\nexpect = \"src/lib.rs::checked\"\n"
            )
        })
        .collect();
    write(
        ".verus-mutants.toml",
        &format!("[verification]\ncommand = [\"sh\", \"verus.sh\"]\n{more}{mutants}"),
    );
    dir
}

fn tool(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(args)
        .current_dir(root)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

fn summary(root: &Path) -> serde_json::Value {
    let file = root.join("target/verus-mutants/summary.json");
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

#[test]
fn each_class_has_its_word_and_on_request_its_exit_status() {
    let project = project("");
    let root = project.path();
    for (number, verdict, outcome, code) in FAULTS {
        let id = format!("M-{number}");
        let args = ["run", "--manual-only", "--mutant", &id];
        let plain = tool(root, &args, &[]);
        assert_eq!(
            plain.status.code(),
            Some(i32::from(*code != 0)),
            "{}",
            text(&plain)
        );
        let result = &summary(root)["results"][0];
        assert_eq!(
            (&result["verdict"], &result["outcome"]),
            (&(*verdict).into(), &(*outcome).into())
        );
        let by_class = tool(root, &[&args[..], &["--class-exit-codes"]].concat(), &[]);
        assert_eq!(by_class.status.code(), Some(*code), "{}", text(&by_class));
        assert_eq!(result["kill"].is_object(), *code == 0, "{verdict}");
    }
    let result = &summary(root)["results"][0];
    assert_eq!(
        result["evidence"],
        serde_json::Value::Null,
        "a failed command rests on no error"
    );
    // All at once: the report names each class, and the worst decides.
    let all = tool(root, &["run", "--manual-only", "--class-exit-codes"], &[]);
    assert_eq!(all.status.code(), Some(8));
    let said = text(&all);
    for line in [
        "1 killed by Verus",
        "1 crashed",
        "1 cut off, or verified nothing",
        "1 with an error this tool does not know",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
}

#[test]
fn the_clean_source_comes_first_and_its_counts_are_shown() {
    let project = project("");
    let root = project.path();
    let args = [
        "run",
        "--manual-only",
        "--mutant",
        "M-2",
        "--class-exit-codes",
    ];
    let good = tool(root, &args, &[]);
    assert_eq!(good.status.code(), Some(0), "{}", text(&good));
    assert!(
        text(&good).contains("baseline of app: 4 verified, 0 errors"),
        "{}",
        text(&good)
    );
    let said = summary(root);
    assert_eq!(said["verdict_rule"], 3);
    let clean = &said["baselines"][0];
    assert_eq!(
        (&clean["package"], &clean["verified"], &clean["errors"]),
        (&"app".into(), &4.into(), &0.into())
    );
    // A baseline that fails, or that does not say what it verified, gives no verdict, and leaves none of the run before.
    for broken in ["BROKEN", "SILENT"] {
        assert!(tool(root, &args, &[]).status.success());
        let bad = tool(root, &args, &[(broken, "1")]);
        assert_eq!(bad.status.code(), Some(12), "{broken}: {}", text(&bad));
        assert!(
            !root.join("target/verus-mutants/summary.json").exists(),
            "{broken}"
        );
        assert!(!tool(root, &args[..4], &[(broken, "1")]).status.success());
    }
}

/// A control's baseline may be a word that the source was verified before. It says so, and a switch refuses it.
#[test]
fn a_baseline_that_verifies_nothing_is_told_and_can_be_refused() {
    let project = project("");
    let root = project.path();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        manifest + "[features]\nmutant = []\n",
    )
    .unwrap();
    fs::write(
        root.join(".verus-mutants.toml"),
        "[planted_features]\nprefix = \"mut-\"\ncommand = [\"sh\", \"verus.sh\"]\nbaseline_command = [\"echo\", \"verified before\"]\n\
         [planted_features.expect.\"PF-app.mut-x\"]\nsite = \"src/lib.rs::checked\"\nobligation = { kind = \"postcondition\" }\n\
         [[planted_features.expect.\"PF-app.mut-x\".edit]]\nfile = \"src/lib.rs\"\nfn = \"checked\"\nreplace = \"1\"\nwith = \"2\"\n",
    )
    .unwrap();
    let good = tool(root, &["run", "--planted-only"], &[]);
    assert!(good.status.success(), "{}", text(&good));
    assert!(
        text(&good).contains("baseline of app: passed, and did not say what it verified"),
        "{}",
        text(&good)
    );
    assert_eq!(
        summary(root)["baselines"][0]["verified"],
        serde_json::Value::Null
    );
    let refused = tool(
        root,
        &[
            "run",
            "--planted-only",
            "--require-verified-baselines",
            "--class-exit-codes",
        ],
        &[],
    );
    assert_eq!(refused.status.code(), Some(12), "{}", text(&refused));
    assert!(text(&refused).contains("--require-verified-baselines"));
    // An obligation that cannot be asked for is refused before any run.
    let config = fs::read_to_string(root.join(".verus-mutants.toml")).unwrap();
    for (wrong, why) in [
        ("{ kind = \"postcondtion\" }", "is none of"),
        ("{ }", "names neither a kind nor a text"),
        ("{ says = [\" \"] }", "an empty text"),
    ] {
        fs::write(
            root.join(".verus-mutants.toml"),
            config.replace("{ kind = \"postcondition\" }", wrong),
        )
        .unwrap();
        let listed = tool(root, &["list", "--planted-only"], &[]);
        assert!(
            !listed.status.success() && text(&listed).contains(why),
            "{wrong}: {}",
            text(&listed)
        );
    }
}

#[test]
fn a_manual_mutant_that_changes_nothing_is_refused() {
    let project = project("");
    let config = fs::read_to_string(project.path().join(".verus-mutants.toml")).unwrap();
    fs::write(
        project.path().join(".verus-mutants.toml"),
        config.replace("with = \"2\"", "with = \"1 /* the same */\""),
    )
    .unwrap();
    let listed = tool(project.path(), &["list", "--manual-only"], &[]);
    assert!(!listed.status.success());
    assert!(
        text(&listed).contains("manual mutant M-2: it changes nothing"),
        "{}",
        text(&listed)
    );
}

/// What the rule until 0.19.1 made of these runs is written over their outcomes; read again, each has its own class.
#[test]
fn kept_runs_are_read_again() {
    let project = project("");
    let root = project.path();
    tool(root, &["run", "--manual-only"], &[]);
    let kept = root.join("kept");
    fs::create_dir(&kept).unwrap();
    fs::rename(root.join("target/verus-mutants/logs"), kept.join("logs")).unwrap();
    let mut old = summary(root);
    for key in ["verdict_rule", "baselines"] {
        old.as_object_mut().unwrap().remove(key);
    }
    for result in old["results"].as_array_mut().unwrap() {
        let result = result.as_object_mut().unwrap();
        result.remove("verdict");
        result.remove("evidence");
        if ["M-6", "M-9", "M-8"].contains(&result["mutant"]["id"].as_str().unwrap()) {
            result.insert("outcome".into(), "killed-by-proof".into());
        }
    }
    fs::remove_file(kept.join("logs/M-3.log")).unwrap();
    fs::write(kept.join("summary.json"), old.to_string()).unwrap();
    let said = text(&tool(root, &["replay", "kept/summary.json"], &[]));
    for line in [
        "killed-by-proof -> refused-by-proof",
        "killed-by-proof -> inconclusive",
        "killed-by-proof -> unknown-diagnostic",
        "killed-by-proof -> incomplete",
        "survived -> (not enough kept)",
        "M-3: survived -> (not enough kept): no log M-3.log",
        "4 with another outcome, or without enough to say",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    let json = tool(root, &["replay", "kept/summary.json", "--json"], &[]);
    let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let two = json
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "M-2")
        .unwrap();
    assert_eq!(
        (&two["verdict"], &two["evidence"]["function"]),
        (&"refused-by-proof".into(), &"checked".into())
    );
    // On another source the edit does not find its place.
    fs::write(root.join("src/lib.rs"), "fn checked() -> u8 {\n    2\n}\n").unwrap();
    let config = root.join(".verus-mutants.toml");
    fs::write(
        &config,
        "[verification]\ncommand = [\"sh\", \"verus.sh\"]\n",
    )
    .unwrap();
    let moved = text(&tool(root, &["replay", "kept/summary.json"], &[]));
    assert!(
        moved.contains("the source is not the one it ran on"),
        "{moved}"
    );
}

/// `--clean-proved`: a package whose clean code was proved elsewhere has no baseline, and the report and the summary say
/// where. The verdicts are as ever. A word for another package, or one without a place, leaves the baseline or is refused.
#[test]
fn a_clean_source_that_was_proved_elsewhere_is_not_proved_again() {
    let project =
        project("baseline_command = [\"sh\", \"-c\", \"echo ran >> $RAN; sh verus.sh\"]\n");
    let root = project.path();
    // Outside of the project, which each worker copies.
    let outside = tempfile::tempdir().unwrap();
    let list = outside.path().join("ran");
    let ran = || {
        fs::read_to_string(&list)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let run = |id: &str, more: &[&str]| {
        let args = ["run", "--manual-only", "--mutant", id, "--class-exit-codes"];
        tool(
            root,
            &[&args[..], more].concat(),
            &[("RAN", list.to_str().unwrap())],
        )
    };
    for (id, code) in [("M-2", 0), ("M-3", 3)] {
        let output = run(id, &["--clean-proved", "app=main at 1234"]);
        assert_eq!(output.status.code(), Some(code), "{}", text(&output));
        assert!(text(&output).contains("baseline of app: not run, proved at main at 1234"));
        let clean = &summary(root)["baselines"][0];
        assert_eq!(clean["proved_at"], "main at 1234");
        assert_eq!(clean["verified"], serde_json::Value::Null);
    }
    assert_eq!(ran(), 0);
    let other = run("M-2", &["--clean-proved", "another=main at 1234"]);
    assert_eq!(other.status.code(), Some(0), "{}", text(&other));
    assert!(text(&other).contains("baseline of app: 4 verified, 0 errors"));
    assert!(summary(root)["baselines"][0].get("proved_at").is_none());
    for refused in [
        &["--clean-proved", "app"][..],
        &["--clean-proved", "app="],
        &["--clean-proved", "=main"],
        &["--clean-proved", "app=main", "--require-verified-baselines"],
    ] {
        assert_eq!(run("M-2", refused).status.code(), Some(2), "{refused:?}");
    }
    assert_eq!(ran(), 1);
}
