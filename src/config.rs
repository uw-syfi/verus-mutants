use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::MetadataCommand;
use serde::Deserialize;

use crate::cargo::WorkspacePackage;
use crate::find;
use crate::model::{
    Campaign, Edit, Mutant, Obligation, OracleKind, OracleSpec, RefusedBy, PROOF_KINDS,
};
use crate::modules;
use crate::site::Site;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Directories, relative to this file, whose `*.toml` files each hold one
    /// `[planted_features.expect]` entry (see [`merge_includes`]).
    pub include: Vec<PathBuf>,
    pub project: ProjectConfig,
    pub verification: VerificationConfig,
    pub operators: OperatorsConfig,
    pub operator_oracles: BTreeMap<String, ManualOracleConfig>,
    pub rust_mutants: RustMutantsConfig,
    pub planted_features: PlantedFeaturesConfig,
    pub plain_code: Option<PlainCodeConfig>,
    #[serde(rename = "manual_mutant")]
    pub manual_mutants: Vec<ManualMutantConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub include_packages: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub exclude_functions: Vec<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            include_packages: Vec::new(),
            exclude_globs: vec!["target/".into(), "generated/".into()],
            exclude_functions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct VerificationConfig {
    pub command: Vec<String>,
    pub baseline_command: Vec<String>,
    /// Command for an automatic exec mutant, limited to the module of its file
    /// (`cargo verus focus -p {package} -- --verify-module {module}`): the
    /// mutant edits a function's body, and other modules are verified against
    /// the function's contract only. `{module}` is the module the crate mounts
    /// the file at. Empty, a file whose module is unknown, or a mutant its
    /// module cannot judge (`Mutant::needs_package`): `command`.
    pub exec_command: Vec<String>,
    /// Command for redundancy operators, run once per affected package. It
    /// must verify the whole package (no `{module}` scoping), because callers
    /// live in other modules. Defaults to `baseline_command`, then `command`.
    pub redundancy_command: Vec<String>,
    /// Command for one batch of vacuity probes (every probe of one file),
    /// run once per batch. It may scope to the functions' modules (`{module}`):
    /// whether a function's requires prove false does not depend on other
    /// modules. Defaults to `redundancy_command`, `baseline_command`, then
    /// `command`.
    pub vacuity_command: Vec<String>,
    /// A second command for the probes `vacuity_command` left over the
    /// solver's limit (another solver seed, for example), under the same
    /// limit. Empty: no second try.
    pub vacuity_retry_command: Vec<String>,
    /// Functions (`path.rs::name`) whose vacuity probe goes before the body's
    /// leading `reveal(..)`s at once: after them it runs into the solver's
    /// limit, and the second try before them decides. An entry that names no
    /// probe with a leading reveal is an error.
    pub vacuity_before_reveals: Vec<String>,
    /// Command for a manual Verus mutant with an expected site, limited to
    /// the site's package and module (`{package}`, `{site_module}`), for
    /// example `cargo verus focus -p {package} -- --verify-module
    /// {site_module}`. `focus` matters: `cargo verus build` passes the flag to
    /// every crate it verifies, dependencies included, and they have no such
    /// module. Empty, or a site at the crate root: `command`, unscoped.
    pub scoped_command: Vec<String>,
    pub timeout_seconds: u64,
    /// Wall-clock limit for a worker's clean baseline, which builds the
    /// worker's dependencies cold and so can take much longer than one
    /// mutant. Defaults to `timeout_seconds`.
    pub baseline_timeout_seconds: Option<u64>,
    /// Ask cargo for the compiler's JSON (`--message-format=json`) where a command is `cargo verus build`, `focus`, `verify` or
    /// `check` itself. The log holds the text of it. Off: the text alone is read.
    pub structured_output: bool,
    /// The messages, each whole, that the project's own `#[verifier::custom_err("..")]` put in place of Verus's. An error with
    /// one of them is a failed proof obligation of kind `custom`; with any other unknown message it is no refusal.
    pub proof_messages: Vec<String>,
    /// `run --clean-proved`, never of the file: package -> where its clean code was proved, so no baseline of it runs.
    #[serde(skip)]
    pub clean_proved: std::collections::BTreeMap<String, String>,
}

impl VerificationConfig {
    /// The limit for a clean baseline.
    pub fn baseline_timeout(&self) -> u64 {
        self.baseline_timeout_seconds
            .unwrap_or(self.timeout_seconds)
    }
}

