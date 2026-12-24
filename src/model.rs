use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Campaign {
    Exec,
    Rust,
    Manual,
    /// A defect the project planted behind a compiler cfg as a negative control:
    /// building the package with it on must fail. Nothing is edited.
    Planted,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum OracleKind {
    Verus,
    Test,
    Command,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OracleSpec {
    pub kind: OracleKind,
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub expected_pattern: Option<String>,
    /// For a planted control with an expected site: how it must be refused.
    #[serde(default)]
    pub refused_by: Option<RefusedBy>,
    #[serde(default)]
    pub invalid_pattern: Option<String>,
    #[serde(default)]
    pub required_test_count: Option<usize>,
    /// For a manual Verus mutant with an expected site: the module that
    /// holds the site, for `{site_module}` (`None` for the crate root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_module: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Mutant {
    pub id: String,
    /// For a planted mutant: `original` is empty, `replacement` is the
    /// control's name, and `file` is the package's `Cargo.toml`.
    pub campaign: Campaign,
    pub operator: String,
    pub package: String,
    pub file: PathBuf,
    pub function: Option<String>,
    pub start: usize,
    pub end: usize,
    pub original: String,
    pub replacement: String,
    pub expected_occurrences: usize,
    /// Human-readable subject of a redundancy finding: the contract clause or
    /// the refusal branch the mutation targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Byte range of the whole function a vacuity probe opens (attributes,
    /// signature and body): a batched run attributes each error to the probe
    /// whose function holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<(usize, usize)>,
    /// A vacuity probe whose assertion follows its body's leading `reveal(..)`s:
    /// the edit (start, end, replacement) that puts it before them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_reveals: Option<(usize, usize, String)>,
    /// An exec mutant its file's module cannot judge: its function's body can
    /// matter to other modules (a `const fn`, which rustc evaluates, or an
    /// attribute that may derive a spec from the body), or it is in an inline
    /// `mod`, which verifying the file's module leaves out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_package: bool,
    /// The inline modules around the mutated function in its file, outermost
    /// first: `mod x { .. }` gives `x`. The function's module is the file's,
    /// then these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline: Vec<String>,
    /// A planted control kept outside the source: the edits that plant it. Empty: the source holds it behind the cfg.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<Edit>,
    pub oracle: OracleSpec,
}

/// One edit of a planted control that is kept outside the source (`crate::edits`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    /// The workspace-relative source file.
    pub file: PathBuf,
    /// `replace` is looked for inside this function (`name` or `Type::method`) only.
    #[serde(rename = "fn", default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// The text that `with` takes the place of, matched as Rust tokens; it must occur exactly once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// Instead of `replace`: `with` goes right before the item of this function.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Instead of `replace`: `with` goes right after the item of this function.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// The planted text. Empty: the text of `replace` is taken out.
    pub with: String,
}

/// Operators whose survival means redundancy, not a weak check.
pub const REDUNDANCY_OPERATORS: &[&str] = &["drop-requires", "drop-ensures", "dead-refusal"];

/// The vacuity probe: its survival means the function's requires prove false.
pub const VACUITY_OPERATOR: &str = "vacuous-requires";

impl Mutant {
    pub fn is_redundancy(&self) -> bool {
        REDUNDANCY_OPERATORS.contains(&self.operator.as_str())
    }

    /// A vacuity probe: verified in its own package only (callers do not
    /// matter: the question is whether the function's own requires prove
    /// false).
    pub fn is_vacuity(&self) -> bool {
        self.operator == VACUITY_OPERATOR
    }

    /// A planted control: it runs in place, with no source edit.
    pub fn is_planted(&self) -> bool {
        self.campaign == Campaign::Planted
    }

    /// The name of a planted control, empty for the others.
    pub fn control(&self) -> &str {
        if self.is_planted() {
            &self.replacement
        } else {
            ""
        }
    }
}

/// How a planted control must be refused: by a failed verification
/// obligation (the default), or by the compiler (rustc's type, borrow and
/// ownership checks, Verus's mode and visibility checks), for a control whose
/// sabotage forges a capability the type system withholds.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RefusedBy {
    #[default]
    Proof,
    Compiler,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    KilledByProof,
    KilledByTest,
    KilledByPolicy,
    /// The compiler rejected a planted control with an error located in a
    /// source file: rustc's type, borrow or ownership checks, or Verus's mode
    /// and visibility checks before verification.
    KilledByCompiler,
    /// A planted control whose build was refused, but not at the site its
    /// `[planted_features.expect]` entry names, or not by the check it names
    /// (a compile error where a proof refusal is expected, or the reverse):
    /// the check it targets may be dead. A failure.
    KilledElsewhere,
    Survived,
    /// A redundancy mutant that still verified: a finding, not a failure.
    Redundant,
    /// A vacuity probe (`assert(false);` opening a function whose `requires`
    /// is non-empty) that verified: the requires prove false, so the function
    /// states nothing. A finding that fails the run.
    Vacuous,
    /// A vacuity probe whose function is not in the build that ran, because a
    /// `cfg` leaves it out: a name that does not exist, put into its body,
    /// raised no error. Not judged: neither a finding nor a pass.
    NotInBuild,
    Invalid,
    Timeout,
    InfrastructureFailure,
}

