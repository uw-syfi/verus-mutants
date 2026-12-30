//! Planted controls kept outside the source, through the real binary with shell commands standing in for Verus: they run in
//! a private copy that builds into the project's target directory, a place that is gone is an error with the control's
//! name, and `convert-planted` and `kept` move controls there without changing what they plant.

use std::fs;
use std::path::Path;
use std::process::Command;

const CLEAN: &str =
    "pub fn guard(n: u64) -> bool {\n    let r = n > 4;\n    r\n}\n\npub fn last() {}\n";

/// The stand-in refuses a source that takes everything, or holds the planted function, at its line; it writes down where it
/// ran and the time of a file that no control changes.
const VERIFY: &str = "pwd >> $CARGO_TARGET_DIR/ran; stat -c %Y app/src/other.rs >> $CARGO_TARGET_DIR/times; \
     n=$(grep -n -e 'let r = true' -e 'assert(false)' app/src/lib.rs | head -1 | cut -d: -f1); \
     if [ -n \"$n\" ]; then echo 'error: postcondition not satisfied'; echo \" --> app/src/lib.rs:$n:5\"; echo 'verification results:: 2 verified, 1 errors'; exit 1; fi; \
     d=$CARGO_TARGET_DIR/debug/.fingerprint/app-0123456789abcdef; mkdir -p $d; \
     printf '%s' '{\"features\":\"[\\\"mutant\\\"]\"}' > $d/lib-app.json; echo 'verification results:: 3 verified, 0 errors'";

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn project(source: &str, controls: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nmutant = []\n",
    );
    write(root, "app/src/lib.rs", &format!("mod other;\n{source}"));
    write(root, "app/src/other.rs", "pub fn o() {}\n");
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let other = fs::File::options()
        .append(true)
        .open(root.join("app/src/other.rs"));
    other.unwrap().set_modified(old).unwrap();
    write(
        root,
        ".verus-mutants.toml",
        &format!(
            "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\nrequire_sites = true\n\
             command = [\"sh\", \"-c\", {}]\nbaseline_command = [\"true\"]\n",
            toml::Value::String(VERIFY.to_owned())
        ),
    );
    fs::create_dir(root.join("controls.d")).unwrap();
    for (name, entry) in controls {
        write(
            root,
            &format!("controls.d/PF-app.{name}.toml"),
            &format!("[planted_features.expect.\"PF-app.{name}\"]\n{entry}"),
        );
    }
    dir
}

