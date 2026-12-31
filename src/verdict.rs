//! The verdict on a mutant, from what its run said ([`Reading`]). "Refused by the proof" is a finding: a proof obligation of a
//! known kind failed, in a run that came to its end, at the expected site and with the expected obligation where the project
//! names them. Whatever is not found so has a class of its own ([`Class`]), and none of those is a refusal.
//!
//! What counts when a run says several things of one mutant, in this order:
//! 1. A run that did not come to its end says nothing, whatever it printed before.
//! 2. The expected obligation failed at the site: refused, whatever else the run says.
//! 3. The solver's limit at the site: inconclusive.
//! 4. An error at the site that nobody knows: an unknown diagnostic.
//! 5. A proof that failed elsewhere, or another obligation at the site: refused elsewhere.
//! 6. An unknown error elsewhere: an unknown diagnostic. The limit elsewhere: inconclusive.
//!
//! A mutant without a site has the whole program for its site.

use std::collections::BTreeSet;
use std::path::Path;

use crate::adapters;
use crate::model::{
    Campaign, Class, Evidence, KillLocation, Mutant, Obligation, OracleKind, Outcome, RefusedBy,
};
use crate::reading::{End, Error, Kind, Reading};
use crate::site::{self, Site};

/// The verdict on one mutant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub class: Class,
    pub outcome: Outcome,
    pub why: Option<String>,
    pub evidence: Option<Evidence>,
}

impl Finding {
    pub fn new(class: Class, why: Option<String>) -> Finding {
        Finding {
            class,
            outcome: class.outcome(),
            why,
            evidence: None,
        }
    }

    fn because(class: Class, why: impl Into<String>) -> Finding {
        Finding::new(class, Some(why.into()))
    }

    fn on(self, root: &Path, error: Option<&Error>) -> Finding {
        Finding {
            evidence: error.map(|error| error.evidence(root)),
            ..self
        }
    }

    /// The same class under an older word for it.
    fn told_as(self, outcome: Outcome) -> Finding {
        Finding { outcome, ..self }
    }

    /// Where the obligation failed that refused the mutant.
    pub fn kill(&self) -> Option<KillLocation> {
        let evidence = self.evidence.as_ref()?;
        (self.class == Class::RefusedByProof).then_some(())?;
        Some(KillLocation {
            kind: evidence.kind.clone(),
            file: evidence.file.clone()?,
            line: evidence.line?,
            column: evidence.column?,
            from_ensures: evidence.kind == "postcondition",
        })
    }
}

/// Reads the verdict on `mutant` from its run. `output` is the run's text, for the oracles that look for words in it.
pub fn classify(root: &Path, mutant: &Mutant, reading: &Reading, output: &str) -> Finding {
    match &reading.end {
        End::TimedOut => return Finding::because(Class::Inconclusive, "oracle timed out"),
        End::Passed => return Finding::new(Class::Survived, None),
        _ => {}
    }
    match mutant.oracle.kind {
        OracleKind::Verus => {}
        OracleKind::Test => return by_test(reading, output),
        OracleKind::Command => return by_command(mutant, reading, output),
    }
    let site = expected_site(mutant);
    let expected = Expected {
        site: site.as_ref(),
        obligation: mutant.oracle.obligation.as_ref(),
        planted: mutant.is_planted(),
    };
    if mutant.is_planted() {
        let by = mutant.oracle.refused_by.unwrap_or_default();
        return planted(root, reading, output, &expected, by);
    }
    // A verification command may compose Verus with tests that show the good case. Their failure is a refusal too.
    if site.is_none() && output.contains("test result: FAILED") {
        return Finding::new(Class::RefusedByTest, first_error(output));
    }
    if reading.end == End::NotCompiled {
        let compiler = reading.errors.iter().find(|e| e.kind == Kind::Compiler);
        return Finding::new(Class::Invalid, first_error(output)).on(root, compiler);
    }
    unfinished(reading, output).unwrap_or_else(|| judged(root, reading, &expected))
}

fn by_test(reading: &Reading, output: &str) -> Finding {
    if output.contains("running 0 tests") {
        Finding::because(Class::Invalid, "test oracle selected zero tests")
    } else if output.contains("test result: FAILED") {
        Finding::new(Class::RefusedByTest, first_error(output))
    } else {
        failed(reading, output)
    }
}

fn by_command(mutant: &Mutant, reading: &Reading, output: &str) -> Finding {
    let says = |pattern: &Option<String>| {
        let pattern = pattern.as_ref().filter(|p| output.contains(p.as_str()));
        pattern.cloned()
    };
    if let Some(pattern) = says(&mutant.oracle.invalid_pattern) {
        Finding::because(Class::Invalid, pattern)
    } else if let Some(pattern) = says(&mutant.oracle.expected_pattern) {
        Finding::because(Class::RefusedByPolicy, pattern)
    } else {
        failed(reading, output)
    }
}

