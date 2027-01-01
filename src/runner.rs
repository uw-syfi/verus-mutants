use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use walkdir::WalkDir;

use crate::baseline;
use crate::cargo;
use crate::compiled;
use crate::config;
use crate::discover;
use crate::edits;
use crate::inside;
use crate::materialize;
use crate::model::{
    Campaign, Class, CleanRun, Mutant, MutantResult, Outcome, PlainResult, PlainSummary,
    RunSummary, Verdict,
};
use crate::modules::Mounts;
use crate::oracle::{self, Build, Front};
use crate::parallel;
use crate::plain;
use crate::planted;
use crate::report;
use crate::rust;
use crate::slots::Slot;
use crate::suites::Suites;
use crate::together;
use crate::verdict::Finding;

/// Turns on the redundancy operators named by `--redundancy` or `--operator`.
fn enable_redundancy(loaded: &mut config::LoadedConfig, all: bool, selected: &[String]) {
    let operators = &mut loaded.config.operators;
    let wanted = |name: &str| all || selected.iter().any(|s| s == name);
    operators.drop_requires |= wanted("drop-requires");
    operators.drop_ensures |= wanted("drop-ensures");
    operators.dead_refusal |= wanted("dead-refusal");
    // Not part of `--redundancy`: a vacuous probe fails the run.
    operators.vacuous_requires |= selected.iter().any(|s| s == crate::model::VACUITY_OPERATOR);
    operators.unreached_branch |= selected.iter().any(|s| s == crate::model::BRANCH_OPERATOR);
}

/// Which campaigns discovery includes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// Automatic, manual and (with a prefix) planted mutants.
    #[default]
    All,
    ManualOnly,
    AutomaticOnly,
    PlantedOnly,
}

/// A `--feature-prefix` overrides `[planted_features] prefix`.
fn set_feature_prefix(
    loaded: &mut config::LoadedConfig,
    prefix: Option<&str>,
    selection: Selection,
) -> Result<()> {
    if let Some(prefix) = prefix {
        loaded.config.planted_features.prefix = Some(prefix.to_owned());
    }
    let prefix = loaded.config.planted_features.prefix.as_deref();
    anyhow::ensure!(
        prefix.is_none_or(|p| !p.is_empty()),
        "the prefix of planted controls must not be empty"
    );
    anyhow::ensure!(
        selection != Selection::PlantedOnly || prefix.is_some(),
        "--planted-only needs --feature-prefix or [planted_features] prefix"
    );
    Ok(())
}

pub struct ListOptions<'a> {
    pub manifest: &'a Path,
    pub json: bool,
    pub redundancy: bool,
    pub feature_prefix: Option<&'a str>,
    pub selected_packages: &'a [String],
    pub selection: Selection,
    /// `--none-new-inside`: refuse a planted control in the source that was not there at the merge base with this Git revision.
    pub none_new_inside: Option<&'a str>,
    /// `--together`: say which planted controls share a run.
    pub together: bool,
    /// `--planted-profile`: the profile of the run that `together` speaks of.
    pub planted_profile: Option<&'a str>,
}

pub fn list(options: ListOptions<'_>) -> Result<()> {
    let ListOptions {
        manifest,
        json,
        redundancy,
        feature_prefix,
        selected_packages,
        selection,
        none_new_inside,
        together,
        planted_profile,
    } = options;
    let mut loaded = config::load(manifest)?;
    enable_redundancy(&mut loaded, redundancy, &[]);
    set_feature_prefix(&mut loaded, feature_prefix, selection)?;
    if let Some(name) = planted_profile {
        loaded.config.planted_features.select_profile(name)?;
    }
    if together {
        can_share(&loaded.config)?;
    }
    let mut mutants = discover_since(&loaded, selection, none_new_inside, None, &[])?;
    check_before_reveals(&loaded)?;
    retain_packages(&mut mutants, &loaded.root, selected_packages)?;
    let mut turns = BTreeMap::new();
    if together {
        let (packages, _) = sharing(&loaded.root, mutants.clone(), &loaded.config);
        for (turn, controls) in packages
            .values()
            .flat_map(|shared| shared.iter().enumerate())
        {
            turns.extend(controls.iter().map(|(_, c)| (c.id.clone(), turn + 1)));
        }
    }
    report::print_list(&mutants, json, &turns)
}

/// Keeps the mutants of `selected` packages (all when empty). Every name must
/// be a workspace package: a misspelled package must not select nothing and
/// pass.
fn retain_packages(mutants: &mut Vec<Mutant>, root: &Path, selected: &[String]) -> Result<()> {
    if selected.is_empty() {
        return Ok(());
    }
    let known: BTreeSet<String> = cargo::workspace_packages(root)?
        .into_iter()
        .map(|package| package.name)
        .collect();
    let unknown: Vec<_> = selected
        .iter()
        .filter(|name| !known.contains(*name))
        .collect();
    anyhow::ensure!(unknown.is_empty(), "not workspace packages: {unknown:?}");
    mutants.retain(|mutant| selected.contains(&mutant.package));
    Ok(())
}

/// `compile`: the controls kept outside the source, of `selected` packages (all when empty) and `ids` (all when empty).
/// `answered`: the file that gets each one's id as soon as it is judged. `front`: who reads the planted code. `build_seconds`: the time of
/// each build, in place of the configured one.
pub fn compile(
    manifest: &Path,
    selected: &[String],
    ids: &[String],
    front: Front,
    answered: Option<&Path>,
    build_seconds: Option<u64>,
) -> Result<()> {
    let started = Instant::now();
    let mut loaded = config::load(manifest)?;
    set_feature_prefix(&mut loaded, None, Selection::PlantedOnly)?;
    // Named controls are found and judged alone, as `run` does it: `list` answers for the others.
    let named: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let only = (!named.is_empty()).then_some(&named);
    let mut controls = discover_since(&loaded, Selection::PlantedOnly, None, only, &[])?;
    let outside: BTreeSet<&String> = controls
        .iter()
        .filter(|c| !c.edits.is_empty())
        .map(|c| &c.id)
        .collect();
    let wrong: Vec<_> = ids.iter().filter(|id| !outside.contains(id)).collect();
    anyhow::ensure!(
        wrong.is_empty(),
        "no controls kept outside the source: {wrong:?}"
    );
    controls.retain(|c| !c.edits.is_empty());
    // In the order in which the caller names them: what it cares for most is answered first.
    controls.sort_by_key(|c| ids.iter().position(|id| *id == c.id));
    retain_packages(&mut controls, &loaded.root, selected)?;
    let target = cargo::target_directory(&loaded.root)?;
    let unverified = cargo::unverified(&loaded.root)?;
    let packages = cargo::workspace_packages(&loaded.root)?;
    let timeout = build_seconds.unwrap_or(loaded.config.verification.timeout_seconds);
    let mut said = match answered {
        None => None,
        Some(file) => {
            Some(fs::File::create(file).with_context(|| format!("creating {}", file.display()))?)
        }
    };
    let report = compiled::check(
        &loaded.root,
        &target,
        &packages,
        &controls,
        &unverified,
        Build {
            front,
            timeout_seconds: timeout,
        },
        &mut |control| {
            if let Some(file) = &mut said {
                writeln!(file, "{}", control.id)?;
            }
            Ok(())
        },
    )?;
    for (id, why) in &report.broken {
        println!("\n{id}: {why}");
    }
    let by = match front {
        Front::Plain => "plain cargo",
        Front::Ghost => "Verus without its proofs",
    };
    println!(
        "\n{by}: {} of {} control(s) kept outside the source broken ({} refused by the compiler, {} package(s), \
         {} build(s), {:.1} s)",
        report.broken.len(),
        report.controls,
        report.by_compiler,
        report.packages,
        report.runs,
        started.elapsed().as_secs_f64()
    );
    anyhow::ensure!(
        report.broken.is_empty(),
        "{} control(s) are broken under {by}",
        report.broken.len()
    );
    anyhow::ensure!(
        report.unread.is_empty(),
        "{} control(s) were not read, for their build did not end in its time: {}",
        report.unread.len(),
        report.unread.join(" ")
    );
    Ok(())
}

pub struct RunOptions<'a> {
    pub manifest: &'a Path,
    pub json: bool,
    pub redundancy: bool,
    pub selection: Selection,
    pub feature_prefix: Option<&'a str>,
    pub selected_packages: &'a [String],
    pub fail_fast: bool,
    pub limit: Option<usize>,
    /// `--shard K/N`, K from 1: of the selection after the limits, every N-th mutant.
    pub shard: Option<(usize, usize)>,
    pub selected_ids: &'a [String],
    pub selected_operators: &'a [String],
    pub limit_per_operator: Option<usize>,
    pub exhaustive_operators: &'a [String],
    pub minimum_kill_rate: Option<f64>,
    pub zero_survivor_operators: &'a [String],
    pub in_diff: Option<&'a str>,
    pub selected_files: &'a [PathBuf],
    pub baseline: Option<&'a Path>,
    pub jobs: usize,
    /// `--planted-profile`: the planted controls' commands from
    /// `[planted_features.profiles.NAME]`.
    pub planted_profile: Option<&'a str>,
    /// `--baseline-only`: the baseline of each selected package's planted controls, and no control.
    pub baseline_only: bool,
    /// `--together`: planted controls that may share a Verus run do.
    pub together: bool,
    /// `--worker-root`: where each worker keeps its source copy and target directory across runs.
    pub worker_root: Option<&'a Path>,
    /// Fail when a clean run does not say what it verified.
    pub verified_baselines: bool,
    /// `--clean-proved`: packages whose clean code was proved elsewhere, and where.
    pub clean_proved: &'a [(String, String)],
    /// Say how many mutants the selection has, and nothing more.
    pub select_only: bool,
}

/// `--shard`'s value: `K/N` with 1 <= K <= N.
pub fn parse_shard(text: &str) -> Result<(usize, usize), String> {
    text.split_once('/')
        .and_then(|(shard, of)| Some((shard.parse().ok()?, of.parse().ok()?)))
        .filter(|&(shard, of)| 1 <= shard && shard <= of)
        .ok_or_else(|| format!("{text}: expected K/N with 1 <= K <= N"))
}

/// Every `of`-th mutant, from the `shard`-th (from 1) on.
fn in_shard<T>(mutants: Vec<T>, shard: usize, of: usize) -> Vec<T> {
    mutants.into_iter().skip(shard - 1).step_by(of).collect()
}

/// Why a campaign that ran does not pass, with the exit status that says so. Every other error exits with 1.
#[derive(Debug)]
pub struct Failed {
    pub code: u8,
    why: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Failed {}

impl Failed {
    /// The exit status of a campaign whose worst answer is of `class`. 2 is that of a wrong argument.
    fn by(class: Class, why: String) -> anyhow::Error {
        let code = match class {
            Class::RefusedByProof
            | Class::RefusedByTest
            | Class::RefusedByPolicy
            | Class::RefusedByCompiler
            | Class::Redundant
            | Class::NotInBuild
            | Class::Survived => 3,
            Class::RefusedElsewhere => 4,
            Class::Vacuous | Class::Unreached => 5,
            Class::Invalid => 6,
            Class::Inconclusive => 7,
            Class::Crashed => 8,
            Class::Incomplete => 9,
            Class::UnknownDiagnostic => 10,
            Class::ToolFailure => 11,
        };
        Failed { code, why }.into()
    }

    /// The clean source did not verify, so nothing was asked or nothing counts.
    fn baseline(why: anyhow::Error) -> anyhow::Error {
        Failed {
            code: 12,
            why: format!("{why:#}"),
        }
        .into()
    }
}

/// `Err` where a result is no answer, or a finding by itself: by the first of these that there is. Any of them fails a run.
fn unanswered(results: &[MutantResult]) -> Result<()> {
    let named = |class: Class| -> Vec<&str> {
        let of = results.iter().filter(|r| r.verdict == Some(class));
        // An automatic edit that does not compile is common and no fault of the project's; one that a person wrote is.
        let of = of.filter(|r| {
            class != Class::Invalid
                || r.outcome != Outcome::Invalid
                || r.mutant.campaign == Campaign::Manual
        });
        of.map(|r| r.mutant.id.as_str()).collect()
    };
    for (class, why) in [
        (
            Class::Crashed,
            "one or more mutation oracles failed for infrastructure reasons: the verifier died",
        ),
        (
            Class::Incomplete,
            "one or more mutation oracles failed for infrastructure reasons: a run was cut off, or verified nothing",
        ),
        (
            Class::UnknownDiagnostic,
            "one or more mutation oracles failed for infrastructure reasons: Verus printed an error this tool does not know",
        ),
        (
            Class::ToolFailure,
            "one or more mutation oracles failed for infrastructure reasons: the command failed",
        ),
        (Class::Inconclusive, "one or more mutants timed out"),
        (
            Class::Invalid,
            "one or more curated mutants do not compile, so no proof was asked",
        ),
        (
            Class::RefusedElsewhere,
            "one or more planted controls or vacuity probes were refused away from their expected site",
        ),
        (
            Class::Vacuous,
            "one or more functions have requires that prove false (vacuous)",
        ),
        (
            Class::Unreached,
            "nothing reaches one or more branches, so what is proved there is proved of nothing",
        ),
    ] {
        let ids = named(class);
        if let [first, ..] = ids[..] {
            return Err(Failed::by(
                class,
                format!("{why} ({}, the first {first})", ids.len()),
            ));
        }
    }
    Ok(())
}

/// The results of a worker, and its clean runs.
type Worked = (Vec<MutantResult>, Vec<CleanRun>);

/// The clean runs of the planted controls so far, and whether each has to say that it verified.
struct Clean<'a> {
    runs: &'a mut Vec<CleanRun>,
    must_verify: bool,
}

fn unverified(clean: &CleanRun) -> String {
    format!(
        "--require-verified-baselines: the baseline of {} passed without a `verification results::` line, so it did not say \
         that the clean source verifies: {}",
        clean.package,
        clean.command.join(" ")
    )
}

/// The result of `mutant`, whose run was `execution`.
fn result(mutant: Mutant, execution: oracle::Execution, log: PathBuf) -> MutantResult {
    MutantResult {
        mutant,
        outcome: execution.outcome,
        verdict: Some(execution.class),
        evidence: execution.evidence,
        command: execution.command,
        returncode: execution.returncode,
        elapsed_seconds: execution.elapsed_seconds,
        diagnostic: execution.diagnostic,
        kill: execution.kill,
        verified_packages: Vec::new(),
        verified: None,
        log,
    }
}

