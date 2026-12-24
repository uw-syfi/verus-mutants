//! Asks the test suites of a group about an edit of plain code. An answer
//! needs tests that ran: a build that fails, a suite that ends without a
//! failing test, or one that ran fewer tests than on the clean tree is told
//! apart from a kill and from a survivor.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};

use crate::config::PlainSuiteConfig;
use crate::materialize;
use crate::model::{PlainEdit, PlainResult, SuiteRun, Verdict};
use crate::oracle::{first_error, passed_test_count, run_process};

/// The suites of one group on one worker: the tests each passes on the clean tree.
pub struct Suites<'a> {
    source: &'a Path,
    target: &'a Path,
    logs: &'a Path,
    suites: Vec<(&'a str, &'a PlainSuiteConfig, usize)>,
}

impl<'a> Suites<'a> {
    /// Runs every suite on the clean tree. One that fails or passes no test is an error: it could not judge an edit.
    /// `None`: that alone took until `until`, as the first build on a new machine can.
    pub fn new(
        source: &'a Path,
        target: &'a Path,
        logs: &'a Path,
        names: &'a [String],
        configs: &'a BTreeMap<String, PlainSuiteConfig>,
        until: Option<Instant>,
    ) -> Result<Option<Self>> {
        let mut suites = Vec::new();
        for name in names {
            let config = configs
                .get(name)
                .with_context(|| format!("no suite {name}"))?;
            let log = logs.join(format!("clean-{name}.log"));
            let mut raw = None;
            for command in [&config.build, &config.command] {
                if command.is_empty() {
                    continue;
                }
                eprintln!("clean {name}: {}", command.join(" "));
                let limit = config.baseline_timeout_seconds.min(left(until));
                let ran = run_process(source, target, command, limit)?;
                fs::write(&log, &ran.output)?;
                if ran.timed_out && limit < config.baseline_timeout_seconds {
                    return Ok(None);
                }
                let failed = ran.returncode != Some(0);
                raw = Some(ran);
                if failed {
                    break;
                }
            }
            let raw = raw.with_context(|| format!("suite {name} has no command"))?;
            let passed = passed_test_count(&raw.output);
            anyhow::ensure!(
                raw.returncode == Some(0) && passed > 0,
                "suite {name} cannot judge an edit: on the clean tree it {} ({passed} tests passed); see {}\n{}",
                if raw.timed_out { "timed out" } else { "does not pass" },
                log.display(),
                first_error(&raw.output).unwrap_or_default()
            );
            eprintln!("  {passed} tests pass ({:.0} s)", raw.elapsed_seconds);
            suites.push((name.as_str(), config, passed));
        }
        Ok(Some(Self {
            source,
            target,
            logs,
            suites,
        }))
    }

    /// The verdict on `edit`, applied to the worker's tree and taken back. `until`: when the run is out of time.
    pub fn judge(&self, edit: PlainEdit, until: Option<Instant>) -> Result<PlainResult> {
        let file = self.source.join(&edit.mutant.file);
        let clean = fs::read(&file)
            .with_context(|| format!("reading {} before an edit", file.display()))?;
        materialize::apply(self.source, &edit.mutant)?;
        let result = self.ask(edit, until);
        fs::write(&file, clean).with_context(|| format!("restoring {}", file.display()))?;
        result
    }

    fn ask(&self, edit: PlainEdit, until: Option<Instant>) -> Result<PlainResult> {
        let mut ran = Vec::new();
        for (name, config, clean) in &self.suites {
            let limit = config.timeout_seconds.min(left(until));
            let raw = run_process(self.source, self.target, &config.command, limit)?;
            fs::write(
                self.logs.join(format!("{}-{name}.log", edit.mutant.id)),
                &raw.output,
            )?;
            let judged = if raw.timed_out && limit < config.timeout_seconds {
                Some((Verdict::NotRun, "the run was out of time".to_owned()))
            } else if raw.timed_out {
                Some((Verdict::TimedOut, format!("no end after {limit} s")))
            } else {
                read(raw.returncode == Some(0), &raw.output, *clean)
            };
            if let Some((verdict, why)) = judged {
                return Ok(PlainResult {
                    edit,
                    verdict,
                    ran,
                    why: Some(format!("{name}: {why}")),
                });
            }
            ran.push(SuiteRun {
                suite: (*name).to_owned(),
                passed: passed_test_count(&raw.output),
                seconds: raw.elapsed_seconds,
            });
        }
        Ok(PlainResult {
            edit,
            verdict: Verdict::Survived,
            ran,
            why: None,
        })
    }
}