/// An oracle that is not Verus failed, and not as it was expected to.
fn failed(reading: &Reading, output: &str) -> Finding {
    let class = match reading.end {
        End::Died(_) => Class::Crashed,
        _ => Class::ToolFailure,
    };
    Finding::new(class, first_error(output))
}

/// The verdict of a run that came to no end; `None` of one that did.
fn unfinished(reading: &Reading, output: &str) -> Option<Finding> {
    match &reading.end {
        End::Died(how) => Some(Finding::because(
            Class::Crashed,
            format!("the run died and says nothing: {how}"),
        )),
        End::CutOff(what) => Some(Finding::because(Class::Incomplete, what.clone())),
        End::NoVerifier => Some(Finding::new(Class::ToolFailure, first_error(output))),
        End::TimedOut => Some(Finding::because(Class::Inconclusive, "oracle timed out")),
        End::Passed | End::Judged | End::NotCompiled => None,
    }
}

/// What a project expects of the proof that refuses a mutant.
struct Expected<'a> {
    site: Option<&'a Site>,
    obligation: Option<&'a Obligation>,
    planted: bool,
}

impl Expected<'_> {
    fn holds(&self, root: &Path, error: &Error) -> bool {
        self.site.is_none_or(|site| {
            site::matches(root, std::slice::from_ref(&error.report), site, |_| true).0
        })
    }
}

impl std::fmt::Display for Expected<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.site {
            Some(site) => write!(f, "{site}"),
            None => f.write_str("the program"),
        }
    }
}

/// Whether `error` is the obligation that is asked for.
fn is_the_one(error: &Error, obligation: Option<&Obligation>) -> bool {
    let Some(Obligation { kind, says }) = obligation else {
        return true;
    };
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = words(&error.report.text);
    let right_kind = kind
        .as_ref()
        .is_none_or(|kind| matches!(error.kind, Kind::Proof(found) if found == kind.as_str()));
    right_kind && says.iter().all(|said| text.contains(&words(said)))
}

/// Where the errors of the run lie, for a person.
fn places(root: &Path, reading: &Reading) -> String {
    let reports: Vec<_> = reading.errors.iter().map(|e| e.report.clone()).collect();
    let nowhere = Site {
        file: String::new(),
        function: String::new(),
    };
    let (_, seen) = site::matches(root, &reports, &nowhere, |_| false);
    if seen.is_empty() {
        "no located error".to_owned()
    } else {
        seen.join(", ")
    }
}

/// The verdict of a run in which Verus judged the program and a proof has to refuse the mutant: rules 2 to 6.
fn judged(root: &Path, reading: &Reading, expected: &Expected<'_>) -> Finding {
    let (here, elsewhere): (Vec<&Error>, Vec<&Error>) = reading
        .errors
        .iter()
        .partition(|error| expected.holds(root, error));
    let of = |errors: &[&Error], kind: fn(&Kind) -> bool| -> Option<Error> {
        let found = errors.iter().find(|error| kind(&error.kind));
        found.map(|error| (*error).clone())
    };
    let is_proof: fn(&Kind) -> bool = |kind| matches!(kind, Kind::Proof(_));
    let is_limit: fn(&Kind) -> bool = |kind| *kind == Kind::Limit;
    let is_unknown: fn(&Kind) -> bool = |kind| matches!(kind, Kind::Unknown | Kind::Compiler);
    let mut proofs = here.iter().filter(|error| error.is_proof());
    if let Some(error) = proofs.find(|error| is_the_one(error, expected.obligation)) {
        let kind = match error.kind {
            Kind::Proof(kind) => kind,
            _ => unreachable!("a proof"),
        };
        return Finding::because(Class::RefusedByProof, kind).on(root, Some(error));
    }
    if let Some(error) = of(&here, is_limit) {
        let why = match expected.site {
            Some(site) => format!(
                "the solver's limit (rlimit) was reached in {site}: no verdict, neither proved nor refused"
            ),
            None => NO_VERDICT.to_owned(),
        };
        return Finding::because(Class::Inconclusive, why).on(root, Some(&error));
    }
    if let Some(error) = of(&here, is_unknown) {
        return unknown(&error, &expected.to_string()).on(root, Some(&error));
    }
    if let Some(error) = of(&here, is_proof) {
        let why = format!(
            "expected another obligation to fail in {expected} ({}); there failed `{}`",
            told(expected.obligation),
            error.message()
        );
        return Finding::because(Class::RefusedElsewhere, why).on(root, Some(&error));
    }
    let at = places(root, reading);
    if let Some(error) = of(&elsewhere, is_proof) {
        let why = if expected.planted {
            format!("expected a refusal in {expected}; refused at {at}")
        } else {
            format!("expected a proof failure in {expected}; failed at {at}")
        };
        return Finding::because(Class::RefusedElsewhere, why).on(root, Some(&error));
    }
    if let Some(error) = of(&elsewhere, is_unknown) {
        return unknown(&error, "another function").on(root, Some(&error));
    }
    if let Some(error) = of(&elsewhere, is_limit) {
        let why =
            format!("{NO_VERDICT}; expected a proof failure in {expected}, the limit is at {at}");
        return Finding::because(Class::Inconclusive, why).on(root, Some(&error));
    }
    Finding::because(
        Class::Incomplete,
        "Verus counted errors and printed none of them",
    )
}