fn tool(root: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-verus-mutants"))
        .arg("verus-mutants")
        .args(args)
        .arg("--manifest-path")
        .arg(root)
        .env("CARGO_TARGET_DIR", root.join("build"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    (
        output.status.success(),
        text + &String::from_utf8_lossy(&output.stderr),
    )
}

fn outcomes(root: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(root.join("target/verus-mutants/summary.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    let results = json["results"].as_array().unwrap().iter();
    results
        .map(|r| (text(&r["mutant"]["replacement"]), text(&r["outcome"])))
        .collect()
}

const TAKES_ALL: &str = "site = \"app/src/lib.rs::guard\"\n[[planted_features.expect.\"PF-app.mut-all\".edit]]\n\
     file = \"app/src/lib.rs\"\nfn = \"guard\"\nreplace = \"let r = n > 4;\"\nwith = \"let r = true;\"\n";
const OWN: &str = "site = \"app/src/lib.rs::control_own\"\n[[planted_features.expect.\"PF-app.mut-own\".edit]]\n\
     file = \"app/src/lib.rs\"\nafter = \"guard\"\nwith = '''\nproof fn control_own() {\n    assert(false);\n}\n'''\n";

#[test]
fn edits_run_in_a_private_copy_that_goes_again() {
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL), ("mut-own", OWN)]);
    let root = dir.path();
    fs::create_dir(root.join("build")).unwrap();
    let before = fs::read_to_string(root.join("app/src/lib.rs")).unwrap();
    let (ok, text) = tool(root, &["run", "--planted-only"]);
    assert!(ok, "{text}");
    let killed = |name: &str| (name.to_owned(), "killed-by-proof".to_owned());
    assert_eq!(outcomes(root), [killed("mut-all"), killed("mut-own")]);
    assert_eq!(
        fs::read_to_string(root.join("app/src/lib.rs")).unwrap(),
        before
    );
    let ran = fs::read_to_string(root.join("build/ran")).unwrap();
    assert!(
        ran.lines().count() == 2
            && ran
                .lines()
                .all(|l| l.contains("build/verus-mutants-sources/")),
        "{ran}"
    );
    let times = fs::read_to_string(root.join("build/times")).unwrap();
    assert!(
        times.lines().all(|l| l == "1700000000"),
        "the copy keeps each file's time: {times}"
    );
    let left = fs::read_dir(root.join("build/verus-mutants-sources"))
        .unwrap()
        .count();
    assert_eq!(left, 0, "nothing of the copy is left");
}

/// Cargo builds a package of a `cargo verus` build again when its folder has another path. So the baseline, a control with an
/// edit and one behind the cfg alone run in one folder, and the next run in the same one.
#[test]
fn every_build_of_planted_controls_is_made_in_one_folder_run_after_run() {
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL), ("mut-own", OWN)]);
    let root = dir.path();
    let config = fs::read_to_string(root.join(".verus-mutants.toml")).unwrap();
    let command = "baseline_command = [\"sh\", \"-c\", \"pwd >> $CARGO_TARGET_DIR/ran\"]";
    write(
        root,
        ".verus-mutants.toml",
        &config.replace("baseline_command = [\"true\"]", command),
    );
    fs::create_dir(root.join("build")).unwrap();
    let only = |id: &str| tool(root, &["run", "--planted-only", "--mutant", id]);
    assert!(only("PF-app.mut-all").0);
    assert!(only("PF-app.mut-own").0);
    let baseline = ["run", "--planted-only", "--baseline-only", "-p", "app"];
    let (ok, text) = tool(root, &baseline);
    assert!(ok, "{text}");
    let ran = fs::read_to_string(root.join("build/ran")).unwrap();
    let folders: std::collections::BTreeSet<&str> = ran.lines().collect();
    assert_eq!((ran.lines().count(), folders.len()), (5, 1), "{ran}");
    assert!(
        ran.lines()
            .all(|l| l.ends_with("build/verus-mutants-sources/copy")),
        "{ran}"
    );
}

#[test]
fn a_place_that_moved_is_red_by_the_controls_name_before_any_build() {
    let dir = project(&CLEAN.replace("n > 4", "n > 5"), &[("mut-all", TAKES_ALL)]);
    for command in [["list", "--planted-only"], ["run", "--planted-only"]] {
        let (ok, text) = tool(dir.path(), &command);
        assert!(
            !ok && text.contains("control PF-app.mut-all") && text.contains("found 0"),
            "{text}"
        );
    }
    let gone = project("pub fn other_guard() {}\n", &[("mut-all", TAKES_ALL)]);
    let (ok, text) = tool(gone.path(), &["list", "--planted-only"]);
    assert!(!ok && text.contains("no function `guard`"), "{text}");
}