pub fn run(options: RunOptions<'_>) -> Result<()> {
    let RunOptions {
        manifest,
        json,
        redundancy,
        selection,
        feature_prefix,
        selected_packages,
        fail_fast,
        limit,
        shard,
        selected_ids,
        selected_operators,
        limit_per_operator,
        exhaustive_operators,
        minimum_kill_rate,
        zero_survivor_operators,
        in_diff,
        selected_files,
        baseline,
        jobs,
        planted_profile,
        baseline_only,
        together,
        worker_root,
        verified_baselines,
        clean_proved,
        select_only,
    } = options;
    anyhow::ensure!(jobs > 0, "--jobs must be greater than zero");
    anyhow::ensure!(
        jobs == 1 || !fail_fast,
        "--fail-fast is supported only with --jobs 1"
    );
    if let Some(rate) = minimum_kill_rate {
        anyhow::ensure!(
            (0.0..=1.0).contains(&rate),
            "--minimum-kill-rate must be between 0 and 1"
        );
    }
    let mut loaded = config::load(manifest)?;
    enable_redundancy(&mut loaded, redundancy, selected_operators);
    set_feature_prefix(&mut loaded, feature_prefix, selection)?;
    if let Some(name) = planted_profile {
        loaded.config.planted_features.select_profile(name)?;
    }
    if together {
        can_share(&loaded.config)?;
    }
    loaded.config.verification.clean_proved = clean_proved.iter().cloned().collect();
    let root = &loaded.root;
    if !baseline_only && !select_only {
        // The verdicts of an earlier run must not stand there as those of this one, should it end before it has any.
        report::forget(root)?;
    }
    let accepted = baseline.map(baseline::load).transpose()?;
    // A run that names its planted controls is one part of a listed whole: it asks nothing about the others.
    let named: BTreeSet<&str> = selected_ids.iter().map(String::as_str).collect();
    let only = (selection == Selection::PlantedOnly && !named.is_empty()).then_some(&named);
    // The vacuity probes of some files are a question about these files alone: no other is read. In a workspace of 4,600
    // files the search took a minute of each run, however few it was asked about.
    let probes_of_files = selection == Selection::AutomaticOnly
        && !selected_files.is_empty()
        && matches!(selected_operators, [one] if one == crate::model::VACUITY_OPERATOR);
    let mut mutants = if probes_of_files {
        let files: BTreeSet<PathBuf> = selected_files.iter().cloned().collect();
        let packages = cargo::workspace_packages(root)?;
        let mut probes = discover::vacuity_probes(root, &packages, &loaded.config, &files)?;
        if !select_only {
            check_before_reveals(&loaded)?; // a stale entry stops this run as it stops one over all files
            let listed = &loaded.config.verification.vacuity_before_reveals;
            let of_these = |entry: &&String| {
                let file = entry.split_once("::").map(|(file, _)| Path::new(file));
                file.is_some_and(|file| files.contains(file))
            };
            let mine: Vec<String> = listed.iter().filter(of_these).cloned().collect();
            ask_before_reveals(root, &mut probes, &mine)?;
        }
        probes
    } else {
        discover_since(&loaded, selection, None, only, selected_packages)?
    };
    // An operator is known if it finds a mutant anywhere in the workspace: a selected package
    // or file where it finds none is an empty selection, not a misspelt operator.
    let mut known_operators: BTreeSet<String> =
        mutants.iter().map(|m| m.operator.clone()).collect();
    if probes_of_files {
        known_operators.insert(crate::model::VACUITY_OPERATOR.to_owned());
    }
    retain_packages(&mut mutants, root, selected_packages)?;
    let discovered = mutants.clone();
    if !selected_ids.is_empty() {
        let selected: BTreeSet<_> = selected_ids.iter().collect();
        mutants.retain(|mutant| selected.contains(&mutant.id));
        let found: BTreeSet<_> = mutants.iter().map(|mutant| &mutant.id).collect();
        let missing: Vec<_> = selected.difference(&found).collect();
        anyhow::ensure!(
            missing.is_empty(),
            "selected mutant IDs were not found: {missing:?}"
        );
    }
    if !selected_operators.is_empty() {
        let selected: BTreeSet<_> = selected_operators.iter().collect();
        mutants.retain(|mutant| selected.contains(&mutant.operator));
        // The packages were read alone: whether another has the operator is asked when they have not.
        if !selected_packages.is_empty()
            && !selected
                .iter()
                .all(|operator| known_operators.contains(*operator))
        {
            let everywhere = discover_since(&loaded, selection, None, only, &[])?;
            known_operators.extend(everywhere.into_iter().map(|m| m.operator));
        }
        let found: BTreeSet<_> = known_operators.iter().collect();
        let missing: Vec<_> = selected.difference(&found).collect();
        anyhow::ensure!(
            missing.is_empty(),
            "selected automatic operators were not found: {missing:?}"
        );
    }
    // A selection (a diff, files or packages) that holds no mutable code is not a failure; only
    // a whole-workspace run that discovers nothing is.
    let scoped = in_diff.is_some() || !selected_files.is_empty() || !selected_packages.is_empty();
    if let Some(reference) = in_diff {
        let changed = changed_files_since(root, reference)?;
        retain_in_scope(&mut mutants, root, &changed, exhaustive_operators)?;
        // A vacuity probe asks about one function's requires, so a diff selects the probes of the
        // functions it adds or changes, not every function of a changed file.
        if mutants.iter().any(Mutant::is_probe) {
            let lines = changed_lines_since(root, reference)?;
            retain_changed_functions(&mut mutants, root, &lines)?;
        }
    }
    if !selected_files.is_empty() {
        let selected: BTreeSet<PathBuf> = selected_files.iter().cloned().collect();
        retain_in_scope(&mut mutants, root, &selected, exhaustive_operators)?;
    }
    if let Some(per_operator) = limit_per_operator {
        let exhaustive: BTreeSet<_> = exhaustive_operators.iter().collect();
        let mut retained = BTreeMap::new();
        mutants.retain(|mutant| {
            if exhaustive.contains(&mutant.operator) {
                return true;
            }
            let count = retained
                .entry((mutant.package.clone(), mutant.operator.clone()))
                .or_insert(0usize);
            if *count >= per_operator {
                false
            } else {
                *count += 1;
                true
            }
        });
    }
    if let Some(limit) = limit {
        mutants.truncate(limit);
    }
    if baseline_only {
        // A package without a control has no baseline to run: it must not pass for one that was verified.
        let having: BTreeSet<_> = mutants.iter().map(|mutant| &mutant.package).collect();
        let without: Vec<_> = selected_packages
            .iter()
            .filter(|package| !having.contains(package))
            .collect();
        anyhow::ensure!(
            without.is_empty(),
            "--baseline-only: no planted control in {without:?}"
        );
        return planted_baselines(root, &mutants, &loaded.config, verified_baselines);
    }
    if mutants.is_empty() && scoped {
        // A change that touches no mutable code is not a failure.
        println!("no mutants in the selected packages, files or diff");
        return Ok(());
    }
    anyhow::ensure!(!mutants.is_empty(), "no mutants discovered");
    if let Some((shard, of)) = shard {
        mutants = in_shard(mutants, shard, of);
        if mutants.is_empty() {
            println!("no mutants in shard {shard}/{of}");
            return Ok(());
        }
    }
    if select_only {
        println!("{} mutant(s) selected, none run", mutants.len());
        return Ok(());
    }
    let digest = source_digest(root)?;
    let mut baselines = Vec::new();
    let log_root = root.join("target/verus-mutants/logs");
    fs::create_dir_all(&log_root)?;
    let (planted_mutants, mutants): (Vec<_>, Vec<_>) =
        mutants.into_iter().partition(Mutant::is_planted);
    let clean = Clean {
        runs: &mut baselines,
        must_verify: verified_baselines,
    };
    let mut results = execute_planted(
        root,
        planted_mutants,
        &loaded.config,
        fail_fast,
        together,
        clean,
    )?;
    let stopped = fail_fast && results.iter().any(stops_fail_fast);
    let mutants = if stopped { Vec::new() } else { mutants };
    let dependents = dependents_of(&mutants, root)?;
    let place = WorkerPlace::of(worker_root, &mutants, root)?;
    let scoped = |mutant: &Mutant| {
        oracle::shares_a_run(&loaded.config.verification, &root.join(&mutant.file))
    };
    let apart = oracle::one_module_a_run(&loaded.config.verification);
    let units = work_units(mutants, apart, scoped);
    let worker_count = jobs.min(units.len());
    let mut assignments: Vec<Vec<Vec<Mutant>>> = vec![Vec::new(); worker_count];
    for (index, unit) in units.into_iter().enumerate() {
        assignments[index % worker_count].push(unit);
    }
    let (more, clean) = if worker_count == 0 {
        (Vec::new(), Vec::new())
    } else if worker_count == 1 {
        execute_worker(
            0,
            root,
            assignments.pop().expect("one worker assignment"),
            &loaded.config.verification,
            &dependents,
            &place,
            fail_fast,
        )?
    } else {
        std::thread::scope(|scope| -> Result<Worked> {
            let mut handles = Vec::new();
            for (worker, assignment) in assignments.into_iter().enumerate() {
                let verification = &loaded.config.verification;
                let dependents = &dependents;
                let place = &place;
                handles.push(scope.spawn(move || {
                    execute_worker(
                        worker,
                        root,
                        assignment,
                        verification,
                        dependents,
                        place,
                        false,
                    )
                }));
            }
            let mut combined = Worked::default();
            for handle in handles {
                let (results, clean) = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("mutation worker panicked"))??;
                combined.0.extend(results);
                combined.1.extend(clean);
            }
            Ok(combined)
        })?
    };
    results.extend(more);
    baselines.extend(clean);
    if verified_baselines {
        let unsaid = baselines.iter().find(|clean| clean.verified.is_none());
        if let Some(clean) = unsaid {
            return Err(Failed::baseline(anyhow::anyhow!(unverified(clean))));
        }
    }
    results.sort_by(|left, right| left.mutant.id.cmp(&right.mutant.id));
    let summary = RunSummary {
        schema_version: 1,
        verdict_rule: crate::model::VERDICT_RULE,
        baselines,
        source_digest: digest,
        results,
    };
    report::publish(root, &summary, json)?;
    unanswered(&summary.results)?;
    let killed = summary
        .results
        .iter()
        .filter(|result| {
            matches!(
                result.outcome,
                Outcome::KilledByProof
                    | Outcome::KilledByTest
                    | Outcome::KilledByPolicy
                    | Outcome::KilledByCompiler
            )
        })
        .count();
    let verdict = accepted
        .as_ref()
        .map(|entries| baseline::evaluate(entries, &discovered, &summary.results));
    let accepted_ids: BTreeSet<&str> = match (&accepted, &verdict) {
        (Some(entries), Some(_)) => summary
            .results
            .iter()
            .filter(|result| {
                result.outcome == Outcome::Survived
                    && entries.iter().any(|entry| entry.matches(&result.mutant))
            })
            .map(|result| result.mutant.id.as_str())
            .collect(),
        _ => BTreeSet::new(),
    };
    let survived = summary
        .results
        .iter()
        .filter(|result| {
            result.outcome == Outcome::Survived && !accepted_ids.contains(result.mutant.id.as_str())
        })
        .count();
    let required: BTreeSet<_> = zero_survivor_operators.iter().collect();
    let observed_operators: BTreeSet<_> = summary
        .results
        .iter()
        .map(|result| &result.mutant.operator)
        .collect();
    let missing_required: Vec<_> = required.difference(&observed_operators).collect();
    anyhow::ensure!(
        missing_required.is_empty(),
        "required zero-survivor operators were not selected: {missing_required:?}"
    );
    let critical_survivors: Vec<_> = summary
        .results
        .iter()
        .filter(|result| {
            result.outcome == Outcome::Survived
                && required.contains(&result.mutant.operator)
                && !accepted_ids.contains(result.mutant.id.as_str())
        })
        .map(|result| result.mutant.id.as_str())
        .collect();
    if !critical_survivors.is_empty() {
        return Err(Failed::by(
            Class::Survived,
            format!("required operators have surviving mutants: {critical_survivors:?}"),
        ));
    }
    if let Some(verdict) = &verdict {
        report_baseline(verdict);
        if !verdict.is_clean() {
            let why = format!(
                "baseline check failed: {} new survivors, {} entries no longer survive, {} entries no longer exist",
                verdict.unlisted.len(),
                verdict.no_longer_surviving.len(),
                verdict.no_longer_exist.len()
            );
            return Err(Failed::by(Class::Survived, why));
        }
    }
    if let Some(required) = minimum_kill_rate {
        let observed = if killed + survived == 0 {
            1.0
        } else {
            killed as f64 / (killed + survived) as f64
        };
        if observed < required {
            let why = format!("mutation kill rate {observed:.3} is below required {required:.3}");
            return Err(Failed::by(Class::Survived, why));
        }
    } else if survived > 0 && verdict.is_none() {
        return Err(Failed::by(
            Class::Survived,
            "one or more mutants survived".into(),
        ));
    }
    Ok(())
}

pub struct PlainOptions<'a> {
    pub manifest: &'a Path,
    /// Print the plan as JSON and run nothing.
    pub list: bool,
    /// Reports of a run's jobs to print as one; runs nothing.
    pub merge: &'a [PathBuf],
    pub seed: &'a str,
    /// Only this group's edits.
    pub group: Option<&'a str>,
    /// The number of edits of the whole run, instead of the config's.
    pub edits: Option<usize>,
    pub shard: Option<(usize, usize)>,
    /// Start no edit that could end later than this many seconds from now.
    pub deadline_seconds: Option<u64>,
    pub worker_root: Option<&'a Path>,
}