fn told(obligation: Option<&Obligation>) -> String {
    let Some(Obligation { kind, says }) = obligation else {
        return "any".into();
    };
    let says = says.iter().map(|said| format!("saying `{said}`"));
    let parts: Vec<String> = kind.iter().cloned().chain(says).collect();
    parts.join(", ")
}

fn unknown(error: &Error, place: &str) -> Finding {
    Finding::because(
        Class::UnknownDiagnostic,
        format!(
            "Verus reports `{}` in {place}, a message this tool does not know: no verdict. If the project wrote it \
             (`verifier::custom_err`), name it in verification.proof_messages",
            error.message()
        ),
    )
}

/// The diagnostic of a run whose only errors are the solver's limit.
const NO_VERDICT: &str =
    "the solver's limit (rlimit) was reached and nothing was refused: no verdict";

/// A planted control. It passes by a failed proof obligation or, where its entry says `by = "compiler"` or it has none, by a
/// compiler error in a Rust source file: rustc's type, borrow and ownership checks, and Verus's own checks before any proof.
/// A package without the `mutant` feature, a manifest error or a missing tool refuses nothing. A compile error never speaks
/// for a control that a proof has to refuse, not even inside its function: a sabotage that no longer type-checks tests nothing.
fn planted(
    root: &Path,
    reading: &Reading,
    output: &str,
    expected: &Expected<'_>,
    by: RefusedBy,
) -> Finding {
    if let Some(finding) = unfinished(reading, output) {
        return finding;
    }
    let mut compiler = reading.errors.iter().filter(|e| e.kind == Kind::Compiler);
    let compiled = reading.end != End::NotCompiled;
    match (expected.site, by) {
        (None, _) if !compiled => match compiler.find(|error| error.report.at.is_some()) {
            Some(error) => Finding::because(Class::RefusedByCompiler, &error.report.header)
                .on(root, Some(error)),
            None => Finding::new(Class::ToolFailure, first_error(output)),
        },
        (Some(site), RefusedBy::Compiler) => {
            let there = |error: &&Error| {
                !compiled && expected.holds(root, error) && is_the_one(error, expected.obligation)
            };
            if let Some(error) = compiler.find(there) {
                return Finding::because(Class::RefusedByCompiler, &error.report.header)
                    .on(root, Some(error));
            }
            let at = places(root, reading);
            let first = reading.errors.first();
            let proof = reading.errors.iter().any(Error::is_proof);
            let why = if proof && compiled {
                format!(
                    "expected a refusal by the compiler in {site}; refused by verification ({at})"
                )
            } else {
                format!("expected a refusal by the compiler in {site}; the errors are at {at}")
            };
            Finding::because(Class::RefusedElsewhere, why).on(root, first)
        }
        (Some(site), RefusedBy::Proof) if !compiled => {
            let why = format!(
                "expected a refusal by verification in {site}; refused by the compiler ({})",
                places(root, reading)
            );
            Finding::because(Class::Invalid, why)
                .told_as(Outcome::KilledElsewhere)
                .on(root, compiler.next())
        }
        _ => judged(root, reading, expected),
    }
}

/// The site that `mutant` must be refused at, if it has one: a planted control's, or `expect` of a manual Verus mutant.
pub fn expected_site(mutant: &Mutant) -> Option<Site> {
    let named = mutant.is_planted()
        || mutant.campaign == Campaign::Manual && mutant.oracle.kind == OracleKind::Verus;
    let pattern = mutant.oracle.expected_pattern.as_deref();
    named.then_some(pattern).flatten().and_then(Site::parse)
}

/// What one Verus run says of several planted controls.
#[derive(Debug, PartialEq, Eq)]
pub enum Shared {
    /// Every error lies at the site of exactly one of them: for each, the obligation that refused it. One whose site reached the
    /// solver's limit has none, and so has one where another obligation than the expected failed.
    Exact(Vec<Option<Evidence>>),
    /// An error too many, and each such in the file of one of them: these. The run counts for nobody.
    TooMany(BTreeSet<usize>),
    /// The run counts for nobody, and names nobody who could leave: it did not come to its end, Verus did not verify the
    /// program, or an error is elsewhere, unknown or about termination.
    Nothing,
}