/// The whole seconds left, at least one.
fn left(until: Option<Instant>) -> u64 {
    until.map_or(u64::MAX, |until| {
        let left = until.saturating_duration_since(Instant::now());
        left.as_secs().max(1)
    })
}

/// What a suite's output says of an edit; `None`: it did not notice it. `clean`: the tests it passes on the clean tree.
fn read(succeeded: bool, output: &str, clean: usize) -> Option<(Verdict, String)> {
    if succeeded {
        let passed = passed_test_count(output);
        return (passed < clean).then(|| {
            let why = format!("only {passed} of its {clean} tests ran");
            (Verdict::NotRun, why)
        });
    }
    if let Some(test) = failed_test(output) {
        return Some((Verdict::Killed, test));
    }
    if let Some(signal) = died_testing(output) {
        return Some((Verdict::Killed, signal));
    }
    let error = first_error(output).unwrap_or_else(|| "failed with no error line".into());
    if output.contains("error: could not compile") {
        return Some((Verdict::DidNotCompile, error));
    }
    Some((Verdict::NotRun, error))
}

/// The first failing test, when a test binary reported a failure.
fn failed_test(output: &str) -> Option<String> {
    output.contains("\ntest result: FAILED").then(|| {
        output
            .lines()
            .find_map(|line| {
                line.strip_prefix("test ")?
                    .strip_suffix(" ... FAILED")
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "a test failed".into())
    })
}

/// The signals a program raises by its own fault. Any other comes from outside (SIGKILL: out of memory; SIGTERM: the
/// job was stopped), so it says nothing of the edit.
const OWN_FAULT: &[&str] = &[
    "SIGABRT", "SIGBUS", "SIGFPE", "SIGILL", "SIGSEGV", "SIGSYS", "SIGTRAP",
];

/// A test process that ended by a fault of its own after it had started its tests and before it reported on them.
fn died_testing(output: &str) -> Option<String> {
    let started = output.rfind("\nrunning ")?;
    let rest = &output[started + 1..];
    if rest.starts_with("running 0 tests") || rest.contains("\ntest result: ") {
        return None;
    }
    let from = rest.find("(signal: ")?;
    let end = rest[from..].find(')')?;
    let signal = &rest[from + 1..from + end];
    let own = OWN_FAULT.iter().any(|name| signal.contains(name));
    own.then(|| format!("a test process ended by {signal}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str =
        "   Compiling a v0.1.0\n     Running unittests src/lib.rs\n\nrunning 2 tests\n";

    #[test]
    fn only_a_test_that_ran_kills() {
        let say = |ok: bool, text: &str| read(ok, text, 2).map(|(verdict, _)| verdict);
        let passed = format!("{RUNNING}test result: ok. 2 passed; 0 failed\n");
        assert_eq!(say(true, &passed), None);
        let failed =
            format!("{RUNNING}test t::x ... FAILED\n\ntest result: FAILED. 1 passed; 1 failed\n");
        assert_eq!(
            read(false, &failed, 2),
            Some((Verdict::Killed, "t::x".into()))
        );
        let died = format!("{RUNNING}error: test failed\n  process didn't exit successfully: `x` (signal: 6, SIGABRT: process abort signal)\n");
        assert_eq!(say(false, &died), Some(Verdict::Killed));
        // The rest is no answer, whatever the exit code.
        let compile = "error[E0308]: mismatched types\nerror: could not compile `a`\n";
        assert_eq!(say(false, compile), Some(Verdict::DidNotCompile));
        assert_eq!(
            say(false, "error: no such command\n"),
            Some(Verdict::NotRun)
        );
        let fewer = format!("{RUNNING}test result: ok. 1 passed; 0 failed\n");
        assert_eq!(say(true, &fewer), Some(Verdict::NotRun));
        // Ended from outside while its tests ran: out of memory, or somebody stopped it.
        for signal in ["9, SIGKILL: kill", "15, SIGTERM: termination signal"] {
            let ended = died.replace("6, SIGABRT: process abort signal", signal);
            assert_ne!(ended, died);
            assert_eq!(say(false, &ended), Some(Verdict::NotRun), "{signal}");
        }
        // A process killed after its tests reported, as a limit in a script does.
        let late = format!("{passed}Terminated (signal: 15, SIGTERM)\n");
        assert_eq!(say(false, &late), Some(Verdict::NotRun));
    }
}