/// The `plain` campaign: edits of code outside `verus!`, judged by test suites. A report: a survivor, an edit that did
/// not compile and one that timed out do not fail it. What fails it is a run that could not judge: a stale config, a
/// suite that does not pass on the clean tree, or edits none of which had its tests run though there was time.
pub fn plain(options: PlainOptions<'_>) -> Result<()> {
    let started = Instant::now();
    if !options.merge.is_empty() {
        println!("{}", report::plain(&merged(options.merge)?));
        return Ok(());
    }
    let mut loaded = config::load(options.manifest)?;
    let mut config = loaded
        .config
        .plain_code
        .take()
        .context("the mutation config has no [plain_code]")?;
    config.edits = options.edits.unwrap_or(config.edits);
    let root = &loaded.root;
    let packages = cargo::workspace_packages(root)?;
    let mut plan = plain::plan(
        root,
        &packages,
        &config,
        &loaded.config.operators,
        options.seed,
    )?;
    if let Some(name) = options.group {
        plan.groups.retain(|group| group.name == name);
        anyhow::ensure!(!plan.groups.is_empty(), "[plain_code] has no group {name}");
    }
    let mut summary = PlainSummary {
        schema_version: 1,
        seed: options.seed.to_owned(),
        possible: plan
            .groups
            .iter()
            .map(|group| (group.name.clone(), group.possible))
            .collect(),
        unnamed: plan.unnamed,
        unmounted: plan.unmounted,
        left_out: plan.left_out,
        empty: plan.empty,
        results: Vec::new(),
    };
    if let Some((shard, of)) = options.shard {
        for group in &mut plan.groups {
            group.edits = in_shard(std::mem::take(&mut group.edits), shard, of);
        }
    }
    if options.list {
        let edits: Vec<_> = plan.groups.iter().flat_map(|group| &group.edits).collect();
        println!("{}", serde_json::to_string_pretty(&edits)?);
        eprint!("{}", report::plain_files(&summary));
        return Ok(());
    }

    let output = root.join("target/verus-mutants");
    let logs = output.join("logs");
    fs::create_dir_all(&logs)?;
    let sandbox = TempDir::new().context("creating the sandbox")?;
    let base = options.worker_root.unwrap_or(sandbox.path()).join("plain");
    let (source, target) = (base.join("source"), base.join("target"));
    materialize::sync_project(root, &source)?;
    let until = options
        .deadline_seconds
        .map(|seconds| started + Duration::from_secs(seconds));
    let publish = |summary: &PlainSummary| -> Result<()> {
        fs::write(
            output.join("plain.json"),
            serde_json::to_string_pretty(summary)?,
        )?;
        fs::write(output.join("plain.md"), report::plain(summary))?;
        Ok(())
    };
    publish(&summary)?;
    let mut out_of_time = false;
    for group in plan
        .groups
        .into_iter()
        .filter(|group| !group.edits.is_empty())
    {
        let suites = Suites::new(
            &source,
            &target,
            &logs,
            &group.suites,
            &config.suites,
            until,
        )?;
        let mut longest = Duration::ZERO;
        for edit in group.edits {
            let begun = Instant::now();
            let in_time = until.is_none_or(|until| begun + longest < until);
            let result = match &suites {
                Some(suites) if in_time => suites.judge(edit, until)?,
                _ => {
                    out_of_time = true;
                    PlainResult {
                        edit,
                        verdict: Verdict::NotRun,
                        ran: Vec::new(),
                        why: Some("the run was out of time".into()),
                    }
                }
            };
            longest = longest.max(begun.elapsed());
            eprintln!(
                "{}:{} {}: {:?} ({:.0} s)",
                result.edit.mutant.file.display(),
                result.edit.line,
                result.edit.mutant.operator,
                result.verdict,
                begun.elapsed().as_secs_f64()
            );
            summary.results.push(result);
            // After every edit, so a job that is cut keeps what it learned.
            publish(&summary)?;
        }
    }
    println!("{}", report::plain(&summary));
    anyhow::ensure!(
        summary.results.is_empty()
            || out_of_time
            || summary
                .results
                .iter()
                .any(|result| result.verdict != Verdict::NotRun),
        "no edit had its tests run"
    );
    Ok(())
}

/// The parts of one run as one summary; parts of different seeds are refused.
fn merged(files: &[PathBuf]) -> Result<PlainSummary> {
    let mut whole: Option<PlainSummary> = None;
    for file in files {
        let text =
            fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
        let part: PlainSummary =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let Some(whole) = &mut whole else {
            whole = Some(part);
            continue;
        };
        anyhow::ensure!(
            whole.seed == part.seed,
            "{}: seed {}, not {}: a part of another run",
            file.display(),
            part.seed,
            whole.seed
        );
        whole.possible.extend(part.possible);
        whole.results.extend(part.results);
    }
    whole.context("no report to merge")
}

fn report_baseline(verdict: &baseline::Verdict) {
    println!("\nbaseline: {} accepted survivors", verdict.accepted);
    for result in &verdict.unlisted {
        println!(
            "  NEW survivor {} in {}; add to the baseline if intended:\n{}",
            result.mutant.id,
            result.mutant.file.display(),
            baseline::suggest(result)
        );
    }
    for entry in &verdict.no_longer_surviving {
        println!(
            "  STALE (no longer survives, remove it): {} {}::{} -> {:?}",
            entry.operator,
            entry.file.display(),
            entry.function.as_deref().unwrap_or("<none>"),
            entry.replacement
        );
    }
    for entry in &verdict.no_longer_exist {
        println!(
            "  GONE (matches no mutant, remove or update it): {} {}::{} -> {:?}",
            entry.operator,
            entry.file.display(),
            entry.function.as_deref().unwrap_or("<none>"),
            entry.replacement
        );
    }
}

/// The most files one vacuity run takes. A run says nothing before it ends, so
/// a run of everything would lose everything to a deadline.
const FILES_A_RUN: usize = 16;

/// The mutants in the units a worker takes whole. Every vacuity probe of one
/// file is in one unit, and so are the files of one package that `scoped`
/// accepts, up to `FILES_A_RUN`: one Verus run verifies all their modules, so
/// the package is read once. With `apart`, a run answers for one module only, and
/// a file's probes part by the inline module they are in. Every other mutant is
/// its own unit.
fn work_units(
    mutants: Vec<Mutant>,
    apart: bool,
    scoped: impl Fn(&Mutant) -> bool,
) -> Vec<Vec<Mutant>> {
    let mut units: Vec<Vec<Mutant>> = Vec::new();
    let mut unit_of: BTreeMap<(String, String, PathBuf, Vec<String>), usize> = BTreeMap::new();
    // Package and operator: the unit, and that unit's files. An assertion at a function's entry hides those in its branches.
    let mut open: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    for mutant in mutants {
        if !mutant.is_probe() {
            units.push(vec![mutant]);
            continue;
        }
        let inline = if apart {
            mutant.inline.clone()
        } else {
            Vec::new()
        };
        let kind = (mutant.package.clone(), mutant.operator.clone());
        let (package, operator) = kind.clone();
        let key = (package, operator, mutant.file.clone(), inline);
        if let Some(&unit) = unit_of.get(&key) {
            units[unit].push(mutant);
            continue;
        }
        let shares = scoped(&mutant);
        match open.get_mut(&kind).filter(|_| shares) {
            Some((unit, files)) if *files < FILES_A_RUN => {
                *files += 1;
                unit_of.insert(key, *unit);
                units[*unit].push(mutant);
            }
            _ => {
                unit_of.insert(key, units.len());
                if shares {
                    open.insert(kind, (units.len(), 1));
                }
                units.push(vec![mutant]);
            }
        }
    }
    units
}

/// Applies every probe of `batch` (one package's files, or one file) at once,
/// runs one verification and restores the files. One result per probe. A run of
/// several files that gives no verdict at all is repeated file by file. The
/// probes the solver's limit stopped get one more run ([`ask_again`]).
fn execute_vacuity_batch(
    worker: usize,
    root: &Path,
    source: &Path,
    target: &Path,
    mut batch: Vec<Mutant>,
    verification: &config::VerificationConfig,
) -> Result<Vec<MutantResult>> {
    batch.sort_by(|a, b| (&a.file, a.start).cmp(&(&b.file, b.start)));
    let mut texts: BTreeMap<PathBuf, String> = BTreeMap::new();
    for probe in &batch {
        if !texts.contains_key(&probe.file) {
            let path = source.join(&probe.file);
            let text = fs::read_to_string(&path)
                .with_context(|| format!("reading {} before the vacuity probes", path.display()))?;
            texts.insert(probe.file.clone(), text);
        }
    }
    if texts.len() > 1 {
        eprintln!(
            "worker {worker} vacuity run: {} probe(s) in {} files of {}",
            batch.len(),
            texts.len(),
            batch[0].package
        );
    }
    let template = oracle::vacuity_template(verification);
    let run = |probes: &[Mutant], template: &[String]| -> Result<Vec<oracle::Execution>> {
        let mut probed: BTreeMap<&Path, String> = BTreeMap::new();
        // Later probes first, so an earlier one's range still holds.
        for probe in probes.iter().rev() {
            let text = probed
                .entry(&probe.file)
                .or_insert_with(|| texts[&probe.file].clone());
            anyhow::ensure!(
                text.get(probe.start..probe.end) == Some(probe.original.as_str()),
                "vacuity probe {} no longer matches {}",
                probe.id,
                probe.file.display()
            );
            text.replace_range(probe.start..probe.end, &probe.replacement);
        }
        let mut written = Ok(());
        for (file, text) in &probed {
            written = written.and(fs::write(source.join(file), text));
        }
        let executions = written.map_err(anyhow::Error::from).and_then(|()| {
            oracle::execute_vacuity_batch(
                source,
                target,
                probes,
                &texts,
                template,
                verification,
                worker,
            )
        });
        for file in probed.keys() {
            fs::write(source.join(file), &texts[*file]).with_context(|| {
                format!("restoring {} after the vacuity probes", file.display())
            })?;
        }
        executions
    };
    let mut executions = run(&batch, template)?;
    if texts.len() > 1 && !executions.iter().any(oracle::judged) {
        eprintln!("worker {worker}   no verdict from that run: file by file");
        let mut results = Vec::new();
        for file in texts.keys() {
            let alone = batch.iter().filter(|p| p.file == *file).cloned().collect();
            results.extend(execute_vacuity_batch(
                worker,
                root,
                source,
                target,
                alone,
                verification,
            )?);
        }
        return Ok(results);
    }
    // The files whose probes are all refused by a proof are said now: no later question touches those, and a caller whose clock ends
    // the run during one keeps their verdicts.
    let mut said = BTreeSet::new();
    for file in texts.keys() {
        let probes = || {
            batch
                .iter()
                .zip(&executions)
                .filter(|(p, _)| p.file == *file)
        };
        if probes().all(|(_, e)| e.outcome == Outcome::KilledByProof) {
            say_file(worker, root, file, probes())?;
            said.insert(file.clone());
        }
    }
    // One module that a `cfg` leaves out makes Verus refuse the whole run. The probes in the others are asked again without it.
    let mut asked: Vec<usize> = (0..batch.len()).collect();
    loop {
        let probes: Vec<_> = asked.iter().map(|&i| batch[i].clone()).collect();
        let mut said: Vec<_> = asked.iter().map(|&i| executions[i].clone()).collect();
        ask_again(
            worker,
            &probes,
            &texts,
            &mut said,
            verification,
            |probes, command| run(probes, command),
        )?;
        confirm_in_build(worker, &probes, &texts, &mut said, |probes| {
            run(probes, template)
        })?;
        for (&i, execution) in asked.iter().zip(said) {
            executions[i] = execution;
        }
        let left: Vec<usize> = asked
            .iter()
            .copied()
            .filter(|&i| oracle::module_unknown(&executions[i]))
            .collect();
        if left.is_empty() || left.len() == asked.len() {
            break;
        }
        let probes: Vec<_> = left.iter().map(|&i| batch[i].clone()).collect();
        for (&i, execution) in left.iter().zip(run(&probes, template)?) {
            executions[i] = execution;
        }
        asked = left;
    }
    for file in texts.keys().filter(|file| !said.contains(*file)) {
        let probes = batch.iter().zip(&executions);
        say_file(worker, root, file, probes.filter(|(p, _)| p.file == *file))?;
    }
    let results = batch.into_iter().zip(executions);
    Ok(results
        .map(|(mutant, execution)| {
            let log = vacuity_log(&mutant);
            result(mutant, execution, log)
        })
        .collect())
}

/// Where the log of a vacuity probe stands, from the project's root.
fn vacuity_log(probe: &Mutant) -> PathBuf {
    PathBuf::from(format!("target/verus-mutants/logs/{}.log", probe.id))
}

/// Says the verdicts of one file's probes and writes their logs: a line with their number, then one for each. Once a file.
fn say_file<'a>(
    worker: usize,
    root: &Path,
    file: &Path,
    probes: impl Iterator<Item = (&'a Mutant, &'a oracle::Execution)>,
) -> Result<()> {
    let probes: Vec<_> = probes.collect();
    eprintln!(
        "worker {worker} vacuity batch: {} probe(s) in {}",
        probes.len(),
        file.display()
    );
    for (probe, execution) in probes {
        fs::write(root.join(vacuity_log(probe)), &execution.output)?;
        eprintln!(
            "worker {worker}   {} {}: {:?}",
            probe.id,
            probe.function.as_deref().unwrap_or("?"),
            execution.outcome
        );
    }
    Ok(())
}

/// Asks the probes of `batch` that are over the solver's limit once more, all in
/// one `run`: before the body's leading reveals where there are any, and with
/// `vacuity_retry_command` when it is set. A probe neither changes is not asked.
fn ask_again(
    worker: usize,
    batch: &[Mutant],
    texts: &BTreeMap<PathBuf, String>,
    executions: &mut [oracle::Execution],
    verification: &config::VerificationConfig,
    run: impl Fn(&[Mutant], &[String]) -> Result<Vec<oracle::Execution>>,
) -> Result<()> {
    let retry = &verification.vacuity_retry_command;
    let command = if retry.is_empty() {
        oracle::vacuity_template(verification)
    } else {
        retry
    };
    let mut again = Vec::new();
    let mut probes = Vec::new();
    for (i, probe) in batch.iter().enumerate() {
        if !oracle::ran_into_rlimit(&executions[i]) {
            continue;
        }
        let mut probe = probe.clone();
        let mut how = "the retry command";
        if probe.before_reveals.is_some() {
            let text = &texts[&batch[i].file];
            if !move_before_reveals(&mut probe, text) {
                continue;
            }
            how = "before the reveals";
        } else if retry.is_empty() {
            continue;
        }
        again.push((i, how));
        probes.push(probe);
    }
    if probes.is_empty() {
        return Ok(());
    }
    eprintln!(
        "worker {worker}   {} probe(s) over the solver's limit: asked once more",
        probes.len()
    );
    for ((i, how), second) in again.into_iter().zip(run(&probes, command)?) {
        executions[i] = oracle::asked_again(executions[i].clone(), second, how);
    }
    Ok(())
}

