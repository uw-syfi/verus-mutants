//! What one run of Verus printed, as typed errors and as the way the run ended. The compiler's own JSON is read where the
//! command asked cargo for it (`--message-format=json`), and the text behind it.
//!
//! A run is read only once it came to its end. Verus prints its counts there, and only for a program that type-checked, so
//! counts with an error in them say that a proof was asked and that all errors are on the page.

use crate::adapters;
use crate::model::{Counts, Evidence, Said};
use crate::site::{self, Report};

/// How a run ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum End {
    /// Exit 0.
    Passed,
    /// Verus verified the program and counted errors.
    Judged,
    /// The compiler, or Verus before any proof, did not accept the program.
    NotCompiled,
    /// It ran longer than it may.
    TimedOut,
    /// A program of the run died: how.
    Died(String),
    /// Verus did not come to its counts: what is missing.
    CutOff(String),
    /// No word of a program: the command itself failed.
    #[default]
    NoVerifier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One of `crate::model::PROOF_KINDS`.
    Proof(&'static str),
    Limit,
    /// An error with a code of rustc's, or one of a program that Verus did not verify.
    Compiler,
    /// An error that Verus counted, or that names no source, in words that no adapter knows.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub report: Report,
    pub kind: Kind,
}

impl Error {
    pub fn is_proof(&self) -> bool {
        matches!(self.kind, Kind::Proof(_))
    }

    /// The message without `error: `.
    pub fn message(&self) -> &str {
        let header = self.report.header.as_str();
        header.split_once(": ").map_or(header, |(_, said)| said)
    }

