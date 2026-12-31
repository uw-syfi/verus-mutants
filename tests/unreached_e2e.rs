//! The probe of the branches against real Verus: an arm that a function's requires shut out is a finding, and one that
//! something reaches is not.

mod common;

#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn branches_that_nothing_reaches_are_found_and_no_other() {
    let project = common::fixture_project("branches");
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "unreached-branch"],
    );
    assert!(
        !success,
        "a branch that nothing reaches fails the run: {results:?}"
    );
    let of = |outcome: &str| -> Vec<(&str, &str)> {
        results
            .iter()
            .filter(|(_, _, _, said)| said == outcome)
            .map(|(function, _, label, _)| (function.as_str(), label.as_str()))
            .collect()
    };
    assert_eq!(
        of("unreached"),
        [
            ("blocks", "else of if x < 10"),
            ("blocks", "else of let Some(y)"),
            ("blocks", "if x > 20"),
            ("blocks", "if x > 7"),
            ("lemma_cases", "proof: if x == 3"),
            ("lemma_cases", "proof: if x > 5"),
            ("shut_out", "match arm `Some(page)`"),
        ]
    );
    assert_eq!(
        of("killed-by-proof"),
        [
            ("blocks", "if x < 10"),
            ("blocks", "if x < 5"),
            ("lemma_cases", "proof: if x < 2"),
            ("lemma_cases", "proof: if x == 2"),
            ("let_in", "match arm `None`"),
            ("let_in", "match arm `None`"),
            ("let_in", "match arm `Some(page)`"),
            ("says_so", "match arm `Some(y)`"),
            ("says_so_too", "match arm `Some(y)`"),
            ("shut_out", "match arm `None`"),
            ("shut_out", "match arm `None`"),
        ]
    );
    assert_eq!(results.len(), 18, "every probe has one of the two answers");
}

/// The probes of the requires and of the branches in one campaign: each kind has a run of its own, for an assertion at a
/// function's entry would hide those behind it.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn the_probes_of_the_requires_hide_none_of_the_branches() {
    let project = common::fixture_project("branches");
    let (_, results) = common::run(
        project.path(),
        &[
            "--automatic-only",
            "--operator",
            "unreached-branch",
            "--operator",
            "vacuous-requires",
        ],
    );
    let count = |operator: &str, outcome: &str| {
        results
            .iter()
            .filter(|(_, by, _, said)| by == operator && said == outcome)
            .count()
    };
    assert_eq!(count("vacuous-requires", "killed-by-proof"), 6);
    assert_eq!(count("unreached-branch", "unreached"), 7);
    assert_eq!(count("unreached-branch", "killed-by-proof"), 11);
}