#[test]
fn a_control_whose_plant_passes_survives_and_one_refused_elsewhere_fails() {
    let weak = TAKES_ALL.replace("let r = true;", "let r = n > 3;");
    let dir = project(CLEAN, &[("mut-all", &weak)]);
    let (ok, text) = tool(dir.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert_eq!(outcomes(dir.path())[0].1, "survived");
    let elsewhere = TAKES_ALL.replacen("lib.rs::guard", "lib.rs::last", 1);
    let dir = project(CLEAN, &[("mut-all", &elsewhere)]);
    let (ok, text) = tool(dir.path(), &["run", "--planted-only"]);
    assert!(!ok, "{text}");
    assert_eq!(outcomes(dir.path())[0].1, "killed-elsewhere");
}

#[test]
fn edits_in_no_library_file_or_of_a_control_in_the_source_too_are_refused() {
    let outside = TAKES_ALL.replace("file = \"app/src/lib.rs\"", "file = \"app/Cargo.toml\"");
    let dir = project(CLEAN, &[("mut-all", &outside)]);
    let (ok, text) = tool(dir.path(), &["list", "--planted-only"]);
    assert!(!ok && text.contains("no file of the library"), "{text}");
    let both = format!(
        "{CLEAN}#[cfg(all(feature = \"mutant\", verus_mutant = \"mut-all\"))]\nfn p() {{}}\n"
    );
    let dir = project(&both, &[("mut-all", TAKES_ALL)]);
    let (ok, text) = tool(dir.path(), &["list", "--planted-only"]);
    assert!(!ok && text.contains("one of the two"), "{text}");
}

const KEYS: &str = "mod key { pub struct Key; pub struct Lock; }\n";

/// A control that plants `with` in place of the line that imports `Key`.
fn imports(name: &str, with: &str) -> String {
    let edit =
        format!("[[planted_features.expect.\"PF-app.{name}\".edit]]\nfile = \"app/src/lib.rs\"\n");
    format!(
        "site = \"app/src/lib.rs::control_own\"\n{edit}replace = \"use key::Key;\"\nwith = '''\n{with}\n'''\n\
         {edit}after = \"guard\"\nwith = \"proof fn control_own() {{\\n    assert(false);\\n}}\"\n"
    )
}

/// Coral's `mut-build-rows-swapped`, 2026-12-27: the source had come to import a name that the control imports, behind a
/// cfg that plain cargo leaves out. Every run was red at the `use`, and none asked the proof.
#[test]
fn a_control_that_imports_a_name_twice_is_refused_and_the_one_beside_it_is_listed() {
    let source = format!("{KEYS}use key::Key;\n{CLEAN}");
    let ghost = "#[cfg(verus_keep_ghost)]\n";
    let twice = imports("mut-twice", &format!("{ghost}use key::Key;\nuse key::Key;"));
    let once = imports("mut-once", &format!("{ghost}use key::Lock;\nuse key::Key;"));
    let list = ["list", "--planted-only"];

    let (ok, text) = tool(project(&source, &[("mut-once", &once)]).path(), &list);
    assert!(ok && text.contains("mut-once"), "{text}");

    let dir = project(&source, &[("mut-once", &once), ("mut-twice", &twice)]);
    let (ok, text) = tool(dir.path(), &list);
    assert!(
        !ok && text.contains("control PF-app.mut-twice: edit of app/src/lib.rs: line 5 of the planted text imports `Key`, and line 4 imports it already"),
        "{text}"
    );
    assert!(!text.contains("PF-app.mut-once"), "{text}");
}

#[test]
fn a_control_in_the_source_that_imports_a_name_twice_is_refused() {
    let source = |name: &str| {
        format!(
            "{KEYS}use key::Key;\n#[cfg(all(feature = \"mutant\", verus_mutant = \"mut-in\"))]\nuse key::{name};\n{CLEAN}"
        )
    };
    let site = "site = \"app/src/lib.rs::guard\"\n";
    let list = |name: &str| {
        let dir = project(&source(name), &[("mut-in", site)]);
        tool(dir.path(), &["list", "--planted-only"])
    };
    let (ok, text) = list("Lock");
    assert!(ok, "{text}");
    let (ok, text) = list("Key");
    assert!(
        !ok && text.contains("control PF-app.mut-in: ") && text.contains("imports `Key`"),
        "{text}"
    );
}

/// The listing judges every control; a run that names some is a part of it and judges those alone.
#[test]
fn a_run_that_names_its_controls_asks_nothing_about_the_others() {
    let gone = TAKES_ALL
        .replace("mut-all", "mut-gone")
        .replace("n > 4", "n > 5");
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL), ("mut-gone", &gone)]);
    let root = dir.path();
    fs::create_dir(root.join("build")).unwrap();
    let (ok, text) = tool(root, &["list", "--planted-only"]);
    assert!(!ok && text.contains("PF-app.mut-gone"), "{text}");
    let run = |id: &str| tool(root, &["run", "--planted-only", "--mutant", id]);
    let (ok, text) = run("PF-app.mut-all");
    assert!(ok, "{text}");
    assert_eq!(
        outcomes(root),
        [("mut-all".to_owned(), "killed-by-proof".to_owned())]
    );
    let (ok, text) = run("PF-app.mut-gone");
    assert!(!ok && text.contains("found 0"), "{text}");
    for unknown in ["PF-app.mut-none", "PF-none.mut-all"] {
        let (ok, text) = run(unknown);
        assert!(!ok && text.contains("were not found"), "{text}");
    }
}

/// A source with both controls behind the cfg.
const INLINE: &str = "pub fn guard(n: u64) -> bool {\n    // Planted control `mut-all`: takes everything.\n    \
     #[cfg(not(all(feature = \"mutant\", verus_mutant = \"mut-all\")))]\n    let r = n > 4;\n    \
     #[cfg(all(feature = \"mutant\", verus_mutant = \"mut-all\"))]\n    let r = true;\n    r\n}\n\n\
     #[cfg(all(feature = \"mutant\", verus_mutant = \"mut-own\"))]\nproof fn control_own() {\n    assert(false);\n}\n\npub fn last() {}\n";

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output();
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn inline_project() -> tempfile::TempDir {
    let site = |f: &str| format!("site = \"app/src/lib.rs::{f}\"\n");
    let dir = project(
        INLINE,
        &[
            ("mut-all", &site("guard")),
            ("mut-own", &site("control_own")),
        ],
    );
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "inline"]);
    dir
}

