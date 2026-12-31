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
use crate::config::{check_obligation, PlantedFeaturesConfig};
use crate::controls::{self, Found, Naming};
use crate::edits;
use crate::find;
use crate::gate::Build;
use crate::imports;
use crate::model::{Campaign, Edit, Mutant, OracleKind, OracleSpec};
use crate::modules;
use crate::parallel;
use crate::site::Site;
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
    Ok(controls(root, packages, prefix, config, None)?.found)
}

/// What the source holds, by the real path of each file with a control: its package, and the places.
pub type Inside = BTreeMap<PathBuf, (String, Found)>;

/// What the source and the expect entries hold.
#[derive(Default)]
pub struct Controls {
    /// The controls as `mutants` gives them.
    pub found: Vec<Mutant>,
    /// The places in the source that hold those behind the cfg.
    pub inside: Inside,
    /// Of each control kept outside the source, whether its site is one function of its planted text (`Site::check_in`).
    pub sites: BTreeMap<String, Result<(), String>>,
}

/// The files of one library, by real path.
type Library = BTreeSet<PathBuf>;

/// Whether `package` can have one of the controls `only` (`None`: any control).
fn can_have(package: &WorkspacePackage, only: Option<&BTreeSet<&str>>) -> bool {
    let start = format!("PF-{}.", package.name);
    only.is_none_or(|ids| ids.iter().any(|id| id.starts_with(&start)))
}

/// The controls of `packages`. `only`: these ids alone, for a run that names its controls. The packages that have none of
/// them are not read, and no other control is planted or judged: the listing before the run did that.
pub fn controls(
    root: &Path,
    packages: &[WorkspacePackage],
    prefix: &str,
    config: &PlantedFeaturesConfig,
    only: Option<&BTreeSet<&str>>,
) -> Result<Controls> {
    let naming = Naming {
        key: &config.cfg_key,
        prefix,
    };
    let mut controls = Controls::default();
    let mut problems = Vec::new();
    // Every file of a package is read for the cfg, and its library's `mod` declarations are followed once.
    let asked: Vec<_> = packages.iter().filter(|p| can_have(p, only)).collect();
    let texts = parallel::map(&asked, |package| {
        let start = format!("PF-{}.", package.name);
        let entry = config.expect.keys().any(|id| id.starts_with(&start));
        let files = sources(&package.root, naming.key)?;
        let needed = entry || !files.is_empty() || package.features.contains_key(SWITCH);
        let library = needed.then(|| library(package));
        anyhow::Ok((files, library))
    });
    let mut read = Vec::new();
    let mut libraries: BTreeMap<&str, Library> = BTreeMap::new();
    for (package, texts) in asked.into_iter().zip(texts) {
        let (files, library) = texts?;
        libraries.extend(library.map(|library| (package.name.as_str(), library)));
        read.push((package, files));
    }
    for (package, files) in read {
        let library = libraries.get(package.name.as_str());
        let names = match library {
            Some(library) => names(
                root,
                package,
                (files, library),
                naming,
                &mut controls.inside,
                &mut problems,
            )?,
            None => BTreeSet::new(),
        };
        let file = relative(root, &package.root.join("Cargo.toml"));
        for name in names {
            // Package names cannot contain `.`, so the id is unambiguous.
            let id = format!("PF-{}.{name}", package.name);
            if only.is_some_and(|ids| !ids.contains(id.as_str())) {
                continue;
            }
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
            let made = control(id, name, &package.name, &file, config);
            controls.found.push(made);
        }
        outside(
            (root, packages, package),
            (naming, config, only),
            &mut libraries,
            &mut controls,
            &mut problems,
        );
    }
    twice_inside((root, packages), &controls, naming, &mut problems)?;
    anyhow::ensure!(
        problems.is_empty(),
        "[planted_features] cfg_key {:?}, in the source:\n  {}",
        config.cfg_key,
        problems.join("\n  ")
    );
    let order =
        |a: &Mutant, b: &Mutant| (&a.package, &a.replacement).cmp(&(&b.package, &b.replacement));
    controls.found.sort_by(order);
    Ok(controls)
}

/// The files of `package`'s library.
fn library(package: &WorkspacePackage) -> Library {
    let root = package.library.as_deref();
    root.map(modules::library).unwrap_or_default()
}

