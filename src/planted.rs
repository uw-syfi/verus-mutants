//! Planted negative controls: defects a project keeps in its source behind a
//! compiler cfg, so that building the package with one of them on must fail
//! (`crate::controls` has the form). A control's name is the value of the cfg;
//! its package declares the one Cargo feature `mutant`. Discovery reads the
//! library sources of every workspace package and Cargo metadata; nothing is
//! edited, so the runner builds the controls in place.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::cargo::{self, WorkspacePackage};
use crate::config::PlantedFeaturesConfig;
use crate::controls::{self, Found, Naming};
use crate::edits;
use crate::model::{Campaign, Mutant, OracleKind, OracleSpec};
use crate::modules;
use crate::parallel;
use crate::slots::SWITCH;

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

/// One mutant per control in the library sources of `packages`, sorted by
/// package then name. `root` is the workspace root. It is an error, with every
/// place named, when the cfg stands anywhere in another form, in a file the
/// package's library does not mount (no control run compiles it), or in a
/// package without `mutant = []`.
pub fn mutants(
    root: &Path,
    packages: &[WorkspacePackage],
    prefix: &str,
    config: &PlantedFeaturesConfig,
) -> Result<Vec<Mutant>> {
    Ok(controls(root, packages, prefix, config)?.0)
}

/// What the source holds, by the real path of each file with a control: its package, and the places.
pub type Inside = BTreeMap<PathBuf, (String, Found)>;

/// The controls as `mutants` gives them, and the places in the source that hold those behind the cfg.
pub fn controls(
    root: &Path,
    packages: &[WorkspacePackage],
    prefix: &str,
    config: &PlantedFeaturesConfig,
) -> Result<(Vec<Mutant>, Inside)> {
    let naming = Naming {
        key: &config.cfg_key,
        prefix,
    };
    let mut found = Vec::new();
    let mut problems = Vec::new();
    let mut inside = Inside::new();
    for package in packages {
        let names = names(root, package, naming, &mut inside, &mut problems)?;
        let file = relative(root, &package.root.join("Cargo.toml"));
        for name in names {
            // Package names cannot contain `.`, so the id is unambiguous.
            let id = format!("PF-{}.{name}", package.name);
            if config
                .expect
                .get(&id)
                .is_some_and(|e| !e.edits().is_empty())
            {
                problems.push(format!(
                    "control {id} is behind the cfg in the source, and its expect entry holds edits: one of the two"
                ));
                continue;
            }
            found.push(control(id, name, &package.name, &file, config));
        }
        outside(
            root,
            packages,
            package,
            prefix,
            config,
            &mut found,
            &mut problems,
        )?;
    }
    anyhow::ensure!(
        problems.is_empty(),
        "[planted_features] cfg_key {:?}, in the source:\n  {}",
        config.cfg_key,
        problems.join("\n  ")
    );
    found.sort_by(|a, b| (&a.package, &a.replacement).cmp(&(&b.package, &b.replacement)));
    Ok((found, inside))
}

/// The control `id` of `package`, whose manifest is `file`.
fn control(
    id: String,
    name: String,
    package: &str,
    file: &Path,
    config: &PlantedFeaturesConfig,
) -> Mutant {
    let entry = config.expect.get(&id);
    Mutant {
        campaign: Campaign::Planted,
        operator: OPERATOR.into(),
        package: package.to_owned(),
        file: file.to_path_buf(),
        function: None,
        start: 0,
        end: 0,
        original: String::new(),
        replacement: name,
        expected_occurrences: 1,
        detail: None,
        scope: None,
        before_reveals: None,
        needs_package: false,
        inline: Vec::new(),
        edits: entry.map(|e| e.edits().to_vec()).unwrap_or_default(),
        oracle: OracleSpec {
            kind: OracleKind::Verus,
            package: None,
            command: config.command.clone(),
            // For a planted control: its expected refusal site,
            // `path::function` (see `crate::site`).
            expected_pattern: entry.map(|e| e.site().to_owned()),
            refused_by: entry.map(|e| e.by()),
            invalid_pattern: None,
            required_test_count: None,
            site_module: None,
        },
        id,
    }
}

/// The package whose library the edits of `control` change: its own, or one that its own depends on.
pub fn planted_in<'p>(
    root: &Path,
    packages: &'p [WorkspacePackage],
    control: &Mutant,
) -> Option<&'p str> {
    let file = root.join(&control.edits.first()?.file);
    let owner = packages.iter().filter(|p| file.starts_with(&p.root));
    let owner = owner.max_by_key(|p| p.root.components().count())?;
    // A file that the package's library takes from elsewhere (`#[path]`) is its own.
    let below = cargo::dependency_closure(packages, &control.package);
    let own = || packages.iter().find(|p| p.name == control.package);
    let owner = Some(owner).filter(|p| below.contains(&p.name)).or_else(own);
    owner.map(|p| p.name.as_str())
}

