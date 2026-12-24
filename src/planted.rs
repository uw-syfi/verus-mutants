//! Planted negative controls: Cargo features a project adds so that building a
//! package with one of them must fail (a sabotage behind
//! `#[cfg(feature = "...")]`). A feature is planted when its name starts with
//! the configured prefix. Discovery reads Cargo metadata only; nothing is
//! parsed or edited, so the runner builds them in place.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::cargo::{self, WorkspacePackage};
use crate::config::PlantedFeaturesConfig;
use crate::model::{Campaign, Mutant, OracleKind, OracleSpec};

/// The operator name of every planted mutant.
pub const OPERATOR: &str = "planted-feature";

/// Build inputs outside every package that can change any package's build.
const WORKSPACE_WIDE: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo",
];

/// One mutant per `(package, feature)` whose feature name starts with
/// `prefix`, sorted by package then feature. `root` is the workspace root.
pub fn mutants(
    root: &Path,
    packages: &[WorkspacePackage],
    prefix: &str,
    config: &PlantedFeaturesConfig,
) -> Vec<Mutant> {
    let mut found = Vec::new();
    for package in packages {
        let manifest = package.root.join("Cargo.toml");
        let file = manifest
            .strip_prefix(root)
            .map(Path::to_path_buf)
            .unwrap_or(manifest);
        for feature in &package.features {
            if feature.len() <= prefix.len() || !feature.starts_with(prefix) {
                continue;
            }
            // Package names cannot contain `.`, so the id is unambiguous.
            let id = format!("PF-{}.{feature}", package.name);
            let entry = config.expect.get(&id);
            let expected_pattern = entry.map(|e| e.site().to_owned());
            let refused_by = entry.map(|e| e.by());
            found.push(Mutant {
                id,
                campaign: Campaign::Planted,
                operator: OPERATOR.into(),
                package: package.name.clone(),
                file: file.clone(),
                function: None,
                start: 0,
                end: 0,
                original: String::new(),
                replacement: feature.clone(),
                expected_occurrences: 1,
                detail: None,
                scope: None,
                before_reveals: None,
                needs_package: false,
                oracle: OracleSpec {
                    kind: OracleKind::Verus,
                    package: None,
                    command: config.command.clone(),
                    // For a planted feature: its expected refusal site,
                    // `path::function` (see `crate::site`).
                    expected_pattern,
                    refused_by,
                    invalid_pattern: None,
                    required_test_count: None,
                    site_module: None,
                },
            });
        }
    }
    found.sort_by(|a, b| (&a.package, &a.replacement).cmp(&(&b.package, &b.replacement)));
    found
}

/// Checks the `[planted_features.expect]` table against the discovered
/// controls `found` and the workspace at `root`: every entry is
/// `path.rs::function` naming exactly one function of a file that parses
/// (`crate::site::Site::check`) and names a control, and with `require_sites`
/// every control has an entry. A run never starts with a control whose refusal
/// site is unchecked.
pub fn check_sites(
    root: &Path,
    found: &[Mutant],
    config: &PlantedFeaturesConfig,
) -> anyhow::Result<()> {
    let mut problems = Vec::new();
    for (id, entry) in &config.expect {
        let site = entry.site();
        match crate::site::Site::parse(site) {
            None => problems.push(format!(
                "expect entry {id} = {site:?} is not `path.rs::function`"
            )),
            Some(parsed) => {
                if let Err(problem) = parsed.check(root) {
                    problems.push(format!("expect entry {id}: {problem}"));
                }
            }
        }
        if !found.iter().any(|mutant| &mutant.id == id) {
            problems.push(format!("expect entry {id} names no planted control"));
        }
    }
    if config.require_sites {
        for mutant in found
            .iter()
            .filter(|mutant| !config.expect.contains_key(&mutant.id))
        {
            problems.push(format!(
                "planted control {} has no expect entry (require_sites = true)",
                mutant.id
            ));
        }
    }
    anyhow::ensure!(
        problems.is_empty(),
        "[planted_features.expect]:\n  {}",
        problems.join("\n  ")
    );
    Ok(())
}