/// Reads [`Shared`] from a run in `root` that failed. `sites`: of its controls, no two in one file, with the obligation of each.
pub fn together(
    root: &Path,
    reading: &Reading,
    sites: &[Site],
    obligations: &[Option<Obligation>],
) -> Shared {
    let counted: usize = reading.counts.iter().map(|counts| counts.errors).sum();
    // An error that Verus counted and did not print could be anyone's.
    if reading.end != End::Judged || reading.errors.len() < counted {
        return Shared::Nothing;
    }
    let mut refused: Vec<Option<Evidence>> = vec![None; sites.len()];
    let mut limited = vec![false; sites.len()];
    let mut too_many = BTreeSet::new();
    for error in &reading.errors {
        let (header, spans) = (&error.report.header, &error.report.spans);
        // Functions that reach each other by calls are proved to end together: such an error can be a neighbour's doing.
        if matches!(error.kind, Kind::Unknown | Kind::Compiler) || adapters::is_termination(header)
        {
            return Shared::Nothing;
        }
        let Some(at) = site::blamed(root, header, spans, sites) else {
            let Some(beside) = site::beside(header, spans, sites) else {
                return Shared::Nothing;
            };
            too_many.extend(beside);
            continue;
        };
        if error.kind == Kind::Limit {
            limited[at] = true;
        } else if is_the_one(error, obligations[at].as_ref()) {
            refused[at].get_or_insert_with(|| error.evidence(root));
        }
    }
    if !too_many.is_empty() {
        return Shared::TooMany(too_many);
    }
    let each = refused.into_iter().zip(limited);
    Shared::Exact(
        each.map(|(refused, limited)| refused.filter(|_| !limited))
            .collect(),
    )
}

/// The verdict on one vacuity probe whose `assert(false);` stands at line `at` of
/// its file, in a function of the `lines` (first, last), from one
/// run that may hold other probes. An error belongs to the function it is
/// in; one elsewhere never changes this verdict.
/// - An `assertion failed` at line `at`: `RefusedByProof` (the requires are
///   satisfiable as far as the solver can tell).
/// - The solver's limit in this function, or a run that timed out:
///   `Inconclusive` (never a pass, the limit not raised; after a limit
///   the runner asks once more before the body's reveals).
/// - Another proof that failed in this function: `RefusedElsewhere` (the
///   probe's own question is unanswered). An error there that nobody knows: `UnknownDiagnostic`.
/// - Verus gave its results, and there is nothing in this
///   function: `Vacuous` (the requires prove false), a finding, once the
///   runner has seen that the function is in the build (`oracle::in_build`).
/// - The run did not come to its end, or the program did not compile: no verdict.
pub fn vacuity(
    mutant: &Mutant,
    at: usize,
    lines: (usize, usize),
    reading: &Reading,
    output: &str,
) -> Finding {
    if reading.end == End::TimedOut {
        return Finding::because(Class::Inconclusive, "oracle timed out: unknown");
    }
    if let Some(finding) = unfinished(reading, output) {
        return finding;
    }
    if reading.end == End::NotCompiled {
        // The probe compiles, so the fault is the run's: it says nothing of the requires, and it has to fail the run.
        return Finding::new(Class::Invalid, first_error(output))
            .told_as(Outcome::InfrastructureFailure);
    }
    if reading.counts.is_empty() {
        return Finding::because(
            Class::Incomplete,
            "no `verification results::` line: Verus verified nothing",
        );
    }
    let file = mutant.file.to_string_lossy();
    let here = |error: &&Error| {
        let place = error.report.at.as_ref();
        place.is_some_and(|(path, line, _)| {
            same_file(&file, path) && (lines.0..=lines.1).contains(line)
        })
    };
    let errors: Vec<&Error> = reading.errors.iter().filter(here).collect();
    let line = |error: &Error| error.report.at.as_ref().map_or(0, |(_, line, _)| *line);
    let ground = |finding: Finding, error: &Error| Finding {
        evidence: Some(Evidence {
            function: mutant.function.clone(),
            ..error.evidence(Path::new(""))
        }),
        ..finding
    };
    let own = |error: &&&Error| error.kind == Kind::Proof("assertion") && line(error) == at;
    if let Some(error) = errors.iter().find(own) {
        return ground(Finding::because(Class::RefusedByProof, "assertion"), error);
    }
    if let Some(error) = errors.iter().find(|error| error.kind == Kind::Limit) {
        let why = format!("{} at line {}: unknown", error.message(), line(error));
        return ground(Finding::because(Class::Inconclusive, why), error);
    }
    if let Some(error) = errors.iter().find(|error| !error.is_proof()) {
        return ground(unknown(error, "the probe's function"), error);
    }
    if let Some(error) = errors.first() {
        let why = format!(
            "expected the probe's assertion at {}:{at} to be refused; refused by `{}` at line {}",
            mutant.file.display(),
            error.message(),
            line(error)
        );
        return ground(Finding::because(Class::RefusedElsewhere, why), error);
    }
    Finding::because(
        Class::Vacuous,
        format!(
            "assert(false) at {}:{at} verified: the requires of `{}` prove false",
            mutant.file.display(),
            mutant.function.as_deref().unwrap_or("?")
        ),
    )
}

