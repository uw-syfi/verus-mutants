//! Whether the planted controls kept outside the source still compile, with no Verus run: a change that breaks the code a
//! control plants is seen in seconds, before the merge, not at the next run of the controls.
//!
//! With ghost code erased, a control that Verus refuses by a proof still compiles. One that the compiler refuses fails
//! inside its expected site, or compiles: Verus's own mode and visibility checks refuse code that plain cargo takes. In a
//! package with `[package.metadata.verus] verify = false` nothing else refuses it, so there it must fail.
//!
//! The controls of a package that a proof refuses are planted together, those whose edits overlap in different builds.
//! When the build of a group fails, each error that lies in the text of one control, and that no other one can have made, names that
//! control ([`own_errors`]), and the others are built once more without it. A control that holds an error which another one can have made
//! is built again apart from every such other one ([`clear`]), so at most as often as controls stand in one body. Where no error lies in
//! a control, those that change a body alone are parted from the others, and then each half is planted alone, down to one control. So
//! what two controls do to each other is never a finding, and one that compiles only beside another one passes here. A control that the
//! compiler refuses is always planted alone. Each line says the seconds of its build, so a run that is stopped has said where its time
//! went.
//!
//! A build that does not end in its time says nothing: its controls are named as not read, no other build of that package is begun, and
//! the run fails without calling one of them broken.
//!
//! With [`Front::Ghost`] Verus reads the planted code, and proves nothing: a name that is gone from a proof block or a spec function is
//! seen too, and a control that the compiler has to refuse has to be refused here.
//!
//! The first build of a package waits for every crate below it. So with several packages all of them are built once as they are, together,
//! before any fault is planted ([`oracle::warm`]). They are asked in the order in which their controls come.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;

use crate::cargo::WorkspacePackage;
use crate::edits;
use crate::materialize;
use crate::model::{Edit, Mutant, RefusedBy};
use crate::oracle::{self, Build, Compiled, Front};
use crate::planted;
use crate::site::{self, Site};

/// The controls that are built together: of one package, and alone for each that the compiler refuses (its id).
type Group<'c> = ((&'c str, Option<&'c str>), Vec<&'c Mutant>);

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
    /// The controls without an answer: the build of their package did not end in its time.
    pub unread: Vec<String>,
}

