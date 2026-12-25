//! Whether the planted controls kept outside the source still compile, with no Verus run: a change that breaks the code a
//! control plants is seen in seconds, before the merge, not at the next run of the controls.
//!
//! With ghost code erased, a control that Verus refuses by a proof still compiles. One that the compiler refuses fails
//! inside its expected site, or compiles: Verus's own mode and visibility checks refuse code that plain cargo takes. In a
//! package with `[package.metadata.verus] verify = false` nothing else refuses it, so there it must fail.
//!
//! The controls of a package that a proof refuses are planted together, those whose edits overlap in different builds.
//! When the build of a group fails, each half is planted alone, down to one control; so what two controls do to each other is never a
//! finding, and one that compiles only beside another one passes here. A control that the compiler refuses is always
//! planted alone.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use crate::cargo::WorkspacePackage;
use crate::edits;
use crate::materialize;
use crate::model::{Edit, Mutant, RefusedBy};
use crate::oracle::{self, Compiled};
use crate::planted;
use crate::site::Site;

/// What [`check`] found.
#[derive(Debug, Default)]
pub struct Report {
    pub controls: usize,
    /// Of them, those the compiler must refuse.
    pub by_compiler: usize,
    pub packages: usize,
    /// Builds.
    pub runs: usize,
    /// Each control that is broken, and why.
    pub broken: Vec<(String, String)>,
}

/// Builds the library of each package with its `controls` planted. `unverified`: the packages Verus checks nothing in.
pub fn check(
    root: &Path,
    target: &Path,
    packages: &[WorkspacePackage],
    controls: &[Mutant],
    unverified: &BTreeSet<String>,
    timeout_seconds: u64,
) -> Result<Report> {
    let mut groups: BTreeMap<(&str, Option<&str>), Vec<&Mutant>> = BTreeMap::new();
    for control in controls {
        let alone = by_compiler(control).then_some(control.id.as_str());
        // What holds the planted text is built: the control's own package, or the one it is planted in.
        let built = planted::planted_in(root, packages, control).unwrap_or(&control.package);
        let group = groups.entry((built, alone));
        group.or_default().push(control);
    }
    let built: BTreeSet<&str> = groups.keys().map(|(package, _)| *package).collect();
    let mut report = Report {
        controls: controls.len(),
        by_compiler: controls.iter().filter(|c| by_compiler(c)).count(),
        packages: built.len(),
        ..Report::default()
    };
    if controls.is_empty() {
        return Ok(report);
    }
    // Two runs on one target directory would take each other's build for their own.
    let _turn = materialize::turn(target, "compile")?;
    let copy = materialize::Copy::of(root, target)?;
    for ((package, _), group) in groups {
        let builds = apart(root, group);
        let mut parts: Vec<&[&Mutant]> = builds.iter().rev().map(Vec::as_slice).collect();
        while let Some(part) = parts.pop() {
            let together: Vec<Edit> = part.iter().flat_map(|c| c.edits.clone()).collect();
            let result = match edits::plant(&together, |file| planted::read(root, file)) {
                Ok(planted) => copy.with(&planted, |source| {
                    report.runs += 1;
                    let built = oracle::compile(source, target, package, timeout_seconds)?;
                    Ok(match part {
                        [control] => broken(source, control, unverified.contains(package), built),
                        _ => (!matches!(built, Compiled::Clean)).then(String::new),
                    })
                })?,
                Err(why) => Some(why),
            };
            match (part, result) {
                ([control], None) => println!("ok      {}", control.id),
                ([control], Some(why)) => {
                    println!("BROKEN  {}", control.id);
                    report.broken.push((control.id.clone(), why));
                }
                (_, None) => println!(
                    "ok      {package}: {} controls compile together",
                    part.len()
                ),
                (_, Some(_)) => {
                    println!(
                        "split   {package}: {} controls together fail; each half alone",
                        part.len()
                    );
                    let (first, second) = part.split_at(part.len() / 2);
                    parts.extend([second, first]);
                }
            }
        }
    }
    report.broken.sort();
    Ok(report)
}

/// `group` in as few parts as this finds, no two edits of a part in one place. A control whose places are not found joins
/// the first part, and is named when that fails.
fn apart<'m>(root: &Path, group: Vec<&'m Mutant>) -> Vec<Vec<&'m Mutant>> {
    let mut parts: Vec<Vec<&Mutant>> = Vec::new();
    let mut taken: Vec<Vec<edits::Place<'_>>> = Vec::new();
    for control in group {
        let places =
            edits::places(&control.edits, |file| planted::read(root, file)).unwrap_or_default();
        let free = taken.iter().position(|taken| {
            places.iter().all(|(file, start, end)| {
                taken
                    .iter()
                    .all(|(other, from, to)| file != other || end <= from || to <= start)
            })
        });
        let at = free.unwrap_or(parts.len());
        if at == parts.len() {
            parts.push(Vec::new());
            taken.push(Vec::new());
        }
        parts[at].push(control);
        taken[at].extend(places);
    }
    parts
}

fn by_compiler(control: &Mutant) -> bool {
    control.oracle.refused_by == Some(RefusedBy::Compiler)
}

/// Why the build of `control` alone, planted under `source`, shows it broken.
fn broken(source: &Path, control: &Mutant, unverified: bool, built: Compiled) -> Option<String> {
    let site = control.oracle.expected_pattern.as_deref();
    let shown = site.unwrap_or("(no site)");
    let output = match built {
        Compiled::Clean if by_compiler(control) && unverified => {
            return Some(format!(
                "it compiles, and Verus checks nothing in {} (`verify = false`), so nothing refuses it in {shown}",
                control.package
            ))
        }
        Compiled::Clean => return None,
        Compiled::Unknown(why) => return Some(why),
        Compiled::Refused(output) => output,
    };
    let (inside, seen) = site
        .and_then(Site::parse)
        .map_or((false, Vec::new()), |site| {
            crate::site::refusal_matches(source, &output, &site, |_| true)
        });
    let mut why = match (by_compiler(control), inside) {
        (true, true) => return None,
        (true, false) => format!("the compiler must refuse it in {shown}, but no error lies there"),
        (false, true) => format!(
            "the compiler refuses it in {shown}, where a proof must; if that is the intended refusal, its entry says \
             `by = \"compiler\"`"
        ),
        (false, false) => {
            "it no longer compiles, so Verus would refuse it for no proof".to_owned()
        }
    };
    if !seen.is_empty() {
        let _ = write!(why, " ({})", seen.join(", "));
    }
    let _ = write!(why, "\n{}", oracle::error_excerpt(&output, 4000).trim_end());
    Some(why)
}