#[test]
fn convert_planted_moves_the_controls_and_kept_finds_them() {
    let dir = inline_project();
    let root = dir.path();
    let (ok, text) = tool(root, &["convert-planted", "-p", "app", "--dry-run"]);
    assert!(
        ok && text.contains("2 controls (2 edits) would leave 1 source files"),
        "{text}"
    );
    assert!(fs::read_to_string(root.join("app/src/lib.rs"))
        .unwrap()
        .contains("verus_mutant"));
    write(root, "ids", "# one\nPF-app.mut-all\n\n");
    let ids = root.join("ids");
    let (ok, text) = tool(root, &["convert-planted", "--ids", ids.to_str().unwrap()]);
    assert!(ok, "{text}");
    let half = fs::read_to_string(root.join("app/src/lib.rs")).unwrap();
    assert!(
        !half.contains("mut-all") && half.contains("mut-own"),
        "{half}"
    );
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        ok && text.contains("2 controls kept") && text.contains("1 left the source"),
        "{text}"
    );
    let (ok, text) = tool(root, &["convert-planted", "-p", "app"]);
    assert!(ok, "{text}");
    assert_eq!(
        fs::read_to_string(root.join("app/src/lib.rs")).unwrap(),
        format!("mod other;\n{CLEAN}")
    );
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(ok && text.contains("2 left the source"), "{text}");
    let entry = fs::read_to_string(root.join("controls.d/PF-app.mut-all.toml")).unwrap();
    assert!(
        entry.starts_with("# Planted control `mut-all`: takes everything.\n"),
        "{entry}"
    );
    let (ok, text) = tool(root, &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert!(outcomes(root).iter().all(|(_, o)| o == "killed-by-proof"));
}

#[test]
fn kept_refuses_a_lost_a_moved_and_a_weakened_control() {
    let dir = inline_project();
    let root = dir.path();
    assert!(tool(root, &["convert-planted", "-p", "app"]).0);
    let file = root.join("controls.d/PF-app.mut-all.toml");
    let entry = fs::read_to_string(&file).unwrap();
    fs::write(&file, entry.replace("let r = true;", "let r = n > 3;")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all")
            && text.contains("do not plant what the source held"),
        "{text}"
    );
    fs::write(&file, entry.replace("lib.rs::guard", "lib.rs::last")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("lib.rs::guard") && text.contains("now at app/src/lib.rs::last"),
        "{text}"
    );
    fs::remove_file(&file).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("control PF-app.mut-all is gone"),
        "{text}"
    );
    write(
        root,
        "body",
        "Some text.\ncontrol-retired: PF-app.mut-all, its guard is gone\n",
    );
    let body = root.join("body");
    let (ok, text) = tool(
        root,
        &[
            "kept",
            "--since",
            "HEAD",
            "--retired",
            body.to_str().unwrap(),
        ],
    );
    assert!(ok && text.contains("1 retired"), "{text}");
}

#[test]
fn kept_judges_a_control_whose_file_changed_otherwise_too() {
    let dir = inline_project();
    let root = dir.path();
    assert!(tool(root, &["convert-planted", "-p", "app"]).0);
    let lib = root.join("app/src/lib.rs");
    let more = fs::read_to_string(&lib).unwrap() + "pub const MORE: u64 = 1;\n";
    fs::write(&lib, more).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(ok && text.contains("2 left the source"), "{text}");
    let file = root.join("controls.d/PF-app.mut-all.toml");
    let entry = fs::read_to_string(&file).unwrap();
    fs::write(&file, entry.replace("let r = true;", "let r = nothing();")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all") && !text.contains("PF-app.mut-own"),
        "{text}"
    );
    write(
        root,
        "body",
        "control-changed: PF-app.mut-all, a stronger mistake\n",
    );
    let body = root.join("body");
    let named = [
        "kept",
        "--since",
        "HEAD",
        "--retired",
        body.to_str().unwrap(),
    ];
    let (ok, text) = tool(root, &named);
    assert!(ok && text.contains("  changed PF-app.mut-all: "), "{text}");
}

