//! Which edits of code outside `verus!` one run makes: the files, read from
//! the project's own inventory of trusted code, their share of the edits, and
//! a draw that a seed repeats.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::cargo::WorkspacePackage;
use crate::config::{OperatorsConfig, PlainCodeConfig};
use crate::discover;
use crate::model::{Mutant, PlainEdit};
use crate::modules;

/// A whole run's edits, group by group in the config's order.
pub struct Plan {
    pub groups: Vec<PlannedGroup>,
    /// Inventory files with code to edit that no group and no `unsampled` entry names.
    pub unnamed: Vec<PathBuf>,
    /// Inventory files no crate mounts: nothing compiles them, so nothing can test them.
    pub unmounted: Vec<PathBuf>,
    /// Files left out because the tests' build does not hold their code, or they are test code themselves.
    pub left_out: Vec<PathBuf>,
    /// Files a group names one by one that hold nothing to edit outside `verus!`.
    pub empty: Vec<PathBuf>,
}

pub struct PlannedGroup {
    pub name: String,
    pub suites: Vec<String>,
    /// How many edits the group's files offer.
    pub possible: usize,
    pub edits: Vec<PlainEdit>,
}

pub fn plan(
    root: &Path,
    packages: &[WorkspacePackage],
    config: &PlainCodeConfig,
    operators: &OperatorsConfig,
    seed: &str,
) -> Result<Plan> {
    check(config)?;
    let files = rust_files(root)?;
    let inventory = inventory(root, config)?;
    let listed: BTreeSet<&PathBuf> = files.iter().filter(|f| inventory.holds(f)).collect();
    anyhow::ensure!(
        !listed.is_empty(),
        "{}: [{}] names no Rust file",
        config.inventory.display(),
        config.inventory_table
    );

    let mut owner: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut claim = |patterns: &[String], who: &str, outside: bool| -> Result<()> {
        for pattern in patterns {
            let glob = globs(std::slice::from_ref(pattern))?;
            let named: Vec<_> = files.iter().filter(|f| glob.is_match(f)).collect();
            anyhow::ensure!(
                !named.is_empty(),
                "[plain_code] {who}: {pattern} names no file"
            );
            anyhow::ensure!(
                outside || named.iter().any(|f| listed.contains(f)),
                "[plain_code] {who}: {pattern} names no file of the inventory"
            );
            for file in named {
                if !outside && !listed.contains(file) {
                    continue;
                }
                if let Some(other) = owner.insert(file.clone(), who.to_owned()) {
                    anyhow::ensure!(
                        other == who,
                        "[plain_code] {} is named by {other} and by {who}",
                        file.display()
                    );
                }
            }
        }
        Ok(())
    };
    for group in &config.groups {
        claim(
            &group.files,
            &format!("group {}", group.name),
            group.outside_inventory,
        )?;
    }
    for entry in &config.unsampled {
        claim(&entry.files, "unsampled", false)?;
    }

    let mut sources: BTreeMap<String, modules::Sources> = BTreeMap::new();
    let mut found: BTreeMap<String, Vec<Mutant>> = BTreeMap::new();
    let mut plan = Plan {
        groups: Vec::new(),
        unnamed: Vec::new(),
        unmounted: Vec::new(),
        left_out: Vec::new(),
        empty: Vec::new(),
    };
    let singly: BTreeSet<&str> = config
        .groups
        .iter()
        .flat_map(|group| group.files.iter().map(String::as_str))
        .collect();
    let named: BTreeSet<&PathBuf> = owner.keys().chain(listed.iter().copied()).collect();
    for file in named {
        let who = owner.get(file);
        if who.is_some_and(|who| who == "unsampled") {
            continue;
        }
        let package = package_of(root, packages, file)?;
        let own = file.strip_prefix(relative(root, &package.root)?)?;
        if !own.starts_with("src") {
            plan.left_out.push(file.clone()); // a build script or an integration test
            continue;
        }
        let sources = sources
            .entry(package.name.clone())
            .or_insert_with(|| modules::sources(&package.root));
        let real = root.join(file).canonicalize()?;
        if !sources.mounted.contains(&real) {
            plan.unmounted.push(file.clone());
            continue;
        }
        if !sources.built.contains(&real) {
            plan.left_out.push(file.clone()); // a `#[cfg(test)] mod`, mostly
            continue;
        }
        let external_bodies = config
            .groups
            .iter()
            .any(|group| group.external_bodies && who == Some(&format!("group {}", group.name)));
        let mutants = discover::plain_mutants(root, package, file, operators, external_bodies)?;
        if mutants.is_empty() && file.to_str().is_some_and(|file| singly.contains(file)) {
            plan.empty.push(file.clone());
        }
        match who {
            Some(who) => found.entry(who.clone()).or_default().extend(mutants),
            None if !mutants.is_empty() => plan.unnamed.push(file.clone()),
            None => {}
        }
    }

    let quotas = apportion(
        config.edits,
        &config.groups.iter().map(|g| g.share).collect::<Vec<_>>(),
    );
    for (group, quota) in config.groups.iter().zip(quotas) {
        let mutants = found
            .remove(&format!("group {}", group.name))
            .unwrap_or_default();
        anyhow::ensure!(
            !mutants.is_empty(),
            "[plain_code] group {}: its files hold no code outside verus! to edit",
            group.name
        );
        let possible = mutants.len();
        let edits = draw(mutants, quota, seed)
            .into_iter()
            .map(|mutant| {
                let text = fs::read_to_string(root.join(&mutant.file))?;
                let line = 1 + text[..mutant.start].matches('\n').count();
                Ok(PlainEdit {
                    group: group.name.clone(),
                    line,
                    mutant,
                })
            })
            .collect::<Result<_>>()?;
        plan.groups.push(PlannedGroup {
            name: group.name.clone(),
            suites: group.suites.clone(),
            possible,
            edits,
        });
    }
    Ok(plan)
}

