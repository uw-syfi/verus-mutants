use std::collections::BTreeSet;
use std::fs::{self, File};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tempfile::TempDir;

use crate::adapters;
use crate::config::VerificationConfig;
use crate::model::{Campaign, KillLocation, Mutant, OracleKind, Outcome, RefusedBy};
use crate::modules;

#[derive(Clone)]
pub struct Execution {
    pub outcome: Outcome,
    pub command: Vec<String>,
    pub returncode: Option<i32>,
    pub elapsed_seconds: f64,
    pub output: String,
    pub diagnostic: Option<String>,
    pub kill: Option<KillLocation>,
}

/// Expands `{package}`, `{module}`, `{function}`, `{control}` and `{worker}`
/// in a command template for one mutant on one worker.
///
/// `{module}` is the Verus module path of the mutated code: its file's, derived
/// from the path below `src/` (`src/a/b.rs` and `src/a/b/mod.rs` give `a::b`),
/// then the inline modules around it (`Mutant::inline`). For the root of
/// `lib.rs` and `main.rs` it is the package's crate name. `{function}` is the
/// mutated function, empty for a manual mutant without `fn`. `{control}` is a
/// planted control's name, empty for the others. `{site_module}` is
/// the module of the expected site (see [`site_module`]).
pub fn expand(template: &[String], mutant: &Mutant, worker: usize) -> Vec<String> {
    let package = mutant.oracle.package.as_deref().unwrap_or(&mutant.package);
    let module = module_path(mutant);
    let function = mutant.function.as_deref().unwrap_or("");
    let worker = worker.to_string();
    template
        .iter()
        .map(|part| {
            part.replace("{package}", package)
                .replace("{module}", &module)
                .replace("{function}", function)
                .replace("{control}", mutant.control())
                .replace("{worker}", &worker)
                .replace(
                    "{site_module}",
                    site_module(mutant).as_deref().unwrap_or(""),
                )
        })
        .collect()
}

/// The command `template` for a run that verifies `modules` alone: the flag of `{site_module}` once for each (Verus takes it more than once).
/// The rest is expanded for `mutant`.
pub fn expand_modules(template: &[String], mutant: &Mutant, modules: &[&str]) -> Vec<String> {
    const MODULE: &str = "{site_module}";
    let Some(at) = template.iter().position(|part| part.contains(MODULE)) else {
        return expand(template, mutant, 0);
    };
    let apart = template[at] == MODULE && at > 0 && template[at - 1].starts_with("--");
    let from = at - usize::from(apart);
    let mut command = expand(&template[..from], mutant, 0);
    for module in modules {
        let unit = template[from..=at].iter();
        command.extend(unit.map(|part| part.replace(MODULE, module)));
    }
    command.extend(expand(&template[at + 1..], mutant, 0));
    command
}

/// What a Verus run said of several controls that were planted together, each to be refused by a proof at its own site.
#[derive(Debug, PartialEq, Eq)]
pub enum Shared {
    /// Every error lies at the site of exactly one of them: for each, whether it was refused. One whose site reached the solver's limit was not.
    Exact(Vec<bool>),
    /// An error too many, and each such in the file of one of them: these. The run counts for nobody.
    TooMany(BTreeSet<usize>),
    /// The run counts for nobody, and names nobody who could leave: Verus did not verify the program, or an error is elsewhere or about termination.
    Nothing,
}

/// Reads [`Shared`] from the `output` of a run in `root` that failed. `sites`: of its controls, no two in one file.
pub fn together(root: &std::path::Path, output: &str, sites: &[crate::site::Site]) -> Shared {
    if !adapters::verified_with_errors(output) {
        return Shared::Nothing;
    }
    let (mut refused, mut limited) = (vec![false; sites.len()], vec![false; sites.len()]);
    let mut too_many = BTreeSet::new();
    for (header, spans) in crate::site::errors(output) {
        if header.starts_with("error: could not compile")
            || header.starts_with("error: aborting due to")
        {
            continue;
        }
        // Functions that reach each other by calls are proved to end together: such an error can be a neighbour's doing.
        if adapters::is_termination(&header) {
            return Shared::Nothing;
        }
        let Some(at) = crate::site::blamed(root, &header, &spans, sites) else {
            let Some(beside) = crate::site::beside(&header, &spans, sites) else {
                return Shared::Nothing;
            };
            too_many.extend(beside);
            continue;
        };
        if adapters::is_solver_limit(&header) {
            limited[at] = true;
        } else {
            refused[at] = true;
        }
    }
    if !too_many.is_empty() {
        return Shared::TooMany(too_many);
    }
    let each = refused.iter().zip(limited);
    Shared::Exact(
        each.map(|(refused, limited)| *refused && !limited)
            .collect(),
    )
}