/// The build in which Verus checks the library of `package`: its default features and the switch, and the cfg of the
/// control `name` if there is one.
fn build(package: Option<&WorkspacePackage>, naming: Naming<'_>, name: Option<&str>) -> Build {
    let mut on: BTreeSet<&str> = BTreeSet::from([SWITCH]);
    let features = package.map(|p| &p.features);
    let mut open = vec!["default"];
    while let Some(feature) = open.pop() {
        if let Some(more) = features.and_then(|f| f.get(feature)) {
            if on.insert(feature) {
                // `dep:x` and `x/y` name no feature of this package.
                open.extend(more.iter().map(String::as_str));
            }
        }
    }
    let feature = |name: &str| ("feature".to_owned(), name.to_owned());
    let cfg = name.map(|name| (naming.key.to_owned(), name.to_owned()));
    Build {
        words: vec!["verus_keep_ghost".into()],
        values: on.into_iter().map(feature).chain(cfg).collect(),
    }
}

/// The controls behind the cfg that import a name that is there already, to `problems`.
fn twice_inside(
    (root, packages): (&Path, &[WorkspacePackage]),
    controls: &Controls,
    naming: Naming<'_>,
    problems: &mut Vec<String>,
) -> Result<()> {
    let real_root = root.canonicalize()?;
    let mut asked = BTreeSet::new();
    for (file, (package, found)) in &controls.inside {
        for ((_, name), imports) in found.names.iter().zip(&found.imports) {
            let id = format!("PF-{package}.{name}");
            if *imports && controls.found.iter().any(|c| c.id == id) {
                asked.insert((file, package, name, id));
            }
        }
    }
    let asked: Vec<_> = asked.into_iter().collect();
    let faults = parallel::map(&asked, |(file, package, name, _)| {
        let text = fs::read_to_string(file).map_err(|error| error.to_string())?;
        let package = packages.iter().find(|p| p.name == **package);
        let (off, on) = (
            build(package, naming, None),
            build(package, naming, Some(name.as_str())),
        );
        imports::twice((&text, &off), (&text, &on))
    });
    for ((file, _, _, id), faults) in asked.into_iter().zip(faults) {
        let shown = relative(&real_root, file);
        let faults = faults.unwrap_or_else(|why| vec![why]);
        let named = faults.iter();
        problems.extend(named.map(|why| format!("control {id}: {}: {why}", shown.display())));
    }
    Ok(())
}

/// Whether the word `use` is in the code of `text`: comments do not count. A text that cannot be read may have it.
fn imports(text: &str) -> bool {
    find::token_ranges(text).map_or(true, |found| {
        found.iter().any(|(a, b)| &text[*a..*b] == "use")
    })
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
        branch: None,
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
            obligation: entry.and_then(|e| e.obligation().cloned()),
            invalid_pattern: None,
            required_test_count: None,
            site_module: None,
        },
        id,
    }
}

/// The package in whose directory the workspace-relative `file` stands.
fn owner<'p>(
    root: &Path,
    packages: &'p [WorkspacePackage],
    file: &Path,
) -> Option<&'p WorkspacePackage> {
    let file = root.join(file);
    let around = packages.iter().filter(|p| file.starts_with(&p.root));
    around.max_by_key(|p| p.root.components().count())
}

/// The package whose library the edits of `control` change: its own, or one that its own depends on.
pub fn planted_in<'p>(
    root: &Path,
    packages: &'p [WorkspacePackage],
    control: &Mutant,
) -> Option<&'p str> {
    let owner = owner(root, packages, &control.edits.first()?.file)?;
    // A file that the package's library takes from elsewhere (`#[path]`) is its own.
    let below = cargo::dependency_closure(packages, &control.package);
    let own = || packages.iter().find(|p| p.name == control.package);
    let owner = Some(owner).filter(|p| below.contains(&p.name)).or_else(own);
    owner.map(|p| p.name.as_str())
}