#[test]
fn kept_refuses_a_control_that_lost_the_part_it_had_in_another_file() {
    let dir = inline_project();
    let root = dir.path();
    let switched = "pub fn o() {}\n#[cfg(all(feature = \"mutant\", verus_mutant = \"mut-all\"))]\npub fn more() {}\n";
    write(root, "app/src/other.rs", switched);
    git(root, &["commit", "-qam", "in two files"]);
    let (ok, text) = tool(root, &["convert-planted", "-p", "app"]);
    assert!(ok && text.contains("(3 edits)"), "{text}");
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(ok && text.contains("2 left the source"), "{text}");
    // The edits of the first file alone.
    write(
        root,
        "controls.d/PF-app.mut-all.toml",
        &format!("[planted_features.expect.\"PF-app.mut-all\"]\n{TAKES_ALL}"),
    );
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all")
            && text.contains("app/src/other.rs held a part of it"),
        "{text}"
    );
}

#[test]
fn kept_reads_the_earlier_commits_own_config() {
    let dir = inline_project();
    let root = dir.path();
    // The folder has another name now, and one control was lost on the way.
    fs::rename(root.join("controls.d"), root.join("plants.d")).unwrap();
    fs::remove_file(root.join("plants.d/PF-app.mut-own.toml")).unwrap();
    let config = root.join(".verus-mutants.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("controls.d", "plants.d")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("control PF-app.mut-own is gone") && !text.contains("mut-all"),
        "{text}"
    );
    // A commit without any control has nothing to compare with.
    git(root, &["rm", "-rq", "--cached", "controls.d"]);
    git(root, &["commit", "-qm", "none"]);
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("names no planted control there"),
        "{text}"
    );
}

#[test]
fn an_edit_that_only_takes_a_text_out_never_follows_its_code() {
    let out = TAKES_ALL.replace("let r = true;", "");
    let dir = project(CLEAN, &[("mut-all", &out)]);
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "outside"]);
    // The code changed, and the edit with it: what it takes out is another text now.
    for (file, from, to) in [
        ("app/src/lib.rs", "n > 4;", "4 < n;"),
        ("controls.d/PF-app.mut-all.toml", "n > 4;", "4 < n;"),
    ] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        fs::write(root.join(file), text.replace(from, to)).unwrap();
    }
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all: its edits are not those it had"),
        "{text}"
    );
}

#[test]
fn kept_refuses_changed_edits_unless_a_line_speaks_for_them() {
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL), ("mut-own", OWN)]);
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "outside"]);
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(ok && !text.contains("edits changed"), "{text}");
    let file = root.join("controls.d/PF-app.mut-all.toml");
    let entry = fs::read_to_string(&file).unwrap();
    fs::write(&file, entry.replace("let r = true;", "let r = n > 3;")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all: its edits are not those it had")
            && !text.contains("mut-own"),
        "{text}"
    );
    // The code around it changed, and it plants the same: printed, not refused.
    let lib = root.join("app/src/lib.rs");
    let clean = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, clean.replace("n > 4;", "4 < n;")).unwrap();
    fs::write(&file, entry.replace("n > 4;", "4 < n;")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        ok && text.contains("edits another text now, and plants the same: PF-app.mut-all"),
        "{text}"
    );
    fs::write(&lib, clean).unwrap();
    // The code is as it was, and the same text is planted in the place of another statement.
    fs::write(&file, entry.replace("\"let r = n > 4;\"", "\"r\\n}\"")).unwrap();
    let (ok, text) = tool(root, &["kept", "--since", "HEAD"]);
    assert!(
        !ok && text.contains("PF-app.mut-all: its edits are not those it had"),
        "{text}"
    );
    fs::write(&file, entry.replace("let r = true;", "let r = n > 3;")).unwrap();
    // A pattern speaks for it; one of another crate does not, nor does a line without a reason.
    let body = root.join("body");
    let named = [
        "kept",
        "--since",
        "HEAD",
        "--retired",
        body.to_str().unwrap(),
    ];
    for (line, good) in [
        (
            "- `control-changed: PF-app.*, the check reads one more value`",
            true,
        ),
        ("control-changed: PF-other.*, the same", false),
        ("control-changed: PF-app.mut-all,", false),
        (
            "control-changed: PF-ap*, the package is not written out",
            false,
        ),
    ] {
        write(root, "body", line);
        let (ok, text) = tool(root, &named);
        assert!(ok == good, "{line}: {text}");
        assert!(
            !good || text.contains("  changed PF-app.mut-all: its edits"),
            "{text}"
        );
    }
}