/// Builds the library of each package with its `controls` planted. `unverified`: the packages Verus checks nothing in. `answered` hears of each
/// control as soon as a build has judged it.
pub fn check(
    root: &Path,
    target: &Path,
    packages: &[WorkspacePackage],
    controls: &[Mutant],
    unverified: &BTreeSet<String>,
    build: Build,
    answered: &mut dyn FnMut(&Mutant) -> Result<()>,
) -> Result<Report> {
    let mut groups: BTreeMap<(&str, Option<&str>), Vec<&Mutant>> = BTreeMap::new();
    let mut order: Vec<&str> = Vec::new();
    for control in controls {
        let alone = by_compiler(control).then_some(control.id.as_str());
        // What holds the planted text is built: the control's own package, or the one it is planted in.
        let built = planted::planted_in(root, packages, control).unwrap_or(&control.package);
        if !order.contains(&built) {
            order.push(built);
        }
        let group = groups.entry((built, alone));
        group.or_default().push(control);
    }
    let mut report = Report {
        controls: controls.len(),
        by_compiler: controls.iter().filter(|c| by_compiler(c)).count(),
        packages: order.len(),
        ..Report::default()
    };
    if controls.is_empty() {
        return Ok(report);
    }
    // Two runs on one target directory would take each other's build for their own.
    let _turn = materialize::turn(target, "compile")?;
    let mut copy = materialize::Copy::of(root, target)?;
    if build.front == Front::Ghost {
        copy.renew()?;
    }
    if order.len() > 1 {
        let start = Instant::now();
        oracle::warm(copy.path(), target, &order, build)?;
        println!(
            "first   {} packages together as they are ({:.1} s)",
            order.len(),
            start.elapsed().as_secs_f64()
        );
    }
    let mut groups: Vec<Group<'_>> = groups.into_iter().collect();
    groups.sort_by_key(|((package, _), _)| order.iter().position(|name| name == package));
    let mut stopped: BTreeMap<&str, String> = BTreeMap::new();
    for ((package, _), group) in groups {
        let builds = apart(root, group);
        let mut parts: Vec<Vec<&Mutant>> = builds.into_iter().rev().collect();
        // One build of this package did not end in its time: each other one has as much to do.
        if let Some(why) = stopped.get(package) {
            let left: Vec<&Mutant> = parts.drain(..).flatten().collect();
            unread(&mut report, package, &left, why);
        }
        while let Some(part) = parts.pop() {
            let together: Vec<Edit> = part.iter().flat_map(|c| c.edits.clone()).collect();
            // Nothing but this build refuses it then.
            let last = match build.front {
                Front::Ghost => Some("Verus takes it too"),
                Front::Plain => unverified
                    .contains(package)
                    .then_some("Verus checks nothing there (`verify = false`)"),
            };
            let start = Instant::now();
            // The controls that hold an error, and none of them is surely its maker, by their places in `part`.
            let mut doubted = BTreeSet::new();
            let mut late = None;
            // What is broken, by its place in `part`; `None`: they fail, and no error names one.
            let found = match edits::plant(&together, |file| planted::read(root, file)) {
                Ok(planted) => copy.with(&planted, |source| {
                    report.runs += 1;
                    let built = oracle::compile(source, target, package, build)?;
                    if let Compiled::Stopped(why) = built {
                        late = Some(why);
                        return Ok(None);
                    }
                    Ok(match (part.as_slice(), built) {
                        ([control], built) => Some(
                            broken(source, control, last, built)
                                .map(|why| (0, why))
                                .into_iter()
                                .collect::<Vec<_>>(),
                        ),
                        (_, Compiled::Clean) => Some(Vec::new()),
                        (_, Compiled::Unknown(_) | Compiled::Stopped(_)) => None,
                        (_, Compiled::Refused(output)) => {
                            let (own, held) = own_errors(root, &part, &output);
                            doubted = held;
                            let named = own.into_iter().filter_map(|(at, text)| {
                                let refused = Compiled::Refused(text);
                                Some((at, broken(source, part[at], last, refused)?))
                            });
                            Some(named.collect::<Vec<_>>()).filter(|named| !named.is_empty())
                        }
                    })
                })?,
                Err(why) if part.len() == 1 => Some(vec![(0, why)]),
                Err(_) => None,
            };
            let took = format!("({:.1} s)", start.elapsed().as_secs_f64());
            if let Some(why) = late {
                // No word on any of them, so none is broken, and halves would only take as long again.
                let left: Vec<&Mutant> =
                    part.into_iter().chain(parts.drain(..).flatten()).collect();
                unread(&mut report, package, &left, &why);
                stopped.insert(package, why);
                continue;
            }
            match found {
                Some(found) if found.is_empty() => {
                    match part.as_slice() {
                        [control] => println!("ok      {} {took}", control.id),
                        _ => println!(
                            "ok      {package}: {} controls compile together {took}",
                            part.len()
                        ),
                    }
                    part.iter().try_for_each(|control| answered(control))?;
                }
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
                        answered(control)?;
                        report.broken.push((control.id.clone(), why));
                    }
                    if !rest.is_empty() {
                        println!(
                            "again   {package}: {} controls without them {took}",
                            rest.len()
                        );
                        parts.push(rest);
                    }
                }
                None => {
                    let held = doubted.iter().map(|at| part[*at]).collect();
                    let alone = clear(root, held);
                    // One build of all of them would be this one again.
                    if alone.first().is_some_and(|first| first.len() < part.len()) {
                        println!(
                            "apart   {package}: {} of {} controls hold an error that another one can have made: {} build(s) for them {took}",
                            doubted.len(),
                            part.len(),
                            alone.len()
                        );
                        let all = part.into_iter().enumerate();
                        let rest: Vec<&Mutant> = all
                            .filter_map(|(at, control)| (!doubted.contains(&at)).then_some(control))
                            .collect();
                        if !rest.is_empty() {
                            parts.push(rest);
                        }
                        parts.extend(alone);
                        continue;
                    }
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
                    println!("split   {package}: {how} alone {took}");
                }
            }
        }
    }
    report.broken.sort();
    Ok(report)
}

/// Says that nobody has read `left`, and why.
fn unread(report: &mut Report, package: &str, left: &[&Mutant], why: &str) {
    println!("unread  {package}: {} controls: {why}", left.len());
    report
        .unread
        .extend(left.iter().map(|control| control.id.clone()));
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

/// `held` in parts in which an error in the text of one control is its own: a control that changes what others see stands alone, and no two
/// of a part stand in one body.
fn clear<'m>(root: &Path, held: Vec<&'m Mutant>) -> Vec<Vec<&'m Mutant>> {
    let mut parts: Vec<Vec<&Mutant>> = Vec::new();
    let mut taken: Vec<Vec<(PathBuf, usize)>> = Vec::new();
    let mut alone = Vec::new();
    for control in held {
        if reach(root, control) == Reach::Others {
            alone.push(vec![control]);
            continue;
        }
        let bodies = bodies_of(root, control);
        let free = taken
            .iter()
            .position(|taken| bodies.iter().all(|body| !taken.contains(body)));
        let at = free.unwrap_or(parts.len());
        if at == parts.len() {
            parts.push(Vec::new());
            taken.push(Vec::new());
        }
        parts[at].push(control);
        taken[at].extend(bodies);
    }
    parts.extend(alone);
    parts
}