/// Before a probe is called vacuous, or its module unknown: is its function in
/// the build at all? One a `cfg` leaves out refuses nothing either. So each such
/// probe gets a call of a function that does not exist for its assertion. Refused
/// there: the first answer stands. Compiled: the function is not in the build.
fn confirm_in_build(
    worker: usize,
    batch: &[Mutant],
    texts: &BTreeMap<PathBuf, String>,
    executions: &mut [oracle::Execution],
    run: impl Fn(&[Mutant]) -> Result<Vec<oracle::Execution>>,
) -> Result<()> {
    // A function with a branch that was refused is in it.
    let seen: BTreeSet<_> = (0..batch.len())
        .filter(|&i| batch[i].is_branch() && executions[i].outcome == Outcome::KilledByProof)
        .map(|i| (&batch[i].file, batch[i].scope))
        .collect();
    let mut open: Vec<usize> = (0..batch.len())
        .filter(|&i| oracle::maybe_not_in_build(&executions[i]))
        .filter(|&i| !seen.contains(&(&batch[i].file, batch[i].scope)))
        .collect();
    while !open.is_empty() {
        eprintln!(
            "worker {worker}   {} probe(s) refused nothing: are they in the build?",
            open.len()
        );
        let probes: Vec<_> = open
            .iter()
            .map(|&i| oracle::uncompilable(&batch[i]))
            .collect();
        let output = run(&probes)?.swap_remove(0).output;
        let before = open.len();
        open.retain(|&i| match oracle::in_build(texts, &batch[i], &output) {
            Some(true) => false,
            Some(false) => {
                executions[i] = oracle::not_in_build(&batch[i], &executions[i]);
                false
            }
            None => true,
        });
        // A refused call stops the build, so the others are asked without it. No answer for any: what was said stands.
        if open.len() == before {
            break;
        }
    }
    Ok(())
}

fn stops_fail_fast(result: &MutantResult) -> bool {
    matches!(
        result.outcome,
        Outcome::Survived
            | Outcome::Vacuous
            | Outcome::Unreached
            | Outcome::Timeout
            | Outcome::InfrastructureFailure
            | Outcome::KilledElsewhere
    )
}

/// Keeps the mutants a change to `changed` (workspace-relative files) can
/// affect, plus every mutant of an exhaustive operator. A source mutant is in
/// scope when its file changed; a planted control when its package, or a
/// workspace package it depends on, owns a changed file (see
/// `planted::affected`).
fn retain_in_scope(
    mutants: &mut Vec<Mutant>,
    root: &Path,
    changed: &BTreeSet<PathBuf>,
    exhaustive_operators: &[String],
) -> Result<()> {
    let affected = if mutants.iter().any(Mutant::is_planted) {
        planted::affected(root, &cargo::workspace_packages(root)?, changed)
    } else {
        Some(BTreeSet::new())
    };
    let exhaustive: BTreeSet<_> = exhaustive_operators.iter().collect();
    mutants.retain(|mutant| {
        exhaustive.contains(&mutant.operator)
            || if mutant.is_planted() {
                affected
                    .as_ref()
                    .is_none_or(|packages| packages.contains(&mutant.package))
            } else {
                changed.contains(&mutant.file)
            }
    });
    Ok(())
}

/// Runs planted controls one at a time in a private copy of the project (`materialize::Copy`), which builds into the
/// project's Cargo target directory and lies at the same path each time, so what an earlier run built there stays warm. No
/// command runs in the project's own tree: one that did would name every package otherwise, and Cargo would build them all
/// again for it and once more for the next in the copy. Each package is first built with the
/// switch on and no control (`[planted_features] baseline_command`); a planted
/// kill means nothing if that build fails too. Every command holds the
/// package's mutant slot (`crate::slots`), so none can replay another's build.
fn execute_planted(
    root: &Path,
    mutants: Vec<Mutant>,
    config: &config::Config,
    fail_fast: bool,
    share: bool,
    mut runs: Clean<'_>,
) -> Result<Vec<MutantResult>> {
    let mut results = Vec::new();
    if mutants.is_empty() {
        return Ok(results);
    }
    let target = cargo::target_directory(root)?;
    let verification = &config.verification;
    let log_root = root.join("target/verus-mutants/logs");
    let mut clean = BTreeSet::new();
    let copy = materialize::Copy::of(root, &target)?;
    let mutants = if share && !fail_fast {
        let shared =
            execute_together(root, &target, mutants, config, &mut clean, &copy, &mut runs)?;
        results = shared.0;
        shared.1
    } else {
        mutants
    };
    let packages = if mutants.iter().any(|m| !m.edits.is_empty()) {
        cargo::workspace_packages(root)?
    } else {
        Vec::new()
    };
    for mutant in mutants {
        if clean.insert(mutant.package.clone()) {
            planted_baseline(copy.path(), &target, &mutant, config, &log_root, &mut runs)?;
        }
        eprintln!("planted {}: {}", mutant.package, mutant.control());
        let run = |source: &Path, target: &Path| {
            let scoped = &config.planted_features.scoped_command;
            execute_planted_one(source, target, &mutant, scoped, verification)
        };
        let owner = planted::planted_in(root, &packages, &mutant);
        let execution = if mutant.edits.is_empty() {
            run(copy.path(), &target)?
        } else {
            let planted = edits::plant(&mutant.edits, |file| planted::read(root, file))
                .map_err(|why| anyhow::anyhow!("control {}: {why}", mutant.id))?;
            if owner == Some(mutant.package.as_str()) {
                copy.with(&planted, |source| run(source, &target))?
            } else {
                copy.with(&planted, |source| {
                    let own = materialize::Apart::of(source, &target)?;
                    build_planted(source, own.path(), &mutant, config)?;
                    run(source, own.path())
                })?
            }
        };
        let log = PathBuf::from(format!("target/verus-mutants/logs/{}.log", mutant.id));
        fs::write(root.join(&log), &execution.output)?;
        eprintln!(
            "planted   {:?} ({:.2}s)",
            execution.outcome, execution.elapsed_seconds
        );
        results.push(result(mutant, execution, log));
        if fail_fast && results.last().is_some_and(stops_fail_fast) {
            break;
        }
    }
    results.sort_by(|a, b| a.mutant.id.cmp(&b.mutant.id));
    Ok(results)
}

/// Whether the planted controls have a command that verifies the module of a control's site.
fn by_module(config: &config::Config) -> bool {
    let mut scoped = config.planted_features.scoped_command.iter();
    scoped.any(|part| part.contains("{site_module}"))
}

/// `--together` where no control could share a run is a mistake, and not an answer.
fn can_share(config: &config::Config) -> Result<()> {
    anyhow::ensure!(
        by_module(config),
        "--together: no control can share a run, since no scoped_command with {{site_module}} is set; if a profile has it, name it by --planted-profile"
    );
    Ok(())
}

/// Controls with the Verus module of each, planted in one run.
type Turn = Vec<(String, Mutant)>;

/// The controls of `mutants` that share a run, by package and then by run, two or more in each; and those that are asked alone: they may not share, or none is
/// left to share with.
fn sharing(
    root: &Path,
    mutants: Vec<Mutant>,
    config: &config::Config,
) -> (BTreeMap<String, Vec<Turn>>, Vec<Mutant>) {
    let by_module = by_module(config);
    let mut alone = Vec::new();
    let mut packages: BTreeMap<String, Turn> = BTreeMap::new();
    let sites: Vec<PathBuf> = mutants
        .iter()
        .filter(|_| by_module)
        .filter_map(|mutant| crate::site::Site::parse(mutant.oracle.expected_pattern.as_deref()?))
        .map(|site| root.join(site.file))
        .collect();
    let mounts = Mounts::of(sites.iter().map(PathBuf::as_path));
    let modules = parallel::map(&mutants, |mutant| {
        let module = oracle::site_module(mutant).filter(|_| by_module)?;
        together::may(root, mutant, &module, &mounts).then_some(module)
    });
    for (mutant, module) in mutants.into_iter().zip(modules) {
        match module {
            Some(module) => {
                let package = packages.entry(mutant.package.clone()).or_default();
                package.push((module, mutant));
            }
            None => alone.push(mutant),
        }
    }
    let mut shared = BTreeMap::new();
    for (package, controls) in packages {
        let (turns, single): (Vec<_>, Vec<_>) = together::rounds(controls)
            .into_iter()
            .partition(|turn| turn.len() > 1);
        alone.extend(single.into_iter().flatten().map(|(_, control)| control));
        shared.insert(package, turns);
    }
    (shared, alone)
}

/// `--together`: the controls that may share a run (`together::may`) in runs of one a module, each package's after its baseline. The results of those that such
/// a run judged, and the controls that have to be asked alone. A run counts only if every error lies at the site of exactly one of its controls
/// (`oracle::together`); one that is missing there is asked alone, and the others count. Controls whose module had an error too many leave the group and are
/// asked alone; the rest is asked together once more, and that run counts only if it is exact, else each of them is asked alone. So a run of several never
/// says that a control survives, and only a refusal at the control's own site, in a run without an unexplained error, says that it does not.
fn execute_together(
    root: &Path,
    target: &Path,
    mutants: Vec<Mutant>,
    config: &config::Config,
    clean: &mut BTreeSet<String>,
    copy: &materialize::Copy,
    runs: &mut Clean<'_>,
) -> Result<(Vec<MutantResult>, Vec<Mutant>)> {
    let log_root = root.join("target/verus-mutants/logs");
    let mut results = Vec::new();
    let (packages, mut alone) = sharing(root, mutants, config);
    for (package, turns) in packages {
        for (turn, group) in turns.into_iter().enumerate() {
            if clean.insert(package.clone()) {
                planted_baseline(copy.path(), target, &group[0].1, config, &log_root, runs)?;
            }
            let first = format!("run {}", turn + 1);
            let (mut group, mut name) = (group, first.clone());
            let mut asked = ask_together(root, target, config, copy, &name, &group)?;
            if let oracle::Shared::TooMany(leave) = &asked.said {
                let (left, rest): (Vec<_>, Vec<_>) = group
                    .into_iter()
                    .enumerate()
                    .partition(|(at, _)| leave.contains(at));
                let names: Vec<&str> = left.iter().map(|(_, (_, c))| c.control()).collect();
                eprintln!(
                    "together {package}, {first}: an error too many beside {}: asked alone, the other {} together once more",
                    names.join(", "),
                    rest.len()
                );
                alone.extend(left.into_iter().map(|(_, (_, control))| control));
                group = rest.into_iter().map(|(_, control)| control).collect();
                if group.len() < 2 {
                    alone.extend(group.into_iter().map(|(_, control)| control));
                    continue;
                }
                name = format!("{first} once more");
                asked = ask_together(root, target, config, copy, &name, &group)?;
            }
            let said = match asked.said {
                oracle::Shared::Exact(said) => said,
                _ => vec![None; group.len()],
            };
            let refused = said.iter().flatten().count();
            eprintln!(
                "together {package}, {name}: {refused} refused, each at its site ({:.2}s); {} to be asked alone",
                asked.execution.elapsed_seconds,
                group.len() - refused
            );
            let beside = format!("with {} others in one run", group.len() - 1);
            let each = asked.execution.elapsed_seconds / group.len() as f64;
            for ((_, mutant), refused) in group.into_iter().zip(said) {
                let Some(evidence) = refused else {
                    alone.push(mutant);
                    continue;
                };
                eprintln!("planted {}: {}", mutant.package, mutant.control());
                eprintln!("planted   refused at its site, {beside}");
                eprintln!("planted   {:?} ({each:.2}s)", Outcome::KilledByProof);
                let finding = Finding {
                    evidence: Some(evidence),
                    ..Finding::new(
                        Class::RefusedByProof,
                        Some(format!("refused at its site, {beside}")),
                    )
                };
                results.push(MutantResult {
                    kill: finding.kill(),
                    outcome: finding.outcome,
                    verdict: Some(finding.class),
                    diagnostic: finding.why,
                    evidence: finding.evidence,
                    elapsed_seconds: each,
                    ..result(mutant, asked.execution.clone(), asked.log.clone())
                });
            }
        }
    }
    alone.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((results, alone))
}

/// One Verus run of several controls: what it did, what it says of them, and its log.
struct Asked {
    execution: oracle::Execution,
    said: oracle::Shared,
    log: PathBuf,
}

/// Plants the controls of `group` in `copy` together and verifies their modules, in the run that the log calls `name`.
fn ask_together(
    root: &Path,
    target: &Path,
    config: &config::Config,
    copy: &materialize::Copy,
    name: &str,
    group: &[(String, Mutant)],
) -> Result<Asked> {
    let package = &group[0].1.package;
    let all: Vec<_> = group.iter().flat_map(|(_, c)| c.edits.clone()).collect();
    let texts = edits::plant(&all, |file| planted::read(root, file))
        .map_err(|why| anyhow::anyhow!("controls of {package} together: {why}"))?;
    let sites = group
        .iter()
        .filter_map(|(_, c)| c.oracle.expected_pattern.as_deref());
    let sites: Vec<_> = sites.filter_map(crate::site::Site::parse).collect();
    anyhow::ensure!(sites.len() == group.len(), "a control without a site");
    let obligations: Vec<_> = group
        .iter()
        .map(|(_, c)| c.oracle.obligation.clone())
        .collect();
    // The run names no control: with this name the cfg turns nothing on.
    let mut run = group[0].1.clone();
    run.replacement = "together".into();
    run.oracle.expected_pattern = None;
    run.oracle.obligation = None;
    let modules: Vec<&str> = group.iter().map(|(module, _)| module.as_str()).collect();
    let command = oracle::expand_modules(&config.planted_features.scoped_command, &run, &modules);
    eprintln!(
        "together {package}, {name}: {} controls, one a module",
        group.len()
    );
    let (execution, said) = copy.with(&texts, |source| {
        let execution =
            execute_in_slot(source, target, &run, command.clone(), &config.verification)?;
        // A run that passed refused nobody, and one that was cut says nothing.
        let said = if execution.returncode == Some(0) {
            oracle::Shared::Exact(vec![None; sites.len()])
        } else {
            oracle::together(source, &execution.reading, &sites, &obligations)
        };
        Ok((execution, said))
    })?;
    let log = PathBuf::from(format!(
        "target/verus-mutants/logs/together-{package}-{}.log",
        name.trim_start_matches("run ").replace(' ', "-")
    ));
    fs::write(root.join(&log), &execution.output)?;
    Ok(Asked {
        execution,
        said,
        log,
    })
}

