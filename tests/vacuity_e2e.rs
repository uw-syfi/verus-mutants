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
            ("exec_sound", "killed-by-proof"),
            ("lemma_contradictory", "vacuous"),
            ("lemma_refusal_only", "vacuous"),
            ("lemma_sound", "killed-by-proof"),
        ],
        "lemma_free has no requires and is not probed"
    );
}