impl Default for VerificationConfig {
    fn default() -> Self {
        Self {
            command: vec![
                "cargo".into(),
                "verus".into(),
                "build".into(),
                "-p".into(),
                "{package}".into(),
            ],
            baseline_command: Vec::new(),
            exec_command: Vec::new(),
            redundancy_command: Vec::new(),
            vacuity_command: Vec::new(),
            vacuity_retry_command: Vec::new(),
            vacuity_before_reveals: Vec::new(),
            scoped_command: Vec::new(),
            timeout_seconds: 240,
            baseline_timeout_seconds: None,
            structured_output: true,
            proof_messages: Vec::new(),
            clean_proved: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct OperatorsConfig {
    pub mutate_contracts: bool,
    pub mutate_spec_functions: bool,
    pub condition_to_true: bool,
    pub condition_to_false: bool,
    pub logical_clause_deletion: bool,
    pub relational_replacement: bool,
    pub boolean_literal_replacement: bool,
    pub integer_literal_replacement: bool,
    pub arithmetic_replacement: bool,
    pub statement_deletion: bool,
    pub struct_field_value_substitution: bool,
    pub match_arm_body_substitution: bool,
    pub external_body_insertion: bool,
    pub external_body_visibility_widening: bool,
    /// Redundancy campaign: a survivor is a finding, not a test failure.
    /// Enabled here or with `--redundancy` / `--operator NAME`.
    pub drop_requires: bool,
    pub drop_ensures: bool,
    pub dead_refusal: bool,
    /// Vacuity probe: open the body of each function that has a `requires`
    /// with `assert(false);`. A probe that verifies means the requires prove
    /// false; reported as `vacuous` and fails the run. Enabled here or with
    /// `--operator vacuous-requires` (not by `--redundancy`).
    pub vacuous_requires: bool,
    /// Probe of the branches: an assertion of `false` at the entry of each
    /// `match` arm, `if` or `else` block and `else` of a `let`, in exec and
    /// proof functions. A probe that verifies means that nothing reaches the
    /// branch; reported as `unreached` and fails the run. Enabled here or with
    /// `--operator unreached-branch` (not by `--redundancy`).
    pub unreached_branch: bool,
    /// A `return` expression whose text, ignoring whitespace, contains one of
    /// these marks its branch as a refusal for `dead-refusal`.
    pub refusal_patterns: Vec<String>,
}

impl Default for OperatorsConfig {
    fn default() -> Self {
        Self {
            mutate_contracts: false,
            mutate_spec_functions: false,
            condition_to_true: true,
            condition_to_false: true,
            logical_clause_deletion: true,
            relational_replacement: true,
            boolean_literal_replacement: true,
            integer_literal_replacement: true,
            arithmetic_replacement: true,
            statement_deletion: true,
            struct_field_value_substitution: true,
            match_arm_body_substitution: true,
            external_body_insertion: false,
            external_body_visibility_widening: false,
            drop_requires: false,
            drop_ensures: false,
            dead_refusal: false,
            vacuous_requires: false,
            unreached_branch: false,
            refusal_patterns: vec!["return Err(".into(), "return None".into()],
        }
    }
}

/// `[[manual_mutant]]`: replace one piece of source text with another.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualMutantConfig {
    pub id: String,
    #[serde(default)]
    pub package: Option<String>,
    pub file: PathBuf,
    /// The function the edit is confined to: its name, or `Type::method`
    /// (`path.rs::name` is accepted when the path is `file`). Only
    /// occurrences of `replace` inside that function's item count.
    #[serde(default, rename = "fn")]
    pub function: Option<String>,
    /// Matched as Rust tokens (see `crate::find`): whitespace, line breaks
    /// and comments between tokens do not matter.
    #[serde(rename = "replace")]
    pub original: String,
    #[serde(rename = "with")]
    pub replacement: String,
    #[serde(default = "one")]
    pub expected_occurrences: usize,
    #[serde(default)]
    pub oracle: Option<ManualOracleConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualOracleConfig {
    pub kind: OracleKind,
    /// For a `[[manual_mutant]]` with `kind = "verus"`: the function,
    /// `path.rs::name` or `path.rs::Type::method`, where verification must
    /// fail. A proof failure only elsewhere is `killed-elsewhere`, a failure.
    #[serde(default)]
    pub expect: Option<String>,
    /// With `expect`: which obligation has to fail there.
    #[serde(default)]
    pub obligation: Option<Obligation>,
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub expected_pattern: Option<String>,
    #[serde(default)]
    pub invalid_pattern: Option<String>,
    #[serde(default)]
    pub required_test_count: Option<usize>,
}

impl ManualOracleConfig {
    pub fn to_spec(&self, default_package: &str) -> OracleSpec {
        OracleSpec {
            kind: self.kind.clone(),
            package: self
                .package
                .clone()
                .or_else(|| Some(default_package.to_owned())),
            command: self.command.clone(),
            expected_pattern: self.expected_pattern.clone(),
            refused_by: None,
            obligation: None,
            invalid_pattern: self.invalid_pattern.clone(),
            required_test_count: self.required_test_count,
            site_module: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RustMutantsConfig {
    pub enabled: bool,
    pub inventory_command: Vec<String>,
    pub oracle: Option<ManualOracleConfig>,
}

/// `[plain_code]`: the `plain` campaign, edits of code outside `verus!`, which only a test can notice.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlainCodeConfig {
    /// The TOML file that lists the project's trusted plain code, read at every run, and the dotted path of its table;
    /// the table's `include` globs minus its `exclude` globs are the files to sample.
    pub inventory: PathBuf,
    pub inventory_table: String,
    /// The number of edits of one whole run (all groups, all shards).
    pub edits: usize,
    #[serde(rename = "group")]
    pub groups: Vec<PlainGroupConfig>,
    /// Inventory files no group samples, each with its reason. One in neither is reported by name.
    #[serde(default)]
    pub unsampled: Vec<PlainUnsampledConfig>,
    pub suites: BTreeMap<String, PlainSuiteConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlainGroupConfig {
    pub name: String,
    /// The group's part of the edits, relative to the other groups' shares.
    pub share: usize,
    /// Globs of its files; one that names no file is an error.
    pub files: Vec<String>,
    /// The suites that must notice an edit, run in this order until one does.
    pub suites: Vec<String>,
    /// Also edit the `external_body` functions inside `verus!`: Verus does not read their bodies either.
    #[serde(default)]
    pub external_bodies: bool,
    /// The group's files are not in the inventory (a project's own judge of its tests, say).
    #[serde(default)]
    pub outside_inventory: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlainUnsampledConfig {
    pub files: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlainSuiteConfig {
    pub command: Vec<String>,
    /// Optional: builds the suite before its clean run, which a command with a limit of its own may need on a cold
    /// target directory.
    #[serde(default)]
    pub build: Vec<String>,
    /// Limit for one edit's run, its build included.
    pub timeout_seconds: u64,
    /// Limit for the clean run, which builds the worker's dependencies.
    pub baseline_timeout_seconds: u64,
}

/// One `[planted_features.expect]` entry: a site refused by verification, or a
/// site with the check that must refuse it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpectEntry {
    Site(String),
    Full(ExpectFull),
}

/// A string is a site; a table is `{ site, by }` read strictly, so a misspelled
/// key or value is reported as such (an untagged enum would hide the cause).
impl<'de> Deserialize<'de> for ExpectEntry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ExpectEntry;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(r#"a site "path.rs::function" or { site = "path.rs::function", by = "proof" | "compiler" }"#)
            }
            fn visit_str<E: serde::de::Error>(
                self,
                v: &str,
            ) -> std::result::Result<ExpectEntry, E> {
                Ok(ExpectEntry::Site(v.to_owned()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<ExpectEntry, A::Error> {
                ExpectFull::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(ExpectEntry::Full)
            }
        }
        d.deserialize_any(V)
    }
}

/// `{ site = "path::function", by = "proof" | "compiler" }`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExpectFull {
    pub site: String,
    #[serde(default)]
    pub by: RefusedBy,
    /// Which obligation has to fail at the site; none: any.
    #[serde(default)]
    pub obligation: Option<Obligation>,
    /// The edits that plant the control, when it is kept outside the source (`crate::edits`).
    #[serde(default, rename = "edit")]
    pub edits: Vec<Edit>,
}

impl ExpectEntry {
    /// The `path::function` site.
    pub fn site(&self) -> &str {
        match self {
            ExpectEntry::Site(site) | ExpectEntry::Full(ExpectFull { site, .. }) => site,
        }
    }

    /// The check that must refuse the control.
    pub fn by(&self) -> RefusedBy {
        match self {
            ExpectEntry::Site(_) => RefusedBy::Proof,
            ExpectEntry::Full(full) => full.by,
        }
    }

    /// The obligation that has to fail at the site; `None`: any.
    pub fn obligation(&self) -> Option<&Obligation> {
        match self {
            ExpectEntry::Site(_) => None,
            ExpectEntry::Full(full) => full.obligation.as_ref(),
        }
    }

    /// The edits that plant the control; none: the source holds it behind the cfg.
    pub fn edits(&self) -> &[Edit] {
        match self {
            ExpectEntry::Site(_) => &[],
            ExpectEntry::Full(full) => &full.edits,
        }
    }
}

/// Whether `obligation`, of a mutant that `by` has to refuse, can be asked for at all.
pub fn check_obligation(obligation: &Obligation, by: RefusedBy) -> Result<(), String> {
    match &obligation.kind {
        Some(kind) if by == RefusedBy::Compiler => Err(format!(
            "obligation.kind = \"{kind}\" is a proof's, and the compiler has to refuse it"
        )),
        Some(kind) if !PROOF_KINDS.contains(&kind.as_str()) => Err(format!(
            "obligation.kind = \"{kind}\" is none of {}",
            PROOF_KINDS.join(", ")
        )),
        None if obligation.says.is_empty() => {
            Err("obligation names neither a kind nor a text".into())
        }
        _ if obligation.says.iter().any(|said| said.trim().is_empty()) => {
            Err("obligation.says holds an empty text, which every error holds".into())
        }
        _ => Ok(()),
    }
}

/// Planted negative controls: values of the compiler cfg `cfg_key` in a
/// package's source, behind its Cargo feature `mutant` (`crate::controls`).
/// Building the package with one of them on must fail.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct PlantedFeaturesConfig {
    /// What every control's name starts with (for example `mut-`). Unset (and
    /// no `--feature-prefix`): the campaign is off.
    pub prefix: Option<String>,
    /// The compiler cfg whose value names the control. `{cfg_key}` in a
    /// command stands for it.
    pub cfg_key: String,
    /// Builds `{package}` with the feature `mutant` and the control
    /// `{control}` on; it must fail.
    pub command: Vec<String>,
    /// Builds `{package}` with the feature `mutant` and no control; it must
    /// succeed, once per package, before its controls run. A command other than
    /// `cargo` only has to exit 0: the package was verified elsewhere.
    pub baseline_command: Vec<String>,
    /// Where and how each control must be refused, keyed by control id
    /// (`PF-<package>.<control>`): `path::function`, a workspace-relative
    /// source file and the function around the rejecting error, refused by
    /// verification; or `{ site = "path::function", by = "compiler" }` for a
    /// control the compiler must refuse. A control refused elsewhere or by the
    /// other check is `killed-elsewhere`, a failure.
    pub expect: BTreeMap<String, ExpectEntry>,
    /// Every planted control must have an `expect` entry; discovery fails on
    /// a control without one, and on an entry that names no control.
    pub require_sites: bool,
    /// Optional: `command` limited to the Verus module of the control's
    /// expected site (`{site_module}`, for example `-- --verify-module
    /// {site_module}`). A control with a site in a module of its package runs
    /// this first; only a refusal at the site counts, and any other result
    /// runs `command` on the whole package, whose verdict stands. Empty: off.
    pub scoped_command: Vec<String>,
    /// Optional: `command` with nothing proved (`-- --no-verify`). A control whose edits stand in a package below its own
    /// runs it first, in the time of `baseline_command`: it builds the packages between the two, and decides nothing.
    pub build_command: Vec<String>,
    /// The included file each entry of `expect` is in, by control id.
    #[serde(skip)]
    pub expect_files: BTreeMap<String, PathBuf>,
    /// Named sets of the commands above, chosen with `--planted-profile NAME`;
    /// each field a profile sets replaces the top-level one.
    pub profiles: BTreeMap<String, PlantedProfile>,
}

/// `[planted_features.profiles.NAME]`: the commands a run with
/// `--planted-profile NAME` uses instead of the top-level ones.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlantedProfile {
    pub command: Option<Vec<String>>,
    pub baseline_command: Option<Vec<String>>,
    pub scoped_command: Option<Vec<String>>,
    pub build_command: Option<Vec<String>>,
}

impl PlantedFeaturesConfig {
    /// Replaces the commands with those profile `name` sets; an unknown name
    /// is an error, never a silent fallback to the default commands.
    pub fn select_profile(&mut self, name: &str) -> Result<()> {
        let Some(profile) = self.profiles.get(name).cloned() else {
            anyhow::bail!(
                "--planted-profile {name}: no [planted_features.profiles.{name}] (profiles: {:?})",
                self.profiles.keys().collect::<Vec<_>>()
            );
        };
        if let Some(command) = profile.command {
            self.command = command;
        }
        if let Some(command) = profile.baseline_command {
            self.baseline_command = command;
        }
        if let Some(command) = profile.scoped_command {
            self.scoped_command = command;
        }
        if let Some(command) = profile.build_command {
            self.build_command = command;
        }
        Ok(())
    }

    /// Puts the cfg's name into every command. A command of the older form,
    /// with one Cargo feature per control, is an error.
    pub fn keyed(mut self) -> Result<Self> {
        let key = self.cfg_key.clone();
        let mut letters = key.bytes();
        let identifier = letters
            .next()
            .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
            && letters.all(|b| b == b'_' || b.is_ascii_alphanumeric());
        anyhow::ensure!(
            identifier,
            "[planted_features] cfg_key = {key:?} is not the name of a cfg"
        );
        let profiles = self.profiles.values_mut().flat_map(|profile| {
            [
                &mut profile.command,
                &mut profile.baseline_command,
                &mut profile.scoped_command,
                &mut profile.build_command,
            ]
            .into_iter()
            .flatten()
        });
        let commands = [
            &mut self.command,
            &mut self.baseline_command,
            &mut self.scoped_command,
            &mut self.build_command,
        ];
        for command in commands.into_iter().chain(profiles) {
            for part in command {
                anyhow::ensure!(
                    !part.contains("{feature}"),
                    "[planted_features]: a control is no Cargo feature: write \"--features\", \"mutant\", \"--\", \
                     \"--cfg\", '{key}=\"{{control}}\"' in place of {{feature}}"
                );
                *part = part.replace("{cfg_key}", &key);
            }
        }
        Ok(self)
    }
}

impl Default for PlantedFeaturesConfig {
    fn default() -> Self {
        let cargo = |extra: &[&str]| -> Vec<String> {
            let switch = ["--features", crate::slots::SWITCH];
            ["cargo", "verus", "build", "-p", "{package}"]
                .iter()
                .chain(&switch)
                .chain(extra)
                .map(|part| (*part).to_owned())
                .collect()
        };
        Self {
            prefix: None,
            cfg_key: "verus_mutant".into(),
            command: cargo(&["--", "--cfg", "{cfg_key}=\"{control}\""]),
            baseline_command: cargo(&[]),
            expect: BTreeMap::new(),
            require_sites: false,
            scoped_command: Vec::new(),
            build_command: Vec::new(),
            expect_files: BTreeMap::new(),
            profiles: BTreeMap::new(),
        }
    }
}

fn one() -> usize {
    1
}

pub struct LoadedConfig {
    pub root: PathBuf,
    pub config: Config,
}

pub fn load(path: &Path) -> Result<LoadedConfig> {
    let (root, config_path) =
        if path.is_dir() || path.file_name().is_some_and(|n| n == "Cargo.toml") {
            let mut command = MetadataCommand::new();
            if path.is_dir() {
                command.current_dir(path);
            } else {
                command.manifest_path(path);
            }
            command.no_deps();
            let metadata = command.exec().context("discovering Cargo workspace root")?;
            let root = metadata.workspace_root.as_std_path().to_path_buf();
            let config_path = root.join(".verus-mutants.toml");
            (root, config_path)
        } else {
            let absolute = path
                .canonicalize()
                .context("canonicalizing mutation configuration")?;
            let root = absolute
                .parent()
                .context("mutation manifest has no parent")?
                .to_path_buf();
            (root, absolute)
        };
    if !config_path.is_file() {
        let mut config = Config::default();
        config.planted_features = config.planted_features.keyed()?;
        return Ok(LoadedConfig { root, config });
    }
    let text = fs::read_to_string(&config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let mut config: Config =
        toml::from_str(&text).with_context(|| format!("parsing {}", config_path.display()))?;
    config.planted_features = config
        .planted_features
        .keyed()
        .with_context(|| format!("reading {}", config_path.display()))?;
    merge_includes(&mut config, &config_path)?;
    let elsewhere = config
        .operator_oracles
        .values()
        .chain(config.rust_mutants.oracle.as_ref())
        .any(|oracle| oracle.expect.is_some());
    anyhow::ensure!(
        !elsewhere,
        "{}: expect is a [[manual_mutant]] oracle key; operator and rust_mutants oracles take expected_pattern",
        config_path.display()
    );
    let seen_by_others = config.operators.mutate_contracts
        || config.operators.mutate_spec_functions
        || config.operators.external_body_visibility_widening;
    anyhow::ensure!(
        config.verification.exec_command.is_empty() || !seen_by_others,
        "{}: exec_command verifies the mutant's module only, but mutate_contracts, \
         mutate_spec_functions and external_body_visibility_widening change what other modules see",
        config_path.display()
    );
    Ok(LoadedConfig { root, config })
}

/// An included file: only `[planted_features.expect]`, read strictly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncludedFile {
    planted_features: IncludedPlanted,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncludedPlanted {
    expect: BTreeMap<String, ExpectEntry>,
}

/// The entries of the text of an included file.
pub fn included(text: &str) -> Result<BTreeMap<String, ExpectEntry>> {
    let file: IncludedFile = toml::from_str(text)?;
    Ok(file.planted_features.expect)
}

/// Reads every `*.toml` file of each `include` directory, in name order, into
/// `planted_features.expect`. One file holds one control, named after it: the
/// entry for `PF-pkg.mut-x` lives in `PF-pkg.mut-x.toml`, so adding a control
/// adds a file and edits none. A file with any other key or table, with zero or
/// several entries, or named after another id is refused, and so is an id that
/// two files (or a file and the main config) both define.
fn merge_includes(config: &mut Config, config_path: &Path) -> Result<()> {
    let base = config_path.parent().unwrap_or(Path::new("."));
    let mut defined_in: BTreeMap<String, PathBuf> = config
        .planted_features
        .expect
        .keys()
        .map(|id| (id.clone(), config_path.to_path_buf()))
        .collect();
    for dir in &config.include {
        let dir = base.join(dir);
        anyhow::ensure!(
            dir.is_dir(),
            "{}: include directory {} does not exist",
            config_path.display(),
            dir.display()
        );
        let mut files = Vec::new();
        for entry in
            fs::read_dir(&dir).with_context(|| format!("reading directory {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "toml") {
                files.push(path);
            }
        }
        files.sort();
        for file in files {
            let text =
                fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            let entries = included(&text).with_context(|| {
                format!(
                    "parsing {} (an included file holds only [planted_features.expect])",
                    file.display()
                )
            })?;
            let stem = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            anyhow::ensure!(
                entries.len() == 1,
                "{}: an included file holds exactly one control, found {}",
                file.display(),
                entries.len()
            );
            for (id, site) in entries {
                anyhow::ensure!(
                    id == stem,
                    "{}: the file defines {id}, so it must be named {id}.toml",
                    file.display()
                );
                if let Some(first) = defined_in.get(&id) {
                    anyhow::bail!(
                        "control {id} is defined twice: in {} and in {}",
                        first.display(),
                        file.display()
                    );
                }
                defined_in.insert(id.clone(), file.clone());
                let files = &mut config.planted_features.expect_files;
                files.insert(id.clone(), file.clone());
                config.planted_features.expect.insert(id, site);
            }
        }
    }
    Ok(())
}

impl ManualMutantConfig {
    /// The function named by `fn`, with a leading `path.rs::` of this
    /// mutant's own file removed; another file is an error.
    fn function(&self) -> Result<Option<String>> {
        let Some(function) = &self.function else {
            return Ok(None);
        };
        let Some(site) = Site::parse(function) else {
            return Ok(Some(function.clone()));
        };
        anyhow::ensure!(
            Path::new(&site.file) == self.file,
            "manual mutant {}: fn = \"{function}\" names another file than {}",
            self.id,
            self.file.display()
        );
        Ok(Some(site.function))
    }

    pub fn into_mutant(self, root: &Path, packages: &[WorkspacePackage]) -> Result<Mutant> {
        let file = root.join(&self.file);
        let source = fs::read_to_string(&file)
            .with_context(|| format!("reading manual mutant target {}", file.display()))?;
        let function = self.function()?;
        let spans = find::spans(
            &source,
            &self.original,
            function.as_deref(),
            self.expected_occurrences,
        )
        .map_err(|why| anyhow::anyhow!("manual mutant {} {why}", self.id))?;
        let (start, end) = spans[0];
        let with = find::replacement(&self.original, &self.replacement);
        let planted = find::apply(&source, &spans, with);
        anyhow::ensure!(
            !find::same_as_clean(&source, &planted).unwrap_or(false),
            "manual mutant {}: it changes nothing",
            self.id
        );
        let package = match self.package {
            Some(package) => package,
            None => infer_package(&file, packages)?.name.clone(),
        };
        let oracle = self.oracle.unwrap_or(ManualOracleConfig {
            kind: OracleKind::Verus,
            expect: None,
            obligation: None,
            package: None,
            command: Vec::new(),
            expected_pattern: None,
            invalid_pattern: None,
            required_test_count: None,
        });
        if let Some(obligation) = &oracle.obligation {
            anyhow::ensure!(
                oracle.expect.is_some(),
                "manual mutant {}: obligation needs expect, the function where it has to fail",
                self.id
            );
            check_obligation(obligation, RefusedBy::Proof)
                .map_err(|why| anyhow::anyhow!("manual mutant {}: {why}", self.id))?;
        }
        let (expected_pattern, oracle_package, site_module) = match &oracle.expect {
            None => (oracle.expected_pattern, oracle.package, None),
            Some(expect) => {
                anyhow::ensure!(
                    oracle.kind == OracleKind::Verus,
                    "manual mutant {}: expect needs oracle kind = \"verus\"",
                    self.id
                );
                anyhow::ensure!(
                    oracle.expected_pattern.is_none(),
                    "manual mutant {}: set expect or expected_pattern, not both",
                    self.id
                );
                let site = Site::parse(expect).with_context(|| {
                    format!(
                        "manual mutant {}: expect = \"{expect}\" is not path.rs::function",
                        self.id
                    )
                })?;
                site.check(root)
                    .map_err(|why| anyhow::anyhow!("manual mutant {}: expect {why}", self.id))?;
                let site_file = root.join(&site.file);
                // Verification must fail in the site's package, so that is the
                // package to verify unless the oracle names one.
                let package = match oracle.package {
                    Some(package) => package,
                    None => infer_package(&site_file, packages)?.name.clone(),
                };
                let module = modules::mounted_at(&site_file).filter(|m| !m.is_empty());
                (Some(expect.clone()), Some(package), module)
            }
        };
        Ok(Mutant {
            id: self.id,
            campaign: Campaign::Manual,
            operator: "manual".into(),
            package,
            file: self.file,
            function,
            start,
            end,
            original: self.original,
            replacement: self.replacement,
            expected_occurrences: self.expected_occurrences,
            detail: None,
            scope: None,
            branch: None,
            before_reveals: None,
            needs_package: false,
            inline: Vec::new(),
            edits: Vec::new(),
            oracle: OracleSpec {
                kind: oracle.kind,
                package: oracle_package,
                command: oracle.command,
                expected_pattern,
                refused_by: None,
                obligation: oracle.obligation,
                invalid_pattern: oracle.invalid_pattern,
                required_test_count: oracle.required_test_count,
                site_module,
            },
        })
    }
}

fn infer_package<'a>(
    file: &Path,
    packages: &'a [WorkspacePackage],
) -> Result<&'a WorkspacePackage> {
    let absolute = file
        .canonicalize()
        .with_context(|| format!("canonicalizing manual mutant target {}", file.display()))?;
    packages
        .iter()
        .filter(|package| absolute.starts_with(&package.root))
        .max_by_key(|package| package.root.components().count())
        .with_context(|| {
            format!(
                "cannot infer a Verus package for {}; set manual_mutant.package",
                file.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{load, ExpectEntry, VerificationConfig};
    use std::fs;
    use std::path::Path;

    /// A config file with `main` as its text and `files` in `controls.d/`.
    fn included(main: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("mutants.toml"), main).unwrap();
        fs::create_dir(dir.path().join("controls.d")).unwrap();
        for (name, text) in files {
            fs::write(dir.path().join("controls.d").join(name), text).unwrap();
        }
        dir
    }

    fn load_error(dir: &Path) -> String {
        format!("{:#}", load(&dir.join("mutants.toml")).err().unwrap())
    }

    const MAIN: &str = "include = [\"controls.d\"]\n[planted_features]\nprefix = \"mut-\"\n";

    #[test]
    fn included_files_merge_into_the_expect_table() {
        let dir = included(
            &format!("{MAIN}[planted_features.expect]\n\"PF-a.mut-x\" = \"a/src/lib.rs::f\"\n"),
            &[
                (
                    "PF-b.mut-y.toml",
                    "[planted_features.expect]\n\"PF-b.mut-y\" = \"b/src/lib.rs::g\"\n",
                ),
                (
                    "PF-c.mut-z.toml",
                    "[planted_features.expect]\n\"PF-c.mut-z\" = { site = \"c/src/lib.rs::h\", by = \"compiler\" }\n",
                ),
                ("README.md", "not a control\n"),
            ],
        );
        let expect = load(&dir.path().join("mutants.toml"))
            .unwrap()
            .config
            .planted_features
            .expect;
        let ids: Vec<_> = expect.keys().map(String::as_str).collect();
        assert_eq!(ids, ["PF-a.mut-x", "PF-b.mut-y", "PF-c.mut-z"]);
        assert_eq!(expect["PF-c.mut-z"].site(), "c/src/lib.rs::h");
        assert!(matches!(expect["PF-c.mut-z"], ExpectEntry::Full(_)));
    }

    #[test]
    fn a_control_defined_twice_names_both_files() {
        let entry = "[planted_features.expect]\n\"PF-b.mut-y\" = \"b/src/lib.rs::g\"\n";
        let dir = included(
            &format!("{MAIN}[planted_features.expect]\n\"PF-b.mut-y\" = \"b/src/lib.rs::g\"\n"),
            &[("PF-b.mut-y.toml", entry)],
        );
        let error = load_error(dir.path());
        assert!(
            error.contains("PF-b.mut-y is defined twice")
                && error.contains("mutants.toml")
                && error.contains("PF-b.mut-y.toml"),
            "{error}"
        );

        // Across two included directories.
        let dir = included(
            "include = [\"controls.d\", \"more.d\"]\n",
            &[("PF-b.mut-y.toml", entry)],
        );
        fs::create_dir(dir.path().join("more.d")).unwrap();
        fs::write(dir.path().join("more.d/PF-b.mut-y.toml"), entry).unwrap();
        let error = load_error(dir.path());
        assert!(
            error.contains("controls.d/PF-b.mut-y.toml")
                && error.contains("more.d/PF-b.mut-y.toml"),
            "{error}"
        );
    }

    #[test]
    fn an_included_file_holds_only_its_one_named_control() {
        let refused = [
            // Another table.
            "[verification]\ntimeout_seconds = 1\n[planted_features.expect]\n\"PF-b.mut-y\" = \"b::g\"\n",
            // Another key beside expect.
            "[planted_features]\nprefix = \"x-\"\n[planted_features.expect]\n\"PF-b.mut-y\" = \"b::g\"\n",
            // An unknown top-level key.
            "include = []\n[planted_features.expect]\n\"PF-b.mut-y\" = \"b::g\"\n",
            // A misspelled entry key.
            "[planted_features.expect]\n\"PF-b.mut-y\" = { sit = \"b::g\" }\n",
            // Two controls.
            "[planted_features.expect]\n\"PF-b.mut-y\" = \"b::g\"\n\"PF-b.mut-w\" = \"b::g\"\n",
            // None.
            "[planted_features.expect]\n",
            // Named after another control.
            "[planted_features.expect]\n\"PF-b.mut-w\" = \"b::g\"\n",
        ];
        for text in refused {
            let dir = included(MAIN, &[("PF-b.mut-y.toml", text)]);
            let error = load_error(dir.path());
            assert!(error.contains("PF-b.mut-y.toml"), "{text}: {error}");
        }
    }

    #[test]
    fn a_missing_include_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("mutants.toml"), MAIN).unwrap();
        let error = load_error(dir.path());
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn the_baseline_timeout_defaults_to_the_mutant_timeout() {
        let parse = |text: &str| toml::from_str::<VerificationConfig>(text).unwrap();
        assert_eq!(parse("timeout_seconds = 60\n").baseline_timeout(), 60);
        assert_eq!(
            parse("timeout_seconds = 60\nbaseline_timeout_seconds = 900\n").baseline_timeout(),
            900
        );
        assert_eq!(parse("").baseline_timeout(), 240);
    }

    #[test]
    fn member_directory_resolves_workspace_configuration_root() {
        let workspace = tempfile::tempdir().unwrap();
        let member = workspace.path().join("member");
        fs::create_dir_all(member.join("src")).unwrap();
        fs::write(
            workspace.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"member\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(member.join("src/lib.rs"), "verus! {}\n").unwrap();

        let loaded = load(&member).unwrap();
        assert_eq!(loaded.root, workspace.path().canonicalize().unwrap());
    }

    #[test]
    fn exec_command_is_refused_with_operators_other_modules_see() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let config = |operator: &str| {
            let text = format!("[verification]\nexec_command = [\"v\"]\n[operators]\n{operator}\n");
            fs::write(dir.path().join("mutants.toml"), text).unwrap();
        };
        config("");
        assert_eq!(
            load(&dir.path().join("mutants.toml"))
                .unwrap()
                .config
                .verification
                .exec_command,
            ["v"]
        );
        for operator in [
            "mutate_contracts",
            "mutate_spec_functions",
            "external_body_visibility_widening",
        ] {
            config(&format!("{operator} = true"));
            assert!(
                load_error(dir.path()).contains("exec_command verifies the mutant's module only")
            );
        }
    }
}