/// The controls of `package` that are kept outside its source: the expect entries with edits. Each edit changes a file of
/// the library of one package, this one or one it depends on (no control run compiles another file), and every place is
/// found now, before any build.
fn outside(
    root: &Path,
    packages: &[WorkspacePackage],
    package: &WorkspacePackage,
    prefix: &str,
    config: &PlantedFeaturesConfig,
    found: &mut Vec<Mutant>,
    problems: &mut Vec<String>,
) -> Result<()> {
    let start = format!("PF-{}.", package.name);
    let manifest = relative(root, &package.root.join("Cargo.toml"));
    let mut libraries: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut below = None;
    let own = config.expect.iter().filter_map(|(id, entry)| {
        let name = id.strip_prefix(&start)?;
        (!entry.edits().is_empty()).then_some((id, name, entry))
    });
    let own: Vec<_> = own.collect();
    // Each place is looked for in its whole file, which is most of the time that a listing takes.
    let misplaced = parallel::map(&own, |(_, _, entry)| {
        edits::plant(entry.edits(), |file| read(root, file)).err()
    });
    for ((id, name, entry), misplaced) in own.into_iter().zip(misplaced) {
        if !controls::is_name(name, prefix) {
            problems.push(format!(
                "expect entry {id}: a control's name is `{prefix}` and then [a-z0-9-]+"
            ));
            continue;
        }
        let made = control(
            id.clone(),
            name.to_owned(),
            &package.name,
            &manifest,
            config,
        );
        let below = below.get_or_insert_with(|| cargo::dependency_closure(packages, &package.name));
        let owner = planted_in(root, packages, &made).filter(|owner| below.contains(*owner));
        let owner = owner.unwrap_or(&package.name);
        let library = libraries.entry(owner.to_owned()).or_insert_with(|| {
            let owner = packages.iter().find(|p| p.name == owner);
            let file = owner.and_then(|p| p.library.as_deref());
            file.map(modules::library).unwrap_or_default()
        });
        for edit in entry.edits() {
            let real = root.join(&edit.file).canonicalize();
            if real.as_ref().map_or(true, |file| !library.contains(file)) {
                problems.push(format!(
                    "expect entry {id}: {} is no file of the library of {owner}; the edits of a control stand in one library, \
                     of its own package or of one it depends on",
                    edit.file.display(),
                ));
            }
        }
        if let Some(why) = misplaced {
            problems.push(format!("control {id}: {why}"));
        }
        found.push(made);
    }
    Ok(())
}

/// The text of the workspace-relative `file`.
pub fn read(root: &Path, file: &Path) -> Result<String, String> {
    fs::read_to_string(root.join(file))
        .map_err(|error| format!("cannot read {}: {error}", file.display()))
}

/// The controls in the library sources of `package`. Whatever makes one of
/// them no control, or could hide one, goes to `problems`.
fn names(
    root: &Path,
    package: &WorkspacePackage,
    naming: Naming<'_>,
    inside: &mut Inside,
    problems: &mut Vec<String>,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut files = sources(&package.root, naming.key)?;
    // Only a package that names the cfg or has the switch can have a control.
    if files.is_empty() && !package.features.contains_key(SWITCH) {
        return Ok(names);
    }
    let library = package
        .library
        .as_deref()
        .map(modules::library)
        .unwrap_or_default();
    for file in &library {
        // `#[path]` can mount a file from outside the package.
        if !files.contains_key(file) {
            let text = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
            let text = String::from_utf8_lossy(&text).into_owned();
            if text.contains(naming.key) {
                files.insert(file.clone(), text);
            }
        }
    }
    let real_root = root.canonicalize()?;
    for (file, text) in files {
        let shown = relative(&real_root, &file);
        let shown = shown.display();
        let found = match controls::read(&text, naming) {
            Ok(found) => found,
            Err(error) => {
                problems.push(format!("{shown}: names `{}`, but: {error}", naming.key));
                continue;
            }
        };
        for (line, fault) in &found.faults {
            problems.push(format!("{shown}:{line}: {fault}"));
        }
        let Some((line, _)) = found.names.first() else {
            continue;
        };
        if !library.contains(&file) {
            problems.push(format!(
                "{shown}:{line}: a control outside the library of {}: no control run compiles this file",
                package.name
            ));
            continue;
        }
        if package.features.get(SWITCH).is_none_or(|on| !on.is_empty()) {
            problems.push(format!(
                "{shown}:{line}: a control, but package {} has no `{SWITCH} = []` under [features]",
                package.name
            ));
        }
        names.extend(found.names.iter().map(|(_, name)| name.clone()));
        inside.insert(file, (package.name.clone(), found));
    }
    Ok(names)
}

