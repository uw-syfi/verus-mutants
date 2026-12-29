//! Reads the kept runs of an earlier campaign again, by today's rule and without running anything: what each verdict was, what it
//! is, and which runs do not hold enough to say.
//!
//! A run can be read again from its log and its entry in `summary.json` (exit status, mutant, command), on the source it ran on:
//! the site of a mutant is a function, and an error is a line, so the lines of that source with the mutant in it are needed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::edits;
use crate::find;
use crate::model::{Campaign, Class, Evidence, Mutant, MutantResult, Outcome, RunSummary};
use crate::oracle;
use crate::planted;
use crate::reading::{self, Kind, Reading};
use crate::verdict::{self, Finding};

#[derive(Serialize)]
struct Again {
    id: String,
    summary: PathBuf,
    before: Outcome,
    /// `None`: the kept run does not say; `why` tells what is missing.
    verdict: Option<Class>,
    outcome: Option<Outcome>,
    why: Option<String>,
    evidence: Option<Evidence>,
}

/// Prints how the results of `summaries` read now. `logs`: where their logs are, by file name (none: in `logs` beside each summary).
/// `own`: `verification.proof_messages`.
pub fn replay(
    root: &Path,
    summaries: &[PathBuf],
    logs: Option<&Path>,
    own: &[String],
    json: bool,
) -> Result<()> {
    let mut all = Vec::new();
    for path in summaries {
        let text = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let summary: RunSummary =
            serde_json::from_slice(&text).with_context(|| format!("parsing {}", path.display()))?;
        let beside = path.parent().unwrap_or(Path::new(".")).join("logs");
        let logs = logs.unwrap_or(&beside);
        for result in summary.results {
            let (found, missing) = match again(root, &result, logs, own) {
                Ok(found) => (Some(found), None),
                Err(why) => (None, Some(why)),
            };
            all.push(Again {
                id: result.mutant.id,
                summary: path.clone(),
                before: result.outcome,
                verdict: found.as_ref().map(|found| found.class),
                outcome: found.as_ref().map(|found| found.outcome.clone()),
                evidence: found.as_ref().and_then(|found| found.evidence.clone()),
                why: found.and_then(|found| found.why).or(missing),
            });
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    let mut table: BTreeMap<(String, String), usize> = BTreeMap::new();
    for one in &all {
        let now = one
            .verdict
            .map_or("(not enough kept)".into(), |class| word(&class));
        *table.entry((word(&one.before), now)).or_default() += 1;
    }
    println!(
        "{} results, by today's rule ({}):",
        all.len(),
        crate::model::VERDICT_RULE
    );
    for ((before, now), count) in &table {
        println!("{count:>7}  {before} -> {now}");
    }
    let changed: Vec<_> = all
        .iter()
        .filter(|one| one.outcome.as_ref() != Some(&one.before))
        .collect();
    println!(
        "\n{} with another outcome, or without enough to say:",
        changed.len()
    );
    for one in changed {
        let now = one
            .verdict
            .map_or("(not enough kept)".into(), |class| word(&class));
        println!(
            "  {}: {} -> {now}: {}",
            one.id,
            word(&one.before),
            one.why.as_deref().unwrap_or_default()
        );
    }
    Ok(())
}

/// The word that a value has in JSON.
fn word(value: &impl Serialize) -> String {
    let value = serde_json::to_value(value).unwrap_or_default();
    value.as_str().unwrap_or("?").to_owned()
}

/// The verdict on `result` as its kept run gives it now; `Err`: what the kept run lacks.
fn again(
    root: &Path,
    result: &MutantResult,
    logs: &Path,
    own: &[String],
) -> Result<Finding, String> {
    let mutant = &result.mutant;
    if mutant.is_vacuity() || mutant.is_redundancy() {
        return Err(
            "vacuity probes and redundancy mutants are not read again: ask them again".into(),
        );
    }
    let name = result.log.file_name().ok_or("its entry names no log")?;
    let log = fs::read_to_string(logs.join(name))
        .map_err(|error| format!("no log {}: {error}", name.to_string_lossy()))?;
    let timed_out = result.returncode.is_none() && result.outcome == Outcome::Timeout;
    let (reading, output) = reading::read(result.returncode, timed_out, last_run(&log), own);
    if result.returncode == Some(0) {
        // Why an exit status of 0 did not count stood in Cargo's directory, not in the log.
        if result.outcome == Outcome::InfrastructureFailure {
            let why = result.diagnostic.clone();
            return Ok(Finding::new(Class::Incomplete, why));
        }
        if oracle::verified_nothing(&result.command, &output) {
            let why = oracle::REPLAYED.to_owned();
            return Ok(Finding::new(Class::Incomplete, Some(why)));
        }
    }
    if name.to_string_lossy().starts_with("together-") {
        shared(&reading)?;
    }
    let source = tempfile::tempdir().map_err(|error| error.to_string())?;
    let texts = planted_texts(root, mutant)?;
    lay(root, source.path(), &texts, &reading).map_err(|error| format!("{error:#}"))?;
    Ok(verdict::classify(source.path(), mutant, &reading, &output))
}

/// A log of a control whose module was asked first holds both runs, each below its command; the last one decided.
fn last_run(log: &str) -> &str {
    let heads = log.match_indices("==== ").filter(|(at, _)| {
        let starts = *at == 0 || log.as_bytes()[at - 1] == b'\n';
        starts
            && log[*at..]
                .lines()
                .next()
                .is_some_and(|line| line.ends_with(" ===="))
    });
    let last = heads.last().map(|(at, _)| &log[at..]);
    last.and_then(|run| run.split_once('\n'))
        .map_or(log, |(_, run)| run)
}

/// Whether a run of several controls counts by today's rule: each error is known, and each that Verus counted is on the page.
fn shared(reading: &Reading) -> Result<(), String> {
    let counted: usize = reading.counts.iter().map(|counts| counts.errors).sum();
    let unknown = |error: &reading::Error| matches!(error.kind, Kind::Unknown | Kind::Compiler);
    if reading.errors.len() < counted || reading.errors.iter().any(unknown) {
        return Err(
            "it shared a run with an error that is unknown or not on the page: ask it alone".into(),
        );
    }
    Ok(())
}

/// The files that `mutant` changes, with it in them.
fn planted_texts(root: &Path, mutant: &Mutant) -> Result<BTreeMap<PathBuf, String>, String> {
    let read = |file: &Path| planted::read(root, file);
    if !mutant.edits.is_empty() {
        return edits::plant(&mutant.edits, read)
            .map_err(|why| format!("the source is not the one it ran on: {why}"));
    }
    if mutant.campaign != Campaign::Manual {
        return Ok(BTreeMap::new());
    }
    let source = read(&mutant.file)?;
    let spans = find::spans(
        &source,
        &mutant.original,
        mutant.function.as_deref(),
        mutant.expected_occurrences,
    )
    .map_err(|why| format!("the source is not the one it ran on: {why}"))?;
    let with = find::replacement(&mutant.original, &mutant.replacement);
    Ok(BTreeMap::from([(
        mutant.file.clone(),
        find::apply(&source, &spans, with),
    )]))
}

/// Puts the files that the errors of `reading` name into `source`: those of `texts` as they are there, the others from `root`.
fn lay(
    root: &Path,
    source: &Path,
    texts: &BTreeMap<PathBuf, String>,
    reading: &Reading,
) -> Result<()> {
    let write = |file: &Path, text: &str| -> Result<()> {
        let path = source.join(file);
        fs::create_dir_all(path.parent().context("a file without a directory")?)?;
        Ok(fs::write(path, text)?)
    };
    for (file, text) in texts {
        write(file, text)?;
    }
    for (file, _) in reading.errors.iter().flat_map(|error| &error.report.spans) {
        let file = Path::new(file);
        // An absolute path, or one out of the workspace, is no file of the project's.
        let inside = file
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if inside && !texts.contains_key(file) {
            if let Ok(text) = fs::read_to_string(root.join(file)) {
                write(file, &text)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_run_of_a_log_decided() {
        let two = "==== cargo a ====\nerror: x\n==== cargo b ====\nerror: y\n";
        assert_eq!(last_run(two), "error: y\n");
        assert_eq!(
            last_run("error: ==== x ====\nerror: y\n"),
            "error: ==== x ====\nerror: y\n"
        );
    }
}