/// The packages whose planted features a change to `changed`
/// (workspace-relative paths) can affect: those that own a changed file or
/// depend, through workspace packages, on one that does. `None` means every
/// package: a workspace-wide build input outside every package changed.
pub fn affected(
    root: &Path,
    packages: &[WorkspacePackage],
    changed: &BTreeSet<PathBuf>,
) -> Option<BTreeSet<String>> {
    let mut owners = BTreeSet::new();
    for path in changed {
        let absolute = root.join(path);
        let owner = packages
            .iter()
            .filter(|package| absolute.starts_with(&package.root))
            .max_by_key(|package| package.root.components().count());
        match owner {
            Some(package) => {
                owners.insert(package.name.clone());
            }
            None if workspace_wide(path) => return None,
            None => {}
        }
    }
    Some(
        packages
            .iter()
            .filter(|package| {
                cargo::dependency_closure(packages, &package.name)
                    .iter()
                    .any(|name| owners.contains(name))
            })
            .map(|package| package.name.clone())
            .collect(),
    )
}

fn workspace_wide(path: &Path) -> bool {
    let first = path.components().next();
    let name = path.file_name().and_then(|name| name.to_str());
    first.is_some_and(|part| part.as_os_str() == ".cargo")
        || name.is_some_and(|name| WORKSPACE_WIDE.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::{affected, mutants, OPERATOR};
    use crate::cargo::WorkspacePackage;
    use crate::config::PlantedFeaturesConfig;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn package(name: &str, dependencies: &[&str], features: &[&str]) -> WorkspacePackage {
        WorkspacePackage {
            name: name.into(),
            root: Path::new("/w").join(name),
            source_roots: Vec::new(),
            is_verus: true,
            dependencies: dependencies.iter().map(|d| d.to_string()).collect(),
            features: features.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn workspace() -> Vec<WorkspacePackage> {
        vec![
            package("base", &[], &["mut-a", "std"]),
            package("mid", &["base"], &["mut-b", "mut-c"]),
            package("app", &["mid"], &["mut-", "default"]),
            package("other", &[], &["mut-d"]),
        ]
    }

    #[test]
    fn every_prefixed_feature_is_one_mutant() {
        let found = mutants(
            Path::new("/w"),
            &workspace(),
            "mut-",
            &PlantedFeaturesConfig::default(),
        );
        let pairs: Vec<_> = found
            .iter()
            .map(|m| (m.package.as_str(), m.feature()))
            .collect();
        // `mut-` alone names no control; `std` and `default` are not planted.
        assert_eq!(
            pairs,
            [
                ("base", "mut-a"),
                ("mid", "mut-b"),
                ("mid", "mut-c"),
                ("other", "mut-d")
            ]
        );
        let first = &found[0];
        assert_eq!(first.id, "PF-base.mut-a");
        assert_eq!(first.operator, OPERATOR);
        assert_eq!(first.file, PathBuf::from("base/Cargo.toml"));
        assert!(first.is_planted());
        assert_eq!(
            first.oracle.command,
            PlantedFeaturesConfig::default().command
        );
    }

    #[test]
    fn a_change_affects_its_package_and_every_dependent() {
        let packages = workspace();
        let changed =
            |paths: &[&str]| -> BTreeSet<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let names = |set: Option<BTreeSet<String>>| -> Option<Vec<String>> {
            set.map(|s| s.into_iter().collect())
        };
        let root = Path::new("/w");
        assert_eq!(
            names(affected(root, &packages, &changed(&["base/src/lib.rs"]))),
            Some(vec!["app".into(), "base".into(), "mid".into()])
        );
        assert_eq!(
            names(affected(root, &packages, &changed(&["app/Cargo.toml"]))),
            Some(vec!["app".into()])
        );
        // Documentation outside every package affects none.
        assert_eq!(
            names(affected(
                root,
                &packages,
                &changed(&["README.md", "docs/a.md"])
            )),
            Some(vec![])
        );
        // A workspace-wide build input affects all.
        for wide in [
            "Cargo.lock",
            "Cargo.toml",
            ".cargo/config.toml",
            "rust-toolchain.toml",
        ] {
            assert_eq!(affected(root, &packages, &changed(&[wide])), None, "{wide}");
        }
    }
}