/// The `.rs` files of the package at `package` whose text holds `key`, by real
/// path. A directory with a manifest of its own is another package's; one with
/// Cargo's `CACHEDIR.TAG` holds build output.
pub fn sources(package: &Path, key: &str) -> Result<BTreeMap<PathBuf, String>> {
    let mut found = BTreeMap::new();
    let walk = WalkDir::new(package).into_iter().filter_entry(|entry| {
        let path = entry.path();
        entry.depth() == 0
            || !entry.file_type().is_dir()
            || entry.file_name() != ".git"
                && !path.join("Cargo.toml").is_file()
                && !path.join("CACHEDIR.TAG").is_file()
    });
    for entry in walk {
        let entry = entry.with_context(|| format!("listing {}", package.display()))?;
        let path = entry.path();
        // `is_file` follows a link to a file.
        if path.extension().is_some_and(|extension| extension == "rs") && path.is_file() {
            let text = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            let text = String::from_utf8_lossy(&text);
            if text.contains(key) {
                found.insert(path.canonicalize()?, text.into_owned());
            }
        }
    }
    Ok(found)
}

fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

/// Checks the `[planted_features.expect]` table against the discovered
/// controls `found` and the workspace at `root`: every entry is
/// `path.rs::function` naming exactly one function of a file that parses
/// (`crate::site::Site::check`) and names a control, and with `require_sites`
/// every control has an entry, in a file of its own in the first directory of
/// `include` if there is one. A run never starts with a control whose refusal
/// site is unchecked. A control whose package lacks a Cargo feature that the
/// commands turn on is refused too: Cargo would end its run before Verus, and
/// with it the job's other controls.
pub fn check_sites(
    root: &Path,
    packages: &[WorkspacePackage],
    found: &[Mutant],
    config: &PlantedFeaturesConfig,
    include: &[PathBuf],
) -> Result<()> {
    let mut problems = Vec::new();
    let entries: Vec<_> = config.expect.iter().collect();
    let checked = parallel::map(&entries, |(_, entry)| {
        let site = entry.site();
        let Some(parsed) = crate::site::Site::parse(site) else {
            return Err(format!(" = {site:?} is not `path.rs::function`"));
        };
        // A control may plant the very function that must refuse, so its site is looked up in the planted text.
        let planted = edits::plant(entry.edits(), |file| read(root, file)).unwrap_or_default();
        let checked = match planted.get(Path::new(&parsed.file)) {
            Some(text) => parsed.check_in(text),
            None => parsed.check(root),
        };
        checked.map_err(|problem| format!(": {problem}"))
    });
    for ((id, _), checked) in entries.into_iter().zip(checked) {
        if let Err(problem) = checked {
            problems.push(format!("expect entry {id}{problem}"));
        }
        if !found.iter().any(|mutant| &mutant.id == id) {
            let file = config.expect_files.get(id);
            let file = file.map(|file| format!(" ({})", relative(root, file).display()));
            problems.push(format!(
                "expect entry {id} names no planted control{}: the library sources of its package do not hold it",
                file.unwrap_or_default()
            ));
        }
    }
    let needed = features(config);
    for mutant in found {
        let package = packages.iter().find(|p| p.name == mutant.package);
        let has = |feature: &&&str| package.is_none_or(|p| p.features.contains_key(**feature));
        if let Some(feature) = needed.iter().find(|feature| !has(feature)) {
            problems.push(format!(
                "planted control {} can never run: its package {} has no feature `{feature}`, which the planted commands turn on",
                mutant.id, mutant.package
            ));
        }
    }
    if config.require_sites {
        for mutant in found
            .iter()
            .filter(|mutant| !config.expect.contains_key(&mutant.id))
        {
            let files = include.iter().map(|directory| {
                format!(": {}/{}.toml is missing", directory.display(), mutant.id)
            });
            problems.push(format!(
                "planted control {} has no expect entry (require_sites = true){}",
                mutant.id,
                files.take(1).collect::<String>()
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

/// The Cargo features of the control's own package that the planted commands name: after `--features` or `-F`, before `--`.
fn features(config: &PlantedFeaturesConfig) -> BTreeSet<&str> {
    let commands = [
        &config.command,
        &config.baseline_command,
        &config.scoped_command,
    ];
    let named = commands.into_iter().flat_map(|command| {
        let cargo = command.split(|word| word == "--").next().unwrap_or(command);
        let after = |pair: &'_ [String]| matches!(pair[0].as_str(), "--features" | "-F");
        let apart = cargo.windows(2).filter(move |pair| after(pair));
        let joined = cargo
            .iter()
            .filter_map(|word| word.strip_prefix("--features="));
        apart.map(|pair| pair[1].as_str()).chain(joined)
    });
    named
        .flat_map(|words| words.split([',', ' ']))
        .filter(|name| !name.is_empty() && !name.contains(['/', '{']))
        .collect()
}

/// The packages whose planted controls a change to `changed`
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
    use super::affected;
    use crate::cargo::WorkspacePackage;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn package(name: &str, dependencies: &[&str]) -> WorkspacePackage {
        WorkspacePackage {
            name: name.into(),
            root: Path::new("/w").join(name),
            source_roots: Vec::new(),
            is_verus: true,
            dependencies: dependencies.iter().map(|d| d.to_string()).collect(),
            features: Default::default(),
            library: None,
        }
    }

    fn workspace() -> Vec<WorkspacePackage> {
        vec![
            package("base", &[]),
            package("mid", &["base"]),
            package("app", &["mid"]),
            package("other", &[]),
        ]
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
