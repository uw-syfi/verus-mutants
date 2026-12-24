//! `list --none-new-inside REF`: planted controls in the source only become fewer. The places that name one behind the cfg
//! are counted now and at the merge base with REF, by the control's name; one more place under a name is refused. There is
//! no list of the old ones: the earlier source is that list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::cargo;
use crate::config::LoadedConfig;
use crate::controls::{self, Naming};
use crate::planted;

/// One `cfg` that names a control. `file` is relative to the repository.
struct Place {
    file: String,
    line: usize,
    name: String,
    code: String,
}

/// An error names every place that is new since the merge base of `since` and HEAD. Not new: a place under a name that had
/// as many (it may have moved to another file or package), a place whose control was renamed (one with the same code went
/// away), and the places of a file that is byte for byte an earlier version of its own (a revert).
pub fn none_new(loaded: &LoadedConfig, since: &str) -> Result<()> {
    let config = &loaded.config.planted_features;
    let Some(prefix) = config.prefix.as_deref() else {
        anyhow::bail!("--none-new-inside: no [planted_features] prefix");
    };
    let root = loaded.root.canonicalize()?;
    let packages = cargo::workspace_packages(&loaded.root)?;
    let (mutants, inside) = planted::controls(&loaded.root, &packages, prefix, config)?;
    let top = PathBuf::from(git(&root, &["rev-parse", "--show-toplevel"])?.trim_end());
    let base = git(&top, &["merge-base", since, "HEAD"])?;
    let base = base.trim_end();

    let changed = git(&top, &["diff", "-z", "--name-only", "--no-renames", base])?;
    let changed: BTreeSet<&str> = changed.split_terminator('\0').collect();
    let there = git(&top, &["ls-tree", "-r", "-z", "--name-only", base])?;
    let there: BTreeSet<&str> = there.split_terminator('\0').collect();

    // A file that is the same at both has the same places at both.
    let (mut now, mut ids) = (Vec::new(), BTreeMap::new());
    for (file, (package, found)) in &inside {
        let file = file.strip_prefix(&top).unwrap_or(file);
        let file = file.to_string_lossy().into_owned();
        if there.contains(file.as_str()) && !changed.contains(file.as_str()) {
            continue;
        }
        ids.insert(file.clone(), package.clone());
        now.extend(places(&file, found));
    }
    if now.is_empty() {
        return Ok(());
    }

    let naming = Naming {
        key: &config.cfg_key,
        prefix,
    };
    let outside: BTreeSet<&str> = mutants
        .iter()
        .filter(|m| !m.edits.is_empty())
        .map(|m| m.id.as_str())
        .collect();
    let mut before = Vec::new();
    for file in changed.iter().filter(|file| {
        there.contains(**file) && (file.ends_with(".rs") || ids.contains_key(**file))
    }) {
        let text = git(&top, &["show", &format!("{base}:{file}")])?;
        if !text.contains(naming.key) {
            continue;
        }
        // What cannot be read at the base frees no place.
        let Ok(found) = controls::read(&text, naming) else {
            continue;
        };
        let own = packages
            .iter()
            .filter(|p| in_package(&top.join(file), &p.root))
            .max_by_key(|p| p.root.components().count());
        // A control that is kept outside the source now makes no room in it.
        before.extend(places(file, &found).filter(|place| {
            own.is_none_or(|p| !outside.contains(format!("PF-{}.{}", p.name, place.name).as_str()))
        }));
    }

    // Each place takes the one it was before: the same name and code first, then the same name, then the same code.
    let same: [fn(&Place, &Place) -> bool; 3] = [
        |a, b| a.name == b.name && a.code == b.code,
        |a, b| a.name == b.name,
        |a, b| a.code == b.code,
    ];
    for same in same {
        now.retain(|place| {
            let old = before.iter().position(|old| same(place, old));
            old.map(|at| before.swap_remove(at)).is_none()
        });
    }
    if now.is_empty() {
        return Ok(());
    }
    let restored = restored(&top, base, now.iter().map(|p| p.file.as_str()).collect())?;
    now.retain(|place| !restored.contains(&place.file));
    let Some(first) = now.first() else {
        return Ok(());
    };
    let shown: Vec<String> = now
        .iter()
        .map(|p| format!("{}:{}: {}", p.file, p.line, p.name))
        .collect();
    let id = format!("PF-{}.{}", ids[&first.file], first.name);
    let directory = loaded.config.include.first();
    let directory = directory.map_or(String::new(), |d| format!("{}/", d.display()));
    let key = format!("planted_features.expect.\"{id}\"");
    anyhow::bail!(
        "{} place(s) in the source name a planted control and were not there at {base}:\n  {}\n\
         A new control stands outside the source, in a file of its own; the source keeps the right code only. Example, \
         {directory}{id}.toml:\n\n\
         [{key}]\nsite = \"path/to/file.rs::function\"   # what must refuse it\n\
         [[{key}.edit]]\nfile = \"path/to/file.rs\"\nfn = \"function\"\nreplace = 'let r = i < n;'\nwith = 'let r = true;'\n\n\
         (or `after = \"function\"` with `with`: a planted function.) The tool writes it from what you have, and takes the \
         code out of the source:\n  cargo verus-mutants convert-planted --mutant {id} --manifest-path {}",
        now.len(),
        shown.join("\n  "),
        loaded.root.display()
    );
}

fn places<'a>(file: &'a str, found: &'a controls::Found) -> impl Iterator<Item = Place> + 'a {
    let both = found.names.iter().zip(&found.code);
    both.map(move |((line, name), code)| Place {
        file: file.to_owned(),
        line: *line,
        name: name.clone(),
        code: code.clone(),
    })
}

fn in_package(file: &Path, package: &Path) -> bool {
    let real = package.canonicalize();
    file.starts_with(real.as_deref().unwrap_or(package))
}

/// Those of `files` whose bytes are what the first-parent history of `base` had at the same path in the last 30 days.
fn restored(top: &Path, base: &str, files: BTreeSet<&str>) -> Result<BTreeSet<String>> {
    let mut log = vec![
        "log",
        "--first-parent",
        "-m",
        "--format=",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--since=30.days",
        base,
        "--",
    ];
    log.extend(&files);
    let log = git(top, &log)?;
    let mut found = BTreeSet::new();
    for file in files {
        // A file outside the repository has no history there.
        let Ok(blob) = git(top, &["hash-object", "--", file]) else {
            continue;
        };
        // `:<mode> <mode> <blob> <blob> <status>\t<path>`
        let was = |line: &str| {
            line.split_once('\t').is_some_and(|(what, path)| {
                path == file && what.split(' ').any(|word| word == blob.trim_end())
            })
        };
        if log.lines().any(was) {
            found.insert(file.to_owned());
        }
    }
    Ok(found)
}

fn git(directory: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "core.quotePath=false", "--literal-pathspecs"])
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args[0]))?;
    anyhow::ensure!(
        output.status.success(),
        "--none-new-inside: git {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