/// The Verus module path of a planted control's expected site, for
/// `{site_module}`: the site's file must lie below `src/` of the control's
/// package (`src/a/b.rs` and `src/a/b/mod.rs` give `a::b`), each part an
/// identifier. `None` for anything else: no parseable site, a site in another
/// package, the crate root (`lib.rs`, `main.rs`) or a binary (`src/bin/`).
/// A file mapped elsewhere by `#[path]` gives a module that does not hold
/// the site; the scoped run then misses the refusal and the whole package
/// runs, so a wrong module costs time, never a verdict.
///
/// A manual mutant's site module was read from its crate's `mod`
/// declarations when it was loaded (`OracleSpec::site_module`).
pub fn site_module(mutant: &Mutant) -> Option<String> {
    if !mutant.is_planted() {
        return mutant.oracle.site_module.clone();
    }
    let site = crate::site::Site::parse(mutant.oracle.expected_pattern.as_deref()?)?;
    let package_dir = mutant.file.parent()?;
    let below = std::path::Path::new(&site.file)
        .strip_prefix(package_dir.join("src"))
        .ok()?;
    let mut parts: Vec<String> = below
        .components()
        .map(|part| match part {
            std::path::Component::Normal(name) => name.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let last = parts.pop()?;
    let stem = last.strip_suffix(".rs")?;
    if stem != "mod" {
        parts.push(stem.to_owned());
    }
    let identifier = |part: &String| {
        let mut chars = part.chars();
        chars
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
            && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
    };
    let root = parts.is_empty()
        || parts.first().is_some_and(|first| first == "bin")
        || (parts.len() == 1 && matches!(parts[0].as_str(), "lib" | "main"));
    (!root && parts.iter().all(identifier)).then(|| parts.join("::"))
}

fn module_path(mutant: &Mutant) -> String {
    let components: Vec<_> = mutant
        .file
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let below_src = match components.iter().rposition(|part| part == "src") {
        Some(index) => &components[index + 1..],
        None => &components[..],
    };
    let mut parts: Vec<String> = below_src.to_vec();
    if let Some(last) = parts.last_mut() {
        *last = last.strip_suffix(".rs").unwrap_or(last).to_owned();
    }
    if matches!(parts.last().map(String::as_str), Some("mod")) {
        parts.pop();
    }
    if parts.len() == 1 && matches!(parts[0].as_str(), "lib" | "main") {
        if mutant.inline.is_empty() {
            return mutant.package.replace('-', "_");
        }
        parts.clear();
    }
    modules::within(&parts.join("::"), &mutant.inline)
}

pub fn command_for(
    mutant: &Mutant,
    verification: &VerificationConfig,
    worker: usize,
) -> Result<Vec<String>> {
    let scoped = manual_site(mutant).is_some()
        && mutant.oracle.site_module.is_some()
        && !verification.scoped_command.is_empty();
    let template = if !mutant.oracle.command.is_empty() {
        &mutant.oracle.command
    } else if scoped {
        &verification.scoped_command
    } else {
        &verification.command
    };
    anyhow::ensure!(
        !template.is_empty(),
        "mutant {} has an empty oracle command",
        mutant.id
    );
    Ok(expand(template, mutant, worker))
}

/// The module `verification.exec_command` verifies for an automatic exec
/// mutant, and that command. `None` for any other mutant, one its
/// module cannot judge (`Mutant::needs_package`), or a file whose module is
/// unknown: those run `command_for`. `source` is the
/// tree before the mutation.
pub fn module_command(
    source: &std::path::Path,
    mutant: &Mutant,
    verification: &VerificationConfig,
    worker: usize,
) -> Option<(String, Vec<String>)> {
    let applies = !verification.exec_command.is_empty()
        && mutant.campaign == Campaign::Exec
        && mutant.oracle.kind == OracleKind::Verus
        && mutant.oracle.command.is_empty()
        && !mutant.needs_package
        && !mutant.is_redundancy()
        && !mutant.is_vacuity();
    let file = source.join(&mutant.file);
    if !applies {
        return None;
    }
    let module = modules::mounted_at(&file)?;
    let template = scope_to_module(&verification.exec_command, &module);
    Some((module, expand(&template, mutant, worker)))
}

pub fn execute(
    source: &std::path::Path,
    target: &std::path::Path,
    mutant: &Mutant,
    verification: &VerificationConfig,
    worker: usize,
) -> Result<Execution> {
    let command = command_for(mutant, verification, worker)?;
    execute_command(
        source,
        target,
        mutant,
        command,
        verification.timeout_seconds,
    )
}

/// Runs `command` (already expanded) as `mutant`'s oracle and classifies it.
pub fn execute_command(
    source: &std::path::Path,
    target: &std::path::Path,
    mutant: &Mutant,
    command: Vec<String>,
    timeout_seconds: u64,
) -> Result<Execution> {
    let raw = run_process(source, target, &command, timeout_seconds)?;
    let (outcome, diagnostic) =
        classify(source, mutant, raw.returncode, raw.timed_out, &raw.output);
    let kill = (outcome == Outcome::KilledByProof)
        .then(|| adapters::kill_location(&raw.output))
        .flatten();
    Ok(Execution {
        outcome,
        kill,
        command,
        returncode: raw.returncode,
        elapsed_seconds: raw.elapsed_seconds,
        output: raw.output,
        diagnostic,
    })
}

/// What plain cargo says of a package's library.
pub enum Compiled {
    Clean,
    /// Refused with an error in a source file: the output.
    Refused(String),
    /// Neither: why nothing is known.
    Unknown(String),
}

/// The cfg of a build by [`compile`]. It gives these builds a place of their own in the target directory, so the
/// planted code never stands where a plain `cargo check` looks for its own result.
const COMPILE_CFG: &str = "verus_mutants_compile";

/// Checks the library of `package` under `source` with plain cargo. Lints are no refusals: code that only ghost code reads
/// is unused once that is erased.
pub fn compile(
    source: &std::path::Path,
    target: &std::path::Path,
    package: &str,
    timeout_seconds: u64,
) -> Result<Compiled> {
    let command: Vec<String> = [
        "cargo",
        "rustc",
        "--profile",
        "check",
        "--lib",
        "-p",
        package,
        "--",
        "--cap-lints",
        "warn",
        "--cfg",
        COMPILE_CFG,
    ]
    .map(str::to_owned)
    .into();
    let raw = run_process(source, target, &command, timeout_seconds)?;
    let end = || tail(&raw.output, 4000).to_owned();
    Ok(match raw.returncode {
        _ if raw.timed_out => Compiled::Unknown(format!(
            "`{}` did not end in {timeout_seconds} s",
            command.join(" ")
        )),
        Some(0) if checked_here(&raw.output, package) => Compiled::Clean,
        Some(0) => Compiled::Unknown(format!(
            "cargo took an earlier build of {package} for this one:\n{}",
            end()
        )),
        _ if source_error(&raw.output).is_some() => Compiled::Refused(raw.output),
        _ => Compiled::Unknown(format!(
            "`{}` failed without an error in a source file:\n{}",
            command.join(" "),
            end()
        )),
    })
}

/// Whether cargo says that it built `package` itself, and did not find it built.
fn checked_here(output: &str, package: &str) -> bool {
    output.lines().any(|line| {
        let mut words = line.split_whitespace();
        matches!(words.next(), Some("Checking" | "Compiling")) && words.next() == Some(package)
    })
}

/// Command template for redundancy operators.
pub fn redundancy_template(verification: &VerificationConfig) -> &[String] {
    if !verification.redundancy_command.is_empty() {
        &verification.redundancy_command
    } else if !verification.baseline_command.is_empty() {
        &verification.baseline_command
    } else {
        &verification.command
    }
}

pub fn redundancy_command_for(
    mutant: &Mutant,
    verification: &VerificationConfig,
    worker: usize,
    package: &str,
) -> Vec<String> {
    let mut scoped = mutant.clone();
    scoped.oracle.package = Some(package.to_owned());
    expand(redundancy_template(verification), &scoped, worker)
}

/// Verifies the mutated tree package by package (the defining crate first,
/// then its dependents), stopping at the first package that does not verify.
/// The mutant survives only if every package verifies, and the result lists the
/// packages that ran.
pub fn execute_redundancy(
    source: &std::path::Path,
    target: &std::path::Path,
    mutant: &Mutant,
    verification: &VerificationConfig,
    worker: usize,
    packages: &[String],
) -> Result<(Execution, Vec<String>)> {
    let mut output = String::new();
    let mut elapsed = 0.0;
    let mut ran = Vec::new();
    let mut first_command = Vec::new();
    for package in packages {
        let command = redundancy_command_for(mutant, verification, worker, package);
        let raw = run_process(source, target, &command, verification.timeout_seconds)?;
        elapsed += raw.elapsed_seconds;
        output.push_str(&format!(
            "==== {} ====\n{}\n",
            command.join(" "),
            raw.output
        ));
        ran.push(package.clone());
        if first_command.is_empty() {
            first_command = command;
        }
        let (outcome, diagnostic) =
            classify(source, mutant, raw.returncode, raw.timed_out, &raw.output);
        if outcome != Outcome::Survived {
            let kill = (outcome == Outcome::KilledByProof)
                .then(|| adapters::kill_location(&raw.output))
                .flatten();
            return Ok((
                Execution {
                    outcome,
                    kill,
                    command: first_command,
                    returncode: raw.returncode,
                    elapsed_seconds: elapsed,
                    output,
                    diagnostic,
                },
                ran,
            ));
        }
    }
    Ok((
        Execution {
            outcome: Outcome::Redundant,
            kill: None,
            command: first_command,
            returncode: Some(0),
            elapsed_seconds: elapsed,
            output,
            diagnostic: None,
        },
        ran,
    ))
}

/// The command template for a batch of vacuity probes.
pub fn vacuity_template(verification: &VerificationConfig) -> &[String] {
    if verification.vacuity_command.is_empty() {
        redundancy_template(verification)
    } else {
        &verification.vacuity_command
    }
}

/// `template` with `{module}` set to `module`. The crate root (an empty
/// `module`) has no name for `--verify-module`: there the two arguments become
/// `--verify-root`.
fn scope_to_module(template: &[String], module: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(template.len());
    for part in template {
        match module {
            "" if part == "{module}" => {
                match out.last_mut().filter(|flag| {
                    matches!(flag.as_str(), "--verify-module" | "--verify-only-module")
                }) {
                    Some(flag) => *flag = "--verify-root".to_owned(),
                    None => out.push(part.clone()),
                }
            }
            "" => out.push(part.clone()),
            name => out.push(part.replace("{module}", name)),
        }
    }
    out
}

/// `template` for `modules`: the flag and `{module}` once per module.
fn scope_to_modules(template: &[String], modules: &[String]) -> Vec<String> {
    let at = template.iter().position(|part| part == "{module}");
    let (Some(at @ 1..), [_, _, ..]) = (at, modules) else {
        return scope_to_module(template, modules.first().map_or("", String::as_str));
    };
    let pair = &template[at - 1..=at];
    let mut out = template[..at - 1].to_vec();
    for module in modules {
        out.extend(scope_to_module(pair, module));
    }
    out.extend_from_slice(&template[at + 1..]);
    out
}

/// The module that holds `probe`'s function: where the crate mounts its file,
/// then the inline modules around the function. Verus knows only modules that
/// hold an item of its own, so a file whose items are all in an inline module
/// has no module to name but that one. A file no `mod` declaration reaches goes
/// by its path.
fn probe_module(source: &std::path::Path, probe: &Mutant) -> String {
    modules::mounted_at(&source.join(&probe.file)).map_or_else(
        || module_path(probe),
        |file| modules::within(&file, &probe.inline),
    )
}

/// Whether the vacuity command names modules with a flag Verus takes more than once.
fn takes_modules(verification: &VerificationConfig) -> bool {
    vacuity_template(verification).windows(2).any(|pair| {
        matches!(pair[0].as_str(), "--verify-module" | "--verify-only-module")
            && pair[1] == "{module}"
    })
}

/// Whether `file`'s probes can share a run with other files: the command takes
/// several modules, and the file's is known.
pub fn shares_a_run(verification: &VerificationConfig, file: &std::path::Path) -> bool {
    takes_modules(verification) && modules::mounted_at(file).is_some()
}

/// Whether one vacuity run answers for one module only: the command names one,
/// and not with a flag that can be repeated.
pub fn one_module_a_run(verification: &VerificationConfig) -> bool {
    !takes_modules(verification)
        && vacuity_template(verification)
            .iter()
            .any(|part| part.contains("{module}"))
}

/// A probe's run answered: it reported results, whatever they say of the probe.
pub fn judged(execution: &Execution) -> bool {
    reported(&execution.output)
}

fn reported(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.starts_with("verification results:: "))
}

/// Whether `command` runs Cargo itself, not a script or a message.
pub fn runs_cargo(command: &[String]) -> bool {
    command
        .first()
        .and_then(|program| std::path::Path::new(program).file_stem())
        .is_some_and(|name| name == "cargo")
}

/// Whether `command`, a planted control's or its baseline's, verified nothing although it exited 0: a `cargo verus`
/// run without `--no-verify` that printed no `verification results::` line. Cargo then replayed an earlier build.
pub fn verified_nothing(command: &[String], output: &str) -> bool {
    let subcommand = command.iter().skip(1).find(|part| !part.starts_with('+'));
    runs_cargo(command)
        && subcommand.is_some_and(|name| name == "verus")
        && !command.iter().any(|part| part == "--no-verify")
        && !reported(output)
}

/// Runs one batch of vacuity probes (`vacuous-requires`): every probe of one
/// file or of one package's files (`texts`), already applied, in ONE run of
/// `template` scoped to that package and the modules of those probes. Verus checks each function on its own, so each
/// probe is judged by the errors located in its own function (its `scope`,
/// from its file's text before the probes were applied): see
/// `classify_vacuity`. One `Execution` per probe, in `probes` order; each
/// carries the batch's elapsed time divided evenly and the whole output.
pub fn execute_vacuity_batch(
    source: &std::path::Path,
    target: &std::path::Path,
    probes: &[Mutant],
    texts: &Texts,
    template: &[String],
    verification: &VerificationConfig,
    worker: usize,
) -> Result<Vec<Execution>> {
    let Some(first) = probes.first() else {
        return Ok(Vec::new());
    };
    let mut scoped = first.clone();
    scoped.oracle.package = Some(first.package.clone());
    let mut places: Vec<&Mutant> = probes.iter().collect();
    places.sort_by_key(|p| (&p.file, &p.inline));
    places.dedup_by_key(|p| (&p.file, &p.inline));
    let modules: Vec<_> = places.iter().map(|p| probe_module(source, p)).collect();
    let template = scope_to_modules(template, &modules);
    let command = expand(&template, &scoped, worker);
    // The first run in a worker's target builds the dependencies, as a baseline does.
    let raw = run_process(source, target, &command, verification.baseline_timeout())?;
    let share = raw.elapsed_seconds / probes.len() as f64;
    Ok(probes
        .iter()
        .map(|probe| {
            // The probe's assertion follows the replaced text (the opening brace or the last header).
            let at = line_of(texts, probe, probe.end);
            let lines = probe_lines(texts, probe);
            let (outcome, diagnostic) =
                classify_vacuity(probe, at, lines, raw.timed_out, &raw.output);
            Execution {
                outcome,
                kill: None,
                command: command.clone(),
                returncode: raw.returncode,
                elapsed_seconds: share,
                output: raw.output.clone(),
                diagnostic,
            }
        })
        .collect())
}

type Texts = std::collections::BTreeMap<std::path::PathBuf, String>;

/// The line of `offset` in the text of `probe`'s file, from 1; 0 when there is none.
fn line_of(texts: &Texts, probe: &Mutant, offset: usize) -> usize {
    texts
        .get(&probe.file)
        .and_then(|text| text.get(..offset))
        .map_or(0, |before| before.matches('\n').count() + 1)
}

/// The first and the last line of the function `probe` opens.
fn probe_lines(texts: &Texts, probe: &Mutant) -> (usize, usize) {
    let (start, end) = probe.scope.unwrap_or((probe.end, probe.end));
    (line_of(texts, probe, start), line_of(texts, probe, end))
}

/// A function no crate has. A call of it is refused wherever the compiler reads it.
const NO_SUCH_FUNCTION: &str = "verus_mutants_no_such_function";

/// Whether `execution` leaves open that its probe's function was not in the
/// build: Verus reported results and refused nothing in it, or did not know its
/// module.
pub fn maybe_not_in_build(execution: &Execution) -> bool {
    execution.outcome == Outcome::Vacuous || module_unknown(execution)
}

/// Verus did not know a module of the run, so it judged no probe of it.
pub fn module_unknown(execution: &Execution) -> bool {
    execution.outcome == Outcome::InfrastructureFailure && no_such_module(&execution.output)
}

fn no_such_module(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.starts_with("error: could not find module "))
}