/// `app` depends on `base`; `lone` stands beside them. The stand-in refuses `app` for a weakened `base`, and writes down its
/// target directory and whether `base/src/lib.rs` is newer than what it left there the last time.
fn two_packages(edit_file: &str, second: &str) -> tempfile::TempDir {
    let entry = format!(
        "site = \"app/src/lib.rs::guard\"\n[[planted_features.expect.\"PF-app.mut-base\".edit]]\n\
         file = \"{edit_file}\"\nfn = \"small\"\nreplace = \"n < 4\"\nwith = \"true\"\n{second}"
    );
    let dir = project(CLEAN, &[("mut-base", &entry)]);
    let root = dir.path();
    for name in ["base", "lone"] {
        write(
            root,
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        write(
            root,
            &format!("{name}/src/lib.rs"),
            "pub fn small(n: u64) -> bool {\n    n < 4\n}\n",
        );
    }
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let base = fs::File::options()
        .append(true)
        .open(root.join("base/src/lib.rs"));
    base.unwrap().set_modified(old).unwrap();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"base\", \"lone\"]\nresolver = \"2\"\n",
    );
    let manifest = fs::read_to_string(root.join("app/Cargo.toml")).unwrap();
    write(
        root,
        "app/Cargo.toml",
        &format!("{manifest}\n[dependencies]\nbase = {{ path = \"../base\" }}\n"),
    );
    let config = fs::read_to_string(root.join(".verus-mutants.toml")).unwrap();
    let verify = "echo $CARGO_TARGET_DIR >> $OUT/targets; if grep -q true base/src/lib.rs; then \
         echo 'error: postcondition not satisfied'; echo ' --> app/src/lib.rs:2:5'; echo 'verification results:: 2 verified, 1 errors'; exit 1; fi; exit 3";
    let line = toml::Value::String(VERIFY.to_owned()).to_string();
    let verify = verify.replace("$OUT", root.to_str().unwrap());
    let verify = toml::Value::String(verify).to_string();
    write(root, ".verus-mutants.toml", &config.replace(&line, &verify));
    dir
}

#[test]
fn an_edit_in_a_dependency_builds_in_a_target_directory_that_goes_with_the_copy() {
    let dir = two_packages("base/src/lib.rs", "");
    let root = dir.path();
    let (ok, text) = tool(root, &["run", "--planted-only"]);
    assert!(ok, "{text}");
    assert_eq!(
        outcomes(root),
        [("mut-base".to_owned(), "killed-by-proof".to_owned())]
    );
    let targets = fs::read_to_string(root.join("targets")).unwrap();
    assert!(
        !targets.is_empty()
            && targets
                .lines()
                .all(|t| t.ends_with("build/verus-mutants-sources/copy/target")),
        "never the project's own: {targets}"
    );
    let left = fs::read_dir(root.join("build/verus-mutants-sources"));
    assert_eq!(left.unwrap().count(), 0, "it is gone with the copy");
    // Plain cargo builds the package that holds the planted text.
    let (ok, text) = tool(root, &["compile"]);
    assert!(ok && text.contains("1 package(s), 1 build(s)"), "{text}");
    let base = fs::read_to_string(root.join("base/src/lib.rs")).unwrap();
    assert!(base.contains("n < 4"));
}