/// Where Verus reported the failed obligation that killed a mutant.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KillLocation {
    /// Diagnostic class: `postcondition`, `precondition`, `assertion`,
    /// `invariant`, `decreases`, `arithmetic`, `division`, `bounds`, or `other`.
    pub kind: String,
    /// File named by the first proof error, as printed by Verus.
    pub file: String,
    pub line: usize,
    pub column: usize,
    /// True when the failed obligation is an `ensures` clause (the error span
    /// is the postcondition), false for an in-body assert, invariant,
    /// precondition at a call, or arithmetic check.
    pub from_ensures: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MutantResult {
    pub mutant: Mutant,
    pub outcome: Outcome,
    pub command: Vec<String>,
    pub returncode: Option<i32>,
    pub elapsed_seconds: f64,
    pub diagnostic: Option<String>,
    /// Present for killed-by-proof results whose log has a located error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill: Option<KillLocation>,
    /// Packages verified for this mutant, in order, for redundancy operators.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_packages: Vec<String>,
    /// What an automatic exec mutant's verdict rests on: `module a::b` (the
    /// crate root: `module crate`) or `package`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
    pub log: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RunSummary {
    pub schema_version: u32,
    pub source_digest: String,
    pub results: Vec<MutantResult>,
}

/// One edit of the `plain` campaign: `mutant` changes code outside `verus!`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlainEdit {
    pub group: String,
    pub line: usize,
    pub mutant: Mutant,
}

/// What the test suites said of an edit. Only `Killed` and `Survived` are answers.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// A test failed, or a test process died of its own fault while it ran.
    Killed,
    /// Every suite of the group ran as many tests as on the clean tree, and all passed.
    Survived,
    DidNotCompile,
    TimedOut,
    /// A suite failed with no failing test, ran fewer tests than on the clean tree, or the run was out of time.
    NotRun,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SuiteRun {
    pub suite: String,
    /// The tests that passed.
    pub passed: usize,
    pub seconds: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlainResult {
    pub edit: PlainEdit,
    pub verdict: Verdict,
    /// The suites that ran to an end, in order.
    pub ran: Vec<SuiteRun>,
    /// The suite that decided and what it said; none for a survivor.
    pub why: Option<String>,
}

/// `target/verus-mutants/plain.json`: one job's part of a `plain` run.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlainSummary {
    pub schema_version: u32,
    pub seed: String,
    /// Per group: how many edits its files offer.
    pub possible: std::collections::BTreeMap<String, usize>,
    pub unnamed: Vec<PathBuf>,
    pub unmounted: Vec<PathBuf>,
    pub left_out: Vec<PathBuf>,
    pub empty: Vec<PathBuf>,
    pub results: Vec<PlainResult>,
}
