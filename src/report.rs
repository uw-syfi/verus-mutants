use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};

use crate::model::{Class, Mutant, Outcome, PlainResult, PlainSummary, RunSummary, Verdict};

/// `turns`: the run of its package that each control shares with others, by its id; the others have no `turn`.
pub fn print_list(mutants: &[Mutant], json: bool, turns: &BTreeMap<String, usize>) -> Result<()> {
    if json {
        let mut list = serde_json::to_value(mutants)?;
        for item in list.as_array_mut().into_iter().flatten() {
            if let Some(turn) = item["id"].as_str().and_then(|id| turns.get(id)) {
                item["turn"] = (*turn).into();
            }
        }
        println!("{}", serde_json::to_string_pretty(&list)?);
    } else {
        for mutant in mutants {
            println!(
                "{}  {:<31} {}::{}  {}",
                mutant.id,
                mutant.operator,
                mutant.package,
                subject_name(mutant),
                mutant.file.display()
            );
        }
        println!("{} mutants", mutants.len());
    }
    Ok(())
}

/// Takes the summary of an earlier run away.
pub fn forget(root: &Path) -> Result<()> {
    let path = root.join("target/verus-mutants/summary.json");
    match fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing the old {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// How many results are of `class`, of those with this outcome.
fn of_class(summary: &RunSummary, class: Class) -> usize {
    let of = summary.results.iter();
    of.filter(|result| result.verdict == Some(class)).count()
}

pub fn publish(root: &Path, summary: &RunSummary, json_stdout: bool) -> Result<()> {
    let output = root.join("target/verus-mutants");
    fs::create_dir_all(&output)?;
    let final_path = output.join("summary.json");
    let temporary = output.join(".summary.json.tmp");
    let mut file = fs::File::create(&temporary)?;
    serde_json::to_writer_pretty(&mut file, summary)?;
    writeln!(file)?;
    file.sync_all()?;
    fs::rename(&temporary, &final_path).context("atomically publishing mutation summary")?;
    if json_stdout {
        println!("{}", serde_json::to_string_pretty(summary)?);
    } else {
        let count = |outcome| {
            summary
                .results
                .iter()
                .filter(|result| result.outcome == outcome)
                .count()
        };
        println!("\n{} mutants", summary.results.len());
        println!("  {} killed by Verus", count(Outcome::KilledByProof));
        let kills: Vec<_> = summary
            .results
            .iter()
            .filter_map(|result| result.kill.as_ref())
            .collect();
        if !kills.is_empty() {
            let ensures = kills.iter().filter(|kill| kill.from_ensures).count();
            println!(
                "    ({ensures} at an ensures clause, {} in-body)",
                kills.len() - ensures
            );
        }
        println!("  {} killed by tests", count(Outcome::KilledByTest));
        println!("  {} killed by policy", count(Outcome::KilledByPolicy));
        println!(
            "  {} killed by the compiler (planted controls)",
            count(Outcome::KilledByCompiler)
        );
        println!(
            "  {} refused away from their expected site (planted controls)",
            count(Outcome::KilledElsewhere)
        );
        println!("  {} survived", count(Outcome::Survived));
        println!(
            "  {} redundant (findings, not failures)",
            count(Outcome::Redundant)
        );
        println!(
            "  {} vacuous (requires prove false)",
            count(Outcome::Vacuous)
        );
        println!(
            "  {} unreached (branches that nothing reaches)",
            count(Outcome::Unreached)
        );
        println!(
            "  {} not judged (a cfg leaves the function out of the build)",
            count(Outcome::NotInBuild)
        );
        println!("  {} invalid", count(Outcome::Invalid));
        println!("  {} timed out", count(Outcome::Timeout));
        println!(
            "  {} infrastructure failures",
            count(Outcome::InfrastructureFailure)
        );
        for (class, told) in [
            (Class::Crashed, "crashed"),
            (Class::Incomplete, "cut off, or verified nothing"),
            (
                Class::UnknownDiagnostic,
                "with an error this tool does not know",
            ),
            (Class::ToolFailure, "where the command failed"),
        ] {
            match of_class(summary, class) {
                0 => {}
                n => println!("    ({n} {told})"),
            }
        }
        for clean in &summary.baselines {
            let said = match (clean.verified, &clean.proved_at) {
                (_, Some(place)) => format!("not run, proved at {place}"),
                (Some(verified), None) => format!("{verified} verified, 0 errors"),
                (None, None) => "passed, and did not say what it verified".into(),
            };
            println!("  baseline of {}: {said}", clean.package);
        }
        let killed = count(Outcome::KilledByProof)
            + count(Outcome::KilledByTest)
            + count(Outcome::KilledByPolicy)
            + count(Outcome::KilledByCompiler);
        let survived = count(Outcome::Survived);
        if killed + survived > 0 {
            println!(
                "  {:.1}% kill rate (invalid mutants excluded)",
                100.0 * killed as f64 / (killed + survived) as f64
            );
        }
        print_section("Survivors", summary, Outcome::Survived);
        print_section(
            "Refused away from the expected site",
            summary,
            Outcome::KilledElsewhere,
        );
        print_section("Redundant", summary, Outcome::Redundant);
        print_section("Vacuous requires", summary, Outcome::Vacuous);
        print_section("Unreached branches", summary, Outcome::Unreached);
        print_section("Not judged, not in the build", summary, Outcome::NotInBuild);
        print_section("Timed out", summary, Outcome::Timeout);
        print_section(
            "Infrastructure failures",
            summary,
            Outcome::InfrastructureFailure,
        );
        println!("summary: {}", final_path.display());
    }
    Ok(())
}

/// The function a mutant edits, or what stands in for one.
fn subject_name(mutant: &Mutant) -> &str {
    match (&mutant.function, mutant.is_planted()) {
        (Some(function), _) => function,
        (None, true) => mutant.control(),
        (None, false) => "<manual>",
    }
}

/// One line per result with this outcome, naming the function, the clause or
/// branch (for redundancy operators), the file, and the packages verified.
fn print_section(title: &str, summary: &RunSummary, outcome: Outcome) {
    let rows: Vec<_> = summary
        .results
        .iter()
        .filter(|result| result.outcome == outcome)
        .collect();
    if rows.is_empty() {
        return;
    }
    println!("\n{title} ({}):", rows.len());
    for result in rows {
        let mutant = &result.mutant;
        let subject = if mutant.is_planted() {
            format!("control `{}` of {}", mutant.control(), mutant.package)
        } else {
            mutant
                .detail
                .clone()
                .unwrap_or_else(|| format!("{} -> {}", mutant.original, mutant.replacement))
        };
        println!(
            "  {} {}::{} [{}] {}",
            mutant.operator,
            mutant.file.display(),
            subject_name(mutant),
            mutant.id,
            subject
        );
        if outcome != Outcome::Survived && outcome != Outcome::Redundant {
            if let Some(diagnostic) = &result.diagnostic {
                println!("    {diagnostic} (log: {})", result.log.display());
            }
        }
        if !result.verified_packages.is_empty() {
            println!("    re-verified: {}", result.verified_packages.join(", "));
        }
    }
}

/// The `plain` campaign's report, in Markdown: per group what became of its edits, and every edit that no test noticed or
/// that got no answer, with the suites that ran on it.
pub fn plain(summary: &PlainSummary) -> String {
    let mut text = format!(
        "## Edits of plain trusted code (seed `{}`)\n\n\
         A report, no gate. Killed: a test noticed the edit. Survived: every test named beside it ran and passed.\n\n\
         | group | edits | killed | survived | did not compile | timed out | not run | possible edits |\n\
         | --- | --- | --- | --- | --- | --- | --- | --- |\n",
        summary.seed
    );
    for (group, possible) in &summary.possible {
        let of: Vec<_> = summary
            .results
            .iter()
            .filter(|result| &result.edit.group == group)
            .collect();
        let count = |verdict| of.iter().filter(|result| result.verdict == verdict).count();
        text += &format!(
            "| {group} | {} | {} | {} | {} | {} | {} | {possible} |\n",
            of.len(),
            count(Verdict::Killed),
            count(Verdict::Survived),
            count(Verdict::DidNotCompile),
            count(Verdict::TimedOut),
            count(Verdict::NotRun),
        );
    }
    for group in summary.possible.keys() {
        let mut of = summary.results.iter().filter(|r| &r.edit.group == group);
        if of.clone().next().is_some() && of.all(|r| r.verdict == Verdict::NotRun) {
            text += &format!("\n**WARNING: group {group}: no edit was judged.**\n");
        }
    }
    let section = |title: &str, verdict: Verdict| {
        let of: Vec<_> = summary
            .results
            .iter()
            .filter(|result| result.verdict == verdict)
            .map(plain_line)
            .collect();
        if of.is_empty() {
            return String::new();
        }
        format!("\n### {title} ({})\n\n{}", of.len(), of.concat())
    };
    text += &section("Survived", Verdict::Survived);
    text += &section("Timed out", Verdict::TimedOut);
    text += &section("Not run", Verdict::NotRun);
    text += &section("Did not compile", Verdict::DidNotCompile);
    text += &section("Killed", Verdict::Killed);
    text + &plain_files(summary)
}

/// The files the campaign cannot sample, by name: a silent gap would read as a clean report.
pub fn plain_files(summary: &PlainSummary) -> String {
    let mut text = String::new();
    for file in &summary.unnamed {
        text += &format!(
            "\n**WARNING: inventory file {}: in no group and in no `unsampled` entry, so not sampled.**\n",
            file.display()
        );
    }
    for file in &summary.unmounted {
        text += &format!(
            "\n**WARNING: inventory file {}: mounted by no crate, so no test runs it.**\n",
            file.display()
        );
    }
    for file in &summary.empty {
        text += &format!(
            "\nNo edit possible in {}: it holds no such code outside `verus!`.\n",
            file.display()
        );
    }
    if !summary.left_out.is_empty() {
        let names: Vec<_> = summary
            .left_out
            .iter()
            .map(|file| file.display().to_string())
            .collect();
        text += &format!(
            "\nLeft out, test code or not in the build the tests run ({}): {}.\n",
            names.len(),
            names.join(", ")
        );
    }
    text
}

fn plain_line(result: &PlainResult) -> String {
    let mutant = &result.edit.mutant;
    let code = |text: &str| {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = line.chars().take(100).collect();
        let dots = if cut.len() < line.len() { " ..." } else { "" };
        format!("`` {cut}{dots} ``")
    };
    let mut ran: Vec<_> = result
        .ran
        .iter()
        .map(|run| format!("{} ({} tests)", run.suite, run.passed))
        .collect();
    if ran.is_empty() {
        ran.push("no suite to its end".into());
    }
    format!(
        "- `{}:{}` {}: {} becomes {} ({}). Ran and passed: {}.{}\n",
        mutant.file.display(),
        result.edit.line,
        mutant.function.as_deref().unwrap_or("?"),
        code(&mutant.original),
        code(&mutant.replacement),
        mutant.operator,
        ran.join(", "),
        result
            .why
            .as_ref()
            .map(|why| format!(" {why}."))
            .unwrap_or_default()
    )
}