/// The bodies that `control` changes, each by its file and where it starts.
fn bodies_of(root: &Path, control: &Mutant) -> Vec<(PathBuf, usize)> {
    let read = |file: &Path| planted::read(root, file);
    let places = edits::places(&control.edits, read).unwrap_or_default();
    let mut bodies = Vec::new();
    for (file, start, end) in places {
        let own = read(file).ok().and_then(|source| site::own_bodies(&source));
        let own = own.unwrap_or_default();
        let around = own.iter().find(|(from, to)| *from < start && end < *to);
        bodies.extend(around.map(|(from, _)| (file.to_path_buf(), *from)));
    }
    bodies
}

/// The controls of `part`, by their place in it, that the errors of its build name, each with the text of its first one; and those that
/// hold an error in their lines and are not named. An error names a
/// control when it lies in the lines that the control planted, no other control planted in the same body, no other one changes what the rest
/// of the crate sees, and it is not about two things of one name, which the other one may have brought.
fn own_errors(
    root: &Path,
    part: &[&Mutant],
    output: &str,
) -> (BTreeMap<usize, String>, BTreeSet<usize>) {
    const TWICE: [&str; 6] = ["E0428", "E0592", "E0119", "E0201", "E0034", "E0252"];
    let read = |file: &Path| planted::read(root, file);
    let edits: Vec<&[Edit]> = part
        .iter()
        .map(|control| control.edits.as_slice())
        .collect();
    let Ok(landed) = edits::landed(&edits, read) else {
        return Default::default();
    };
    let wide: Vec<usize> = (0..part.len())
        .filter(|at| reach(root, part[*at]) == Reach::Others)
        .collect();
    let mut bodies: BTreeMap<&Path, Vec<(usize, usize)>> = BTreeMap::new();
    let (mut named, mut held) = (BTreeMap::new(), BTreeSet::new());
    for error in site::errors(output) {
        let Some((file, line, _)) = &error.at else {
            continue;
        };
        let holds = |landed: &edits::Landed<'_>| {
            Path::new(file).ends_with(landed.file)
                && landed.lines.0 <= *line
                && *line <= landed.lines.1
        };
        let holders: Vec<(usize, &edits::Landed<'_>)> = landed
            .iter()
            .enumerate()
            .filter_map(|(at, all)| Some((at, all.iter().find(|landed| holds(landed))?)))
            .collect();
        held.extend(holders.iter().map(|(at, _)| *at));
        let [(at, here)] = holders[..] else {
            continue;
        };
        if TWICE.iter().any(|code| error.header.contains(code)) {
            continue;
        }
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
    held.retain(|at| !named.contains_key(at));
    (named, held)
}

fn by_compiler(control: &Mutant) -> bool {
    control.oracle.refused_by == Some(RefusedBy::Compiler)
}

/// Whether an error is about a name that does not exist: a function, a path, a method or a field. A rename makes one of any planted text.
fn names_nothing(header: &str) -> bool {
    ["[E0425]", "[E0433]", "[E0599]", "[E0609]"]
        .iter()
        .any(|code| header.contains(code))
}

/// Why the build of `control` alone, planted under `source`, shows it broken.
/// `last`: why no later check refuses one that compiles.
fn broken(source: &Path, control: &Mutant, last: Option<&str>, built: Compiled) -> Option<String> {
    let site = control.oracle.expected_pattern.as_deref();
    let shown = site.unwrap_or("(no site)");
    let output = match built {
        Compiled::Clean if by_compiler(control) => {
            return last.map(|last| {
                format!(
                    "it compiles in {}, and {last}, so nothing refuses it in {shown}",
                    control.package
                )
            })
        }
        Compiled::Clean => return None,
        Compiled::Unknown(why) | Compiled::Stopped(why) => return Some(why),
        Compiled::Refused(output) => output,
    };
    let place = site.and_then(Site::parse);
    let refused = |kind: &dyn Fn(&str) -> bool| {
        place.as_ref().map_or((false, Vec::new()), |site| {
            crate::site::refusal_matches(source, &output, site, kind)
        })
    };
    let (inside, seen) = refused(&|_| true);
    let pinned = |control: &Mutant| {
        let obligation = control.oracle.obligation.as_ref();
        obligation.is_some_and(|o| !o.says.is_empty())
    };
    let mut why = match (by_compiler(control), inside) {
        (true, true) if !pinned(control) && refused(&names_nothing).0 => format!(
            "the compiler refuses it in {shown} for a name that is not there, which says nothing of the property; if that is the intended refusal, its \
             entry says the words of the error (`obligation.says`)"
        ),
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