/// Such a control starts from the clean builds, each as old as it is, and its `build_command` goes first; how that ends
/// decides nothing.
#[test]
fn an_edit_in_a_dependency_starts_from_the_clean_builds_and_builds_before_it_proves() {
    let ends = [
        ("exit 0", "built ("),
        ("exit 7", "not all built: an error"),
        ("sleep 30", "not all built: the time was over"),
    ];
    for (end, said) in ends {
        let dir = two_packages("base/src/lib.rs", "");
        let root = dir.path();
        write(
            root,
            "build/verus-partial/debug/deps/libbase.rmeta",
            "clean",
        );
        write(root, "build/verus-partial/debug/incremental/x", "large");
        write(root, "build/debug/deps/other", "not of cargo verus focus");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let lib = root.join("build/verus-partial/debug/deps/libbase.rmeta");
        let lib = fs::File::options().append(true).open(lib).unwrap();
        lib.set_modified(old).unwrap();
        let build = format!(
            "cd $CARGO_TARGET_DIR; echo build $PWD >> {0}/targets; find . -type f -name '[a-z]*' >> {0}/found; \
             stat -c %Y verus-partial/debug/deps/libbase.rmeta >> {0}/found; grep -c true ../base/src/lib.rs >> {0}/found; {end}",
            root.display()
        );
        let build = toml::Value::String(build);
        let config = fs::read_to_string(root.join(".verus-mutants.toml")).unwrap();
        let config = config.replace(
            "baseline_command = [\"true\"]\n",
            &format!("baseline_command = [\"true\"]\nbuild_command = [\"sh\", \"-c\", {build}]\n"),
        );
        let limit = "[verification]\ntimeout_seconds = 60\nbaseline_timeout_seconds = 2\n";
        write(root, ".verus-mutants.toml", &format!("{config}{limit}"));
        let (ok, text) = tool(root, &["run", "--planted-only"]);
        assert!(ok && text.contains(said), "{end}: {text}");
        let killed = ("mut-base".to_owned(), "killed-by-proof".to_owned());
        assert_eq!(outcomes(root), [killed], "{end}");
        let found = fs::read_to_string(root.join("found")).unwrap();
        assert_eq!(
            found, "./verus-partial/debug/deps/libbase.rmeta\n1700000000\n1\n",
            "the clean build alone, with its time, beside the planted text"
        );
        let targets = fs::read_to_string(root.join("targets")).unwrap();
        let first: Vec<bool> = targets.lines().map(|l| l.starts_with("build ")).collect();
        assert_eq!(first, [true, false], "{targets}");
        let clean = fs::read_to_string(root.join("build/verus-partial/debug/deps/libbase.rmeta"));
        assert_eq!(clean.unwrap(), "clean");
    }
}

/// A control in its own package has no such build: nothing of it stands in another one.
#[test]
fn an_edit_in_the_controls_own_package_runs_no_build_command() {
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL)]);
    let config = fs::read_to_string(dir.path().join(".verus-mutants.toml")).unwrap();
    let config = config.replace(
        "command = [\"true\"]\n",
        "command = [\"true\"]\nbuild_command = [\"false\"]\n",
    );
    write(dir.path(), ".verus-mutants.toml", &config);
    let (ok, text) = tool(dir.path(), &["run", "--planted-only"]);
    assert!(ok && !text.contains("nothing proved"), "{text}");
}

#[test]
fn edits_in_a_package_that_is_no_dependency_or_in_two_packages_are_refused() {
    let dir = two_packages("lone/src/lib.rs", "");
    let (ok, text) = tool(dir.path(), &["list", "--planted-only"]);
    assert!(
        !ok && text.contains("lone/src/lib.rs is no file of the library of app"),
        "{text}"
    );
    let second = "[[planted_features.expect.\"PF-app.mut-base\".edit]]\nfile = \"app/src/lib.rs\"\nfn = \"guard\"\n\
         replace = \"n > 4\"\nwith = \"true\"\n";
    let dir = two_packages("base/src/lib.rs", second);
    let (ok, text) = tool(dir.path(), &["list", "--planted-only"]);
    assert!(
        !ok && text.contains("app/src/lib.rs is no file of the library of base"),
        "{text}"
    );
}

/// `mut-all` changes `guard`, which moves to a file of its own; `entry` is what the control's file says then.
fn guard_moves(entry: &str, left_behind: &str) -> (bool, String) {
    let dir = project(CLEAN, &[("mut-all", TAKES_ALL), ("mut-own", OWN)]);
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "in lib.rs"]);
    let guard = CLEAN.split("\n\n").next().unwrap();
    write(root, "app/src/guard.rs", &format!("{guard}\n"));
    write(
        root,
        "app/src/lib.rs",
        &format!("mod guard;\nmod other;\npub fn last() {{}}\n{left_behind}"),
    );
    write(root, "controls.d/PF-app.mut-all.toml", entry);
    let own = OWN.replace("app/src/lib.rs", "app/src/guard.rs");
    write(
        root,
        "controls.d/PF-app.mut-own.toml",
        &format!("[planted_features.expect.\"PF-app.mut-own\"]\n{own}"),
    );
    tool(root, &["kept", "--since", "HEAD"])
}

