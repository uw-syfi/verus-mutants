//! `run --planted-only --together` through the real binary, with a shell script standing in for Verus: controls of different modules share a run, and a control
//! counts as refused there only when every error lies at the place of exactly one of them.

use std::fs;
use std::path::Path;
use std::process::Command;

/// `verus.sh CONTROL --verify-module M..`: writes down what it was asked, then refuses, in the modules it was asked for, each file that holds a planted `2`
/// at its line. A planted `3` is refused in `lib.rs`, another function than its own; a `4` reaches the solver's limit, in the words of Verus 0.2026.12.27; a `5` does not compile. A `1 + 0` is harmless,
/// but is refused too while another file calls `g` where it did not, or holds an `8`: as when both functions come to stand in one circle of calls. A planted `9`
/// is refused, and the first one of a run upsets the solver at `g`, the function behind it: an error too many.
const VERUS: &str = r#"echo "$@" >> $CARGO_TARGET_DIR/ran.log; shift; n=0
while [ $# -gt 0 ]; do f=app/src/$2.rs; shift 2
  grep -q '{ 1 + 0 }' $f && grep -q -e '{ g() }' -e '{ 8 }' app/src/*.rs && { n=$((n+1)); echo "error: decreases not satisfied at call"; echo " --> $f:1:1"; echo; }
  grep -q -e '{ g() }' -e '{ 8 }' $f && { n=$((n+1)); echo "error: postcondition not satisfied"; echo " --> $f:1:1"; echo; }
  grep -q '{ 9 }' $f && { n=$((n+1)); echo "error: postcondition not satisfied"; echo " --> $f:1:1"; echo; }
  grep -q '{ 9 }' $f && [ -z "$upset" ] && { upset=1; n=$((n+1)); echo "error: assertion failed"; echo " --> $f:3:1"; echo; }
  grep -q '{ 5 }' $f && { echo "error[E0308]: mismatched types"; echo " --> $f:1:1"; exit 101; }
  grep -q '{ 2 }' $f && { n=$((n+1)); echo "error: postcondition not satisfied"; echo " --> $f:1:1"; echo; }
  grep -q '{ 3 }' $f && { n=$((n+1)); echo "error: assertion failed"; echo " --> app/src/lib.rs:5:1"; echo; }
  grep -q '{ 4 }' $f && { n=$((n+1)); echo "error: function body check: resource limit (rlimit) exceeded; consider rerunning with --profile for more details"; echo " --> $f:1:1"; echo; }
done
if [ $n = 0 ]; then d=$CARGO_TARGET_DIR/debug/.fingerprint/app-0123456789abcdef; mkdir -p $d
  printf '%s' '{"features":"[\"mutant\"]"}' > $d/lib-app.json; echo 'verification results:: 3 verified, 0 errors'; exit 0; fi
echo "verification results:: 3 verified, $n errors"; echo 'error: could not compile `app` (lib)'; exit 101
"#;

/// One control a file: `f()` gives another number.
fn project(planted: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nmutant = []\n",
    );
    write(
        "app/src/lib.rs",
        "mod a;\nmod b;\nmod c;\n\npub fn other() {}\n",
    );
    for module in ["a", "b", "c"] {
        write(
            &format!("app/src/{module}.rs"),
            "pub fn f() -> u64 { 1 }\n\npub fn g() -> u64 { 7 }\n",
        );
    }
    write("verus.sh", VERUS);
    let sh = "[\"sh\", \"verus.sh\", \"{control}\", \"--verify-module\", \"{site_module}\"]";
    write(
        ".verus-mutants.toml",
        &format!(
            "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\ncommand = {sh}\nscoped_command = {sh}\n\
             baseline_command = [\"true\"]\n"
        ),
    );
    for (name, with) in planted {
        let (id, module) = (format!("PF-app.mut-{name}"), &name[..1]);
        write(
            &format!("controls.d/{id}.toml"),
            &format!(
                "[planted_features.expect.\"{id}\"]\nsite = \"app/src/{module}.rs::f\"\n[[planted_features.expect.\"{id}\".edit]]\n\
                 file = \"app/src/{module}.rs\"\nfn = \"f\"\nreplace = \"1\"\nwith = \"{with}\"\n"
            ),
        );
    }
    fs::create_dir(root.join("build")).unwrap();
    dir
}

/// Whether the run passed, its output, each control's outcome, and what the stand-in was asked.
fn run(root: &Path, more: &[&str]) -> (bool, String, Vec<(String, String)>, Vec<String>) {
    let _ = fs::remove_file(root.join("build/ran.log"));
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "run", "--planted-only", "--manifest-path"])
        .arg(root)
        .args(more)
        .env("CARGO_TARGET_DIR", root.join("build"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    let json = fs::read_to_string(root.join("target/verus-mutants/summary.json"))
        .unwrap_or_else(|_| panic!("{text}"));
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let word = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    let results = json["results"].as_array().unwrap().iter();
    let outcomes = results
        .map(|r| (word(&r["mutant"]["replacement"]), word(&r["outcome"])))
        .collect();
    let asked = fs::read_to_string(root.join("build/ran.log")).unwrap();
    (
        output.status.success(),
        text,
        outcomes,
        asked.lines().map(str::to_owned).collect(),
    )
}

fn said(outcomes: &[(String, String)]) -> Vec<(&str, &str)> {
    outcomes
        .iter()
        .map(|(name, outcome)| (name.as_str(), outcome.as_str()))
        .collect()
}

#[test]
fn controls_of_different_modules_share_a_run_and_one_module_has_one() {
    let dir = project(&[("a", "2"), ("a-more", "2"), ("b", "2"), ("c", "2")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(ok, "{text}");
    let killed = |name| (name, "killed-by-proof");
    assert_eq!(
        said(&outcomes),
        [
            killed("mut-a"),
            killed("mut-a-more"),
            killed("mut-b"),
            killed("mut-c")
        ]
    );
    assert_eq!(
        asked,
        [
            "together --verify-module a --verify-module b --verify-module c",
            "mut-a-more --verify-module a"
        ]
    );
    // One line a control, as a run of it alone prints it.
    for name in ["mut-a", "mut-b", "mut-c", "mut-a-more"] {
        assert!(
            text.contains(&format!(
                "planted app: {name}\nplanted   refused at its site"
            )),
            "{text}"
        );
    }
    assert_eq!(
        text.matches("planted   KilledByProof (").count(),
        4,
        "{text}"
    );
    let (ok, text, alone, asked) = run(dir.path(), &[]);
    assert!(ok && asked.len() == 4, "{text}");
    assert_eq!(alone, outcomes, "the same answers one by one");
}

/// `list --together` names the run that each control shares, as `run --together` makes it: a plan can keep a run's controls in one job.
#[test]
fn the_list_says_which_controls_share_a_run() {
    let dir = project(&[
        ("a", "2"),
        ("a-more", "2"),
        ("a-most", "2"),
        ("b", "2"),
        ("b-more", "2"),
    ]);
    let ask = |more: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
            .args(["verus-mutants", "list", "--planted-only", "--json"])
            .arg("--manifest-path")
            .arg(dir.path())
            .args(more)
            .output()
            .unwrap()
    };
    let list = |more: &[&str]| -> Vec<(String, Option<u64>)> {
        let output = ask(more);
        assert!(output.status.success(), "{output:?}");
        let list: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let of = |c: &serde_json::Value| {
            let id = c["id"].as_str().unwrap().to_owned();
            (id, c.get("turn").map(|turn| turn.as_u64().unwrap()))
        };
        list.as_array().unwrap().iter().map(of).collect()
    };
    assert!(list(&[]).iter().all(|(_, turn)| turn.is_none()));
    let turns = list(&["--together"]);
    let wanted = [
        ("PF-app.mut-a", Some(1)),
        ("PF-app.mut-a-more", Some(2)),
        ("PF-app.mut-a-most", None),
        ("PF-app.mut-b", Some(1)),
        ("PF-app.mut-b-more", Some(2)),
    ];
    let wanted = wanted.map(|(id, turn)| (id.to_owned(), turn));
    assert_eq!(turns, wanted);
    // Asked by name in one job, the controls of a turn share one run there too.
    let second = [
        "--mutant",
        "PF-app.mut-a-more",
        "--mutant",
        "PF-app.mut-b-more",
    ];
    let (ok, text, outcomes, asked) = run(dir.path(), &[&["--together"], &second[..]].concat());
    assert!(ok && outcomes.len() == 2, "{text}");
    assert_eq!(asked, ["together --verify-module a --verify-module b"]);
    // The command of one module stands in a profile alone, as in Coral: with the run's profile the answer is the same, and without it the list
    // refuses, where it would say that no control shares.
    let config = dir.path().join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap();
    let scoped = text
        .lines()
        .find(|line| line.starts_with("scoped_command"))
        .unwrap();
    let text = text.replace(&format!("{scoped}\n"), "");
    let text = format!("{text}[planted_features.profiles.quick]\n{scoped}\n");
    fs::write(&config, text).unwrap();
    assert_eq!(list(&["--together", "--planted-profile", "quick"]), wanted);
    let refused = ask(&["--together"]);
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && why.contains("name it by --planted-profile"),
        "{why}"
    );
    let refused = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .args(["verus-mutants", "run", "--planted-only", "--together"])
        .arg("--manifest-path")
        .arg(dir.path())
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && why.contains("name it by --planted-profile"),
        "nor does the run ask each alone in silence: {why}"
    );
}

#[test]
fn one_that_is_not_refused_is_asked_alone_and_survives() {
    let dir = project(&[("a", "2"), ("b", "1 + 0"), ("c", "2")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(!ok, "{text}");
    assert_eq!(
        said(&outcomes),
        [
            ("mut-a", "killed-by-proof"),
            ("mut-b", "survived"),
            ("mut-c", "killed-by-proof")
        ]
    );
    assert_eq!(
        asked.len(),
        3,
        "together, then the module and the package of the one: {asked:?}"
    );
    assert!(
        asked[1..].iter().all(|line| line.starts_with("mut-b ")),
        "{asked:?}"
    );
}

/// The one way by which a control that nothing refuses alone could be called refused beside another: the other calls what its function did not call, and so upsets
/// its neighbour. Such a control shares no run.
#[test]
fn one_that_only_its_neighbour_upsets_is_not_called_refused() {
    let dir = project(&[("a", "g()"), ("b", "1 + 0"), ("c", "2")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(!ok, "{text}");
    let wanted = [
        ("mut-a", "killed-by-proof"),
        ("mut-b", "survived"),
        ("mut-c", "killed-by-proof"),
    ];
    assert_eq!(said(&outcomes), wanted, "{text}");
    assert_eq!(
        asked[0], "together --verify-module b --verify-module c",
        "the one that calls is not beside them"
    );
    // Control of the stand-in: planted together, both would lie at their places.
    fs::write(
        dir.path().join("app/src/a.rs"),
        "pub fn f() -> u64 { g() }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("app/src/b.rs"),
        "pub fn f() -> u64 { 1 + 0 }\n",
    )
    .unwrap();
    let mut both = Command::new("sh");
    both.args([
        "verus.sh",
        "x",
        "--verify-module",
        "a",
        "--verify-module",
        "b",
    ])
    .current_dir(dir.path());
    let both = both
        .env("CARGO_TARGET_DIR", dir.path().join("build"))
        .output()
        .unwrap();
    let both = String::from_utf8_lossy(&both.stdout).into_owned();
    let at = |file: &str| both.contains(&format!("--> app/src/{file}.rs:1:1"));
    assert!(at("a") && at("b") && both.contains(", 2 errors"), "{both}");
}

/// An error too many in the module of one of them: that one leaves and is asked alone, the others are asked together once more, and only that run counts.
#[test]
fn one_whose_module_has_an_error_too_many_leaves_and_the_others_are_asked_once_more() {
    let dir = project(&[("a", "9"), ("b", "2"), ("c", "1 + 0")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(!ok, "{text}");
    let wanted = [
        ("mut-a", "killed-by-proof"),
        ("mut-b", "killed-by-proof"),
        ("mut-c", "survived"),
    ];
    assert_eq!(said(&outcomes), wanted, "{text}");
    assert_eq!(
        asked[..3],
        [
            "together --verify-module a --verify-module b --verify-module c",
            "together --verify-module b --verify-module c",
            "mut-a --verify-module a"
        ]
    );
    assert!(
        asked[3..].iter().all(|line| line.starts_with("mut-c ")),
        "b, refused in the exact run, is not asked again; c, missing there, is: {asked:?}"
    );
    assert!(
        text.contains(
            "run 1: an error too many beside mut-a: asked alone, the other 2 together once more"
        ) && text.contains("run 1 once more: 1 refused, each at its site"),
        "{text}"
    );
    // Too few are left to share.
    let dir = project(&[("a", "9"), ("b", "2")]);
    let (ok, text, _, asked) = run(dir.path(), &["--together"]);
    assert!(ok, "{text}");
    assert_eq!(
        asked,
        [
            "together --verify-module a --verify-module b",
            "mut-a --verify-module a",
            "mut-b --verify-module b"
        ]
    );
}

/// The second run has an error too many as well: it counts for nobody, and there is no third.
#[test]
fn a_second_run_that_is_not_exact_counts_for_nobody() {
    let dir = project(&[("a", "9"), ("b", "9"), ("c", "2")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(ok && outcomes.len() == 3, "{text}");
    assert_eq!(
        asked,
        [
            "together --verify-module a --verify-module b --verify-module c",
            "together --verify-module b --verify-module c",
            "mut-a --verify-module a",
            "mut-b --verify-module b",
            "mut-c --verify-module c"
        ]
    );
    assert!(
        text.contains("run 1 once more: 0 refused, each at its site")
            && text.contains("2 to be asked alone"),
        "{text}"
    );
}

/// The same upset by a way that no text shows (the `8`): both errors lie at their places, and one is about termination. The run speaks for none.
#[test]
fn an_error_about_termination_makes_the_run_speak_for_none() {
    let dir = project(&[("a", "8"), ("b", "1 + 0"), ("c", "2")]);
    let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
    assert!(!ok, "{text}");
    let wanted = [
        ("mut-a", "killed-by-proof"),
        ("mut-b", "survived"),
        ("mut-c", "killed-by-proof"),
    ];
    assert_eq!(said(&outcomes), wanted, "{text}");
    assert_eq!(
        asked[0],
        "together --verify-module a --verify-module b --verify-module c"
    );
    assert!(
        text.contains("0 refused, each at its site") && text.contains("3 to be asked alone"),
        "{text}"
    );
}

#[test]
fn an_error_elsewhere_a_compile_error_or_a_limit_gives_no_control_a_pass_that_it_would_not_have_alone(
) {
    for (with, outcome, alone) in [
        ("3", "killed-elsewhere", 3),
        ("5", "killed-elsewhere", 3),
        ("4", "timeout", 1),
    ] {
        let dir = project(&[("a", "2"), ("b", with), ("c", "2")]);
        let (ok, text, outcomes, asked) = run(dir.path(), &["--together"]);
        assert!(!ok, "{with}: {text}");
        assert_eq!(
            said(&outcomes),
            [
                ("mut-a", "killed-by-proof"),
                ("mut-b", outcome),
                ("mut-c", "killed-by-proof")
            ],
            "{with}: {text}"
        );
        let named: std::collections::BTreeSet<&str> = asked[1..]
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect();
        assert_eq!(named.len(), alone, "{with}: who was asked alone: {asked:?}");
    }
}