/// `probe` with a call of a function that does not exist in place of its assertion.
pub fn uncompilable(probe: &Mutant) -> Mutant {
    let mut out = probe.clone();
    out.replacement = out
        .replacement
        .replace("assert(false);", &format!("{NO_SUCH_FUNCTION}();"));
    out
}

/// Whether the compiler read `probe`'s function in the run of [`uncompilable`]
/// probes that gave `output`: it refused the call there. `None` when it did not
/// and the run ended before the crate was compiled, so nothing is known.
pub fn in_build(texts: &Texts, probe: &Mutant, output: &str) -> Option<bool> {
    let lines = probe_lines(texts, probe);
    let file = probe.file.to_string_lossy();
    let mut said = output.lines().peekable();
    while let Some(line) = said.next() {
        if !(line.starts_with("error") && line.contains(NO_SUCH_FUNCTION)) {
            continue;
        }
        let at = said
            .peek()
            .and_then(|next| next.trim_start().strip_prefix("--> "))
            .and_then(|arrow| {
                let mut parts = arrow.rsplitn(3, ':').skip(1);
                Some((parts.next()?.parse::<usize>().ok()?, parts.next()?))
            });
        if at.is_some_and(|(at, path)| same_file(&file, path) && (lines.0..=lines.1).contains(&at))
        {
            return Some(true);
        }
    }
    // The crate went through the compiler with the call in it: Verus gave results, or looked for the modules.
    (reported(output) || no_such_module(output)).then_some(false)
}

/// Whether the compiler's `path` names `file`: one may start higher up than the other.
fn same_file(file: &str, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    file.ends_with(path) || path.ends_with(file)
}

/// The answer to a probe whose function is not in the build.
pub fn not_in_build(probe: &Mutant, first: &Execution) -> Execution {
    Execution {
        outcome: Outcome::NotInBuild,
        diagnostic: Some(format!(
            "`{}` in {} is not in this build (a cfg leaves it out): a call of a function that does not exist, put into it, compiled",
            probe.function.as_deref().unwrap_or("?"),
            probe.file.display()
        )),
        ..first.clone()
    }
}

/// A probe left unknown by the solver's limit, not by the run's wall clock.
pub fn ran_into_rlimit(execution: &Execution) -> bool {
    execution.outcome == Outcome::Timeout
        && execution
            .diagnostic
            .as_ref()
            .is_some_and(|d| d.contains("rlimit"))
}

/// The answer to a probe that ran into the solver's limit (`first`) and was
/// asked again another way (`second`, `how`): `second`'s verdict, marked as
/// such, or `first` when it has none.
pub fn asked_again(first: Execution, second: Execution, how: &str) -> Execution {
    let elapsed_seconds = first.elapsed_seconds + second.elapsed_seconds;
    if !matches!(second.outcome, Outcome::KilledByProof | Outcome::Vacuous) {
        return Execution {
            elapsed_seconds,
            ..first
        };
    }
    Execution {
        elapsed_seconds,
        diagnostic: second
            .diagnostic
            .map(|d| format!("{d} ({how}: over the rlimit before)")),
        ..second
    }
}

/// Verdict of one vacuity probe whose `assert(false);` sits at line `at` of
/// the mutant's file, in a function spanning `lines` (first, last), from one
/// run that may hold other probes. Errors are attributed by location: an error
/// located in this function's lines is this probe's; one located elsewhere
/// belongs to another function and never changes this verdict.
/// - an `assertion failed` at line `at`: `KilledByProof` (the requires are
///   satisfiable as far as the solver can tell);
/// - an rlimit located in this function, or the whole run timing out:
///   `Timeout` (unknown; never a pass, the limit not raised; after an rlimit
///   the runner asks once more before the body's reveals);
/// - any other error in this function: `KilledElsewhere` (the probe's own
///   question is unanswered);
/// - the run verified (Verus reported its results) and nothing located in this
///   function: `Vacuous` (the requires prove false), a finding, once the
///   runner has seen that the function is in the build ([`in_build`]);
/// - Verus never reported results (a compile error, a missing tool):
///   `InfrastructureFailure`.
fn classify_vacuity(
    mutant: &Mutant,
    at: usize,
    lines: (usize, usize),
    timed_out: bool,
    output: &str,
) -> (Outcome, Option<String>) {
    if timed_out {
        return (Outcome::Timeout, Some("oracle timed out: unknown".into()));
    }
    let file = mutant.file.to_string_lossy();
    let errors: Vec<_> = error_sites(output)
        .into_iter()
        .filter(|(_, path, line)| same_file(&file, path) && (lines.0..=lines.1).contains(line))
        .collect();
    if errors
        .iter()
        .any(|(header, _, line)| header.starts_with("assertion failed") && *line == at)
    {
        return (Outcome::KilledByProof, Some("assertion".into()));
    }
    if let Some((header, _, line)) = errors
        .iter()
        .find(|(header, _, _)| header.contains("rlimit"))
    {
        return (
            Outcome::Timeout,
            Some(format!("{header} at line {line}: unknown")),
        );
    }
    if let Some((header, _, line)) = errors.first() {
        return (
            Outcome::KilledElsewhere,
            Some(format!(
                "expected the probe's assertion at {}:{at} to be refused; refused by `{header}` at line {line}",
                mutant.file.display()
            )),
        );
    }
    if reported(output) {
        return (
            Outcome::Vacuous,
            Some(format!(
                "assert(false) at {}:{at} verified: the requires of `{}` prove false",
                mutant.file.display(),
                mutant.function.as_deref().unwrap_or("?")
            )),
        );
    }
    (Outcome::InfrastructureFailure, first_error(output))
}

/// `(header, file, line)` of every located `error: ...` in Verus output.
fn error_sites(output: &str) -> Vec<(String, String, usize)> {
    let mut sites = Vec::new();
    let mut lines = output.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(header) = line.strip_prefix("error: ") else {
            continue;
        };
        let Some(arrow) = lines
            .peek()
            .and_then(|next| next.trim_start().strip_prefix("--> "))
        else {
            continue;
        };
        let mut parts = arrow.rsplitn(3, ':');
        let (Some(_column), Some(at), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let Ok(at) = at.trim().parse() {
            sites.push((header.to_owned(), path.to_owned(), at));
        }
    }
    sites
}

/// Runs a clean baseline and writes its whole output to `log`, whether it
/// passes or not, so a failing baseline can be diagnosed from the file. A
/// failure's error names the log and quotes the output from its first
/// `error` line (compilers and Verus print notes after the errors, so the
/// tail alone often shows none).
pub fn baseline(
    source: &std::path::Path,
    target: &std::path::Path,
    command: &[String],
    timeout_seconds: u64,
    kind: &OracleKind,
    required_test_count: Option<usize>,
    log: &std::path::Path,
) -> Result<String> {
    let raw = run_process(source, target, command, timeout_seconds)?;
    fs::write(log, &raw.output)
        .with_context(|| format!("writing baseline log {}", log.display()))?;
    anyhow::ensure!(
        !raw.timed_out,
        "baseline timed out: {}\nfull output: {}",
        command.join(" "),
        log.display()
    );
    anyhow::ensure!(
        raw.returncode == Some(0),
        "baseline failed: {}\nfull output: {}\n{}",
        command.join(" "),
        log.display(),
        error_excerpt(&raw.output, 4000)
    );
    if kind == &OracleKind::Verus {
        anyhow::ensure!(
            adapters::has_positive_verification(&raw.output),
            "Verus baseline completed without a positive verification summary: {}\nfull output: {}",
            command.join(" "),
            log.display()
        );
    }
    if kind == &OracleKind::Test {
        let passed = passed_test_count(&raw.output);
        let required = required_test_count.unwrap_or(1);
        anyhow::ensure!(
            passed >= required,
            "test baseline passed {passed} tests, expected at least {required}"
        );
    }
    Ok(raw.output)
}