#[test]
fn a_control_that_moved_with_its_function_needs_no_line_and_nothing_else_passes_as_that() {
    let head = "[planted_features.expect.\"PF-app.mut-all\"]\n";
    let there = format!(
        "{head}{}",
        TAKES_ALL.replace("app/src/lib.rs", "app/src/guard.rs")
    );
    let (ok, text) = guard_moves(&there, "");
    // The site of the second one is the function that it plants, which no source holds.
    assert!(
        ok && text.contains("moved with its function: PF-app.mut-all")
            && text.contains("moved with its function: PF-app.mut-own"),
        "{text}"
    );
    let red = "control PF-app.mut-all: refused at";
    // Another function, another planted text, a function of that name still in the old file.
    let other = there.replace("::guard\"", "::last\"");
    assert!(guard_moves(&other, "").1.contains(red));
    let weaker = there.replace("let r = true;", "let r = n > 3;");
    assert!(guard_moves(&weaker, "").1.contains(red));
    let (_, text) = guard_moves(&there, "pub fn guard(n: u64) -> bool {\n    n > 4\n}\n");
    assert!(text.contains(red), "{text}");
}

#[test]
fn a_control_of_another_package_is_the_old_one_only_where_its_site_moved_there() {
    let entry = "site = \"base/src/lib.rs::small\"\n[[planted_features.expect.\"PF-base.mut-small\".edit]]\n\
         file = \"base/src/lib.rs\"\nfn = \"small\"\nreplace = \"n < 4\"\nwith = \"true\"\n";
    let old = format!("[planted_features.expect.\"PF-base.mut-small\"]\n{entry}");
    let renamed = |moves: bool| {
        let dir = two_packages("base/src/lib.rs", "");
        let root = dir.path();
        write(root, "controls.d/PF-base.mut-small.toml", &old);
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "in base"]);
        fs::remove_file(root.join("controls.d/PF-base.mut-small.toml")).unwrap();
        fs::remove_file(root.join("controls.d/PF-app.mut-base.toml")).unwrap();
        let mut new = old.replace("PF-base.", "PF-app.");
        if moves {
            new = new.replace("base/src/lib.rs", "app/src/small.rs");
            fs::create_dir_all(root.join("app/src")).unwrap();
            let text = fs::read_to_string(root.join("base/src/lib.rs")).unwrap();
            write(root, "app/src/small.rs", &text);
            write(root, "base/src/lib.rs", "");
        }
        write(root, "controls.d/PF-app.mut-small.toml", &new);
        write(
            root,
            "body",
            "control-retired: PF-app.mut-base, not in this test",
        );
        let body = root.join("body");
        let args = [
            "kept",
            "--since",
            "HEAD",
            "--retired",
            body.to_str().unwrap(),
        ];
        tool(root, &args)
    };
    let (ok, text) = renamed(true);
    assert!(
        ok && text.contains("moved with its function: PF-base.mut-small, now PF-app.mut-small"),
        "{text}"
    );
    let (ok, text) = renamed(false);
    assert!(
        !ok && text.contains("control PF-base.mut-small is gone"),
        "{text}"
    );
}

#[test]
fn a_control_in_the_source_moves_only_with_the_text_it_plants() {
    let moved = |plant: &str| {
        let dir = inline_project();
        let root = dir.path();
        let (guard, rest) = INLINE.split_once("\n\n").unwrap();
        // The whole package goes to another folder too, and `guard` to a file of its own.
        fs::rename(root.join("app"), root.join("moved")).unwrap();
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"moved\"]\nresolver = \"2\"\n",
        );
        let guard = guard.replace("let r = true;", plant);
        write(root, "moved/src/guard.rs", &format!("{guard}\n"));
        write(
            root,
            "moved/src/lib.rs",
            &format!("mod guard;\nmod other;\n{rest}"),
        );
        for (name, file) in [("mut-all", "guard.rs"), ("mut-own", "lib.rs")] {
            let path = root.join(format!("controls.d/PF-app.{name}.toml"));
            let entry = fs::read_to_string(&path).unwrap();
            let there = format!("moved/src/{file}");
            fs::write(&path, entry.replace("app/src/lib.rs", &there)).unwrap();
        }
        tool(root, &["kept", "--since", "HEAD"])
    };
    let (ok, text) = moved("let r = true;");
    assert!(
        ok && text.contains("moved with its function: PF-app.mut-all")
            && text.contains("moved with its function: PF-app.mut-own"),
        "{text}"
    );
    let (ok, text) = moved("let r = n > 3;");
    assert!(
        !ok && text.contains("control PF-app.mut-all: refused at") && !text.contains("mut-own:"),
        "{text}"
    );
}