/// The controls of `package` that are kept outside its source: the expect entries with edits. Each edit changes a file of
/// the library of one package, this one or one it depends on (no control run compiles another file), and every place is
/// found now, before any build. The planted text is made once here, and all that is asked of it is asked here: that its
/// site is one function of it, and that it imports no name twice.
fn outside<'p>(
    (root, packages, package): (&Path, &'p [WorkspacePackage], &WorkspacePackage),
    (naming, config, only): (Naming<'_>, &PlantedFeaturesConfig, Option<&BTreeSet<&str>>),
    libraries: &mut BTreeMap<&'p str, Library>,
    controls: &mut Controls,
    problems: &mut Vec<String>,
) {
    let start = format!("PF-{}.", package.name);
    let manifest = relative(root, &package.root.join("Cargo.toml"));
    let mut below = None;
    let own = config.expect.iter().filter_map(|(id, entry)| {
        let name = id.strip_prefix(&start)?;
        let asked = only.is_none_or(|ids| ids.contains(id.as_str()));
        (asked && !entry.edits().is_empty()).then_some((id, name, entry))
    });
    let own: Vec<_> = own.collect();
    // Each place is looked for in its whole file, which is most of the time that a listing takes.
    let judged = parallel::map(&own, |(_, _, entry)| {
        let planted = edits::plant(entry.edits(), |file| read(root, file))?;
        let site = Site::parse(entry.site()).map(|site| {
            match planted.get(Path::new(&site.file)) {
                // A control may plant the very function that must refuse.
                Some(text) => site.check_in(text),
                None => site.check(root),
            }
        });
        Ok::<_, String>((site, twice(root, packages, entry.edits(), &planted, naming)))
    });
    for ((id, name, entry), judged) in own.into_iter().zip(judged) {
        if !controls::is_name(name, naming.prefix) {
            problems.push(format!(
                "expect entry {id}: a control's name is `{}` and then [a-z0-9-]+",
                naming.prefix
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
        let owner = packages
            .iter()
            .find(|p| p.name == owner)
            .expect("a package");
        let library = libraries.entry(&owner.name);
        let library = library.or_insert_with(|| self::library(owner));
        let owner = &owner.name;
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
        match judged {
            Err(why) => problems.push(format!("control {id}: {why}")),
            Ok((site, twice)) => {
                problems.extend(twice.iter().map(|why| format!("control {id}: {why}")));
                controls.sites.extend(site.map(|site| (id.clone(), site)));
            }
        }
        controls.found.push(made);
    }
}

/// What the files that `edits` made `planted` import twice. Only a file whose planted text has a `use` is asked.
fn twice(
    root: &Path,
    packages: &[WorkspacePackage],
    edits: &[Edit],
    planted: &BTreeMap<PathBuf, String>,
    naming: Naming<'_>,
) -> Vec<String> {
    let mut faults = Vec::new();
    for (file, text) in planted {
        let mut own = edits.iter().filter(|edit| edit.file == *file);
        if !own.any(|edit| imports(&edit.with)) {
            continue;
        }
        let owner = owner(root, packages, file);
        let build = build(owner, naming, None);
        let found = read(root, file)
            .and_then(|clean| imports::twice((&clean, &build), (text, &build)))
            .unwrap_or_else(|why| vec![why]);
        faults.extend(
            found
                .iter()
                .map(|why| format!("edit of {}: {why}", file.display())),
        );
    }
    faults
}

/// The text of the workspace-relative `file`.
pub fn read(root: &Path, file: &Path) -> Result<String, String> {
    fs::read_to_string(root.join(file))
        .map_err(|error| format!("cannot read {}: {error}", file.display()))
}

/// The controls in the library sources of `package`: `files` are those of its files that name the cfg (`sources`),
/// `library` those that its library mounts. Whatever makes one of them no control, or could hide one, goes to `problems`.
fn names(
    root: &Path,
    package: &WorkspacePackage,
    (mut files, library): (BTreeMap<PathBuf, String>, &Library),
    naming: Naming<'_>,
    inside: &mut Inside,
    problems: &mut Vec<String>,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    // Only a package that names the cfg or has the switch can have a control.
    if files.is_empty() && !package.features.contains_key(SWITCH) {
        return Ok(names);
    }
    for file in library {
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

/// Checks the `[planted_features.expect]` table (with `only`, its entries of these ids) against the discovered
/// `controls` and the workspace at `root`: every entry is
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
    controls: &Controls,
    config: &PlantedFeaturesConfig,
    include: &[PathBuf],
    only: Option<&BTreeSet<&str>>,
) -> Result<()> {
    let found = &controls.found;
    let mut problems = Vec::new();
    let entries = config.expect.iter();
    let entries = entries.filter(|(id, _)| only.is_none_or(|ids| ids.contains(id.as_str())));
    let entries: Vec<_> = entries.collect();
    let checked = parallel::map(&entries, |(id, entry)| {
        let site = entry.site();
        let Some(parsed) = Site::parse(site) else {
            return Err(format!(" = {site:?} is not `path.rs::function`"));
        };
        // That of a control kept outside the source was looked up in its planted text.
        let known = controls.sites.get(*id).cloned();
        let checked = known.unwrap_or_else(|| parsed.check(root));
        checked.map_err(|problem| format!(": {problem}"))
    });
    for ((id, entry), checked) in entries.into_iter().zip(checked) {
        let obligation = entry.obligation().map(|o| check_obligation(o, entry.by()));
        if let Some(Err(why)) = obligation {
            problems.push(format!("expect entry {id}: {why}"));
        }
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
        &config.build_command,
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