fn check(config: &PlainCodeConfig) -> Result<()> {
    let mut names = BTreeSet::new();
    anyhow::ensure!(!config.groups.is_empty(), "[plain_code] has no group");
    for group in &config.groups {
        let name = &group.name;
        anyhow::ensure!(
            names.insert(name),
            "[plain_code] two groups are named {name}"
        );
        anyhow::ensure!(group.share > 0, "[plain_code] group {name}: share is 0");
        anyhow::ensure!(
            !group.suites.is_empty(),
            "[plain_code] group {name}: no suite, so nothing could notice an edit"
        );
        for suite in &group.suites {
            let known = config.suites.get(suite);
            anyhow::ensure!(
                known.is_some_and(|suite| !suite.command.is_empty()),
                "[plain_code] group {name}: no command for suite {suite}"
            );
        }
    }
    for entry in &config.unsampled {
        anyhow::ensure!(
            !entry.reason.trim().is_empty(),
            "[plain_code] unsampled {:?}: no reason",
            entry.files
        );
    }
    Ok(())
}

struct Inventory {
    include: GlobSet,
    exclude: GlobSet,
}

impl Inventory {
    fn holds(&self, file: &Path) -> bool {
        self.include.is_match(file) && !self.exclude.is_match(file)
    }
}

fn inventory(root: &Path, config: &PlainCodeConfig) -> Result<Inventory> {
    let path = root.join(&config.inventory);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let value: toml::Value =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let table = config
        .inventory_table
        .split('.')
        .try_fold(&value, |at, key| at.get(key))
        .with_context(|| format!("{} has no [{}]", path.display(), config.inventory_table))?;
    let list = |key: &str| -> Result<Vec<String>> {
        let Some(value) = table.get(key) else {
            return Ok(Vec::new());
        };
        value
            .clone()
            .try_into()
            .with_context(|| format!("{}: {key} is not a list of globs", path.display()))
    };
    Ok(Inventory {
        include: globs(&list("include")?)?,
        exclude: globs(&list("exclude")?)?,
    })
}

fn globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .with_context(|| format!("invalid glob {pattern}"))?,
        );
    }
    Ok(builder.build()?)
}

/// Every `.rs` file below `root` but those of its target directory and of hidden directories, relative to it.
fn rust_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let walk = WalkDir::new(root).follow_links(false).into_iter();
    for entry in walk.filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        entry.depth() == 0 || !(name.starts_with('.') || entry.depth() == 1 && name == "target")
    }) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "rs") {
            files.push(entry.path().strip_prefix(root)?.to_path_buf());
        }
    }
    files.sort();
    Ok(files)
}

fn relative(root: &Path, directory: &Path) -> Result<PathBuf> {
    let directory = directory.canonicalize()?;
    Ok(directory
        .strip_prefix(root.canonicalize()?)
        .with_context(|| format!("{} lies outside the workspace", directory.display()))?
        .to_path_buf())
}

fn package_of<'a>(
    root: &Path,
    packages: &'a [WorkspacePackage],
    file: &Path,
) -> Result<&'a WorkspacePackage> {
    let mut best: Option<(usize, &WorkspacePackage)> = None;
    for package in packages {
        let Ok(directory) = relative(root, &package.root) else {
            continue;
        };
        let depth = directory.components().count();
        if file.starts_with(&directory) && best.is_none_or(|(deepest, _)| depth > deepest) {
            best = Some((depth, package));
        }
    }
    best.map(|(_, package)| package)
        .with_context(|| format!("[plain_code] {} is in no workspace package", file.display()))
}

/// `total` split by `shares`, the largest remainders rounded up (the earlier share first).
fn apportion(total: usize, shares: &[usize]) -> Vec<usize> {
    let sum: usize = shares.iter().sum();
    let mut parts: Vec<_> = shares.iter().map(|share| total * share / sum).collect();
    let mut order: Vec<_> = (0..shares.len()).collect();
    order.sort_by_key(|&at| (std::cmp::Reverse(total * shares[at] % sum), at));
    let left = total - parts.iter().sum::<usize>();
    for &at in order.iter().take(left) {
        parts[at] += 1;
    }
    parts
}

/// `count` of `mutants` in an order the seed fixes, a second edit of a function only once every function has one: so
/// one long function does not take the sample.
fn draw(mutants: Vec<Mutant>, count: usize, seed: &str) -> Vec<Mutant> {
    let mut hashed: Vec<_> = mutants
        .into_iter()
        .map(|mutant| {
            let digest = Sha256::digest(format!("{seed}\0{}", mutant.id).as_bytes());
            (hex::encode(digest), mutant)
        })
        .collect();
    hashed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut taken: BTreeMap<(PathBuf, Option<String>), usize> = BTreeMap::new();
    let mut ranked: Vec<_> = hashed
        .into_iter()
        .map(|(hash, mutant)| {
            let rank = taken
                .entry((mutant.file.clone(), mutant.function.clone()))
                .or_default();
            *rank += 1;
            (*rank, hash, mutant)
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    ranked
        .into_iter()
        .take(count)
        .map(|(_, _, mutant)| mutant)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::apportion;

    #[test]
    fn the_shares_add_up_to_the_edits() {
        assert_eq!(apportion(125, &[4, 3, 2, 1]), [50, 38, 25, 12]);
        assert_eq!(apportion(10, &[4, 3, 2, 1]), [4, 3, 2, 1]);
        assert_eq!(apportion(2, &[4, 3, 2, 1]), [1, 1, 0, 0]);
    }
}