pub(crate) struct RawExecution {
    pub(crate) returncode: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) elapsed_seconds: f64,
    pub(crate) output: String,
}

/// Expands `{source}` and `{target}`, the worker's isolated source tree and
/// Cargo target directory, when the command runs. A container command mounts
/// them at the same paths, for example `-v {source}:{source} -w {source}`.
fn bind_paths(
    command: &[String],
    source: &std::path::Path,
    target: &std::path::Path,
) -> Vec<String> {
    let source = source.display().to_string();
    let target = target.display().to_string();
    command
        .iter()
        .map(|part| {
            part.replace("{source}", &source)
                .replace("{target}", &target)
        })
        .collect()
}

pub(crate) fn run_process(
    source: &std::path::Path,
    target: &std::path::Path,
    command: &[String],
    timeout_seconds: u64,
) -> Result<RawExecution> {
    fs::create_dir_all(target)?;
    let capture = TempDir::new().context("creating command-output directory")?;
    let output_path = capture.path().join("combined.log");
    let stdout = File::create(&output_path)?;
    let stderr = stdout.try_clone()?;
    let started = Instant::now();
    let command = bind_paths(command, source, target);
    let finished = crate::process::run_with_timeout(
        Command::new(&command[0])
            .args(&command[1..])
            .current_dir(source)
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_TERM_COLOR", "never")
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr)),
        Duration::from_secs(timeout_seconds),
    )
    .with_context(|| format!("spawning {}", command.join(" ")))?;
    let (returncode, timed_out) = match finished.status {
        Some(status) => (status.code(), false),
        None => (None, true),
    };
    let output = fs::read_to_string(output_path)?;
    Ok(RawExecution {
        returncode,
        timed_out,
        elapsed_seconds: started.elapsed().as_secs_f64(),
        output,
    })
}

fn classify(
    root: &std::path::Path,
    mutant: &Mutant,
    returncode: Option<i32>,
    timed_out: bool,
    output: &str,
) -> (Outcome, Option<String>) {
    if timed_out {
        return (Outcome::Timeout, Some("oracle timed out".into()));
    }
    if returncode == Some(0) {
        return (Outcome::Survived, None);
    }
    if mutant.is_planted() {
        let expected = mutant
            .oracle
            .expected_pattern
            .as_deref()
            .and_then(crate::site::Site::parse);
        let by = mutant.oracle.refused_by.unwrap_or_default();
        return classify_planted(root, output, expected.as_ref().map(|site| (site, by)));
    }
    if let Some(site) = manual_site(mutant) {
        return classify_at_site(root, output, &site);
    }
    match mutant.oracle.kind {
        OracleKind::Verus => {
            // A verification command may compose Verus with executable
            // positive witnesses. Their failure is a semantic kill, not an
            // infrastructure error.
            if output.contains("test result: FAILED") {
                (Outcome::KilledByTest, first_error(output))
            } else if only_solver_limits(output) {
                (Outcome::Timeout, Some(NO_VERDICT.into()))
            } else if let Some(kind) = adapters::proof_failure(output) {
                (Outcome::KilledByProof, Some(kind.into()))
            } else if adapters::looks_invalid(output) {
                (Outcome::Invalid, first_error(output))
            } else {
                (Outcome::InfrastructureFailure, first_error(output))
            }
        }
        OracleKind::Test => {
            if output.contains("running 0 tests") {
                (
                    Outcome::Invalid,
                    Some("test oracle selected zero tests".into()),
                )
            } else if output.contains("test result: FAILED") {
                (Outcome::KilledByTest, first_error(output))
            } else {
                (Outcome::InfrastructureFailure, first_error(output))
            }
        }
        OracleKind::Command => {
            if mutant
                .oracle
                .invalid_pattern
                .as_ref()
                .is_some_and(|pattern| output.contains(pattern))
            {
                (Outcome::Invalid, mutant.oracle.invalid_pattern.clone())
            } else if mutant
                .oracle
                .expected_pattern
                .as_ref()
                .is_some_and(|pattern| output.contains(pattern))
            {
                (
                    Outcome::KilledByPolicy,
                    mutant.oracle.expected_pattern.clone(),
                )
            } else {
                (Outcome::InfrastructureFailure, first_error(output))
            }
        }
    }
}

/// A planted control is killed only by a recognized rejection of the program:
/// a failed Verus obligation, or a compiler error located in a Rust source
/// file (rustc's type, borrow and ownership checks, and Verus's own mode and
/// visibility checks, which run before verification). Anything else, such as
/// a package without the `mutant` feature, a manifest error or a missing tool,
/// is an infrastructure failure, never a kill. With an `expected` site, a kill counts only when
/// it is by the expected check (verification, or the compiler for a control
/// that forges a capability) and a rejecting error lies in that function;
/// otherwise it is `KilledElsewhere`. A compile error is never evidence for a
/// proof-refused control, even inside its function: a sabotage that no longer
/// type-checks tests nothing. Nor is the solver's limit reached there: Verus
/// gave up on the function, which it also does on a correct one, so that is
/// `Timeout` (no verdict), a failure.
fn classify_planted(
    root: &std::path::Path,
    output: &str,
    expected: Option<(&crate::site::Site, RefusedBy)>,
) -> (Outcome, Option<String>) {
    let (killed, by) = if let Some(kind) = adapters::proof_failure(output) {
        if expected.is_none() && only_solver_limits(output) {
            return (Outcome::Timeout, Some(NO_VERDICT.into()));
        }
        (
            (Outcome::KilledByProof, Some(kind.into())),
            RefusedBy::Proof,
        )
    } else if let Some(line) = source_error(output) {
        (
            (Outcome::KilledByCompiler, Some(line.to_owned())),
            RefusedBy::Compiler,
        )
    } else {
        return (Outcome::InfrastructureFailure, first_error(output));
    };
    let Some((site, want)) = expected else {
        return killed;
    };
    // Each error is weighed by its own kind: a proof failure elsewhere never
    // vouches for a compile error at the site, nor the reverse.
    let wants_proof = want == RefusedBy::Proof;
    // A header is a compile error only when Verus did not verify the program:
    // once it reports failed obligations, every error is a proof failure, even
    // one its diagnostic list does not name (`by(compute)`), or the solver's
    // limit, which refuses nothing.
    let verified = adapters::verified_with_errors(output);
    let is_proof = |header: &str| verified || adapters::is_proof_error(header);
    let (hit, seen) = crate::site::refusal_matches(root, output, site, |header| {
        is_proof(header) == wants_proof && !adapters::is_solver_limit(header)
    });
    let label = |b: RefusedBy| match b {
        RefusedBy::Proof => "verification",
        RefusedBy::Compiler => "the compiler",
    };
    if hit {
        return match (want, by == want) {
            (_, true) => killed,
            (RefusedBy::Proof, false) => (
                Outcome::KilledByProof,
                Some("proof failure at the site".into()),
            ),
            (RefusedBy::Compiler, false) => (
                Outcome::KilledByCompiler,
                Some("compile error at the site".into()),
            ),
        };
    }
    if wants_proof {
        if let Some(why) = solver_limit_at(root, output, site) {
            return (Outcome::Timeout, Some(why));
        }
    }
    let (other, _) =
        crate::site::refusal_matches(root, output, site, |header| is_proof(header) != wants_proof);
    let at = if seen.is_empty() {
        "no located error".to_owned()
    } else {
        seen.join(", ")
    };
    let why = if other {
        let got = if wants_proof {
            RefusedBy::Compiler
        } else {
            RefusedBy::Proof
        };
        format!(
            "expected a refusal by {} in {site}; refused by {} ({at})",
            label(want),
            label(got)
        )
    } else {
        format!("expected a refusal in {site}; refused at {at}")
    };
    (Outcome::KilledElsewhere, Some(why))
}

/// The diagnostic of a run whose only errors are the solver's limit.
const NO_VERDICT: &str =
    "the solver's limit (rlimit) was reached and nothing was refused: no verdict";

/// Why a run gives no verdict on `site`: Verus ran into the solver's limit in
/// that function. `None` when it did not.
fn solver_limit_at(
    root: &std::path::Path,
    output: &str,
    site: &crate::site::Site,
) -> Option<String> {
    let (limit, _) = crate::site::refusal_matches(root, output, site, adapters::is_solver_limit);
    limit.then(|| {
        format!("the solver's limit (rlimit) was reached in {site}: no verdict, neither proved nor refused")
    })
}

/// Whether every error of `output` is the solver's limit, and there is one: the
/// run refused nothing. Read from the headers, since the limit may be printed
/// without a location; cargo's and rustc's closing lines name no error.
fn only_solver_limits(output: &str) -> bool {
    let mut errors = output
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("error:") || line.starts_with("error["))
        .filter(|line| {
            !line.starts_with("error: could not compile")
                && !line.starts_with("error: aborting due to")
        })
        .peekable();
    errors.peek().is_some() && errors.all(adapters::is_solver_limit)
}

/// The site a manual Verus mutant must fail at (`expect`), if it has one.
fn manual_site(mutant: &Mutant) -> Option<crate::site::Site> {
    let manual_verus =
        mutant.campaign == Campaign::Manual && mutant.oracle.kind == OracleKind::Verus;
    manual_verus
        .then_some(mutant.oracle.expected_pattern.as_deref())
        .flatten()
        .and_then(crate::site::Site::parse)
}