/// The verdict on a probe of a branch, whose assertion stands at `place` (its line and columns) in a function of the
/// `lines` (first, last). Verus says every error of the function, so what is not among them is proved. The refusals of the
/// other probes there say nothing of this one.
/// - Refused at `place`: `RefusedByProof` (something may reach the branch, as far as the solver can tell).
/// - The solver's limit in this function, or a run that timed out: `Inconclusive`. An error there that nobody knows:
///   `UnknownDiagnostic`. No verdict without an end of the run, as for [`vacuity`].
/// - Else `Unreached`, a finding, once the runner has seen that the function is in the build.
pub fn branch(
    mutant: &Mutant,
    place: (usize, (usize, usize)),
    lines: (usize, usize),
    reading: &Reading,
    output: &str,
) -> Finding {
    let (at, (first, last)) = place;
    let file = mutant.file.to_string_lossy();
    let own = reading.errors.iter().find(|error| {
        let there = error.report.at.as_ref();
        error.kind == Kind::Proof("assertion")
            && there.is_some_and(|(path, line, column)| {
                same_file(&file, path) && *line == at && (first..=last).contains(column)
            })
    });
    if let (Some(error), true) = (own, reading.end == End::Judged) {
        let found = Finding::because(Class::RefusedByProof, "assertion");
        return Finding {
            evidence: Some(Evidence {
                function: mutant.function.clone(),
                ..error.evidence(Path::new(""))
            }),
            ..found
        };
    }
    // No line of a file is 0, so this asks everything but the probe's own place.
    let found = vacuity(mutant, 0, lines, reading, output);
    match found.class {
        Class::Vacuous | Class::RefusedElsewhere => Finding::because(
            Class::Unreached,
            format!(
                "assert(false) at {}:{at} verified: nothing reaches this branch of `{}`: {}",
                mutant.file.display(),
                mutant.function.as_deref().unwrap_or("?"),
                mutant.detail.as_deref().unwrap_or("?")
            ),
        ),
        _ => found,
    }
}

/// Whether the compiler's `path` names `file`: one may start higher up than the other.
pub fn same_file(file: &str, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    file.ends_with(path) || path.ends_with(file)
}

