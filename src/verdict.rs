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
}

impl Expected<'_> {
    fn holds(&self, root: &Path, error: &Error) -> bool {
        self.site
            .is_none_or(|site| site::matches(root, &[error.report.clone()], site, |_| true).0)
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
        let why = format!("expected a proof failure in {expected}; failed at {at}");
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