    /// This error as the ground of a verdict; its function is read under `root`.
    pub fn evidence(&self, root: &std::path::Path) -> Evidence {
        let at = self.report.at.as_ref();
        Evidence {
            message: self.report.header.clone(),
            kind: match self.kind {
                Kind::Proof(kind) => kind,
                Kind::Limit => "limit",
                Kind::Compiler => "compiler",
                Kind::Unknown => "unknown",
            }
            .into(),
            file: at.map(|(file, ..)| file.clone()),
            line: at.map(|(_, line, _)| *line),
            column: at.map(|(.., column)| *column),
            function: at.and_then(|(file, line, _)| site::function_at(root, file, *line)),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub end: End,
    pub errors: Vec<Error>,
    pub counts: Vec<Counts>,
}

/// `raw` as a person reads it, each `compiler-message` of cargo's JSON replaced by its text and the other JSON lines of cargo
/// left out; the errors that JSON held; and the lines that were no JSON.
fn unpack(raw: &str) -> (String, Vec<Report>, String) {
    let (mut shown, mut reports, mut rest) = (String::new(), Vec::new(), String::new());
    for line in raw.split_inclusive('\n') {
        let object = line
            .starts_with("{\"reason\":")
            .then(|| serde_json::from_str::<serde_json::Value>(line).ok())
            .flatten();
        let Some(object) = object else {
            shown.push_str(line);
            rest.push_str(line);
            continue;
        };
        if object["reason"] != "compiler-message" {
            continue;
        }
        let message = &object["message"];
        shown.push_str(message["rendered"].as_str().unwrap_or_default());
        reports.extend(site::from_json(message));
    }
    (shown, reports, rest)
}

/// Whether an error is only the compiler's or cargo's closing line, which says that there were others.
fn closes(header: &str) -> bool {
    header.starts_with("error: could not compile") || header.starts_with("error: aborting due to")
}

/// Reads the run that ended with `code` (`None`: by a signal) and printed `raw`; `own` are the project's own messages of
/// failed obligations. Also gives the output as text.
pub fn read(code: Option<i32>, timed_out: bool, raw: &str, own: &[String]) -> (Reading, String) {
    let (shown, mut reports, rest) = unpack(raw);
    reports.extend(site::errors(&rest));
    let closed = reports.iter().any(|report| closes(&report.header));
    let counts = adapters::counts(&shown);
    let judged = counts.iter().any(|counts| counts.errors > 0);
    let mut broke = adapters::broke_down(&shown).map(str::to_owned);
    let mut errors = Vec::new();
    for report in reports {
        if closes(&report.header) {
            continue;
        }
        let message = report.header.strip_prefix("error: ");
        let said = message.map_or(Said::Unknown, adapters::said);
        let kind = match (message, said) {
            (None, _) => Kind::Compiler,
            (Some(message), _) if own.iter().any(|own| own == message) => Kind::Proof("custom"),
            (_, Said::Proof(kind)) => Kind::Proof(kind),
            (_, Said::Limit) => Kind::Limit,
            (_, Said::Broke) => {
                broke.get_or_insert_with(|| report.header.clone());
                Kind::Unknown
            }
            // Before any proof: Verus's checks of modes and of what it supports have no code.
            (_, Said::Unknown) if !judged && report.at.is_some() => Kind::Compiler,
            (_, Said::Unknown) => Kind::Unknown,
        };
        errors.push(Error { report, kind });
    }
    let has = |kind: fn(&Kind) -> bool| errors.iter().any(|error| kind(&error.kind));
    // Such a failure ends Verus before its counts, and the compiler closes the run.
    let stopped = has(|kind| matches!(kind, Kind::Proof(kind) if adapters::ends_the_run(kind)));
    let end = if timed_out || code == Some(124) {
        End::TimedOut
    } else if code.is_none_or(|code| code >= 128) {
        End::Died(code.map_or("it was ended by a signal".into(), |code| {
            format!("exit status {code}: a signal ended it")
        }))
    } else if code == Some(0) && judged {
        End::CutOff(
            "exit status 0, although Verus counted errors: something hides its status".into(),
        )
    } else if code == Some(0) {
        End::Passed
    } else if judged {
        End::Judged
    } else if let Some(line) = broke {
        End::Died(line.trim().to_owned())
    } else if has(|kind| *kind == Kind::Compiler) {
        End::NotCompiled
    } else if stopped && closed {
        End::Judged
    } else if has(|kind| matches!(kind, Kind::Proof(_))) {
        End::CutOff("a proof failed, but no `verification results::` line with an error followed, so the run did not come to its end".into())
    } else if has(|kind| *kind == Kind::Limit) && closed {
        End::Judged
    } else if has(|kind| *kind == Kind::Limit) {
        End::CutOff(
            "the solver's limit was reached, but no `verification results::` line followed".into(),
        )
    } else {
        End::NoVerifier
    };
    let reading = Reading {
        end,
        errors,
        counts,
    };
    (reading, shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(code: Option<i32>, raw: &str) -> End {
        read(code, false, raw, &[]).0.end
    }

    const FAILED: &str = "error: postcondition not satisfied\n --> src/a.rs:3:5\n";
    const COUNTED: &str = "verification results:: 9 verified, 1 errors\n";
    const CLOSED: &str = "error: could not compile `a` (lib) due to 1 previous error\n";

    #[test]
    fn only_a_run_that_came_to_its_end_is_judged() {
        let whole = format!("{FAILED}{COUNTED}{CLOSED}");
        assert_eq!(ended(Some(101), &whole), End::Judged);
        assert_eq!(read(Some(101), true, &whole, &[]).0.end, End::TimedOut);
        assert_eq!(
            ended(Some(124), &whole),
            End::TimedOut,
            "`timeout` around it"
        );
        for code in [None, Some(137), Some(139)] {
            assert!(matches!(ended(code, &whole), End::Died(_)), "{code:?}");
        }
        // Another crate's counts are not those of the crate that failed.
        let other = "verification results:: 2045 verified, 0 errors\n";
        for cut in [
            FAILED.to_owned(),
            format!("{other}{FAILED}"),
            format!("{other}{FAILED}{CLOSED}"),
            format!("{FAILED}verification results:: 9 veri"),
        ] {
            assert!(matches!(ended(Some(101), &cut), End::CutOff(_)), "{cut}");
        }
        let panicked = format!(
            "{FAILED}thread '<unnamed>' (7) panicked at air/src/smt_process.rs:95:17:\n{CLOSED}"
        );
        assert!(matches!(ended(Some(101), &panicked), End::Died(_)));
        assert!(matches!(ended(Some(0), COUNTED), End::CutOff(_)));
        assert_eq!(
            ended(Some(0), "verification results:: 9 verified, 0 errors\n"),
            End::Passed
        );
        assert_eq!(
            ended(Some(101), "error: no such command: `verus`\n"),
            End::NoVerifier
        );
        assert_eq!(ended(Some(101), ""), End::NoVerifier);
    }

    #[test]
    fn a_program_that_was_not_verified_has_compile_errors() {
        for refused in [
            "error[E0308]: mismatched types\n",
            "error: disallowed: constructor for an opaque datatype\n --> a/src/sync.rs:88:9\n",
        ] {
            assert_eq!(ended(Some(101), refused), End::NotCompiled, "{refused}");
        }
        // Once Verus counted errors, a message that nobody knows is none of the compiler's.
        let raw = format!("error: some future diagnostic\n --> src/a.rs:3:5\n{COUNTED}");
        let (reading, _) = read(Some(101), false, &raw, &[]);
        assert_eq!(reading.end, End::Judged);
        assert_eq!(reading.errors[0].kind, Kind::Unknown);
        let ice = "error: internal compiler error: no\n --> src/a.rs:3:5\n";
        assert!(matches!(ended(Some(101), ice), End::Died(_)));
    }

    #[test]
    fn a_failed_computation_ends_the_run_by_itself() {
        let failed = "error: expression simplifies to `2 == 3`, which evaluates to false\n --> src/a.rs:3:5\n";
        assert_eq!(ended(Some(101), &format!("{failed}{CLOSED}")), End::Judged);
        assert!(matches!(ended(Some(101), failed), End::CutOff(_)));
        let limit = "error: `assert_by_compute` timed out\n --> src/a.rs:3:5\n";
        assert_eq!(ended(Some(101), &format!("{limit}{CLOSED}")), End::Judged);
    }

    #[test]
    fn a_projects_own_message_is_known_only_when_the_project_names_it() {
        let raw = format!("error: the word of this project\n --> src/a.rs:3:5\n{COUNTED}");
        let kind = |own: &[String]| read(Some(101), false, &raw, own).0.errors[0].kind;
        assert_eq!(kind(&[]), Kind::Unknown);
        assert_eq!(
            kind(&["the word of this project".into()]),
            Kind::Proof("custom")
        );
        assert_eq!(
            kind(&["the word".into()]),
            Kind::Unknown,
            "the whole message"
        );
    }

    /// Every fault that `ci/record_verus_output.sh` planted, in the output of two releases: the JSON and the text say the same.
    #[test]
    fn json_and_text_of_real_runs_say_the_same() {
        let recorded = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recorded");
        let mut read_ones = 0;
        for release in std::fs::read_dir(recorded).unwrap() {
            for file in std::fs::read_dir(release.unwrap().path()).unwrap() {
                let file = file.unwrap().path();
                if file.extension().is_some_and(|kind| kind != "txt") {
                    continue;
                }
                let of = |file: &std::path::Path| {
                    let raw = std::fs::read_to_string(file).unwrap();
                    let (raw, code) = raw.trim_end().rsplit_once("\nexit ").unwrap();
                    read(Some(code.parse().unwrap()), false, &format!("{raw}\n"), &[])
                };
                let ((text, _), (json, shown)) = (of(&file), of(&file.with_extension("json")));
                assert!(!shown.contains("{\"reason\""), "{file:?}");
                let alike = |end: &End| match end {
                    End::Died(_) => End::Died(String::new()),
                    end => end.clone(),
                };
                assert_eq!(alike(&text.end), alike(&json.end), "{file:?}");
                assert_eq!(text.counts, json.counts, "{file:?}");
                let errors = |reading: &Reading| -> Vec<_> {
                    let each = reading.errors.iter();
                    let mut all: Vec<_> = each
                        .map(|e| {
                            let Report {
                                header, at, spans, ..
                            } = e.report.clone();
                            (header, at, spans, format!("{:?}", e.kind))
                        })
                        .collect();
                    all.sort();
                    all
                };
                assert_eq!(errors(&text), errors(&json), "{file:?}");
                read_ones += 1;
            }
        }
        assert!(read_ones >= 40, "{read_ones}");
    }
}