/// `--baseline-only`: the baseline of every package of `mutants` once, as a run of its controls has it.
fn planted_baselines(
    root: &Path,
    mutants: &[Mutant],
    config: &config::Config,
    must_verify: bool,
) -> Result<()> {
    let target = cargo::target_directory(root)?;
    let log_root = root.join("target/verus-mutants/logs");
    fs::create_dir_all(&log_root)?;
    if mutants.is_empty() {
        return Ok(());
    }
    // In the copy, as the controls: what is built here is what they find.
    let copy = materialize::Copy::of(root, &target)?;
    let mut done = BTreeSet::new();
    for mutant in mutants {
        if done.insert(&mutant.package) {
            let started = Instant::now();
            let mut runs = Vec::new();
            let clean = &mut Clean {
                runs: &mut runs,
                must_verify,
            };
            planted_baseline(copy.path(), &target, mutant, config, &log_root, clean)?;
            let seconds = started.elapsed().as_secs_f64();
            eprintln!(
                "planted {}: baseline passed ({seconds:.2}s)",
                mutant.package
            );
        }
    }
    Ok(())
}

/// For a control whose edits stand in a package below its own: builds every package that holds the planted text, with nothing
/// proved, by `[planted_features] build_command` and in the baseline's time, so the control's own time is for its proof. It
/// decides nothing. What does not build, or not in time, fails in the control's own command too, and is judged there.
fn build_planted(
    source: &Path,
    target: &Path,
    mutant: &Mutant,
    config: &config::Config,
) -> Result<()> {
    if config.planted_features.build_command.is_empty() {
        return Ok(());
    }
    let command = oracle::expand(&config.planted_features.build_command, mutant, 0);
    let limit = config.verification.baseline_timeout();
    let _slot = Slot::take(target, &mutant.package)?;
    let raw = oracle::run_process(source, target, &command, limit)?;
    let how = match raw.returncode {
        _ if raw.timed_out => "not all built: the time was over",
        Some(0) => "built",
        _ => "not all built: an error",
    };
    eprintln!(
        "planted   the packages with the planted text, nothing proved: {how} ({:.2}s)",
        raw.elapsed_seconds
    );
    Ok(())
}

/// The baseline of `mutant`'s package. Every baseline starts from an empty
/// slot, so one that wraps cargo cannot replay an old build either. A command
/// that is not `cargo` need not have built anything (it may say where the
/// package was verified), so only its exit status is asked.
fn planted_baseline(
    source: &Path,
    target: &Path,
    mutant: &Mutant,
    config: &config::Config,
    log_root: &Path,
    clean: &mut Clean<'_>,
) -> Result<()> {
    let package = &mutant.package;
    let command = oracle::expand(&config.planted_features.baseline_command, mutant, 0);
    eprintln!("planted baseline: {}", command.join(" "));
    let slot = Slot::take(target, package)?;
    let log = log_root.join(format!("baseline-planted-{package}.log"));
    let (run, output) = oracle::baseline(
        source,
        target,
        &command,
        config.verification.baseline_timeout(),
        &crate::model::OracleKind::Command,
        None,
        &log,
        package,
    )
    .map_err(Failed::baseline)?;
    if oracle::runs_cargo(&command) {
        built_here(&slot, &command, &output).map_err(|why| {
            Failed::baseline(anyhow::anyhow!(
                "planted baseline of {package}: {why}\nfull output: {}",
                log.display()
            ))
        })?;
    }
    if clean.must_verify && run.verified.is_none() {
        return Err(Failed::baseline(anyhow::anyhow!(unverified(&run))));
    }
    clean.runs.push(run);
    Ok(())
}

/// Checks that `command`, which exited 0 holding `slot`, was a build of its
/// own, and forgets it, so the next command of the package builds again. `Err`:
/// it may not have been, so its exit status says nothing.
fn built_here(slot: &Slot<'_>, command: &[String], output: &str) -> Result<(), String> {
    if oracle::verified_nothing(command, output) {
        return Err(oracle::REPLAYED.into());
    }
    slot.forget()
}

/// One command of a planted control, in its package's mutant slot.
fn execute_in_slot(
    root: &Path,
    target: &Path,
    mutant: &Mutant,
    command: Vec<String>,
    verification: &config::VerificationConfig,
) -> Result<oracle::Execution> {
    let slot = Slot::take(target, &mutant.package)?;
    let mut execution = oracle::execute_command(root, target, mutant, command, verification)?;
    if execution.returncode == Some(0) {
        if let Err(why) = built_here(&slot, &execution.command, &execution.output) {
            execution = execution.judged_as(Class::Incomplete, why);
        }
    }
    Ok(execution)
}

/// One planted control. With a `scoped_command` and a site in a module of
/// the control's package, that module is verified first: a refusal at the
/// expected site there is the same refusal a whole-package run reports (one
/// module's obligations do not depend on which other modules are verified),
/// so it passes. A scoped run that exited 0 and cannot be judged (see
/// [`built_here`]) is the control's infrastructure failure: the next build
/// could be no more its own. Any other result (the refusal belongs to another
/// module, as for a site in a trait whose impl lives elsewhere; a clean build;
/// an unknown module; a timeout) runs `command` on the whole package, and that
/// verdict stands. A scoped run therefore never decides a survivor, and only a
/// refusal at the site decides a pass.
fn execute_planted_one(
    root: &Path,
    target: &Path,
    mutant: &Mutant,
    scoped_command: &[String],
    verification: &config::VerificationConfig,
) -> Result<oracle::Execution> {
    let command = oracle::command_for(mutant, verification, 0)?;
    let module = oracle::site_module(mutant);
    let (false, Some(module)) = (scoped_command.is_empty(), module) else {
        return execute_in_slot(root, target, mutant, command, verification);
    };
    let scoped_command = oracle::expand(scoped_command, mutant, 0);
    let scoped = execute_in_slot(root, target, mutant, scoped_command, verification)?;
    match scoped.outcome {
        Outcome::KilledByProof | Outcome::KilledByCompiler => {
            eprintln!("planted   refused at its site within module {module}");
            return Ok(scoped);
        }
        Outcome::InfrastructureFailure if scoped.returncode == Some(0) => return Ok(scoped),
        _ => {}
    }
    eprintln!(
        "planted   module {module} alone: {:?} ({:.2}s); verifying the whole package",
        scoped.outcome, scoped.elapsed_seconds
    );
    let mut whole = execute_in_slot(root, target, mutant, command, verification)?;
    whole.elapsed_seconds += scoped.elapsed_seconds;
    whole.output = format!(
        "==== {} ====\n{}\n==== {} ====\n{}",
        scoped.command.join(" "),
        scoped.output,
        whole.command.join(" "),
        whole.output
    );
    Ok(whole)
}

/// A new modification time on the crate root (`src/lib.rs`, else `src/main.rs`) of the package in `dir`, so a warm
/// target verifies that package again; a package with neither is an error, never a baseline that might not run.
fn touch_package_root(dir: &Path) -> Result<()> {
    let crate_root = ["src/lib.rs", "src/main.rs"]
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
        .with_context(|| {
            format!(
                "--worker-root: {} has no src/lib.rs or src/main.rs",
                dir.display()
            )
        })?;
    touch(&crate_root, "the baseline")
}

/// A new modification time on `path`, its content unchanged, so Cargo
/// rebuilds the package that holds it.
fn touch(path: &Path, before: &str) -> Result<()> {
    fs::File::options()
        .append(true)
        .open(path)
        .and_then(|file| file.set_modified(std::time::SystemTime::now()))
        .with_context(|| format!("touching {} before {before}", path.display()))
}

/// **Where workers build.** By default each worker copies the project into a fresh temporary sandbox and builds it
/// cold. With `--worker-root DIR`, worker N keeps `DIR/worker-N/source` and `DIR/worker-N/target` across runs: the
/// source is synced (only changed files rewritten, unchanged files keep their modification times, files gone from the
/// project removed), so Cargo reuses every unchanged build; each Verus baseline first gives its package's crate root
/// a new modification time, so that package is verified again and prints its summary over warm dependencies.
#[derive(Default)]
struct WorkerPlace {
    root: Option<PathBuf>,
    /// Each package with mutants: its directory, relative to the workspace root.
    package_dirs: BTreeMap<String, PathBuf>,
}

impl WorkerPlace {
    fn of(worker_root: Option<&Path>, mutants: &[Mutant], root: &Path) -> Result<WorkerPlace> {
        let Some(dir) = worker_root else {
            return Ok(WorkerPlace::default());
        };
        let mut package_dirs = BTreeMap::new();
        if !mutants.is_empty() {
            let canonical = root.canonicalize()?;
            for package in cargo::workspace_packages(root)? {
                if mutants.iter().any(|m| m.package == package.name) {
                    let relative = package
                        .root
                        .strip_prefix(&canonical)
                        .or_else(|_| package.root.strip_prefix(root))
                        .with_context(|| {
                            format!("package {} lies outside the workspace", package.name)
                        })?
                        .to_path_buf();
                    package_dirs.insert(package.name, relative);
                }
            }
        }
        Ok(WorkerPlace {
            root: Some(dir.to_path_buf()),
            package_dirs,
        })
    }
}

fn execute_worker(
    worker: usize,
    root: &Path,
    units: Vec<Vec<Mutant>>,
    verification: &config::VerificationConfig,
    dependents: &Dependents,
    place: &WorkerPlace,
    fail_fast: bool,
) -> Result<Worked> {
    let sandbox = TempDir::new().context("creating campaign worker sandbox")?;
    let (source, target) = match &place.root {
        Some(dir) => {
            let base = dir.join(format!("worker-{worker}"));
            materialize::sync_project(root, &base.join("source"))?;
            (base.join("source"), base.join("target"))
        }
        None => {
            materialize::copy_project(root, &sandbox.path().join("source"))?;
            (sandbox.path().join("source"), sandbox.path().join("target"))
        }
    };
    let log_root = root.join("target/verus-mutants/logs");
    // A vacuity probe needs no clean baseline: its run builds the package itself, and its verdict is the
    // error at its own assertion, or none in a run that reported results.
    let judged: Vec<_> = units
        .iter()
        .flatten()
        .filter(|m| !m.is_probe())
        .cloned()
        .collect();
    let commands = baseline_commands(&judged, verification, worker, dependents)?;
    let mut clean = Vec::new();
    for (key, baseline) in dependencies_first(&commands, dependents) {
        let package = &baseline.package;
        // A baseline that is another command (a test, a script) is no proof of the package.
        let proved = (baseline.kind == crate::model::OracleKind::Verus)
            .then(|| verification.clean_proved.get(package))
            .flatten();
        if let Some(place) = proved {
            eprintln!("worker {worker} baseline of {package}: not run, proved at {place}");
            clean.push(CleanRun {
                package: package.clone(),
                command: Vec::new(),
                verified: None,
                errors: None,
                log: PathBuf::new(),
                proved_at: Some(place.clone()),
            });
            continue;
        }
        if place.root.is_some() && baseline.kind == crate::model::OracleKind::Verus {
            let dir = place.package_dirs.get(&baseline.package).with_context(|| {
                format!(
                    "--worker-root: no directory for package {}",
                    baseline.package
                )
            })?;
            touch_package_root(&source.join(dir))?;
        }
        let command = &baseline.command;
        eprintln!("worker {worker} baseline: {}", command.join(" "));
        let (run, _) = oracle::baseline(
            &source,
            &target,
            command,
            verification.baseline_timeout(),
            &baseline.kind,
            baseline.required_test_count,
            &log_root.join(format!("baseline-worker-{worker}-{key}.log")),
            &baseline.package,
        )
        .map_err(Failed::baseline)?;
        clean.push(run);
    }

    let mut results = Vec::new();
    for mut unit in units {
        if unit[0].is_probe() {
            results.extend(execute_vacuity_batch(
                worker,
                root,
                &source,
                &target,
                unit,
                verification,
            )?);
            if fail_fast && results.iter().any(stops_fail_fast) {
                break;
            }
            continue;
        }
        let mutant = unit.remove(0);
        eprintln!("worker {worker} mutant {}: {}", mutant.id, mutant.operator);
        let mutated_path = source.join(&mutant.file);
        let original_source = fs::read(&mutated_path)
            .with_context(|| format!("reading {} before mutation", mutated_path.display()))?;
        let own_module = oracle::module_command(&source, &mutant, verification, worker);
        let verified = match &own_module {
            Some((module, _)) if module.is_empty() => Some("module crate".to_owned()),
            Some((module, _)) => Some(format!("module {module}")),
            None if mutant.campaign == crate::model::Campaign::Exec && !mutant.is_redundancy() => {
                Some("package".to_owned())
            }
            None => None,
        };
        materialize::apply(&source, &mutant)?;
        let mut verified_packages = Vec::new();
        let execution = if mutant.is_redundancy() {
            oracle::execute_redundancy(
                &source,
                &target,
                &mutant,
                verification,
                worker,
                &reverify_packages(&mutant, dependents),
            )
            .map(|(execution, ran)| {
                verified_packages = ran;
                execution
            })
        } else if let Some((_, command)) = own_module {
            oracle::execute_command(&source, &target, &mutant, command, verification)
        } else {
            oracle::execute(&source, &target, &mutant, verification, worker)
        };
        fs::write(&mutated_path, original_source)
            .with_context(|| format!("restoring {} after mutation", mutated_path.display()))?;
        let execution = execution?;
        let log = PathBuf::from(format!("target/verus-mutants/logs/{}.log", mutant.id));
        fs::write(root.join(&log), &execution.output)?;
        eprintln!(
            "worker {worker}   {:?} ({:.2}s{})",
            execution.outcome,
            execution.elapsed_seconds,
            verified
                .as_ref()
                .map(|what| format!(", {what}"))
                .unwrap_or_default()
        );
        results.push(MutantResult {
            verified_packages,
            verified,
            ..result(mutant, execution, log)
        });
        if fail_fast && results.last().is_some_and(stops_fail_fast) {
            break;
        }
    }
    Ok((results, clean))
}

/// The new-side line ranges (first, last; 1-based) each changed file's diff since
/// `merge-base REF HEAD` adds or rewrites; `None` for a whole file (untracked).
type ChangedLines = BTreeMap<PathBuf, Option<Vec<(usize, usize)>>>;