/// A manual Verus mutant with an expected site is killed only by a failed
/// proof obligation located in that function. A proof failure only in other
/// functions is `KilledElsewhere` (the check the mutant targets may be dead
/// while another one happens to fail); the solver's limit reached there is
/// `Timeout` (no verdict); a compile error is `Invalid` (the mutant tests
/// nothing); a passing build is `Survived`.
fn classify_at_site(
    root: &std::path::Path,
    output: &str,
    site: &crate::site::Site,
) -> (Outcome, Option<String>) {
    let Some(kind) = adapters::proof_failure(output) else {
        return if adapters::looks_invalid(output) || source_error(output).is_some() {
            (Outcome::Invalid, first_error(output))
        } else {
            (Outcome::InfrastructureFailure, first_error(output))
        };
    };
    // Once Verus reports failed obligations, every located error is a proof
    // failure, listed diagnostic or not (`by(compute)`), or the solver's limit.
    let verified = adapters::verified_with_errors(output);
    let (hit, seen) = crate::site::refusal_matches(root, output, site, |header| {
        (verified || adapters::is_proof_error(header)) && !adapters::is_solver_limit(header)
    });
    if hit {
        return (Outcome::KilledByProof, Some(kind.into()));
    }
    if let Some(why) = solver_limit_at(root, output, site) {
        return (Outcome::Timeout, Some(why));
    }
    let at = if seen.is_empty() {
        "no located error".to_owned()
    } else {
        seen.join(", ")
    };
    (
        Outcome::KilledElsewhere,
        Some(format!(
            "expected a proof failure in {site}; failed at {at}"
        )),
    )
}

/// The first `error` diagnostic whose primary span (the ` --> ` line after
/// it) is in a `.rs` file: the compiler rejected the source. Cargo and tool
/// errors (unknown features, manifests, missing commands) carry no source
/// span, and a manifest span names `Cargo.toml`.
fn source_error(output: &str) -> Option<&str> {
    let mut lines = output.lines().map(str::trim_start).peekable();
    while let Some(line) = lines.next() {
        if !(line.starts_with("error:") || line.starts_with("error[")) {
            continue;
        }
        let in_source = lines
            .peek()
            .and_then(|next| next.strip_prefix("--> "))
            .is_some_and(|span| {
                let mut parts = span.trim_end().rsplitn(3, ':');
                let column = parts.next().is_some_and(|c| c.parse::<usize>().is_ok());
                let row = parts.next().is_some_and(|r| r.parse::<usize>().is_ok());
                column && row && parts.next().is_some_and(|file| file.ends_with(".rs"))
            });
        if in_source {
            return Some(line);
        }
    }
    None
}

pub(crate) fn passed_test_count(output: &str) -> usize {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("test result: ok. ")?;
            rest.split_once(" passed")?.0.parse::<usize>().ok()
        })
        .sum()
}

pub(crate) fn first_error(output: &str) -> Option<String> {
    output
        .lines()
        .find(|line| line.trim_start().starts_with("error"))
        .map(str::to_owned)
}

/// At most `bytes` of `text` from its first line that starts with `error`,
/// or its tail when no line does.
pub(crate) fn error_excerpt(text: &str, bytes: usize) -> &str {
    let start = text
        .match_indices("error")
        .map(|(i, _)| i)
        .find(|&i| i == 0 || text.as_bytes()[i - 1] == b'\n');
    match start {
        Some(i) => {
            let rest = &text[i..];
            let mut end = rest.len().min(bytes);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            &rest[..end]
        }
        None => tail(text, bytes),
    }
}

fn tail(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        text
    } else {
        let mut start = text.len() - bytes;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        &text[start..]
    }
}

#[cfg(test)]
mod tests {
    use super::{
        baseline, bind_paths, classify, command_for, error_excerpt, expand, passed_test_count,
        site_module,
    };
    use crate::config::{PlantedFeaturesConfig, VerificationConfig};
    use crate::model::{Campaign, Mutant, OracleKind, OracleSpec, Outcome};
    use std::path::PathBuf;

    fn mutant(kind: OracleKind) -> Mutant {
        Mutant {
            id: "M".into(),
            campaign: Campaign::Exec,
            operator: "test".into(),
            package: "p".into(),
            file: PathBuf::from("src/lib.rs"),
            function: None,
            start: 0,
            end: 1,
            original: "a".into(),
            replacement: "b".into(),
            expected_occurrences: 1,
            detail: None,
            scope: None,
            before_reveals: None,
            needs_package: false,
            inline: Vec::new(),
            edits: Vec::new(),
            oracle: OracleSpec {
                kind,
                package: None,
                command: Vec::new(),
                expected_pattern: None,
                refused_by: None,
                invalid_pattern: None,
                required_test_count: None,
                site_module: None,
            },
        }
    }

