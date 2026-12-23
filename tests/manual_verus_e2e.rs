//! Manual mutants with a Verus oracle and an expected site, on real Verus:
//! the mutant is killed only by a proof failure in the function `expect`
//! names, verified with `--verify-module` on that function's module. Set
//! `VERUS_FIXTURE_FOCUS` to an executable that runs `cargo verus focus "$@"`
//! (as `VERUS_FIXTURE_VERIFY` runs `cargo verus build`).

mod common;

/// `M-at-site` breaks `clamp`'s own proof: killed. `M-elsewhere` breaks
/// only `other`, whose module is the same, while naming `clamp`: a proof
/// failure in another function is `killed-elsewhere`, and the run fails.
/// `M-whitespace` is written over two lines and scoped to `clamp`, so it
/// edits `clamp`'s `else { 7 }` and not the identical text in `other`.
/// `M-root` expects a failure at the crate root, which is not scoped.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn a_manual_verus_mutant_is_killed_only_at_its_expected_site() {
    let project = common::fixture_project("manual");
    let config = project.path().join(".verus-mutants.toml");
    let focus = std::env::var("VERUS_FIXTURE_FOCUS").expect("VERUS_FIXTURE_FOCUS");
    let text = std::fs::read_to_string(&config).unwrap().replace(
        "[verification]\n",
        &format!(
            "[verification]\nscoped_command = [{focus:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{site_module}}\"]\n"
        ),
    );
    let mutants = r#"
[[manual_mutant]]
id = "M-at-site"
file = "src/checks.rs"
fn = "clamp"
replace = "else { 7 }"
with = "else { 8 }"
[manual_mutant.oracle]
kind = "verus"
expect = "src/checks.rs::clamp"

[[manual_mutant]]
id = "M-elsewhere"
file = "src/checks.rs"
fn = "other"
replace = "else { 7 }"
with = "else { 10 }"
[manual_mutant.oracle]
kind = "verus"
expect = "src/checks.rs::clamp"

[[manual_mutant]]
id = "M-whitespace"
file = "src/checks.rs"
fn = "src/checks.rs::clamp"
replace = """
if x < 8 { x }
    else { 7 }"""
with = "if x < 9 { x } else { 7 }"
[manual_mutant.oracle]
kind = "verus"
expect = "src/checks.rs::clamp"

[[manual_mutant]]
id = "M-root"
file = "src/lib.rs"
replace = "x <= 9 { x }"
with = "x <= 10 { x }"
[manual_mutant.oracle]
kind = "verus"
expect = "src/lib.rs::root_bound"
"#;
    std::fs::write(&config, text + mutants).unwrap();
    let (success, _) = common::run(project.path(), &["--manual-only"]);
    assert!(!success, "M-elsewhere must fail the run");
    let summary: serde_json::Value = serde_json::from_slice(
        &std::fs::read(project.path().join("target/verus-mutants/summary.json")).unwrap(),
    )
    .unwrap();
    let mut seen: Vec<(String, String, String)> = summary["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let command: Vec<&str> = r["command"]
                .as_array()
                .unwrap()
                .iter()
                .map(|part| part.as_str().unwrap())
                .collect();
            (
                r["mutant"]["id"].as_str().unwrap().to_owned(),
                r["outcome"].as_str().unwrap().to_owned(),
                command[1..].join(" "),
            )
        })
        .collect();
    seen.sort();
    let scoped = "-p man -- --verify-module checks".to_owned();
    assert_eq!(
        seen,
        [
            ("M-at-site".into(), "killed-by-proof".into(), scoped.clone()),
            (
                "M-elsewhere".into(),
                "killed-elsewhere".into(),
                scoped.clone()
            ),
            ("M-root".into(), "killed-by-proof".into(), "-p man".into()),
            ("M-whitespace".into(), "killed-by-proof".into(), scoped),
        ]
    );
}