pub fn first_error(output: &str) -> Option<String> {
    output
        .lines()
        .find(|line| line.trim_start().starts_with("error"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edit, OracleSpec};
    use crate::reading::read;

    const SITE: &str = "app/src/lib.rs::checked";
    /// Lines 1 to 3 are the site, 5 to 7 another function.
    const SOURCE: &str = "fn checked() {\n    let a = 1;\n}\n\nfn other() {\n    let b = 2;\n}\n";
    const PROOF: &str = "error: assertion failed";
    const LIMIT: &str =
        "error: function body check: resource limit (rlimit) exceeded; consider rerunning with `--profile` for more details";
    const UNKNOWN: &str = "error: a sentence of tomorrow";

    fn root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::write(dir.path().join("app/src/lib.rs"), SOURCE).unwrap();
        dir
    }

    fn mutant(campaign: Campaign, site: Option<&str>) -> Mutant {
        Mutant {
            id: "M".into(),
            campaign,
            operator: "x".into(),
            package: "app".into(),
            file: "app/src/lib.rs".into(),
            function: None,
            start: 0,
            end: 0,
            original: String::new(),
            replacement: "mut-x".into(),
            expected_occurrences: 1,
            detail: None,
            scope: None,
            branch: None,
            before_reveals: None,
            needs_package: false,
            inline: Vec::new(),
            edits: Vec::<Edit>::new(),
            oracle: OracleSpec {
                kind: OracleKind::Verus,
                package: None,
                command: Vec::new(),
                expected_pattern: site.map(str::to_owned),
                refused_by: None,
                obligation: None,
                invalid_pattern: None,
                required_test_count: None,
                site_module: None,
            },
        }
    }

    /// A run of these errors, each at a line, that Verus counted and cargo closed.
    fn whole(errors: &[(&str, usize)]) -> String {
        let each = errors.iter().map(|(header, line)| {
            format!("{header}\n --> app/src/lib.rs:{line}:5\n  |\n{line} |     let a = 1;\n  |     ^^^\n\n")
        });
        let n = errors.len();
        format!(
            "{}verification results:: 9 verified, {n} errors\nerror: could not compile `app` (lib) due to {n} previous errors\n",
            each.collect::<String>()
        )
    }

    fn said(m: &Mutant, code: Option<i32>, output: &str) -> Finding {
        let (reading, output) = read(code, false, output, &[]);
        classify(root().path(), m, &reading, &output)
    }

    /// Each class has a run of its own, and only one of these is a refusal.
    #[test]
    fn every_way_a_run_can_end_has_its_own_class() {
        let refused = whole(&[(PROOF, 2)]);
        let typed = "error[E0308]: mismatched types\n --> app/src/lib.rs:2:5\nerror: could not compile `app` (lib) due to 1 previous error\n";
        let cut = &refused[..refused.find("verification").unwrap()];
        let panicked = format!("{cut}thread '<unnamed>' (7) panicked at air/src/smt_process.rs:95:17:\nerror: could not compile `app` (lib)\n");
        let clean = "verification results:: 9 verified, 0 errors\n";
        for site in [Some(SITE), None] {
            for campaign in [Campaign::Planted, Campaign::Manual, Campaign::Exec] {
                let m = mutant(campaign.clone(), site);
                for (class, code, output) in [
                    (Class::RefusedByProof, Some(101), refused.as_str()),
                    (Class::Survived, Some(0), clean),
                    (Class::Inconclusive, Some(101), &whole(&[(LIMIT, 2)])),
                    (Class::Inconclusive, Some(124), cut),
                    (Class::Crashed, Some(101), &panicked),
                    (Class::Crashed, Some(137), &refused),
                    (Class::Crashed, None, &refused),
                    (Class::Incomplete, Some(101), cut),
                    (Class::Incomplete, Some(101), &format!("{clean}{cut}")),
                    (Class::Incomplete, Some(0), &refused),
                    (
                        Class::Incomplete,
                        Some(101),
                        &whole(&[])[..].replace("0 errors", "1 errors"),
                    ),
                    (Class::UnknownDiagnostic, Some(101), &whole(&[(UNKNOWN, 2)])),
                    (
                        Class::ToolFailure,
                        Some(101),
                        "error: no such command: `verus`\n",
                    ),
                    (Class::ToolFailure, Some(1), ""),
                ] {
                    let found = said(&m, code, output);
                    assert_eq!(
                        found.class, class,
                        "{campaign:?} {site:?} {code:?}\n{output}"
                    );
                    assert_eq!(found.outcome, class.outcome());
                    assert_eq!(found.kill().is_some(), class == Class::RefusedByProof);
                }
                let compiled = said(&m, Some(101), typed);
                let expected = match (&campaign, site) {
                    (Campaign::Planted, None) => {
                        (Class::RefusedByCompiler, Outcome::KilledByCompiler)
                    }
                    // The word that readers know for it is kept.
                    (Campaign::Planted, _) => (Class::Invalid, Outcome::KilledElsewhere),
                    _ => (Class::Invalid, Outcome::Invalid),
                };
                assert_eq!(
                    (compiled.class, compiled.outcome),
                    expected,
                    "{campaign:?} {site:?}"
                );
            }
        }
        let (reading, _) = read(None, true, &refused, &[]);
        let found = classify(
            root().path(),
            &mutant(Campaign::Exec, None),
            &reading,
            &refused,
        );
        assert_eq!(found.class, Class::Inconclusive, "timed out");
    }

    /// The order of the rules at the head of this file, two errors at a time and in both orders.
    #[test]
    fn a_run_that_says_two_things_is_read_by_the_rules() {
        use Class::*;
        for campaign in [Campaign::Planted, Campaign::Manual] {
            let m = mutant(campaign, Some(SITE));
            for (one, two, class) in [
                ((PROOF, 2), (LIMIT, 6), RefusedByProof),
                ((PROOF, 2), (LIMIT, 2), RefusedByProof),
                ((PROOF, 2), (UNKNOWN, 2), RefusedByProof),
                ((PROOF, 2), (PROOF, 6), RefusedByProof),
                ((LIMIT, 2), (PROOF, 6), Inconclusive),
                ((LIMIT, 2), (UNKNOWN, 2), Inconclusive),
                ((UNKNOWN, 2), (PROOF, 6), UnknownDiagnostic),
                ((UNKNOWN, 6), (PROOF, 6), RefusedElsewhere),
                ((LIMIT, 6), (PROOF, 6), RefusedElsewhere),
                ((UNKNOWN, 6), (LIMIT, 6), UnknownDiagnostic),
                ((LIMIT, 6), (LIMIT, 6), Inconclusive),
            ] {
                for errors in [[one, two], [two, one]] {
                    let found = said(&m, Some(101), &whole(&errors));
                    assert_eq!(found.class, class, "{errors:?}: {:?}", found.why);
                }
            }
        }
        // Without a site the whole program is the site.
        let m = mutant(Campaign::Exec, None);
        for (errors, class) in [
            ([(LIMIT, 2), (PROOF, 6)], RefusedByProof),
            ([(LIMIT, 2), (UNKNOWN, 6)], Inconclusive),
        ] {
            assert_eq!(said(&m, Some(101), &whole(&errors)).class, class);
        }
    }

    #[test]
    fn the_verdict_says_what_it_rests_on() {
        let m = mutant(Campaign::Planted, Some(SITE));
        // The proof that failed elsewhere came first: the ground is the one at the site.
        let found = said(
            &m,
            Some(101),
            &whole(&[("error: postcondition not satisfied", 6), (PROOF, 2)]),
        );
        let evidence = found.evidence.clone().unwrap();
        assert_eq!(
            (evidence.kind.as_str(), evidence.line),
            ("assertion", Some(2))
        );
        assert_eq!(evidence.function.as_deref(), Some("checked"));
        assert_eq!(evidence.message, PROOF);
        let kill = found.kill().unwrap();
        assert_eq!((kill.line, kill.column, kill.from_ensures), (2, 5, false));
        let unknown = said(&m, Some(101), &whole(&[(UNKNOWN, 2)]));
        assert_eq!(unknown.evidence.unwrap().message, UNKNOWN);
        assert!(unknown.why.unwrap().contains("verification.proof_messages"));
    }

    #[test]
    fn a_named_obligation_has_to_be_the_one_that_fails() {
        let asked = |kind: Option<&str>, says: &[&str], errors: &[(&str, usize)]| {
            let mut m = mutant(Campaign::Planted, Some(SITE));
            m.oracle.obligation = Some(Obligation {
                kind: kind.map(str::to_owned),
                says: says.iter().map(|&said| said.to_owned()).collect(),
            });
            said(&m, Some(101), &whole(errors)).class
        };
        let post = "error: postcondition not satisfied";
        assert_eq!(
            asked(Some("assertion"), &["let a  = 1"], &[(PROOF, 2)]),
            Class::RefusedByProof
        );
        assert_eq!(
            asked(Some("postcondition"), &[], &[(PROOF, 2)]),
            Class::RefusedElsewhere
        );
        assert_eq!(
            asked(None, &["let c"], &[(PROOF, 2)]),
            Class::RefusedElsewhere
        );
        assert_eq!(
            asked(Some("postcondition"), &[], &[(PROOF, 2), (post, 6)]),
            Class::RefusedElsewhere,
            "the right kind at the wrong place"
        );
        assert_eq!(
            asked(Some("postcondition"), &[], &[(PROOF, 2), (post, 2)]),
            Class::RefusedByProof
        );
        assert_eq!(
            asked(Some("postcondition"), &[], &[(PROOF, 2), (LIMIT, 2)]),
            Class::Inconclusive
        );
    }

    #[test]
    fn a_control_for_the_compiler_is_refused_by_the_compiler_alone() {
        let mut m = mutant(Campaign::Planted, Some(SITE));
        m.oracle.refused_by = Some(RefusedBy::Compiler);
        let typed = |line: usize| {
            format!("error[E0382]: use of moved value: `r`\n --> app/src/lib.rs:{line}:5\nerror: could not compile `app` (lib) due to 1 previous error\n")
        };
        assert_eq!(
            said(&m, Some(101), &typed(2)).class,
            Class::RefusedByCompiler
        );
        assert_eq!(
            said(&m, Some(101), &typed(6)).class,
            Class::RefusedElsewhere
        );
        for (error, line) in [(PROOF, 2), (UNKNOWN, 2)] {
            let class = said(&m, Some(101), &whole(&[(error, line)])).class;
            assert_eq!(class, Class::RefusedElsewhere, "{error}");
        }
        // The entry can name the error: its code, or its sentence where Verus's own checks have none.
        m.oracle.obligation = Some(Obligation {
            kind: None,
            says: vec!["error[E0382]".into()],
        });
        assert_eq!(
            said(&m, Some(101), &typed(2)).class,
            Class::RefusedByCompiler
        );
        let another = typed(2).replace("E0382", "E0425");
        assert_eq!(said(&m, Some(101), &another).class, Class::RefusedElsewhere);
        m.oracle.obligation = None;
        let ice = "error: internal compiler error: no\n --> app/src/lib.rs:2:5\n";
        assert_eq!(said(&m, Some(101), ice).class, Class::Crashed);
    }

    /// The oracles that are no Verus keep their words.
    #[test]
    fn tests_and_commands_are_read_as_before() {
        let mut m = mutant(Campaign::Manual, None);
        m.oracle.kind = OracleKind::Test;
        assert_eq!(
            said(&m, Some(101), "running 0 tests\n").class,
            Class::Invalid
        );
        assert_eq!(
            said(&m, Some(101), "test result: FAILED. 1 passed; 1 failed\n").class,
            Class::RefusedByTest
        );
        assert_eq!(
            said(&m, Some(101), &whole(&[(PROOF, 2)])).class,
            Class::ToolFailure
        );
        assert_eq!(said(&m, None, "").class, Class::Crashed);
        m.oracle.kind = OracleKind::Command;
        m.oracle.expected_pattern = Some("violated".into());
        m.oracle.invalid_pattern = Some("no input".into());
        assert_eq!(
            said(&m, Some(1), "policy violated").class,
            Class::RefusedByPolicy
        );
        assert_eq!(
            said(&m, Some(1), "no input, violated").class,
            Class::Invalid
        );
        assert_eq!(said(&m, Some(1), "error: other").class, Class::ToolFailure);
    }

    #[test]
    fn a_shared_run_counts_only_known_errors_that_are_all_on_the_page() {
        let dir = root();
        std::fs::write(dir.path().join("app/src/b.rs"), SOURCE).unwrap();
        let sites: Vec<_> = [SITE, "app/src/b.rs::checked"]
            .iter()
            .filter_map(|s| Site::parse(s))
            .collect();
        let ask = |code: i32, output: &str, obligations: &[Option<Obligation>]| {
            let (reading, _) = read(Some(code), false, output, &[]);
            match together(dir.path(), &reading, &sites, obligations) {
                Shared::Exact(each) => each.iter().map(Option::is_some).map(Some).collect(),
                Shared::TooMany(_) => vec![None],
                Shared::Nothing => vec![],
            }
        };
        let any = [None, None];
        let both = |a: &str, b: &str| whole(&[(a, 2), (b, 2)]).replacen("lib.rs", "b.rs", 1);
        assert_eq!(
            ask(101, &both(PROOF, PROOF), &any),
            [Some(true), Some(true)]
        );
        assert_eq!(
            ask(101, &both(LIMIT, PROOF), &any),
            [Some(true), Some(false)]
        );
        assert_eq!(
            ask(101, &both(UNKNOWN, PROOF), &any),
            [],
            "an unknown error speaks for nobody"
        );
        assert_eq!(
            ask(
                101,
                &both(PROOF, PROOF).replace("2 errors\n", "3 errors\n"),
                &any
            ),
            [],
            "one is not on the page"
        );
        let whole = both(PROOF, PROOF);
        assert_eq!(
            ask(101, &whole[..whole.find("verification").unwrap()], &any),
            [],
            "cut off"
        );
        assert_eq!(ask(137, &whole, &any), [], "killed");
        let post = Some(Obligation {
            kind: Some("postcondition".into()),
            says: Vec::new(),
        });
        assert_eq!(
            ask(101, &whole, &[post, None]),
            [Some(false), Some(true)],
            "another obligation"
        );
        assert_eq!(
            ask(
                101,
                &both(PROOF, PROOF).replace("lib.rs:2", "lib.rs:6"),
                &any
            ),
            [None],
            "beside the site"
        );
    }

    /// The faults of `tests/fixtures/verdicts`, as two releases of Verus answered them.
    #[test]
    fn the_recorded_runs_have_the_class_that_the_table_of_faults_says() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let fixture = here.join("fixtures/verdicts");
        let table: toml::Table = std::fs::read_to_string(fixture.join("faults.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let mut releases = 0;
        for release in std::fs::read_dir(here.join("recorded")).unwrap() {
            let release = release.unwrap().path();
            releases += 1;
            for fault in table["fault"].as_array().unwrap() {
                let word = |key: &str| fault.get(key).and_then(|v| v.as_str()).unwrap_or_default();
                let dir = tempfile::tempdir().unwrap();
                std::fs::create_dir(dir.path().join("src")).unwrap();
                for file in ["src/cases.rs", "src/more.rs", "src/other.rs"] {
                    let mut text = std::fs::read_to_string(fixture.join(file)).unwrap();
                    if file == word("file") {
                        text = text.replacen(word("replace"), word("with"), 1);
                    }
                    std::fs::write(dir.path().join(file), text).unwrap();
                }
                for format in ["txt", "json"] {
                    let log = release.join(format!("{}.{format}", word("name")));
                    let output = std::fs::read_to_string(&log).unwrap();
                    let (output, code) = output.trim_end().rsplit_once("\nexit ").unwrap();
                    let output = format!("{output}\n");
                    let (reading, shown) = read(Some(code.parse().unwrap()), false, &output, &[]);
                    let m = mutant(Campaign::Manual, Some(word("site")));
                    let found = classify(dir.path(), &m, &reading, &shown);
                    let class = serde_json::to_value(found.class).unwrap();
                    assert_eq!(class, word("verdict"), "{log:?}: {:?}", found.why);
                    let kind = found.evidence.map(|e| e.kind).unwrap_or_default();
                    assert!(
                        word("kind").is_empty() || kind == word("kind"),
                        "{log:?}: {kind}"
                    );
                }
            }
            for (name, class) in [
                ("solver-dies", Class::Crashed),
                ("output-json", Class::RefusedByProof),
            ] {
                let output = std::fs::read_to_string(release.join(format!("{name}.txt"))).unwrap();
                let (reading, shown) = read(Some(101), false, &output, &[]);
                let m = mutant(Campaign::Exec, None);
                assert_eq!(
                    classify(Path::new("."), &m, &reading, &shown).class,
                    class,
                    "{release:?} {name}"
                );
            }
        }
        assert_eq!(releases, 2);
    }
}