    #[test]
    fn proof_failures_are_kills_but_compile_failures_are_invalid() {
        let proof = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            "error: postcondition not satisfied",
        );
        assert_eq!(proof.0, Outcome::KilledByProof);
        let test = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            "test result: FAILED. 1 passed; 1 failed",
        );
        assert_eq!(test.0, Outcome::KilledByTest);
        let compile = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            "error[E0308]: mismatched types",
        );
        assert_eq!(compile.0, Outcome::Invalid);
    }

    fn planted() -> Mutant {
        let mut m = mutant(OracleKind::Verus);
        m.campaign = Campaign::Planted;
        m.operator = "planted-feature".into();
        m.package = "app".into();
        m.file = PathBuf::from("app/Cargo.toml");
        m.original = String::new();
        m.replacement = "mut-skip".into();
        m.oracle.command = PlantedFeaturesConfig::default().keyed().unwrap().command;
        m
    }

    #[test]
    fn site_module_is_the_sites_module_in_its_own_package_only() {
        let at = |site: &str| {
            let mut m = planted();
            m.oracle.expected_pattern = Some(site.to_owned());
            site_module(&m)
        };
        assert_eq!(at("app/src/rank.rs::f").as_deref(), Some("rank"));
        assert_eq!(
            at("app/src/rank/retire.rs::T::m").as_deref(),
            Some("rank::retire")
        );
        assert_eq!(at("app/src/rank/mod.rs::f").as_deref(), Some("rank"));
        // No module to scope to: the crate root, a binary, another package,
        // a path that is not a module name, no site.
        assert_eq!(at("app/src/lib.rs::f"), None);
        assert_eq!(at("app/src/main.rs::f"), None);
        assert_eq!(at("app/src/bin/tool.rs::f"), None);
        assert_eq!(at("other/src/rank.rs::f"), None);
        assert_eq!(at("app/tests/rank.rs::f"), None);
        assert_eq!(at("app/src/my-mod.rs::f"), None);
        assert_eq!(at("app/src/../x/rank.rs::f"), None);
        assert_eq!(at("not a site"), None);
        let mut m = planted();
        m.oracle.expected_pattern = Some("app/src/rank.rs::f".into());
        let command = expand(&["--verify-module".into(), "{site_module}".into()], &m, 0);
        assert_eq!(command, ["--verify-module", "rank"]);
    }

    #[test]
    fn a_planted_feature_is_killed_only_by_a_real_rejection() {
        let m = planted();
        let outcome = |code: Option<i32>, output: &str| {
            classify(std::path::Path::new("."), &m, code, false, output).0
        };
        // Verus rejects the sabotaged program.
        assert_eq!(
            outcome(
                Some(1),
                "error: postcondition not satisfied\n --> app/src/lib.rs:3:5\n"
            ),
            Outcome::KilledByProof
        );
        assert_eq!(
            outcome(Some(1), "verification results:: 9 verified, 2 errors\n"),
            Outcome::KilledByProof
        );
        // The compiler rejects the source: a rustc type or ownership error,
        // or a Verus mode or visibility error before verification.
        for rejected in [
            "error[E0308]: mismatched types\n --> app/src/lib.rs:9:1\n",
            "   Compiling app\n  error[E0382]: use of moved value: `r`\n   --> app/src/a.rs:4:13\n",
            "error: disallowed: constructor for an opaque datatype\n   --> engines/m/src/sync.rs:88:9\n",
        ] {
            assert_eq!(
                outcome(Some(101), rejected),
                Outcome::KilledByCompiler,
                "{rejected}"
            );
        }
        // The sabotage built cleanly: the control is vacuous.
        assert_eq!(
            outcome(Some(0), "verification results:: 9 verified, 0 errors"),
            Outcome::Survived
        );
        // Failures that say nothing about the program are never kills.
        for infra in [
            "error: Package `app v0.1.0 (/w/app)` does not have the feature `mut-skpi`",
            "error: none of the selected packages contains this feature: mut-skip",
            "error: failed to parse manifest at `/w/app/Cargo.toml`",
            "error: no such command: `verus`",
            "error: could not compile `app` (lib) due to 1 previous error",
            // No source span: says nothing about the program.
            "error[E0308]: mismatched types",
            "error: unused manifest key\n --> app/Cargo.toml:7:1",
            "error: failed\n --> app/src/lib.rs",
            "",
        ] {
            assert_eq!(
                outcome(Some(101), infra),
                Outcome::InfrastructureFailure,
                "{infra:?}"
            );
        }
    }

    /// Planted case 3: a manual Verus mutant with `expect` is killed only by a
    /// proof failure in that function; a failure in another function is
    /// `KilledElsewhere`, and a compile error at the site is `Invalid`.
    #[test]
    fn a_manual_verus_failure_in_another_fn_does_not_count_as_killed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::write(
            dir.path().join("app/src/lib.rs"),
            "fn checked() {\n    let a = 1;\n}\n\nfn unrelated() {\n    let b = 2;\n}\n",
        )
        .unwrap();
        let mut m = mutant(OracleKind::Verus);
        m.campaign = Campaign::Manual;
        m.oracle.expected_pattern = Some("app/src/lib.rs::checked".into());
        let at = |line: usize| {
            format!(
                "error: assertion failed\n --> app/src/lib.rs:{line}:5\nverification results:: 1 verified, 1 errors\n"
            )
        };
        let run = |out: &str| classify(dir.path(), &m, Some(1), false, out);
        assert_eq!(
            run(&at(2)).0,
            Outcome::KilledByProof,
            "failed in the expected fn"
        );
        let (outcome, why) = run(&at(6));
        assert_eq!(outcome, Outcome::KilledElsewhere, "failed in another fn");
        let why = why.unwrap();
        assert!(
            why.contains("expected a proof failure in app/src/lib.rs::checked"),
            "{why}"
        );
        assert!(why.contains("app/src/lib.rs:6 in fn unrelated"), "{why}");
        let both = format!("{}{}", at(6), at(2));
        assert_eq!(run(&both).0, Outcome::KilledByProof, "the site failed too");
        let ill_typed = "error[E0308]: mismatched types\n --> app/src/lib.rs:2:13\nerror: could not compile `app`\n";
        assert_eq!(
            run(ill_typed).0,
            Outcome::Invalid,
            "a compile error at the site"
        );
        assert_eq!(
            run("error: no such command\n").0,
            Outcome::InfrastructureFailure
        );
        assert_eq!(
            classify(dir.path(), &m, Some(0), false, "").0,
            Outcome::Survived
        );
        // Negative control: the solver's limit at the site refuses nothing, though Verus counts it among its errors. As each release writes it.
        let limits = [
            "Resource limit (rlimit) exceeded",
            "function body check: resource limit (rlimit) exceeded; consider rerunning with `--profile` for more details",
        ];
        for said in limits {
            let limit = |line: usize| at(line).replace("assertion failed", said);
            assert_eq!(run(&limit(2)).0, Outcome::Timeout, "at the site: {said}");
            assert_eq!(run(&limit(6)).0, Outcome::KilledElsewhere, "{said}");
            let beside = format!("{}{}", limit(6), at(2));
            assert_eq!(
                run(&beside).0,
                Outcome::KilledByProof,
                "a true refusal beside it: {said}"
            );
        }
        // Without `expect`, any proof failure kills, as before; a limit does not.
        m.oracle.expected_pattern = None;
        let run = |out: &str| classify(dir.path(), &m, Some(1), false, out);
        for said in limits {
            let limit = at(2).replace("assertion failed", said);
            assert_eq!(run(&limit).0, Outcome::Timeout, "{said}");
            assert_eq!(
                run(&format!("{limit}{}", at(6))).0,
                Outcome::KilledByProof,
                "{said}"
            );
        }
        assert_eq!(
            classify(dir.path(), &m, Some(1), false, &at(6)).0,
            Outcome::KilledByProof
        );
    }

    /// The command of a manual mutant with a site in a module verifies that
    /// module only; at the crate root, or with its own command, it does not.
    #[test]
    fn a_manual_site_scopes_the_command_to_its_module() {
        let mut m = mutant(OracleKind::Verus);
        m.campaign = Campaign::Manual;
        m.oracle.expected_pattern = Some("app/src/a/b.rs::checked".into());
        m.oracle.package = Some("app".into());
        m.oracle.site_module = Some("a::b".into());
        let mut verification = VerificationConfig::default();
        let command = |m: &Mutant, v: &VerificationConfig| command_for(m, v, 0).unwrap().join(" ");
        assert_eq!(
            command(&m, &verification),
            "cargo verus build -p app",
            "no scoped_command: the whole package"
        );
        verification.scoped_command = ["v", "{package}", "{site_module}"]
            .map(String::from)
            .to_vec();
        assert_eq!(command(&m, &verification), "v app a::b");
        m.oracle.site_module = None;
        assert_eq!(command(&m, &verification), "cargo verus build -p app");
        m.oracle.site_module = Some("a::b".into());
        m.oracle.command = vec!["mine".into()];
        assert_eq!(command(&m, &verification), "mine");
    }

    #[test]
    fn a_planted_feature_refused_away_from_its_expected_site_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::write(
            dir.path().join("app/src/lib.rs"),
            "fn checked() {\n    let a = 1;\n}\n\nfn unrelated() {\n    let b = 2;\n}\n",
        )
        .unwrap();
        let mut m = planted();
        m.oracle.expected_pattern = Some("app/src/lib.rs::checked".into());
        let at = |line: usize| {
            format!(
                "error: assertion failed\n --> app/src/lib.rs:{line}:5\nverification results:: 1 verified, 1 errors\n"
            )
        };
        let run = |m: &Mutant, out: &str| classify(dir.path(), m, Some(1), false, out);
        assert_eq!(
            run(&m, &at(2)).0,
            Outcome::KilledByProof,
            "refused in the expected function"
        );
        let (outcome, why) = run(&m, &at(6));
        assert_eq!(
            outcome,
            Outcome::KilledElsewhere,
            "refused in another function"
        );
        assert!(why.unwrap().contains("app/src/lib.rs:6 in fn unrelated"));
        let compile = "error[E0308]: mismatched types\n --> app/src/lib.rs:6:13\n";
        assert_eq!(
            run(&m, compile).0,
            Outcome::KilledElsewhere,
            "an unrelated compile error is not a kill"
        );
        // Negative control: a sabotage that no longer type-checks, its error
        // inside the expected function, is not evidence for a proof-refused
        // control.
        let ill_typed = "error[E0308]: mismatched types\n --> app/src/lib.rs:2:13\n";
        let (outcome, why) = run(&m, ill_typed);
        assert_eq!(
            outcome,
            Outcome::KilledElsewhere,
            "a compile error at the site"
        );
        let why = why.unwrap();
        assert!(
            why.contains("expected a refusal by verification")
                && why.contains("refused by the compiler"),
            "{why}"
        );
        // A capability control declared compiler-refused passes on a compile
        // error at its site, and fails when only a proof refuses it.
        m.oracle.refused_by = Some(crate::model::RefusedBy::Compiler);
        assert_eq!(run(&m, ill_typed).0, Outcome::KilledByCompiler);
        let (outcome, why) = run(&m, &at(2));
        assert_eq!(
            outcome,
            Outcome::KilledElsewhere,
            "a proof refusal where the compiler must refuse"
        );
        assert!(why.unwrap().contains("expected a refusal by the compiler"));
        m.oracle.refused_by = None;
        // Mixed output: a compile error at the site and a proof failure in
        // another function. Each error counts only for its own kind, so the
        // proof failure elsewhere does not vouch for the compile error.
        let mixed = "error[E0308]: mismatched types\n --> app/src/lib.rs:2:13\nerror: assertion failed\n --> app/src/lib.rs:6:5\n";
        let (outcome, why) = run(&m, mixed);
        assert_eq!(outcome, Outcome::KilledElsewhere, "mixed output");
        assert!(why.unwrap().contains("refused by the compiler"));
        // A panic message quoting a proof diagnostic is not a proof failure
        // at the site: the header is not Verus's.
        let quoted = "thread 'main' panicked: assertion failed: x\nerror[E0308]: mismatched types\n --> app/src/lib.rs:2:13\n";
        assert_eq!(
            run(&m, quoted).0,
            Outcome::KilledElsewhere,
            "a quoted diagnostic"
        );
        // A proof failure whose diagnostic the list does not name, in a
        // program Verus verified, is never a compile error at the site.
        let rlimit = "error: Resource limit (rlimit) exceeded\n --> app/src/lib.rs:2:5\nverification results:: 0 verified, 1 errors\n";
        m.oracle.refused_by = Some(crate::model::RefusedBy::Compiler);
        assert_eq!(
            run(&m, rlimit).0,
            Outcome::KilledElsewhere,
            "rlimit is no compile error"
        );
        m.oracle.refused_by = None;
        // Negative control: Verus gave up at the site. It refused nothing, so
        // the control has no verdict, whatever else failed elsewhere.
        let (outcome, why) = run(&m, rlimit);
        assert_eq!(outcome, Outcome::Timeout, "rlimit at the site");
        assert!(why.unwrap().contains("no verdict"));
        let named = rlimit.replace("Resource", "function body check: Resource");
        assert_eq!(run(&m, &named).0, Outcome::Timeout, "Verus names the query");
        assert_eq!(
            run(&m, &format!("{rlimit}{}", at(6))).0,
            Outcome::Timeout,
            "a proof failure in another function does not vouch for it"
        );
        assert_eq!(
            run(&m, &format!("{rlimit}{}", at(2))).0,
            Outcome::KilledByProof,
            "a failed obligation at the site is a refusal, beside a limit too"
        );
        assert_eq!(
            run(&m, &rlimit.replace(":2:5", ":6:5")).0,
            Outcome::KilledElsewhere,
            "a limit in another function"
        );
        let zero = "verification results:: 0 verified, 0 errors\n";
        assert_eq!(run(&m, zero).0, Outcome::InfrastructureFailure);
        assert_eq!(
            run(&m, "error: Package `app` does not have the feature `x`\n").0,
            Outcome::InfrastructureFailure
        );
        m.oracle.expected_pattern = None;
        assert_eq!(
            run(&m, &at(6)).0,
            Outcome::KilledByProof,
            "no expected site: any rejection counts, as before"
        );
        assert_eq!(run(&m, rlimit).0, Outcome::Timeout, "but a limit is none");
        // Printed without a location, and followed by cargo's closing line.
        let bare = "error: function body check: Resource limit (rlimit) exceeded\nverification results:: 3 verified, 1 errors\nerror: could not compile `app` (lib) due to 1 previous error\n";
        assert_eq!(run(&m, bare).0, Outcome::Timeout);
        let beside = format!("error: assertion failed\n{bare}");
        assert_eq!(run(&m, &beside).0, Outcome::KilledByProof);
    }

    #[test]
    fn a_cargo_verus_run_without_a_results_line_verified_nothing() {
        let run = |command: &str, output: &str| {
            let command: Vec<String> = command.split(' ').map(str::to_owned).collect();
            super::verified_nothing(&command, output)
        };
        let results = "    Finished\nverification results:: 0 verified, 0 errors\n";
        for command in [
            "cargo verus focus -p app --features mutant",
            "/usr/bin/cargo +1.96.0 verus build -p app -- --cfg x",
        ] {
            assert!(run(command, "    Finished `dev` profile\n"), "{command}");
            assert!(
                run(command, "note: verification results:: 1 verified"),
                "{command}"
            );
            assert!(!run(command, results), "{command}");
        }
        // Commands that are not asked to verify.
        assert!(!run("cargo verus focus -p app -- --no-verify", ""));
        assert!(!run("cargo check -p verus", ""));
        assert!(!run("echo verus", ""));
    }

    #[test]
    fn the_control_placeholder_names_the_planted_control() {
        let m = planted();
        assert_eq!(
            expand(&m.oracle.command, &m, 0),
            [
                "cargo",
                "verus",
                "build",
                "-p",
                "app",
                "--features",
                "mutant",
                "--",
                "--cfg",
                "verus_mutant=\"mut-skip\""
            ]
        );
        // Other mutants expand it to nothing.
        let other = mutant(OracleKind::Verus);
        assert_eq!(expand(&["f={control}".to_owned()], &other, 0), ["f="]);
    }

    #[test]
    fn arithmetic_and_requires_diagnostics_are_proof_kills() {
        for text in [
            "error: possible division by zero\n --> src/lib.rs:5:9",
            "error: requires not satisfied\n --> src/lib.rs:5:9",
            "error: possible arithmetic underflow/overflow",
            "error: possible array index out of bounds",
        ] {
            let result = classify(
                std::path::Path::new("."),
                &mutant(OracleKind::Verus),
                Some(101),
                false,
                text,
            );
            assert_eq!(result.0, Outcome::KilledByProof, "{text}");
        }
        // An unrecognized diagnostic is still a kill once the verification
        // summary reports errors, because type checking already succeeded.
        let result = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            "error: some future diagnostic\nverification results:: 3 verified, 1 errors",
        );
        assert_eq!(result.0, Outcome::KilledByProof);
        let result = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            "error[E0425]: cannot find value `g` in this scope",
        );
        assert_eq!(result.0, Outcome::Invalid);
    }

    /// `cargo verus build` prints one summary per verified crate, dependencies
    /// first. A failure in a later crate is still a proof kill, not an invalid
    /// mutant because cargo also says `could not compile`.
    #[test]
    fn a_later_failing_summary_line_is_a_proof_kill() {
        let output = "verification results:: 2045 verified, 0 errors\n\
                      error: some future diagnostic\n\
                      verification results:: 3 verified, 1 errors\n\
                      error: could not compile `app` (lib) due to 1 previous error";
        let result = classify(
            std::path::Path::new("."),
            &mutant(OracleKind::Verus),
            Some(101),
            false,
            output,
        );
        assert_eq!(result.0, Outcome::KilledByProof);
    }

    #[test]
    fn source_and_target_placeholders_bind_to_the_worker_sandbox() {
        let template: Vec<String> = ["docker", "-v", "{source}:{source}", "-e", "T={target}"]
            .map(String::from)
            .to_vec();
        let bound = bind_paths(
            &template,
            std::path::Path::new("/w/source"),
            std::path::Path::new("/w/target"),
        );
        assert_eq!(
            bound,
            ["docker", "-v", "/w/source:/w/source", "-e", "T=/w/target"]
        );
    }

    #[test]
    fn command_placeholders_expand_per_mutant_and_worker() {
        let template: Vec<String> = [
            "env",
            "VOL=target-{worker}",
            "verify",
            "-p",
            "{package}",
            "--verify-module",
            "{module}",
            "--fn={function}",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let mut m = mutant(OracleKind::Verus);
        m.package = "my-crate".into();
        m.function = Some("run".into());
        for (file, module) in [
            ("crates/x/src/mgr_rc.rs", "mgr_rc"),
            ("crates/x/src/a/b.rs", "a::b"),
            ("crates/x/src/a/b/mod.rs", "a::b"),
            ("crates/x/src/lib.rs", "my_crate"),
        ] {
            m.file = PathBuf::from(file);
            let command = expand(&template, &m, 3);
            assert_eq!(
                command,
                [
                    "env",
                    "VOL=target-3",
                    "verify",
                    "-p",
                    "my-crate",
                    "--verify-module",
                    module,
                    "--fn=run"
                ],
                "{file}"
            );
        }
    }

    #[test]
    fn test_count_sums_across_cargo_targets() {
        let output = "test result: ok. 1 passed; 0 failed\n\
                      test result: ok. 0 passed; 0 failed\n";
        assert_eq!(passed_test_count(output), 1);
    }

    #[test]
    fn an_exec_mutant_verifies_its_own_module_and_others_the_package() {
        let project = tempfile::tempdir().unwrap();
        let src = project.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let write = |name: &str, text: &str| std::fs::write(src.join(name), text).unwrap();
        write("lib.rs", "#[path = \"b.rs\"]\nmod a;\n");
        write("b.rs", "verus! { fn run() {} }\n");
        write("stray.rs", "fn run() {}\n");
        let mut verification = VerificationConfig::default();
        let mut m = mutant(OracleKind::Verus);
        m.campaign = Campaign::Exec;
        m.package = "app".into();
        m.oracle.package = None;
        m.oracle.command = Vec::new();
        let of = |m: &Mutant, file: &str, verification: &VerificationConfig| {
            let mut m = m.clone();
            m.file = PathBuf::from("src").join(file);
            super::module_command(project.path(), &m, verification, 0).map(|(_, c)| c.join(" "))
        };
        assert_eq!(of(&m, "b.rs", &verification), None, "not configured");
        verification.exec_command = ["v", "{package}", "--verify-module", "{module}"]
            .map(String::from)
            .to_vec();
        let scoped = |file: &str| of(&m, file, &verification);
        assert_eq!(scoped("b.rs").unwrap(), "v app --verify-module a");
        assert_eq!(scoped("lib.rs").unwrap(), "v app --verify-root");
        assert_eq!(scoped("stray.rs"), None, "no `mod` names it");
        for operator in ["drop-requires", "vacuous-requires"] {
            let mut other = m.clone();
            other.operator = operator.into();
            assert_eq!(of(&other, "b.rs", &verification), None, "{operator}");
        }
        for campaign in [Campaign::Manual, Campaign::Planted, Campaign::Rust] {
            let mut other = m.clone();
            other.campaign = campaign;
            assert_eq!(of(&other, "b.rs", &verification), None);
        }
        let mut seen = m.clone();
        seen.needs_package = true;
        assert_eq!(
            of(&seen, "b.rs", &verification),
            None,
            "its module cannot judge it"
        );
        let mut own = m.clone();
        own.oracle.command = vec!["mine".into()];
        assert_eq!(of(&own, "b.rs", &verification), None);
    }

    #[test]
    fn a_probe_is_verified_in_the_module_that_holds_its_function() {
        let project = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let file = project.path().join("src").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write(
            "lib.rs",
            "pub mod open;\nmod dir;\nverus! { mod listed; }\n#[path = \"far.rs\"]\nmod near;\nmod held { mod deep; }\n",
        );
        for name in [
            "open.rs",
            "dir/mod.rs",
            "listed.rs",
            "far.rs",
            "held/deep.rs",
            "stray.rs",
        ] {
            write(name, "");
        }
        let at = |file: &str, inline: &[&str]| {
            let mut probe = mutant(OracleKind::Verus);
            probe.file = PathBuf::from("src").join(file);
            probe.inline = inline.iter().map(|&name| name.to_owned()).collect();
            super::probe_module(project.path(), &probe)
        };
        for (file, module) in [
            ("open.rs", "open"),
            ("dir/mod.rs", "dir"),
            ("listed.rs", "listed"),
            ("far.rs", "near"),
            ("held/deep.rs", "held::deep"),
            ("stray.rs", "stray"),
        ] {
            assert_eq!(at(file, &[]), module);
            assert_eq!(at(file, &["a", "b"]), format!("{module}::a::b"));
        }
        assert_eq!(at("lib.rs", &[]), "");
        assert_eq!(at("lib.rs", &["a"]), "a", "not the root");
        // By the path, for the commands no crate is read for.
        let mut m = mutant(OracleKind::Verus);
        m.file = "src/lib.rs".into();
        m.inline = vec!["a".into()];
        assert_eq!(super::expand(&["{module}".into()], &m, 0), ["a"]);
        m.file = "src/b/c.rs".into();
        assert_eq!(super::expand(&["{module}".into()], &m, 0), ["b::c::a"]);
    }

    #[test]
    fn a_command_answers_for_one_module_or_several() {
        let one = |command: &[&str]| {
            super::one_module_a_run(&VerificationConfig {
                vacuity_command: command.iter().map(|&part| part.to_owned()).collect(),
                ..VerificationConfig::default()
            })
        };
        assert!(!one(&["focus", "--verify-module", "{module}"]));
        assert!(!one(&["focus", "--verify-only-module", "{module}"]));
        assert!(!one(&["build", "-p", "{package}"]), "the whole package");
        assert!(one(&["focus", "--verify-module={module}"]));
        assert!(one(&["./verify", "{module}"]));
    }

    #[test]
    fn a_batch_names_each_module_once() {
        let template: Vec<String> = ["focus", "--", "--verify-module", "{module}"]
            .map(str::to_owned)
            .to_vec();
        let at = |module| super::scope_to_module(&template, module);
        assert_eq!(at("a::b"), ["focus", "--", "--verify-module", "a::b"]);
        assert_eq!(at(""), ["focus", "--", "--verify-root"]);
        let unscoped = vec!["build".to_owned()];
        assert_eq!(super::scope_to_module(&unscoped, ""), unscoped);
        // several files: the flag once per module, the root by its own flag
        let mut template = template;
        template.push("--time".into());
        let several = ["a", "", "b::c"].map(str::to_owned);
        assert_eq!(
            super::scope_to_modules(&template, &several),
            [
                "focus",
                "--",
                "--verify-module",
                "a",
                "--verify-root",
                "--verify-module",
                "b::c",
                "--time"
            ]
        );
        assert_eq!(super::scope_to_modules(&unscoped, &several), unscoped);
        // each module without those below it
        let alone = ["focus", "--verify-only-module", "{module}"].map(str::to_owned);
        assert_eq!(
            super::scope_to_modules(&alone, &several),
            [
                "focus",
                "--verify-only-module",
                "a",
                "--verify-root",
                "--verify-only-module",
                "b::c"
            ]
        );
    }

    fn vacuity_mutant() -> Mutant {
        let mut m = mutant(OracleKind::Verus);
        m.operator = crate::model::VACUITY_OPERATOR.into();
        m.file = "app/src/lib.rs".into();
        m.function = Some("lemma_x".into());
        m
    }

    /// A batch over one file: `lemma_a` (lines 3-6, probe at 5), `lemma_b`
    /// (lines 8-11, probe at 10) and `lemma_c` (lines 13-16, probe at 15).
    fn probe(function: &str, at_line: usize) -> (Mutant, usize, (usize, usize)) {
        let mut m = vacuity_mutant();
        m.function = Some(function.into());
        (m, at_line, (at_line - 2, at_line + 1))
    }

    fn verdict(p: &(Mutant, usize, (usize, usize)), out: &str) -> Outcome {
        super::classify_vacuity(&p.0, p.1, p.2, false, out).0
    }

    #[test]
    fn each_probe_of_a_batch_is_judged_by_the_errors_in_its_own_function() {
        let (a, b, c) = (
            probe("lemma_a", 5),
            probe("lemma_b", 10),
            probe("lemma_c", 15),
        );
        // a and c refused at their own assertion, b not: b's requires prove false.
        let out = "error: assertion failed\n --> app/src/lib.rs:5:15\n\
                   error: assertion failed\n --> src/lib.rs:15:15\n\
                   verification results:: 9 verified, 2 errors\n";
        assert_eq!(verdict(&a, out), Outcome::KilledByProof);
        assert_eq!(verdict(&b, out), Outcome::Vacuous);
        assert_eq!(verdict(&c, out), Outcome::KilledByProof);
        // the same verdicts as single runs
        let single_b = "verification results:: 5 verified, 0 errors\n";
        assert_eq!(verdict(&b, single_b), Outcome::Vacuous);
    }

    #[test]
    fn an_rlimit_makes_only_its_own_function_unknown() {
        let (a, b, c) = (
            probe("lemma_a", 5),
            probe("lemma_b", 10),
            probe("lemma_c", 15),
        );
        let out = "error: assertion failed\n --> app/src/lib.rs:5:15\n\
                   error: Resource limit (rlimit) exceeded\n --> app/src/lib.rs:8:1\n\
                   verification results:: 9 verified, 2 errors\n";
        assert_eq!(verdict(&a, out), Outcome::KilledByProof);
        assert_eq!(verdict(&b, out), Outcome::Timeout, "unknown, never a pass");
        assert_eq!(verdict(&c, out), Outcome::Vacuous, "c's verdict is its own");
        // 0.2026.12.27 writes the limit with a small letter
        let small = out.replace(
            "error: Resource limit (rlimit) exceeded",
            "error: function body check: resource limit (rlimit) exceeded; consider rerunning with `--profile` for more details",
        );
        assert_ne!(small, out);
        assert_eq!(verdict(&a, &small), Outcome::KilledByProof);
        assert_eq!(
            verdict(&b, &small),
            Outcome::Timeout,
            "unknown, never a pass"
        );
        assert_eq!(verdict(&c, &small), Outcome::Vacuous);
        // the whole run timing out leaves every probe unknown
        assert_eq!(
            super::classify_vacuity(&a.0, a.1, a.2, true, "").0,
            Outcome::Timeout
        );
    }

    /// The second answer counts only when it is a verdict.
    #[test]
    fn a_probe_asked_again_keeps_its_timeout_without_a_verdict() {
        let run = |outcome, diagnostic: &str| super::Execution {
            outcome,
            command: Vec::new(),
            returncode: Some(1),
            elapsed_seconds: 1.0,
            output: String::new(),
            diagnostic: Some(diagnostic.into()),
            kill: None,
        };
        let limit = || {
            run(
                Outcome::Timeout,
                "Resource limit (rlimit) exceeded at line 3",
            )
        };
        assert!(super::ran_into_rlimit(&limit()));
        assert!(!super::ran_into_rlimit(&run(
            Outcome::Timeout,
            "oracle timed out"
        )));
        for verdict in [Outcome::KilledByProof, Outcome::Vacuous] {
            let got = super::asked_again(limit(), run(verdict.clone(), "said"), "retry");
            assert_eq!(got.outcome, verdict);
            assert!(got.diagnostic.unwrap().starts_with("said (retry"));
        }
        for none in [
            Outcome::Timeout,
            Outcome::KilledElsewhere,
            Outcome::InfrastructureFailure,
        ] {
            let got = super::asked_again(limit(), run(none, "x"), "retry");
            assert_eq!((got.outcome, got.elapsed_seconds), (Outcome::Timeout, 2.0));
        }
    }

    #[test]
    fn another_error_in_the_function_or_no_results_is_never_a_verdict() {
        let a = probe("lemma_a", 5);
        let elsewhere = "error: postcondition not satisfied\n --> app/src/lib.rs:4:5\n\
                         verification results:: 3 verified, 1 errors\n";
        assert_eq!(verdict(&a, elsewhere), Outcome::KilledElsewhere);
        let other_file = "error: assertion failed\n --> app/src/other.rs:5:15\n\
                          verification results:: 3 verified, 1 errors\n";
        assert_eq!(
            verdict(&a, other_file),
            Outcome::Vacuous,
            "an error in another file is not a's"
        );
        let compile =
            "error[E0425]: cannot find value `x` in this scope\n --> app/src/lib.rs:7:3\n";
        assert_eq!(verdict(&a, compile), Outcome::InfrastructureFailure);
    }

    fn redundancy_fixture() -> (Mutant, crate::config::VerificationConfig) {
        let verification = crate::config::VerificationConfig {
            // Verifies every package except `bad`.
            command: vec![
                "sh".into(),
                "-c".into(),
                "if [ {package} = bad ]; then echo 'error: postcondition not satisfied'; exit 1; fi; \
                 echo 'verification results:: 1 verified, 0 errors'"
                    .into(),
            ],
            ..crate::config::VerificationConfig::default()
        };
        (mutant(OracleKind::Verus), verification)
    }

    #[test]
    fn redundancy_survives_only_if_every_package_verifies() {
        let (mutant, verification) = redundancy_fixture();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let all = ["a".to_string(), "b".to_string()];
        let (execution, ran) =
            super::execute_redundancy(dir.path(), &target, &mutant, &verification, 0, &all)
                .unwrap();
        assert_eq!(execution.outcome, Outcome::Redundant);
        assert_eq!(ran, all);
        let breaking = ["a".to_string(), "bad".to_string(), "never".to_string()];
        let (execution, ran) =
            super::execute_redundancy(dir.path(), &target, &mutant, &verification, 0, &breaking)
                .unwrap();
        assert_eq!(execution.outcome, Outcome::KilledByProof);
        assert_eq!(ran, ["a", "bad"], "stops at the first failing package");
    }

    #[test]
    fn a_failing_baseline_keeps_its_whole_output_and_quotes_the_first_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("baseline.log");
        // Errors first, then more notes than the quoted excerpt holds.
        let script = "echo 'warning: unused'; echo 'error: assertion failed'; \
                      echo ' --> src/lib.rs:3:5'; i=0; while [ $i -lt 600 ]; do \
                      echo 'note: automatically chose triggers'; i=$((i+1)); done; exit 101";
        let command = ["sh", "-c", script].map(String::from);
        let err = baseline(
            dir.path(),
            &dir.path().join("target"),
            &command,
            60,
            &OracleKind::Verus,
            None,
            &log,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("error: assertion failed\n --> src/lib.rs:3:5"),
            "{err}"
        );
        assert!(
            err.contains(&format!("full output: {}", log.display())),
            "{err}"
        );
        let saved = std::fs::read_to_string(&log).unwrap();
        assert!(saved.starts_with("warning: unused\nerror: assertion failed\n"));
        assert_eq!(
            saved.matches("note: automatically chose triggers").count(),
            600
        );

        // A passing baseline is logged too.
        let ok = [
            "sh",
            "-c",
            "echo 'verification results:: 3 verified, 0 errors'",
        ]
        .map(String::from);
        baseline(
            dir.path(),
            &dir.path().join("target"),
            &ok,
            60,
            &OracleKind::Verus,
            None,
            &log,
        )
        .unwrap();
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("3 verified"));
    }

    #[test]
    fn the_excerpt_starts_at_an_error_line_or_falls_back_to_the_tail() {
        assert_eq!(
            error_excerpt("note: a\nerror: b\nnote: c\n", 100),
            "error: b\nnote: c\n"
        );
        assert_eq!(error_excerpt("an error inside a line\nlast", 4), "last");
        assert_eq!(error_excerpt("error: ééé", 9), "error: é");
    }
}
