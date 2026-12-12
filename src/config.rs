use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::MetadataCommand;
use serde::Deserialize;

use crate::cargo::WorkspacePackage;
use crate::model::{Campaign, Mutant, OracleKind, OracleSpec, RefusedBy};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub project: ProjectConfig,
    pub verification: VerificationConfig,
    pub operators: OperatorsConfig,
    pub operator_oracles: BTreeMap<String, ManualOracleConfig>,
    pub rust_mutants: RustMutantsConfig,
    pub planted_features: PlantedFeaturesConfig,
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
    /// Command for redundancy operators, run once per affected package. It
    /// must verify the whole package (no `{module}` scoping), because callers
    /// live in other modules. Defaults to `baseline_command`, then `command`.
    pub redundancy_command: Vec<String>,
    pub timeout_seconds: u64,
    /// Wall-clock limit for a worker's clean baseline, which builds the
    /// worker's dependencies cold and so can take much longer than one
    /// mutant. Defaults to `timeout_seconds`.
    pub baseline_timeout_seconds: Option<u64>,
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
            redundancy_command: Vec::new(),
            timeout_seconds: 240,
            baseline_timeout_seconds: None,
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
            refusal_patterns: vec!["return Err(".into(), "return None".into()],
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ManualMutantConfig {
    pub id: String,
    #[serde(default)]
    pub package: Option<String>,
    pub file: PathBuf,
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
pub struct ManualOracleConfig {
    pub kind: OracleKind,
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
            invalid_pattern: self.invalid_pattern.clone(),
            required_test_count: self.required_test_count,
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
}

/// Planted negative controls: Cargo features whose name starts with `prefix`.
/// Building a package with one of its planted features must fail.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct PlantedFeaturesConfig {
    /// Feature-name prefix that marks a planted control (for example `mut-`).
    /// Unset (and no `--feature-prefix`): the campaign is off.
    pub prefix: Option<String>,
    /// Builds `{package}` with `{feature}` enabled; it must fail.
    pub command: Vec<String>,
    /// Builds `{package}` without the feature; it must succeed, once per
    /// package, before its planted features run.
    pub baseline_command: Vec<String>,
    /// Where and how each control must be refused, keyed by control id
    /// (`PF-<package>.<feature>`): `path::function`, a workspace-relative
    /// source file and the function around the rejecting error, refused by
    /// verification; or `{ site = "path::function", by = "compiler" }` for a
    /// control the compiler must refuse. A control refused elsewhere or by the
    /// other check is `killed-elsewhere`, a failure.
    pub expect: std::collections::BTreeMap<String, ExpectEntry>,
    /// Every planted control must have an `expect` entry; discovery fails on
    /// a control without one, and on an entry that names no control.
    pub require_sites: bool,
}

impl Default for PlantedFeaturesConfig {
    fn default() -> Self {
        let cargo = |extra: &[&str]| -> Vec<String> {
            ["cargo", "verus", "build", "-p", "{package}"]
                .iter()
                .chain(extra)
                .map(|part| (*part).to_owned())
                .collect()
        };
        Self {
            prefix: None,
            command: cargo(&["--features", "{feature}"]),
            baseline_command: cargo(&[]),
            expect: std::collections::BTreeMap::new(),
            require_sites: false,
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
        return Ok(LoadedConfig {
            root,
            config: Config::default(),
        });
    }
    let text = fs::read_to_string(&config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let config =
        toml::from_str(&text).with_context(|| format!("parsing {}", config_path.display()))?;
    Ok(LoadedConfig { root, config })
}

impl ManualMutantConfig {
    pub fn into_mutant(self, root: &Path, packages: &[WorkspacePackage]) -> Result<Mutant> {
        let file = root.join(&self.file);
        let source = fs::read_to_string(&file)
            .with_context(|| format!("reading manual mutant target {}", file.display()))?;
        let count = source.matches(&self.original).count();
        anyhow::ensure!(
            count == self.expected_occurrences,
            "manual mutant {} expected {} occurrence(s), found {}",
            self.id,
            self.expected_occurrences,
            count
        );
        let start = source
            .find(&self.original)
            .context("validated occurrence disappeared")?;
        let package = match self.package {
            Some(package) => package,
            None => infer_package(&file, packages)?.name.clone(),
        };
        let oracle = self.oracle.unwrap_or(ManualOracleConfig {
            kind: OracleKind::Verus,
            package: None,
            command: Vec::new(),
            expected_pattern: None,
            invalid_pattern: None,
            required_test_count: None,
        });
        Ok(Mutant {
            id: self.id,
            campaign: Campaign::Manual,
            operator: "manual".into(),
            package,
            file: self.file,
            function: None,
            start,
            end: start + self.original.len(),
            original: self.original,
            replacement: self.replacement,
            expected_occurrences: self.expected_occurrences,
            detail: None,
            oracle: OracleSpec {
                kind: oracle.kind,
                package: oracle.package,
                command: oracle.command,
                expected_pattern: oracle.expected_pattern,
                refused_by: None,
                invalid_pattern: oracle.invalid_pattern,
                required_test_count: oracle.required_test_count,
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
    use super::{load, VerificationConfig};
    use std::fs;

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
}
