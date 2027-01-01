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
    /// For a control or a manual mutant with an expected site: which obligation has to fail there. `None`: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obligation: Option<Obligation>,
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
    /// Byte range of the branch a branch probe opens, with its pattern or condition: `--in-diff` goes by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<(usize, usize)>,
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

/// The probe of a branch: its survival means that nothing reaches the branch.
pub const BRANCH_OPERATOR: &str = "unreached-branch";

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

    /// A probe of a branch, asked and judged as a vacuity probe is.
    pub fn is_branch(&self) -> bool {
        self.operator == BRANCH_OPERATOR
    }

    /// An assertion of `false` whose answer is its own function's: many share a run.
    pub fn is_probe(&self) -> bool {
        self.is_vacuity() || self.is_branch()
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

/// The obligation that has to fail at an expected site: one error there has to be of this kind and hold all these texts.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Obligation {
    /// One of [`PROOF_KINDS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Texts of Verus's report of that error: its sentence, or the source it quotes. White space does not matter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub says: Vec<String>,
}

/// The kinds of failed proof obligations, as `kill.kind` and `evidence.kind` name them.
pub const PROOF_KINDS: &[&str] = &[
    "postcondition",
    "precondition",
    "assertion",
    "invariant",
    "invariant-mask",
    "atomic",
    "bit-vector",
    "compute",
    "decreases",
    "division",
    "arithmetic",
    "bounds",
    "unwind",
    "type-invariant",
    // An obligation with a message of the project's own (`verification.proof_messages`).
    "custom",
];

/// The rule by which a run's output is read. It grows whenever the same output can get another verdict, so whoever keeps
/// verdicts has to keep this number with them and ask again when it is another one. 1: until 0.19.1, where any error that
/// Verus counted was a refusal. A summary without the number is of rule 1. 2: 0.20.0, which did not know four of Verus's messages.
pub const VERDICT_RULE: u32 = 3;

/// What the message of one `error: ..` diagnostic says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// A proof obligation failed, of this kind ([`PROOF_KINDS`]).
    Proof(&'static str),
    /// A proof ran out of its bounds: neither proved nor refused.
    Limit,
    /// The verifier, the compiler or a solver broke down.
    Broke,
    /// A message that no adapter knows. Never a refusal by a proof.
    Unknown,
}

/// What Verus counted in one crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub verified: usize,
    pub errors: usize,
}

/// What a run says of a mutant. Several of these can stand behind one [`Outcome`], whose words are older.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    /// A proof obligation of a known kind failed, in a run that came to its end; at the expected site, where there is one, and
    /// the expected obligation.
    RefusedByProof,
    RefusedByTest,
    RefusedByPolicy,
    /// The compiler refused it, where that was expected.
    RefusedByCompiler,
    /// Something refused it, but not what was expected, or not there.
    RefusedElsewhere,
    Survived,
    Redundant,
    Vacuous,
    /// Nothing reaches the branch.
    Unreached,
    NotInBuild,
    /// It does not compile, so no proof was asked.
    Invalid,
    /// The solver's limit or the clock: neither proved nor refused.
    Inconclusive,
    /// The verifier, the compiler or a solver died.
    Crashed,
    /// The run was cut off: Verus printed no results for what it verified.
    Incomplete,
    /// Verus counted an error whose message no adapter knows.
    UnknownDiagnostic,
    /// The command failed before Verus or the compiler said anything of the program.
    ToolFailure,
}

impl Class {
    /// The word of [`Outcome`] for it.
    pub fn outcome(self) -> Outcome {
        match self {
            Class::RefusedByProof => Outcome::KilledByProof,
            Class::RefusedByTest => Outcome::KilledByTest,
            Class::RefusedByPolicy => Outcome::KilledByPolicy,
            Class::RefusedByCompiler => Outcome::KilledByCompiler,
            Class::RefusedElsewhere => Outcome::KilledElsewhere,
            Class::Survived => Outcome::Survived,
            Class::Redundant => Outcome::Redundant,
            Class::Vacuous => Outcome::Vacuous,
            Class::Unreached => Outcome::Unreached,
            Class::NotInBuild => Outcome::NotInBuild,
            Class::Invalid => Outcome::Invalid,
            Class::Inconclusive => Outcome::Timeout,
            Class::Crashed | Class::Incomplete | Class::UnknownDiagnostic | Class::ToolFailure => {
                Outcome::InfrastructureFailure
            }
        }
    }
}

/// The error a verdict rests on.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Evidence {
    /// Its first line.
    pub message: String,
    /// One of [`PROOF_KINDS`]; or `limit`, `compiler`, `unknown`.
    pub kind: String,
    pub file: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    /// The function that holds the line, `name` or `Type::method`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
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
    /// A probe at the entry of a branch that verified: nothing reaches the
    /// branch, so whatever is proved in it is proved of nothing. A finding
    /// that fails the run.
    Unreached,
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
    /// One of [`PROOF_KINDS`].
    pub kind: String,
    /// File of the error that the verdict rests on, as printed by Verus.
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
    /// The class of the answer; it says which of several failures `outcome` stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Class>,
    /// The error that the verdict rests on, where there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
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
    /// [`VERDICT_RULE`]; 1 in a summary that has none.
    #[serde(default = "first_rule")]
    pub verdict_rule: u32,
    /// The runs of the clean source before the mutants.
    #[serde(default)]
    pub baselines: Vec<CleanRun>,
    pub source_digest: String,
    pub results: Vec<MutantResult>,
}

fn first_rule() -> u32 {
    1
}

/// A run of the source with no mutant in it, which has to pass before any is asked.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CleanRun {
    pub package: String,
    pub command: Vec<String>,
    /// What Verus counted: functions verified and errors. `None`: the command passed and printed no results, so it did not
    /// say that the clean source verifies.
    pub verified: Option<usize>,
    pub errors: Option<usize>,
    pub log: PathBuf,
    /// `run --clean-proved`: no run at all, for the caller said that the clean source was proved there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proved_at: Option<String>,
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
