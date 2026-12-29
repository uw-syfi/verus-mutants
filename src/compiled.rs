//! Whether the planted controls kept outside the source still compile, with no Verus run: a change that breaks the code a
//! control plants is seen in seconds, before the merge, not at the next run of the controls.
//!
//! With ghost code erased, a control that Verus refuses by a proof still compiles. One that the compiler refuses fails
//! inside its expected site, or compiles: Verus's own mode and visibility checks refuse code that plain cargo takes. In a
//! package with `[package.metadata.verus] verify = false` nothing else refuses it, so there it must fail.
//!
//! The controls of a package that a proof refuses are planted together, those whose edits overlap in different builds.
//! When the build of a group fails, each error that lies in the text of one control, and that no other one can have made, names that
//! control ([`own_errors`]), and the others are built once more without it. Where no error names one, those that change a body alone are
//! parted from the others, and then each half is planted alone, down to one control; so what two controls do to each other is never a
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
use crate::site::{self, Site};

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
        let mut parts: Vec<Vec<&Mutant>> = builds.into_iter().rev().collect();
        while let Some(part) = parts.pop() {
            let together: Vec<Edit> = part.iter().flat_map(|c| c.edits.clone()).collect();
            let unverified = unverified.contains(package);
            // What is broken, by its place in `part`; `None`: they fail, and no error names one.
            let found = match edits::plant(&together, |file| planted::read(root, file)) {
                Ok(planted) => copy.with(&planted, |source| {
                    report.runs += 1;
                    let built = oracle::compile(source, target, package, timeout_seconds)?;
                    Ok(match (part.as_slice(), built) {
                        ([control], built) => Some(
                            broken(source, control, unverified, built)
                                .map(|why| (0, why))
                                .into_iter()
                                .collect::<Vec<_>>(),
                        ),
                        (_, Compiled::Clean) => Some(Vec::new()),
                        (_, Compiled::Unknown(_)) => None,
                        (_, Compiled::Refused(output)) => {
                            let own = own_errors(root, &part, &output);
                            let named = own.into_iter().filter_map(|(at, text)| {
                                let refused = Compiled::Refused(text);
                                Some((at, broken(source, part[at], unverified, refused)?))
                            });
                            Some(named.collect::<Vec<_>>()).filter(|named| !named.is_empty())
                        }
                    })
                })?,
                Err(why) if part.len() == 1 => Some(vec![(0, why)]),
                Err(_) => None,
            };
            match found {
                Some(found) if found.is_empty() => match part.as_slice() {
                    [control] => println!("ok      {}", control.id),
                    _ => println!(
                        "ok      {package}: {} controls compile together",
                        part.len()
                    ),
                },
                Some(found) => {
                    let mut rest = part;
                    for (at, why) in found.into_iter().rev() {
                        let control = rest.remove(at);
                        println!("BROKEN  {}", control.id);
                        // At once, for a run that is stopped says nothing at its end.
                        if let Some(error) = site::errors(&why).first() {
                            let at = error.at.as_ref();
                            let at =
                                at.map_or(String::new(), |(f, l, c)| format!(" ({f}:{l}:{c})"));
                            println!("        {}{at}", error.header);
                        }
                        report.broken.push((control.id.clone(), why));
                    }
                    if !rest.is_empty() {
                        println!("again   {package}: {} controls without them", rest.len());
                        parts.push(rest);
                    }
                }
                None => {
                    let (within, about): (Vec<&Mutant>, Vec<&Mutant>) = part
                        .iter()
                        .partition(|control| reach(root, control) == Reach::Body);
                    let how = if within.is_empty() || about.is_empty() {
                        let mut first = part;
                        let second = first.split_off(first.len() / 2);
                        let how = format!("{} controls together fail; each half", {
                            first.len() + second.len()
                        });
                        parts.extend([second, first]);
                        how
                    } else {
                        let how = format!(
                            "{} controls together fail; the {} that change a body alone, and the others,",
                            part.len(),
                            within.len()
                        );
                        parts.extend([about, within]);
                        how
                    };
                    println!("split   {package}: {how} alone");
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

/// Who can see what a control changes.
#[derive(PartialEq, Eq)]
enum Reach {
    /// Its edits stand in bodies that nothing else reads, or bring whole items under new names.
    Body,
    /// Anything else, a type or a head: an error in the text of another control can be its doing.
    Others,
}

fn reach(root: &Path, control: &Mutant) -> Reach {
    let own = control.edits.iter().all(|edit| {
        if edit.replace.is_none() {
            return true;
        }
        let read = |file: &Path| planted::read(root, file);
        let (Ok(source), Ok(places)) = (
            read(&edit.file),
            edits::places(std::slice::from_ref(edit), read),
        ) else {
            return false;
        };
        let bodies = site::own_bodies(&source).unwrap_or_default();
        places
            .iter()
            .all(|(_, start, end)| bodies.iter().any(|(from, to)| from < start && end < to))
    });
    if own {
        Reach::Body
    } else {
        Reach::Others
    }
}

/// The controls of `part`, by their place in it, that the errors of its build name, each with the text of its first one. An error names a
/// control when it lies in the lines that the control planted, no other control planted in the same body, no other one changes what the rest
/// of the crate sees, and it is not about two things of one name, which the other one may have brought.
fn own_errors(root: &Path, part: &[&Mutant], output: &str) -> BTreeMap<usize, String> {
    const TWICE: [&str; 6] = ["E0428", "E0592", "E0119", "E0201", "E0034", "E0252"];
    let read = |file: &Path| planted::read(root, file);
    let edits: Vec<&[Edit]> = part
        .iter()
        .map(|control| control.edits.as_slice())
        .collect();
    let Ok(landed) = edits::landed(&edits, read) else {
        return BTreeMap::new();
    };
    let wide: Vec<usize> = (0..part.len())
        .filter(|at| reach(root, part[*at]) == Reach::Others)
        .collect();
    let mut bodies: BTreeMap<&Path, Vec<(usize, usize)>> = BTreeMap::new();
    let mut named = BTreeMap::new();
    for error in site::errors(output) {
        let Some((file, line, _)) = &error.at else {
            continue;
        };
        if TWICE.iter().any(|code| error.header.contains(code)) {
            continue;
        }
        let holds = |landed: &edits::Landed<'_>| {
            Path::new(file).ends_with(landed.file)
                && landed.lines.0 <= *line
                && *line <= landed.lines.1
        };
        let mut held = landed.iter().enumerate().filter_map(|(at, all)| {
            let one = all.iter().find(|landed| holds(landed))?;
            Some((at, one))
        });
        let (Some((at, here)), None) = (held.next(), held.next()) else {
            continue;
        };
        if wide.iter().any(|other| *other != at) {
            continue;
        }
        let bodies = bodies.entry(here.file).or_insert_with(|| {
            let source = read(here.file).unwrap_or_default();
            site::own_bodies(&source).unwrap_or_default()
        });
        let body = |landed: &edits::Landed<'_>| {
            let (start, end) = landed.clean;
            bodies.iter().find(|(from, to)| *from < start && end < *to)
        };
        let shared = landed.iter().enumerate().any(|(other, all)| {
            let same = |l: &edits::Landed<'_>| l.file == here.file && body(l) == body(here);
            other != at && body(here).is_some() && all.iter().any(same)
        });
        if !shared {
            named.entry(at).or_insert(error.text);
        }
    }
    named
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