fn changed_lines_since(root: &Path, reference: &str) -> Result<ChangedLines> {
    let git = |arguments: &[&str]| -> Result<String> {
        let result = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .output()
            .context("running git for diff-scoped vacuity probes")?;
        anyhow::ensure!(
            result.status.success(),
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let top = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim());
    let root = root.canonicalize()?;
    let base = git(&["merge-base", reference, "HEAD"])
        .or_else(|_| git(&["rev-parse", "--verify", &format!("{reference}^{{commit}}")]))?;
    let mut lines = ChangedLines::new();
    let mut current: Option<PathBuf> = None;
    for line in git(&[
        "diff",
        "-U0",
        "--no-color",
        "--diff-filter=ACMR",
        base.trim(),
        "--",
    ])?
    .lines()
    {
        if let Some(path) = line.strip_prefix("+++ b/") {
            current = top
                .join(path)
                .strip_prefix(&root)
                .ok()
                .map(Path::to_path_buf);
            if let Some(file) = &current {
                lines
                    .entry(file.clone())
                    .or_insert_with(|| Some(Vec::new()));
            }
        } else if let (Some(file), Some(hunk)) = (&current, line.strip_prefix("@@ ")) {
            // `@@ -a,b +c,d @@`: new lines c..c+d-1 (d = 0: a pure deletion, which touches line c).
            let Some(new) = hunk
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
            else {
                continue;
            };
            let mut parts = new.split(',');
            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
            let count: usize = parts.next().map_or(1, |c| c.parse().unwrap_or(1));
            if let Some(Some(ranges)) = lines.get_mut(file) {
                ranges.push((start.max(1), (start + count.max(1) - 1).max(1)));
            }
        }
    }
    for relative in git(&[
        "ls-files",
        "--full-name",
        "--others",
        "--exclude-standard",
        "--",
    ])?
    .lines()
    {
        if let Ok(file) = top.join(relative).strip_prefix(&root) {
            lines.insert(file.to_path_buf(), None);
        }
    }
    Ok(lines)
}

/// Keeps a vacuity probe only when its function (its `scope`) holds a changed
/// line, and a branch probe when its branch does; other mutants are kept as they are.
fn retain_changed_functions(
    mutants: &mut Vec<Mutant>,
    root: &Path,
    lines: &ChangedLines,
) -> Result<()> {
    let mut texts: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut keep = Vec::with_capacity(mutants.len());
    for mutant in mutants.drain(..) {
        if !mutant.is_probe() {
            keep.push(mutant);
            continue;
        }
        let Some(changed) = lines.get(&mutant.file) else {
            continue;
        };
        let Some(ranges) = changed else {
            keep.push(mutant);
            continue;
        };
        if !texts.contains_key(&mutant.file) {
            let text = fs::read_to_string(root.join(&mutant.file))
                .with_context(|| format!("reading {}", mutant.file.display()))?;
            texts.insert(mutant.file.clone(), text);
        }
        let text = &texts[&mutant.file];
        let line_of = |offset: usize| {
            text.get(..offset)
                .map_or(0, |b| b.matches('\n').count() + 1)
        };
        let (first, last) = mutant
            .branch
            .or(mutant.scope)
            .map_or((line_of(mutant.start), line_of(mutant.end)), |(s, e)| {
                (line_of(s), line_of(e))
            });
        if ranges.iter().any(|&(a, b)| a <= last && first <= b) {
            keep.push(mutant);
        }
    }
    *mutants = keep;
    Ok(())
}

fn changed_files_since(root: &Path, reference: &str) -> Result<BTreeSet<PathBuf>> {
    let output = |arguments: &[&str]| -> Result<String> {
        let result = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .output()
            .context("running git for diff-scoped mutation discovery")?;
        anyhow::ensure!(
            result.status.success(),
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    };
    let top = PathBuf::from(output(&["rev-parse", "--show-toplevel"])?);
    let root = root.canonicalize()?;
    // A shallow clone (CI) may hold REF and HEAD without their merge base:
    // then diff against REF itself.
    let base = output(&["merge-base", reference, "HEAD"])
        .or_else(|_| output(&["rev-parse", "--verify", &format!("{reference}^{{commit}}")]))?;
    let tracked = output(&["diff", "--name-only", "--diff-filter=ACMR", &base, "--"])?;
    let untracked = output(&[
        "ls-files",
        "--full-name",
        "--others",
        "--exclude-standard",
        "--",
    ])?;
    let mut changed = BTreeSet::new();
    for relative in tracked.lines().chain(untracked.lines()) {
        let path = top.join(relative);
        if let Ok(workspace_relative) = path.strip_prefix(&root) {
            changed.insert(workspace_relative.to_path_buf());
        }
    }
    Ok(changed)
}

/// Moves `probe` before the reveals that lead its function's body, in a file
/// of text `text`. False when it has no such place.
fn move_before_reveals(probe: &mut Mutant, text: &str) -> bool {
    let Some((start, end, replacement)) = probe.before_reveals.take() else {
        return false;
    };
    let Some(original) = text.get(start..end) else {
        return false;
    };
    probe.original = original.to_owned();
    (probe.start, probe.end, probe.replacement) = (start, end, replacement);
    true
}

/// `[verification] vacuity_before_reveals`: the probes of the `listed`
/// functions go before their reveals, under the same ids. An entry that moves
/// no probe is an error, so the list names only what needs it.
fn ask_before_reveals(root: &Path, mutants: &mut [Mutant], listed: &[String]) -> Result<()> {
    let mut stale = Vec::new();
    for entry in listed {
        let mut moved = false;
        for probe in mutants.iter_mut().filter(|m| m.is_vacuity()) {
            let named = probe.function.as_deref().is_some_and(|function| {
                entry.split_once("::") == Some((&*probe.file.to_string_lossy(), function))
            });
            if !named {
                continue;
            }
            let text = fs::read_to_string(root.join(&probe.file))
                .with_context(|| format!("reading {}", probe.file.display()))?;
            if move_before_reveals(probe, &text) {
                let said = probe.detail.take().unwrap_or_default();
                probe.detail = Some(format!("{said}, asked before the reveals"));
                moved = true;
            }
        }
        if !moved {
            stale.push(entry.as_str());
        }
    }
    anyhow::ensure!(
        stale.is_empty(),
        "vacuity_before_reveals: no vacuity probe whose function starts with a reveal is named by\n  {}",
        stale.join("\n  ")
    );
    Ok(())
}

/// Refuses a stale entry of `vacuity_before_reveals` without a vacuity run, reading only the files the entries name. A
/// function that moved to another file otherwise stops every later vacuity run, and nothing before it says so.
fn check_before_reveals(loaded: &config::LoadedConfig) -> Result<()> {
    let listed = &loaded.config.verification.vacuity_before_reveals;
    if listed.is_empty() {
        return Ok(());
    }
    let files = listed
        .iter()
        .filter_map(|entry| Some(PathBuf::from(entry.split_once("::")?.0)))
        .collect();
    let packages = cargo::workspace_packages(&loaded.root)?;
    let mut probes = discover::vacuity_probes(&loaded.root, &packages, &loaded.config, &files)?;
    ask_before_reveals(&loaded.root, &mut probes, listed)
}

#[cfg(test)]
fn discover_all(loaded: &config::LoadedConfig, selection: Selection) -> Result<Vec<Mutant>> {
    discover_since(loaded, selection, None, None, &[])
}

/// `none_new_inside`: a commit since which no planted control may have come into the source. `only`: of the planted
/// controls, find and judge these ids alone (`planted::controls`).
fn discover_since(
    loaded: &config::LoadedConfig,
    selection: Selection,
    none_new_inside: Option<&str>,
    only: Option<&BTreeSet<&str>>,
    of: &[String],
) -> Result<Vec<Mutant>> {
    let manual_only = selection == Selection::ManualOnly;
    let automatic = matches!(selection, Selection::All | Selection::AutomaticOnly);
    let manual = matches!(selection, Selection::All | Selection::ManualOnly);
    let prefix = loaded.config.planted_features.prefix.as_deref();
    let planted = prefix.is_some() && matches!(selection, Selection::All | Selection::PlantedOnly);
    let mut mutants = Vec::new();
    let needs_packages = !manual_only
        || loaded.config.manual_mutants.iter().any(|mutant| {
            let site_package = mutant
                .oracle
                .as_ref()
                .is_some_and(|oracle| oracle.expect.is_some() && oracle.package.is_none());
            mutant.package.is_none() || site_package
        });
    let packages = if needs_packages {
        cargo::workspace_packages(&loaded.root)?
    } else {
        Vec::new()
    };
    if let (true, Some(prefix)) = (planted, prefix) {
        let controls = planted::controls(
            &loaded.root,
            &packages,
            prefix,
            &loaded.config.planted_features,
            only,
        )?;
        planted::check_sites(
            &loaded.root,
            &packages,
            &controls,
            &loaded.config.planted_features,
            &loaded.config.include,
            only,
        )?;
        if let Some(since) = none_new_inside {
            inside::none_new(loaded, &packages, &controls.found, &controls.inside, since)?;
        }
        mutants.extend(controls.found);
    }
    if automatic {
        let verified: Vec<_> = packages
            .iter()
            .filter(|package| package.is_verus)
            .cloned()
            .collect();
        anyhow::ensure!(
            !verified.is_empty(),
            "found no Verus workspace packages; expected package.metadata.verus.verify = true or a verus! macro"
        );
        // The edits of some packages are looked for in these alone. Not with the vacuity probes: `ask_before_reveals` below
        // refuses an entry of its list that names no probe, wherever it stands.
        let verified: Vec<_> = verified
            .into_iter()
            .filter(|package| {
                of.is_empty()
                    || of.contains(&package.name)
                    || loaded.config.operators.vacuous_requires
            })
            .collect();
        mutants.extend(discover::automatic_mutants(
            &loaded.root,
            &verified,
            &loaded.config,
        )?);
        mutants.extend(rust::automatic_mutants(
            &loaded.root,
            &loaded.config.rust_mutants,
        )?);
    }
    if manual {
        for configured in loaded.config.manual_mutants.clone() {
            mutants.push(configured.into_mutant(&loaded.root, &packages)?);
        }
    }
    if mutants.iter().any(Mutant::is_vacuity) {
        let listed = &loaded.config.verification.vacuity_before_reveals;
        ask_before_reveals(&loaded.root, &mut mutants, listed)?;
    }
    mutants.sort_by(|a, b| a.id.cmp(&b.id));
    let mut ids = BTreeSet::new();
    for mutant in &mutants {
        anyhow::ensure!(ids.insert(&mutant.id), "duplicate mutant id {}", mutant.id);
    }
    Ok(mutants)
}

struct Baseline {
    command: Vec<String>,
    kind: crate::model::OracleKind,
    required_test_count: Option<usize>,
    /// The workspace package whose mutants this baseline covers, for ordering only.
    package: String,
}

fn unique_commands(
    mutants: &[Mutant],
    verification: &config::VerificationConfig,
    worker: usize,
) -> Result<BTreeMap<String, Baseline>> {
    let mut commands = BTreeMap::new();
    for mutant in mutants {
        let command = oracle::command_for(mutant, verification, worker)?;
        let encoded = serde_json::to_vec(&(
            &command,
            &mutant.oracle.kind,
            mutant.oracle.required_test_count,
        ))?;
        let key = hex::encode(Sha256::digest(encoded));
        commands.entry(key[..12].to_string()).or_insert(Baseline {
            command,
            kind: mutant.oracle.kind.clone(),
            required_test_count: mutant.oracle.required_test_count,
            package: mutant.package.clone(),
        });
    }
    Ok(commands)
}

/// Verus dependents of each package that has redundancy mutants.
type Dependents = BTreeMap<String, Vec<String>>;

fn dependents_of(mutants: &[Mutant], root: &Path) -> Result<Dependents> {
    let mut dependents = Dependents::new();
    if mutants.is_empty() {
        return Ok(dependents);
    }
    // Every package with mutants: redundancy mutants re-verify these dependents, and a worker orders its
    // baselines by them (`dependencies_first`).
    let packages = cargo::workspace_packages(root)?;
    for mutant in mutants {
        dependents
            .entry(mutant.package.clone())
            .or_insert_with(|| cargo::verus_dependents(&packages, &mutant.package));
    }
    Ok(dependents)
}

/// **A worker's baselines, dependencies first.** All baselines of a worker share its target directory, and
/// `cargo verus build -p X` also verifies X's verified dependencies, so a package baselined after a dependent of it
/// would already be built and verified: Cargo replays it as fresh and prints no verification summary, which the
/// positive-summary check of a Verus baseline rightly refuses. A baseline runs after every baseline of a package it
/// depends on (`dependents`: each package's Verus dependents, transitive), else in key order.
fn dependencies_first<'a>(
    commands: &'a BTreeMap<String, Baseline>,
    dependents: &Dependents,
) -> Vec<(&'a String, &'a Baseline)> {
    // A package's rank: how many of this worker's baseline packages it depends on.
    let packages: BTreeSet<&str> = commands.values().map(|b| b.package.as_str()).collect();
    let rank = |package: &str| {
        packages
            .iter()
            .filter(|p| {
                **p != package
                    && dependents
                        .get(**p)
                        .is_some_and(|d| d.iter().any(|x| x == package))
            })
            .count()
    };
    let mut ordered: Vec<_> = commands.iter().collect();
    ordered.sort_by_key(|(key, baseline)| (rank(&baseline.package), key.as_str()));
    ordered
}

/// The defining package, then every Verus package that depends on it.
fn reverify_packages(mutant: &Mutant, dependents: &Dependents) -> Vec<String> {
    let mut packages = vec![mutant.package.clone()];
    packages.extend(dependents.get(&mutant.package).cloned().unwrap_or_default());
    packages
}

fn baseline_commands(
    mutants: &[Mutant],
    verification: &config::VerificationConfig,
    worker: usize,
    dependents: &Dependents,
) -> Result<BTreeMap<String, Baseline>> {
    let (redundancy, ordinary): (Vec<_>, Vec<_>) =
        mutants.iter().cloned().partition(Mutant::is_redundancy);
    let mut commands = baseline_commands_ordinary(&ordinary, verification, worker)?;
    // Redundancy mutants verify whole packages; baseline each one once.
    for mutant in &redundancy {
        for package in reverify_packages(mutant, dependents) {
            let command = oracle::redundancy_command_for(mutant, verification, worker, &package);
            let key = hex::encode(Sha256::digest(serde_json::to_vec(&command)?));
            // `cargo verus build -p X` also verifies X's verified dependencies, so a
            // package an earlier baseline already covered prints no summary: only
            // the exit status is checked.
            commands.entry(key[..12].to_string()).or_insert(Baseline {
                command,
                kind: crate::model::OracleKind::Command,
                required_test_count: None,
                package,
            });
        }
    }
    Ok(commands)
}

fn baseline_commands_ordinary(
    mutants: &[Mutant],
    verification: &config::VerificationConfig,
    worker: usize,
) -> Result<BTreeMap<String, Baseline>> {
    let mut commands = unique_commands(mutants, verification, worker)?;
    if verification.baseline_command.is_empty()
        || !mutants
            .iter()
            .any(|mutant| mutant.oracle.kind == crate::model::OracleKind::Verus)
    {
        return Ok(commands);
    }
    commands.retain(|_, baseline| baseline.kind != crate::model::OracleKind::Verus);
    // Placeholders in the baseline command expand per Verus mutant, so a
    // `-p {package}` or `--verify-module {module}` baseline verifies exactly
    // the scope its mutants do. Identical expansions share one baseline run.
    for mutant in mutants
        .iter()
        .filter(|mutant| mutant.oracle.kind == crate::model::OracleKind::Verus)
    {
        let command = oracle::expand(&verification.baseline_command, mutant, worker);
        let encoded = serde_json::to_vec(&(
            &command,
            &crate::model::OracleKind::Verus,
            Option::<usize>::None,
        ))?;
        let key = hex::encode(Sha256::digest(encoded));
        commands.entry(key[..12].to_string()).or_insert(Baseline {
            command,
            kind: crate::model::OracleKind::Verus,
            required_test_count: None,
            package: mutant.package.clone(),
        });
    }
    Ok(commands)
}

fn source_digest(root: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !digest_excluded(root, entry.path()))
    {
        let entry = entry?;
        let relative = entry.path().strip_prefix(root)?;
        if !entry.file_type().is_file() {
            continue;
        }
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(fs::read(entry.path())?);
        hasher.update([0]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn digest_excluded(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(|part| {
            let part = part.as_os_str();
            part == ".git" || part == "target" || part == ".verus-mutants"
        })
    })
}

#[cfg(test)]
mod tests {
    use super::discover_all;

    fn one_each(mutants: Vec<crate::model::Mutant>) -> Vec<Vec<crate::model::Mutant>> {
        mutants.into_iter().map(|m| vec![m]).collect()
    }

    fn probe(id: &str, operator: &str, scope: (usize, usize)) -> crate::model::Mutant {
        crate::model::Mutant {
            id: id.into(),
            campaign: crate::model::Campaign::Exec,
            operator: operator.into(),
            package: "p".into(),
            file: "src/lib.rs".into(),
            function: Some(id.into()),
            start: scope.0,
            end: scope.0 + 1,
            original: "{".into(),
            replacement: "{ assert(false);".into(),
            expected_occurrences: 1,
            detail: None,
            scope: Some(scope),
            branch: None,
            before_reveals: None,
            needs_package: false,
            inline: Vec::new(),
            edits: Vec::new(),
            oracle: crate::model::OracleSpec {
                kind: crate::model::OracleKind::Verus,
                package: None,
                command: Vec::new(),
                expected_pattern: None,
                refused_by: None,
                obligation: None,
                invalid_pattern: None,
                required_test_count: None,
                site_module: None,
            },
        }
    }

    /// `--in-diff` keeps the vacuity probes of the functions holding a changed line only.
    /// Two files of one package go into one run, each probe judged in its own
    /// file; a run that reports nothing is repeated file by file.
    #[test]
    fn the_files_of_a_package_share_one_vacuity_run_and_part_when_it_says_nothing() {
        let probe_in = |id: &str, file: &str| {
            let mut m = probe(id, crate::model::VACUITY_OPERATOR, (3, 9));
            m.file = file.into();
            m
        };
        let two = vec![probe_in("a", "src/a.rs"), probe_in("b", "src/b.rs")];
        let ids = |units: &[Vec<crate::model::Mutant>]| -> Vec<usize> {
            units.iter().map(Vec::len).collect()
        };
        assert_eq!(ids(&super::work_units(two.clone(), false, |_| true)), [2]);
        assert_eq!(
            ids(&super::work_units(two.clone(), false, |_| false)),
            [1, 1]
        );
        let many: Vec<_> = (0..super::FILES_A_RUN + 1)
            .map(|i| probe_in("a", &format!("src/m{i}.rs")))
            .collect();
        assert_eq!(
            ids(&super::work_units(many, false, |_| true)),
            [super::FILES_A_RUN, 1]
        );

        // A command that names one module answers for the probes of one: the file's others go into a run of their own.
        let mut parts = vec![probe_in("a", "src/a.rs"); 3];
        parts[1].inline = vec!["deep".into()];
        assert_eq!(ids(&super::work_units(parts.clone(), false, |_| true)), [3]);
        assert_eq!(ids(&super::work_units(parts, true, |_| false)), [2, 1]);

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target/verus-mutants/logs")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "mod a;\nmod b;\n").unwrap();
        for f in ["src/a.rs", "src/b.rs"] {
            std::fs::write(dir.path().join(f), "fn{ }\n\n").unwrap();
        }
        // The compiler reads `b`, so its verdict stands after one more run.
        const KNOWS: &str = "if grep -q verus_mutants_no_such_function src/b.rs; then \
             echo 'error[E0425]: cannot find function `verus_mutants_no_such_function` in this scope'; \
             echo ' --> src/b.rs:1:4'; exit 1; fi;";
        // `a` is refused at its assertion and `b` is not. With `both`, a run of both modules reports nothing.
        let outcomes = |both: &str| {
            let script = format!(
                "echo \"$*\" >> runs; {KNOWS} case \"$*\" in *a*b*) {both} ;; esac; case \"$*\" in *a*) \
                 printf 'error: assertion failed\\n --> src/a.rs:1:3\\n';; esac; \
                 echo 'verification results:: 1 verified, 1 errors'; exit 1"
            );
            let words = ["sh", "-c", &script, "x", "--verify-module", "{module}"];
            let verification = crate::config::VerificationConfig {
                vacuity_command: words.map(str::to_owned).to_vec(),
                ..crate::config::VerificationConfig::default()
            };
            let mut batch = two.clone();
            for m in &mut batch {
                (m.start, m.end, m.scope) = (2, 3, Some((0, 5)));
            }
            let _ = std::fs::remove_file(dir.path().join("runs"));
            let target = dir.path().join("t");
            let results = super::execute_vacuity_batch(
                0,
                dir.path(),
                dir.path(),
                &target,
                batch,
                &verification,
            )
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap(),
                "fn{ }\n\n"
            );
            let runs = std::fs::read_to_string(dir.path().join("runs")).unwrap();
            let outcomes: Vec<_> = results.into_iter().map(|r| r.outcome).collect();
            (outcomes, runs.lines().count())
        };
        use crate::model::Outcome::{KilledByProof, Vacuous};
        assert_eq!(outcomes(":"), (vec![KilledByProof, Vacuous], 2));
        assert_eq!(outcomes("exit 1"), (vec![KilledByProof, Vacuous], 4));

        // `a` is over the limit with the first command: the retry command is asked for it alone.
        let words = |script: &str| {
            ["sh", "-c", script, "x", "--verify-module", "{module}"]
                .map(str::to_owned)
                .to_vec()
        };
        let verification = crate::config::VerificationConfig {
            vacuity_command: words(&format!(
                "{KNOWS} printf 'error: Resource limit (rlimit) exceeded\\n --> src/a.rs:1:1\\nverification results:: 1 verified, 1 errors\\n'; exit 1",
            )),
            vacuity_retry_command: words(
                "echo \"$*\" > retry; printf 'error: assertion failed\\n --> src/a.rs:1:3\\nverification results:: 0 verified, 1 errors\\n'; exit 1",
            ),
            ..crate::config::VerificationConfig::default()
        };
        let mut batch = two.clone();
        for m in &mut batch {
            (m.start, m.end, m.scope) = (2, 3, Some((0, 5)));
        }
        let results = super::execute_vacuity_batch(
            0,
            dir.path(),
            dir.path(),
            &dir.path().join("t"),
            batch,
            &verification,
        )
        .unwrap();
        let outcomes: Vec<_> = results.iter().map(|r| r.outcome.clone()).collect();
        assert_eq!(outcomes, [KilledByProof, Vacuous]);
        assert!(results[0]
            .diagnostic
            .as_ref()
            .unwrap()
            .contains("the retry command"));
        let asked = std::fs::read_to_string(dir.path().join("retry")).unwrap();
        assert_eq!(asked, "--verify-module a\n");

        // With leading reveals it is asked before them, in that same one run.
        std::fs::write(dir.path().join("src/a.rs"), "fn{ r; }\n\n").unwrap();
        let mut revealed = two[0].clone();
        (revealed.start, revealed.end, revealed.scope) = (4, 6, Some((0, 8)));
        (revealed.original, revealed.replacement) = ("r;".into(), "r; assert(false);".into());
        revealed.before_reveals = Some((2, 3, "{ assert(false);".into()));
        let results = super::execute_vacuity_batch(
            0,
            dir.path(),
            dir.path(),
            &dir.path().join("t"),
            vec![revealed],
            &verification,
        )
        .unwrap();
        assert_eq!(results[0].outcome, KilledByProof);
        assert!(results[0]
            .diagnostic
            .as_ref()
            .unwrap()
            .contains("before the reveals"));
    }

    /// Planted: a stub for a build that leaves functions out. `src/a.rs` is in the build and `src/b.rs` is not, whatever
    /// their requires say; and a module the crate does not know.
    #[test]
    fn a_probe_whose_function_is_not_in_the_build_is_not_judged() {
        use crate::model::Outcome::{InfrastructureFailure, NotInBuild, Vacuous};
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target/verus-mutants/logs")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "mod a;\nmod b;\n").unwrap();
        for f in ["src/a.rs", "src/b.rs"] {
            std::fs::write(dir.path().join(f), "fn{ }\n\n").unwrap();
        }
        let batch: Vec<_> = ["a", "b"]
            .map(|name| {
                let mut m = probe(name, crate::model::VACUITY_OPERATOR, (2, 3));
                m.file = format!("src/{name}.rs").into();
                m.scope = Some((0, 5));
                m
            })
            .to_vec();
        let run = |script: &str, batch: &[crate::model::Mutant]| {
            let verification = crate::config::VerificationConfig {
                vacuity_command: ["sh", "-c", script, "x", "--verify-module", "{module}"]
                    .map(str::to_owned)
                    .to_vec(),
                ..crate::config::VerificationConfig::default()
            };
            super::execute_vacuity_batch(
                0,
                dir.path(),
                dir.path(),
                &dir.path().join("t"),
                batch.to_vec(),
                &verification,
            )
            .unwrap()
            .into_iter()
            .map(|r| r.outcome)
            .collect::<Vec<_>>()
        };
        let reads = |file: &str| {
            format!(
                "if grep -q verus_mutants_no_such_function {file}; then \
                 echo 'error[E0425]: cannot find function `verus_mutants_no_such_function` in this scope'; \
                 echo ' --> {file}:1:4'; exit 1; fi; "
            )
        };
        let verified = "echo 'verification results:: 1 verified, 0 errors'";
        let unknown = "echo 'error: could not find module b specified by --verify-module or --verify-only-module'";
        let reads_a = reads("src/a.rs");
        assert_eq!(
            run(&format!("{reads_a}{verified}"), &batch),
            [Vacuous, NotInBuild]
        );
        assert_eq!(run(verified, &batch), [NotInBuild, NotInBuild]);
        assert_eq!(run(unknown, &batch[1..]), [NotInBuild]);
        // The function is there and its module is not known: that is a fault of the tool, and it stays one.
        assert_eq!(
            run(&format!("{}{unknown}", reads("src/b.rs")), &batch[1..]),
            [InfrastructureFailure]
        );
        // One file, a function in it and one in a module the build does not have: the first is still judged, once it is asked alone.
        let mut both = vec![batch[0].clone(), batch[0].clone()];
        both[1].id = "in_b".into();
        both[1].inline = vec!["gone".into()];
        std::fs::write(dir.path().join("src/a.rs"), "fn{ }\n\nfn{ }\n").unwrap();
        (both[1].start, both[1].end, both[1].scope) = (9, 10, Some((7, 12)));
        let first_line = "if head -1 src/a.rs | grep -q verus_mutants_no_such_function; then \
             echo 'error[E0425]: cannot find function `verus_mutants_no_such_function` in this scope'; \
             echo ' --> src/a.rs:1:4'; exit 1; fi; \
             case \"$*\" in *gone*) echo 'error: could not find module a::gone specified by --verify-module'; exit 1;; esac; \
             printf 'error: assertion failed\\n --> src/a.rs:1:4\\nverification results:: 0 verified, 1 errors\\n'; exit 1";
        assert_eq!(
            run(first_line, &both),
            [crate::model::Outcome::KilledByProof, NotInBuild]
        );
        // Nothing is known from a run that ends otherwise: the first answer stands.
        let dies =
            "if grep -q verus_mutants_no_such_function src/b.rs; then echo killed; exit 9; fi; ";
        assert_eq!(run(&format!("{dies}{verified}"), &batch[1..]), [Vacuous]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/b.rs")).unwrap(),
            "fn{ }\n\n"
        );
    }

    #[test]
    fn a_diff_selects_the_probes_of_the_functions_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        // lines 1-3: fn a; lines 5-7: fn b.
        let text = "fn a()\n{\n}\n\nfn b()\n{\n}\n";
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), text).unwrap();
        let b_start = text.find("fn b").unwrap();
        let all = || {
            vec![
                probe("a", crate::model::VACUITY_OPERATOR, (0, b_start - 2)),
                probe(
                    "b",
                    crate::model::VACUITY_OPERATOR,
                    (b_start, text.len() - 1),
                ),
                probe("x", "condition-to-true", (0, 1)),
            ]
        };
        let ids = |mutants: &[crate::model::Mutant]| {
            mutants.iter().map(|m| m.id.clone()).collect::<Vec<_>>()
        };
        let mut lines = super::ChangedLines::new();
        lines.insert("src/lib.rs".into(), Some(vec![(6, 6)]));
        let mut mutants = all();
        super::retain_changed_functions(&mut mutants, dir.path(), &lines).unwrap();
        assert_eq!(
            ids(&mutants),
            ["b", "x"],
            "only b holds line 6; other operators untouched"
        );
        lines.insert("src/lib.rs".into(), None);
        let mut mutants = all();
        super::retain_changed_functions(&mut mutants, dir.path(), &lines).unwrap();
        assert_eq!(
            ids(&mutants),
            ["a", "b", "x"],
            "an untracked file counts whole"
        );
        let mut mutants = all();
        super::retain_changed_functions(&mut mutants, dir.path(), &super::ChangedLines::new())
            .unwrap();
        assert_eq!(ids(&mutants), ["x"], "an unchanged file has no probe");
        // Two branches of `b`: one line apart, and only the one that holds the changed line is asked.
        let branch = |id: &str, at: usize| {
            let mut m = probe(id, crate::model::BRANCH_OPERATOR, (b_start, text.len() - 1));
            m.branch = Some((at, at + 1));
            m
        };
        let mut mutants = vec![branch("open", b_start + 7), branch("close", b_start + 9)];
        lines.insert("src/lib.rs".into(), Some(vec![(6, 6)]));
        super::retain_changed_functions(&mut mutants, dir.path(), &lines).unwrap();
        assert_eq!(ids(&mutants), ["open"]);
    }

    /// A dependent whose key sorts first is baselined after its dependency, so each prints its own summary.
    #[test]
    fn a_workers_baselines_run_dependencies_first() {
        use super::{dependencies_first, Baseline, Dependents};
        let baseline = |package: &str| Baseline {
            command: vec![
                "cargo".into(),
                "verus".into(),
                "build".into(),
                "-p".into(),
                package.into(),
            ],
            kind: crate::model::OracleKind::Verus,
            required_test_count: None,
            package: package.into(),
        };
        // Keys: the dependent `app` sorts before its dependency `base`, and `lone` depends on neither.
        let commands = [
            ("0a", baseline("app")),
            ("1b", baseline("base")),
            ("2c", baseline("lone")),
        ]
        .into_iter()
        .map(|(k, b)| (k.to_string(), b))
        .collect();
        let mut dependents = Dependents::new();
        dependents.insert("base".into(), vec!["app".into()]);
        let order: Vec<&str> = dependencies_first(&commands, &dependents)
            .iter()
            .map(|(_, b)| b.package.as_str())
            .collect();
        assert_eq!(order, ["base", "lone", "app"]);
        // With no dependency edges the order is the key order.
        let order: Vec<&str> = dependencies_first(&commands, &Dependents::new())
            .iter()
            .map(|(_, b)| b.package.as_str())
            .collect();
        assert_eq!(order, ["app", "base", "lone"]);
    }
    use crate::config;
    use crate::model::{Campaign, OracleKind};
    use std::fs;

    fn project() -> tempfile::TempDir {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join("src")).unwrap();
        fs::write(
            project.path().join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            project.path().join("src/lib.rs"),
            "verus! { fn checked(x: i32) -> bool { if x > 0 { true } else { false } } }\n",
        )
        .unwrap();
        project
    }

    #[test]
    fn a_listed_probe_goes_before_the_reveals_and_a_stale_entry_is_refused() {
        let project = project();
        let source = "verus! {\nproof fn lemma_r(x: nat)\n    requires p(x),\n{\n    reveal(p);\n    assert(x > 0);\n}\n\
                      proof fn lemma_n(x: nat)\n    requires p(x),\n{\n    assert(x > 0);\n}\n}\n";
        fs::write(project.path().join("src/lib.rs"), source).unwrap();
        let probes = |listed: &[&str]| {
            let mut loaded = config::load(project.path()).unwrap();
            loaded.config.operators.vacuous_requires = true;
            loaded.config.verification.vacuity_before_reveals =
                listed.iter().map(|entry| (*entry).to_owned()).collect();
            discover_all(&loaded, super::Selection::AutomaticOnly)
        };
        let of = |mutants: Vec<crate::model::Mutant>, name: &str| {
            let mut found = mutants
                .into_iter()
                .filter(|m| m.is_vacuity() && m.function.as_deref() == Some(name));
            found.next().unwrap()
        };
        let applied = |m: &crate::model::Mutant| {
            assert_eq!(&source[m.start..m.end], m.original);
            format!(
                "{}{}{}",
                &source[..m.start],
                m.replacement,
                &source[m.end..]
            )
        };
        let plain = of(probes(&[]).unwrap(), "lemma_r");
        assert!(applied(&plain).contains("reveal(p); assert(false);"));
        let listed = probes(&["src/lib.rs::lemma_r"]).unwrap();
        let moved = of(listed.clone(), "lemma_r");
        assert!(
            applied(&moved).contains("{ assert(false);\n    reveal(p);"),
            "{}",
            applied(&moved)
        );
        assert_eq!(
            (&moved.id, moved.before_reveals.is_none()),
            (&plain.id, true)
        );
        assert!(moved
            .detail
            .unwrap()
            .ends_with(", asked before the reveals"));
        assert_eq!(
            of(listed, "lemma_n").detail,
            of(probes(&[]).unwrap(), "lemma_n").detail
        );
        // `check` is `list`'s, without the vacuity operator: it takes and refuses the same entries.
        let check = |listed: &[&str]| {
            let mut loaded = config::load(project.path()).unwrap();
            loaded.config.verification.vacuity_before_reveals =
                listed.iter().map(|entry| (*entry).to_owned()).collect();
            super::check_before_reveals(&loaded)
        };
        check(&[]).unwrap();
        check(&["src/lib.rs::lemma_r"]).unwrap();
        let stale = [
            "src/lib.rs::lemma_n",
            "src/lib.rs::gone",
            "src/other.rs::lemma_r",
            "no_file",
        ];
        for entry in stale {
            let error = probes(&[entry]).unwrap_err().to_string();
            assert!(error.contains(entry), "{error}");
            let error = check(&[entry]).unwrap_err().to_string();
            assert!(error.contains(entry), "{error}");
        }
        let mut all = stale.to_vec();
        all.push("src/lib.rs::lemma_r");
        let error = check(&all).unwrap_err().to_string();
        assert!(stale.iter().all(|entry| error.contains(entry)), "{error}");
        assert!(!error.contains("src/lib.rs::lemma_r"), "{error}");
    }

    #[test]
    fn the_shards_of_a_selection_are_the_selection() {
        let all: Vec<usize> = (0..7).collect();
        for of in 1..9 {
            let mut seen: Vec<usize> = (1..=of)
                .flat_map(|shard| super::in_shard(all.clone(), shard, of))
                .collect();
            seen.sort_unstable();
            assert_eq!(seen, all, "{of} shards");
        }
        assert_eq!(super::parse_shard("2/3"), Ok((2, 3)));
        for bad in ["0/3", "4/3", "3", "a/b", "1/0"] {
            assert!(super::parse_shard(bad).is_err(), "{bad}");
        }
    }

    /// Two packages' baselines in one worker's target directory, the build of `app` also verifying its dependency
    /// `base` (as `cargo verus build -p app` does) and a package already built printing no summary (as Cargo's fresh
    /// replay does). Dependencies first, both baselines print their summaries; the reverse order (the dependent
    /// first) leaves `base` fresh, and its baseline is refused for printing no positive summary.
    #[test]
    fn a_dependent_scheduled_before_its_dependency_still_gets_both_summaries() {
        use super::Dependents;
        let project = project();
        fs::create_dir_all(project.path().join("target/verus-mutants/logs")).unwrap();
        let loaded = config::load(project.path()).unwrap();
        let one = discover_all(&loaded, super::Selection::All)
            .unwrap()
            .remove(0);
        let as_package = |package: &str| {
            let mut m = one.clone();
            m.package = package.into();
            m.oracle.package = Some(package.into());
            m.id = format!("{}-{package}", m.id);
            m
        };
        let mutants = vec![as_package("app"), as_package("base")];
        let script = "t={target}; p={package}; mkdir -p \"$t\"; \
                      if [ -e \"$t/$p.built\" ]; then exit 0; fi; touch \"$t/$p.built\"; \
                      if [ \"$p\" = app ]; then touch \"$t/base.built\"; fi; \
                      echo 'verification results:: 1 verified, 0 errors'";
        let verification = config::VerificationConfig {
            baseline_command: vec!["sh".into(), "-c".into(), script.into()],
            command: vec![
                "sh".into(),
                "-c".into(),
                "echo 'error: assertion failed'; exit 1".into(),
            ],
            ..config::VerificationConfig::default()
        };
        let run = |dependents: &Dependents| {
            super::execute_worker(
                0,
                project.path(),
                one_each(mutants.clone()),
                &verification,
                dependents,
                &Default::default(),
                false,
            )
        };
        let mut dependents = Dependents::new();
        dependents.insert("base".into(), vec!["app".into()]);
        assert_eq!(run(&dependents).unwrap().0.len(), 2);
        // The same graph read backwards puts `app` first: `base` is then fresh and prints nothing.
        let mut reversed = Dependents::new();
        reversed.insert("app".into(), vec!["base".into()]);
        let err = run(&reversed).unwrap_err();
        assert!(
            err.to_string()
                .contains("without a positive verification summary"),
            "{err}"
        );
    }

    /// `--worker-root`: a second run over the same, unchanged project keeps the worker's target warm, and the
    /// baseline still verifies its package. The stand-in build prints a summary only when the crate root is newer
    /// than its last build (as Cargo replays an unchanged package as fresh); the tool's touch of the crate root makes
    /// the second run print it, so the positive-summary check passes on a warm target.
    #[test]
    fn a_warm_worker_root_still_verifies_the_baseline_package() {
        let project = project();
        fs::create_dir_all(project.path().join("target/verus-mutants/logs")).unwrap();
        let loaded = config::load(project.path()).unwrap();
        let mut mutants = discover_all(&loaded, super::Selection::All).unwrap();
        mutants.truncate(1);
        let script = "t={target}; mkdir -p \"$t\"; \
                      if [ -e \"$t/stamp\" ] && [ ! src/lib.rs -nt \"$t/stamp\" ]; then exit 0; fi; \
                      sleep 1; touch \"$t/stamp\"; echo 'verification results:: 1 verified, 0 errors'";
        let verification = config::VerificationConfig {
            baseline_command: vec!["sh".into(), "-c".into(), script.into()],
            command: vec![
                "sh".into(),
                "-c".into(),
                "echo 'error: assertion failed'; exit 1".into(),
            ],
            ..config::VerificationConfig::default()
        };
        let workers = tempfile::tempdir().unwrap();
        let place = super::WorkerPlace::of(Some(workers.path()), &mutants, project.path()).unwrap();
        for run in 0..2 {
            if run == 1 {
                // The crate root as an unchanged file after a night: older than the last build. (Restoring the
                // first run's mutant gave it a new mtime, which would rebuild it anyway.)
                let lib = workers.path().join("worker-0/source/src/lib.rs");
                let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
                fs::File::options()
                    .append(true)
                    .open(lib)
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
            let (results, clean) = super::execute_worker(
                0,
                project.path(),
                one_each(mutants.clone()),
                &verification,
                &Default::default(),
                &place,
                false,
            )
            .unwrap();
            assert_eq!(results.len(), 1);
            assert!(clean.iter().all(|clean| clean.verified > Some(0)));
        }
        assert!(
            workers.path().join("worker-0/target/stamp").exists(),
            "the target is the worker root's"
        );
    }

    #[test]
    fn baseline_command_expands_package_per_mutant_package() {
        let project = project();
        let loaded = config::load(project.path()).unwrap();
        let mutants = discover_all(&loaded, super::Selection::All).unwrap();
        let verification = config::VerificationConfig {
            baseline_command: vec!["verify".into(), "-p".into(), "{package}".into()],
            ..config::VerificationConfig::default()
        };
        let commands =
            super::baseline_commands(&mutants, &verification, 0, &Default::default()).unwrap();
        assert_eq!(commands.len(), 1);
        let baseline = commands.values().next().unwrap();
        assert_eq!(baseline.command, ["verify", "-p", "fixture"]);
    }

    #[test]
    fn a_slow_baseline_gets_the_baseline_timeout_not_the_mutant_timeout() {
        let project = project();
        fs::create_dir_all(project.path().join("target/verus-mutants/logs")).unwrap();
        let loaded = config::load(project.path()).unwrap();
        let mut mutants = discover_all(&loaded, super::Selection::All).unwrap();
        mutants.truncate(1);
        let sh = |script: &str| vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()];
        let mut verification = config::VerificationConfig {
            // The baseline outlasts the mutant limit; each mutant fails at once.
            baseline_command: sh("sleep 2; echo 'verification results:: 1 verified, 0 errors'"),
            command: sh("echo 'error: assertion failed'; exit 1"),
            timeout_seconds: 1,
            baseline_timeout_seconds: Some(60),
            ..config::VerificationConfig::default()
        };
        let (results, _) = super::execute_worker(
            0,
            project.path(),
            one_each(mutants.clone()),
            &verification,
            &Default::default(),
            &Default::default(),
            false,
        )
        .unwrap();
        assert_eq!(results.len(), 1);

        verification.baseline_timeout_seconds = None;
        let err = super::execute_worker(
            0,
            project.path(),
            one_each(mutants),
            &verification,
            &Default::default(),
            &Default::default(),
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("baseline timed out"), "{err}");
    }

    #[test]
    fn zero_config_discovers_exec_mutants() {
        let project = project();
        let loaded = config::load(project.path()).unwrap();
        let mutants = discover_all(&loaded, super::Selection::All).unwrap();

        assert!(!mutants.is_empty());
        assert!(mutants.iter().all(|mutant| {
            mutant.campaign == Campaign::Exec
                && mutant.package == "fixture"
                && mutant.oracle.kind == OracleKind::Verus
        }));
        assert_eq!(
            loaded.config.verification.command,
            ["cargo", "verus", "build", "-p", "{package}"]
        );
    }

    #[test]
    fn manual_mutant_infers_package_and_verus_oracle() {
        let project = project();
        fs::write(
            project.path().join(".verus-mutants.toml"),
            r#"
[[manual_mutant]]
id = "M-TRUE"
file = "src/lib.rs"
replace = "x > 0"
with = "true"
"#,
        )
        .unwrap();
        let loaded = config::load(project.path()).unwrap();
        let mutants = discover_all(&loaded, super::Selection::ManualOnly).unwrap();

        assert_eq!(mutants.len(), 1);
        assert_eq!(mutants[0].package, "fixture");
        assert_eq!(mutants[0].oracle.kind, OracleKind::Verus);
    }
}
