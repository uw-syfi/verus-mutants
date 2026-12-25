use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_metadata::{MetadataCommand, Package};
use walkdir::WalkDir;

#[derive(Clone, Debug)]
pub struct WorkspacePackage {
    pub name: String,
    pub root: PathBuf,
    pub source_roots: Vec<PathBuf>,
    pub is_verus: bool,
    /// Workspace members this package depends on (normal and build edges).
    pub dependencies: Vec<String>,
    /// The package's Cargo features and what each turns on.
    pub features: BTreeMap<String, Vec<String>>,
    /// The root file of its library.
    pub library: Option<PathBuf>,
}

/// Where Cargo builds the workspace at `root`: `CARGO_TARGET_DIR`, a Cargo config file's `build.target-dir`, or
/// `target/` in the workspace.
pub fn target_directory(root: &Path) -> Result<PathBuf> {
    let metadata = metadata(root).no_deps().exec();
    let metadata = metadata.context("asking cargo metadata for the target directory")?;
    Ok(metadata.target_directory.into_std_path_buf())
}

fn metadata(root: &Path) -> MetadataCommand {
    let manifest = root.join("Cargo.toml");
    let mut command = MetadataCommand::new();
    command.current_dir(root);
    if manifest.is_file() {
        command.manifest_path(&manifest);
    }
    command
}

pub fn workspace_packages(root: &Path) -> Result<Vec<WorkspacePackage>> {
    let metadata = metadata(root).exec().context("running cargo metadata")?;
    let workspace_members: BTreeSet<_> = metadata.workspace_members.iter().collect();
    let workspace_names: BTreeSet<&str> = metadata
        .packages
        .iter()
        .filter(|p| workspace_members.contains(&p.id))
        .map(|p| p.name.as_str())
        .collect();
    let mut packages = Vec::new();
    for package in metadata
        .packages
        .iter()
        .filter(|p| workspace_members.contains(&p.id))
    {
        let mut roots = BTreeSet::new();
        for target in &package.targets {
            let source = target.src_path.as_std_path();
            if let Some(parent) = source.parent() {
                roots.insert(parent.to_path_buf());
            }
        }
        let roots: Vec<_> = roots.into_iter().collect();
        let is_verus = is_verified(package) || roots.iter().any(|root| source_uses_verus(root));
        let package_root = package
            .manifest_path
            .parent()
            .context("package manifest has no parent")?
            .as_std_path()
            .to_path_buf();
        packages.push(WorkspacePackage {
            name: package.name.to_string(),
            root: package_root,
            source_roots: roots,
            is_verus,
            dependencies: package
                .dependencies
                .iter()
                .filter(|dependency| {
                    dependency.kind != cargo_metadata::DependencyKind::Development
                        && workspace_names.contains(dependency.name.as_str())
                })
                .map(|dependency| dependency.name.clone())
                .collect(),
            features: package.features.clone(),
            library: package
                .targets
                .iter()
                .find(|target| {
                    let kind = |kind: &cargo_metadata::TargetKind| {
                        let kind = kind.to_string();
                        kind == "proc-macro" || kind.ends_with("lib")
                    };
                    target.kind.iter().any(kind)
                })
                .map(|target| target.src_path.clone().into_std_path_buf()),
        });
    }
    Ok(packages)
}

/// The workspace packages whose manifest says `[package.metadata.verus] verify = false`.
pub fn unverified(root: &Path) -> Result<BTreeSet<String>> {
    let metadata = metadata(root).no_deps().exec();
    let packages = metadata.context("running cargo metadata")?.packages;
    let off = |package: &&Package| {
        let verify = package.metadata.get("verus").and_then(|v| v.get("verify"));
        verify.and_then(|v| v.as_bool()) == Some(false)
    };
    Ok(packages
        .iter()
        .filter(off)
        .map(|p| p.name.to_string())
        .collect())
}

fn source_uses_verus(root: &Path) -> bool {
    WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != "target")
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "rs")
        })
        .any(|entry| {
            std::fs::read_to_string(entry.path()).is_ok_and(|source| source.contains("verus!"))
        })
}

fn is_verified(package: &Package) -> bool {
    package
        .metadata
        .get("verus")
        .and_then(|value| value.get("verify"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Verus workspace packages that transitively depend on `package`, nearest
/// first (ties by name). These are the crates whose callers a contract change
/// in `package` can break.
pub fn verus_dependents(packages: &[WorkspacePackage], package: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut frontier = vec![package.to_owned()];
    while !frontier.is_empty() {
        let mut next: Vec<String> = packages
            .iter()
            .filter(|candidate| {
                candidate.is_verus
                    && candidate.name != package
                    && !found.contains(&candidate.name)
                    && candidate
                        .dependencies
                        .iter()
                        .any(|dependency| frontier.contains(dependency))
            })
            .map(|candidate| candidate.name.clone())
            .collect();
        next.sort();
        found.extend(next.iter().cloned());
        frontier = next;
    }
    found
}

/// `package` and every workspace package it transitively depends on.
pub fn dependency_closure(packages: &[WorkspacePackage], package: &str) -> BTreeSet<String> {
    let mut closure = BTreeSet::new();
    let mut todo = vec![package.to_owned()];
    while let Some(name) = todo.pop() {
        if !closure.insert(name.clone()) {
            continue;
        }
        if let Some(found) = packages.iter().find(|candidate| candidate.name == name) {
            todo.extend(found.dependencies.iter().cloned());
        }
    }
    closure
}

#[cfg(test)]
mod tests {
    use super::workspace_packages;
    use std::fs;

    #[test]
    fn discovers_verus_package_without_metadata() {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join("src")).unwrap();
        fs::write(
            project.path().join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            project.path().join("src/lib.rs"),
            "verus! { fn checked(x: i32) -> bool { x > 0 } }\n",
        )
        .unwrap();

        let packages = workspace_packages(project.path()).unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "fixture");
        assert!(packages[0].is_verus);
    }

    #[test]
    fn dependents_are_transitive_nearest_first_and_skip_non_verus() {
        let package = |name: &str, dependencies: &[&str], is_verus: bool| super::WorkspacePackage {
            name: name.into(),
            root: Default::default(),
            source_roots: Vec::new(),
            is_verus,
            dependencies: dependencies.iter().map(|d| d.to_string()).collect(),
            features: Default::default(),
            library: None,
        };
        let packages = [
            package("base", &[], true),
            package("mid", &["base"], true),
            package("host-only", &["base"], false),
            package("top", &["mid"], true),
            package("unrelated", &[], true),
        ];
        assert_eq!(super::verus_dependents(&packages, "base"), ["mid", "top"]);
        assert!(super::verus_dependents(&packages, "top").is_empty());
    }
}
