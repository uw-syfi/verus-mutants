//! The vacuity probe against real Verus: requires that prove false are
//! `vacuous` and fail the run; satisfiable ones are refused at the probe.

mod common;

#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY)"]
fn vacuous_requires_findings_and_non_findings() {
    let project = common::fixture_project("vacuity");
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "vacuous-requires"],
    );
    assert!(!success, "a vacuous probe fails the run: {results:?}");
    let probes: Vec<_> = results
        .iter()
        .filter(|(_, operator, _, _)| operator == "vacuous-requires")
        .map(|(function, _, _, outcome)| (function.as_str(), outcome.as_str()))
        .collect();
    assert_eq!(
        probes,
        [
            ("axiom_contradictory", "vacuous"),
            ("axiom_sound", "killed-by-proof"),
            ("exec_sound", "killed-by-proof"),
            ("lemma_contradictory", "vacuous"),
            ("lemma_refusal_only", "vacuous"),
            ("lemma_sound", "killed-by-proof"),
        ],
        "lemma_free has no requires and is not probed"
    );
}

/// A batch scoped to its file's module reaches a file mounted with `#[path]`
/// and the crate root: the contradictions planted there are found.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY)"]
fn a_scoped_batch_judges_the_crate_root_and_a_file_mounted_elsewhere() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let verify = std::env::var("VERUS_FIXTURE_VERIFY").unwrap();
    let scoped = format!(
        "vacuity_command = [{verify:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text + &scoped).unwrap();
    let source = project.path().join("src");
    let root = std::fs::read_to_string(source.join("lib.rs")).unwrap();
    std::fs::write(
        source.join("lib.rs"),
        root + "\nmod outer {\n    #[path = \"moved.rs\"]\n    mod inner;\n}\n",
    )
    .unwrap();
    std::fs::create_dir(source.join("outer")).unwrap();
    std::fs::write(
        source.join("outer/moved.rs"),
        "use vstd::prelude::*;\nverus! {\nproof fn lemma_moved(x: nat)\n    requires x < 3, x > 5,\n{\n}\n} // verus!\n",
    )
    .unwrap();
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "vacuous-requires"],
    );
    assert!(!success, "{results:?}");
    let probes: Vec<_> = results
        .iter()
        .map(|(function, _, _, outcome)| (function.as_str(), outcome.as_str()))
        .collect();
    assert_eq!(
        probes,
        [
            ("axiom_contradictory", "vacuous"),
            ("axiom_sound", "killed-by-proof"),
            ("exec_sound", "killed-by-proof"),
            ("lemma_contradictory", "vacuous"),
            ("lemma_moved", "vacuous"),
            ("lemma_refusal_only", "vacuous"),
            ("lemma_sound", "killed-by-proof"),
        ]
    );
}
