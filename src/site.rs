//! Where a planted control is refused: the source file and the enclosing
//! function of each error that rejected its build, and the expected site a
//! control declares (`[planted_features.expect]`, `path.rs::function` or
//! `path.rs::Type::method`).
//!
//! A control that is refused somewhere else (an unrelated compile error, a
//! different proof) is not evidence that its check works, so a declared site
//! that no rejecting error falls in is a failure (`KilledElsewhere`). Sources
//! are parsed by `crate::discover::functions`.

use std::collections::BTreeSet;
use std::path::Path;

use crate::discover::{functions, functions_kept, FnSpan};

/// An expected refusal site: a workspace-relative `.rs` file and a function
/// in it, by name or as `Type::method`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub file: String,
    pub function: String,
}

impl Site {
    /// Parses `path.rs::function` (the function may be `Type::method`);
    /// `None` without a `.rs::` or with an empty part.
    pub fn parse(text: &str) -> Option<Site> {
        let at = text.find(".rs::")?;
        let (file, function) = (&text[..at + 3], &text[at + 5..]);
        (!file.is_empty() && !function.is_empty()).then(|| Site {
            file: file.to_owned(),
            function: function.to_owned(),
        })
    }

    fn names(&self, f: &FnSpan) -> bool {
        names(&self.function, f)
    }

    /// Checks the site against the workspace at `root` before any build: its
    /// file exists and parses, and the name picks out one function (see
    /// [`named`]).
    pub fn check(&self, root: &Path) -> Result<(), String> {
        let source = std::fs::read_to_string(root.join(&self.file))
            .map_err(|error| format!("{}: cannot read {}: {error}", self, self.file))?;
        self.is_in(functions_kept(&source).as_deref().map(Vec::as_slice))
    }

    /// The same check in `source`, the text of the site's file.
    pub fn check_in(&self, source: &str) -> Result<(), String> {
        self.is_in(functions(source).as_deref())
    }

    /// The same check among `fns`, the functions of the site's file.
    fn is_in(&self, fns: Option<&[FnSpan]>) -> Result<(), String> {
        let fns = fns.ok_or_else(|| format!("{self}: {} does not parse", self.file))?;
        named(fns, &self.function)
            .map(|_| ())
            .map_err(|why| format!("{self}: {why}"))
    }
}

fn names(function: &str, f: &FnSpan) -> bool {
    f.name == function || f.qualified.as_deref() == Some(function)
}

/// The functions of `fns` that `function` (a name, or `Type::method`) picks
/// out: exactly one, or several same-named items of one identity
/// (`Type::method`, or a free function) that are each under a `#[cfg]`. Those
/// are alternatives of one function, such as the guarded body and the swapped
/// one a control turns on, so together they are one site.
pub fn named<'a>(fns: &'a [FnSpan], function: &str) -> Result<Vec<&'a FnSpan>, String> {
    let found: Vec<&FnSpan> = fns.iter().filter(|f| names(function, f)).collect();
    let identity = |f: &FnSpan| f.qualified.clone().unwrap_or_else(|| f.name.clone());
    match found.as_slice() {
        [] => Err(format!("no function `{function}`")),
        [_] => Ok(found),
        [first, rest @ ..]
            if found.iter().all(|f| f.cfg)
                && rest.iter().all(|f| identity(f) == identity(first)) =>
        {
            Ok(found)
        }
        _ => Err(format!(
            "{} functions are named `{function}`; name one as Type::method",
            found.len()
        )),
    }
}

impl std::fmt::Display for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}::{}", self.file, self.function)
    }
}

/// The header line (`error: ...` or `error[E...]: ...`) and location (`file`,
/// `line`) of every `error` diagnostic whose span is in a `.rs` file, in
/// output order: its primary span, then the span of each `note: inside `f``
/// frame it carries. Those notes are rustc's backtrace of a failed constant
/// evaluation: a `const _: () = f();` whose `f` panics is reported at the
/// `const` item, and only the note names the line inside `f` that failed.
/// A failed postcondition also has the place where the failing body ends
/// ([`ends`]): the promise can stand in a trait, and the body in an `impl`.
/// Other notes and secondary spans are not locations of the error (a Verus
/// note can point at a callee's ensures).
#[cfg(test)]
pub fn error_spans(output: &str) -> Vec<(String, String, usize)> {
    let each = errors(output).into_iter().flat_map(|report| {
        let named = move |(file, row)| (report.header.clone(), file, row);
        report.spans.into_iter().map(named)
    });
    each.collect()
}

/// One `error` diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// Its first line, `error: ..` or `error[E..]: ..`.
    pub header: String,
    /// Its primary location: file, line and column; `None` without one in a `.rs` file.
    pub at: Option<(String, usize, usize)>,
    /// Its locations as [`error_spans`] has them, the primary one first.
    pub spans: Vec<(String, usize)>,
    /// All of it as the compiler prints it.
    pub text: String,
}

/// Every `error` diagnostic of `output`, in its order.
pub fn errors(output: &str) -> Vec<Report> {
    let lines: Vec<&str> = output.lines().map(str::trim_start).collect();
    let location = |i: usize| -> Option<(String, usize, usize)> {
        let span = lines.get(i)?.strip_prefix("--> ")?;
        let mut parts = span.trim_end().rsplitn(3, ':');
        let (Some(column), Some(row), Some(file)) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        match (file.ends_with(".rs"), row.parse(), column.parse()) {
            (true, Ok(row), Ok(column)) => Some((file.to_owned(), row, column)),
            _ => None,
        }
    };
    let line = |(file, row, _): (String, usize, usize)| (file, row);
    let mut found = Vec::new();
    for (i, header) in lines.iter().enumerate() {
        if !(header.starts_with("error:") || header.starts_with("error[")) {
            continue;
        }
        let at = location(i + 1);
        let mut spans: Vec<(String, usize)> = at.clone().map(line).into_iter().collect();
        let after = lines.iter().skip(i + 1);
        let len =
            after.take_while(|next| !(next.starts_with("error") || next.starts_with("warning")));
        let report = &lines[i + 1..i + 1 + len.count()];
        if header.contains("postcondition not satisfied") {
            spans.extend(ends(report));
        }
        for (j, next) in report.iter().enumerate() {
            if next.starts_with("note: inside `") {
                spans.extend(location(i + 1 + j + 1).map(line));
            }
        }
        // One diagnostic holds no empty line: what follows one is another note.
        let own = report.iter().take_while(|line| !line.is_empty());
        let text: Vec<&str> = std::iter::once(header).chain(own).copied().collect();
        found.push(Report {
            header: header.to_string(),
            at,
            spans,
            text: text.join("\n"),
        });
    }
    found
}

/// The diagnostic that the compiler wrote as the JSON object `message` (rustc's `--error-format=json`, which cargo passes on in
/// a `compiler-message`); `None` for one that is no error.
pub fn from_json(message: &serde_json::Value) -> Option<Report> {
    let word = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    let level = word(&message["level"]);
    if !level.starts_with("error") {
        return None;
    }
    let said = word(&message["message"]);
    let first = said.lines().next().unwrap_or_default();
    let header = match message["code"]["code"].as_str() {
        Some(code) => format!("{level}[{code}]: {first}"),
        None => format!("{level}: {first}"),
    };
    let spans = |message: &serde_json::Value| -> Vec<(bool, String, (String, usize, usize))> {
        let number = |value: &serde_json::Value| usize::try_from(value.as_u64()?).ok();
        let each = message["spans"].as_array().into_iter().flatten();
        each.filter_map(|span| {
            let file = word(&span["file_name"]);
            let place = (number(&span["line_start"])?, number(&span["column_start"])?);
            let end = number(&span["line_end"])?;
            let label = word(&span["label"]);
            // An exit is where the span ends, as the text has it: the label stands below its last line.
            let row = if is_exit(&label) { end } else { place.0 };
            let primary = span["is_primary"].as_bool()?;
            file.ends_with(".rs")
                .then_some((primary, label, (file, row, place.1)))
        })
        .collect()
    };
    let own = spans(message);
    let at = own.iter().find(|(primary, ..)| *primary);
    let at = at.map(|(_, _, place)| place.clone());
    let line = |(file, row, _): &(String, usize, usize)| (file.clone(), *row);
    let mut lines: Vec<(String, usize)> = at.iter().map(line).collect();
    if header.contains("postcondition not satisfied") {
        let exits = own.iter().filter(|(_, label, _)| is_exit(label));
        lines.extend(exits.map(|(_, _, place)| line(place)));
    }
    for child in message["children"].as_array().into_iter().flatten() {
        if word(&child["message"]).starts_with("inside `") {
            lines.extend(spans(child).first().map(|(_, _, place)| line(place)));
        }
    }
    Some(Report {
        header,
        at,
        spans: lines,
        text: word(&message["rendered"]).trim_end().to_owned(),
    })
}

/// Whether a label says that a body ends here without its promise.
fn is_exit(label: &str) -> bool {
    label.ends_with("at the end of the function body") || label.ends_with("at this exit")
}

/// The function around `line` of `file`, read under `root`: `name` or `Type::method`.
pub fn function_at(root: &Path, file: &str, line: usize) -> Option<String> {
    let source = std::fs::read_to_string(root.join(file)).ok()?;
    let fns = functions(&source)?;
    let function = innermost(&fns, line)?;
    Some(function.qualified.clone().unwrap_or(function.name.clone()))
}

/// The byte ranges of the bodies in `source` that nothing outside of them reads ([`FnSpan::own_body`]). `None`: it does not parse.
pub fn own_bodies(source: &str) -> Option<Vec<(usize, usize)>> {
    Some(
        functions(source)?
            .iter()
            .filter_map(|f| f.own_body)
            .collect(),
    )
}

/// The place in `sites` of the one site that an error with the locations `spans` ([`errors`]) lies at. Where a body broke its promise, the exits of that body
/// say it, all of them: the promise can stand in a trait. Without an exit, the first location says it. `None`: at none of them, at several, or nowhere.
pub fn blamed(
    root: &Path,
    header: &str,
    spans: &[(String, usize)],
    sites: &[Site],
) -> Option<usize> {
    let mut at = places(header, spans).iter().map(|place| {
        let mut held = holding(root, std::slice::from_ref(place), sites).into_iter();
        held.next().filter(|_| held.next().is_none())
    });
    let first = at.next()??;
    at.all(|other| other == Some(first)).then_some(first)
}

/// Which of `sites` hold a location of `spans`, by their place in `sites`. A file is read under `root`, as [`refusal_matches`] reads it.
/// Which of an error's locations `spans` say where it is: the exits of the body that broke its promise, else the first.
fn places<'s>(header: &str, spans: &'s [(String, usize)]) -> &'s [(String, usize)] {
    let exits = header.contains("postcondition not satisfied") && spans.len() > 1;
    if exits {
        &spans[1..]
    } else {
        &spans[..spans.len().min(1)]
    }
}

fn is_file(file: &str, site: &Site) -> bool {
    file == site.file || file.ends_with(&format!("/{}", site.file))
}

/// The places in `sites` of those whose files hold an error that is at none of them, or at several. `None`: it is nowhere, or in another file too.
pub fn beside(header: &str, spans: &[(String, usize)], sites: &[Site]) -> Option<BTreeSet<usize>> {
    let mut found = BTreeSet::new();
    for (file, _) in places(header, spans) {
        let here: Vec<usize> = (0..sites.len())
            .filter(|i| is_file(file, &sites[*i]))
            .collect();
        if here.is_empty() {
            return None;
        }
        found.extend(here);
    }
    (!found.is_empty()).then_some(found)
}

fn holding(root: &Path, spans: &[(String, usize)], sites: &[Site]) -> BTreeSet<usize> {
    let mut held = BTreeSet::new();
    for (file, line) in spans {
        let source = std::fs::read_to_string(root.join(file)).ok();
        let fns = source.and_then(|source| functions(&source));
        let Some(function) = fns.as_deref().and_then(|fns| innermost(fns, *line)) else {
            continue;
        };
        let here = |site: &Site| is_file(file, site) && site.names(function);
        held.extend((0..sites.len()).filter(|i| here(&sites[*i])));
    }
    held
}

/// Where the body that broke its postcondition ends, in one error's report: each line that Verus labels as an exit, in the file that
/// the report last named (`-->`, or `:::` for another file than the postcondition's).
fn ends<'a>(report: &'a [&'a str]) -> impl Iterator<Item = (String, usize)> + 'a {
    let (mut file, mut row) = (None, None);
    report.iter().filter_map(move |line| {
        if let Some(span) = line.strip_prefix("--> ").or(line.strip_prefix("::: ")) {
            file = span.trim_end().rsplitn(3, ':').nth(2);
        }
        if let Some((number, _)) = line.split_once(" |") {
            row = number.trim_end().parse::<usize>().ok().or(row);
        }
        // A label's row has no number: the same words behind one are the source's own.
        let exit = line.starts_with('|') && is_exit(line);
        match (exit, file, row) {
            (true, Some(file), Some(row)) => Some((file.to_owned(), row)),
            _ => None,
        }
    })
}

/// The innermost of `fns` whose item holds `line`.
fn innermost(fns: &[FnSpan], line: usize) -> Option<&FnSpan> {
    fns.iter()
        .filter(|f| f.start <= line && line <= f.end)
        .min_by_key(|f| f.end - f.start)
}

/// Where the build was refused, as `file:line in fn name` per error span
/// (`fn ?` when the file cannot be read or parsed, or the line is in no
/// function), and whether one of them whose header `kind` accepts is in
/// `expected`. A span's file is read under `root` (tools print paths relative
/// to the workspace root or absolute); it matches `expected.file` exactly or as
/// a path suffix.
pub fn refusal_matches(
    root: &Path,
    output: &str,
    expected: &Site,
    kind: impl Fn(&str) -> bool,
) -> (bool, Vec<String>) {
    matches(root, &errors(output), expected, |report| {
        kind(&report.header)
    })
}

/// [`refusal_matches`] of the diagnostics `reports`, each accepted by itself.
pub fn matches(
    root: &Path,
    reports: &[Report],
    expected: &Site,
    accepts: impl Fn(&Report) -> bool,
) -> (bool, Vec<String>) {
    let mut seen = Vec::new();
    let mut hit = false;
    let spans = reports
        .iter()
        .flat_map(|report| report.spans.iter().map(move |span| (report, span)));
    for (report, (file, line)) in spans {
        let line = *line;
        let fns = std::fs::read_to_string(root.join(file))
            .ok()
            .and_then(|source| functions(&source));
        let function = fns.as_deref().and_then(|fns| innermost(fns, line));
        hit |= is_file(file, expected)
            && accepts(report)
            && function.is_some_and(|f| expected.names(f));
        let shown = function.map(|f| f.qualified.clone().unwrap_or_else(|| f.name.clone()));
        seen.push(format!(
            "{file}:{line} in fn {}",
            shown.as_deref().unwrap_or("?")
        ));
    }
    (hit, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "\
use vstd::prelude::*;

verus! {

pub fn outer(x: u64) -> (r: u64)
    ensures r == x,
{
    x
}

impl S {
    fn method(&self) {
        let y = 1;
    }
}

impl R {
    fn method(&self) {
        let w = 3;
    }
}

} // verus!

fn plain() {
    let z = 2;
}

#[cfg(not(feature = \"x\"))]
fn swapped() -> u64 {
    1
}

#[cfg(feature = \"x\")]
fn swapped() -> u64 {
    2
}

mod a {
    fn twin() {}
}

mod b {
    fn twin() {}
}

const N: usize = 0;
const fn pins() {
    assert!(N == 10);
}
const _: () = pins();
";

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::write(dir.path().join("app/src/lib.rs"), SOURCE).unwrap();
        std::fs::write(dir.path().join("app/src/broken.rs"), "fn broken( {").unwrap();
        dir
    }

    #[test]
    fn a_site_is_a_rust_file_and_a_function_or_method() {
        assert_eq!(
            Site::parse("runtime/plan/src/reader/lift.rs::read_weights"),
            Some(Site {
                file: "runtime/plan/src/reader/lift.rs".into(),
                function: "read_weights".into()
            })
        );
        assert_eq!(
            Site::parse("a/b.rs::Type::method"),
            Some(Site {
                file: "a/b.rs".into(),
                function: "Type::method".into()
            })
        );
        assert_eq!(Site::parse("no-function"), None);
        assert_eq!(Site::parse("file.rs::"), None);
        assert_eq!(Site::parse("a::b"), None, "the file must be a .rs file");
    }

    #[test]
    fn a_site_must_name_exactly_one_function_of_a_readable_file() {
        let dir = workspace();
        let check = |text: &str| Site::parse(text).unwrap().check(dir.path());
        assert!(check("app/src/lib.rs::outer").is_ok());
        assert!(
            check("app/src/lib.rs::swapped").is_ok(),
            "#[cfg] alternatives of one function are one site"
        );
        assert!(
            check("app/src/lib.rs::twin")
                .unwrap_err()
                .contains("2 functions"),
            "same-named functions of two modules, neither under #[cfg]"
        );
        assert!(check("app/src/lib.rs::S::method").is_ok());
        assert!(
            check("app/src/lib.rs::method")
                .unwrap_err()
                .contains("2 functions"),
            "ambiguous bare name"
        );
        assert!(check("app/src/lib.rs::missing")
            .unwrap_err()
            .contains("no function"));
        assert!(check("app/src/gone.rs::outer")
            .unwrap_err()
            .contains("cannot read"));
        assert!(check("app/src/broken.rs::broken")
            .unwrap_err()
            .contains("does not parse"));
    }

    #[test]
    fn errors_are_located_by_their_primary_span() {
        let output = "error: postcondition not satisfied\n   --> src/a.rs:6:5\nerror[E0308]: mismatched types\n --> src/b.rs:13:9\nerror: could not compile `x`\nwarning: unused\n --> src/c.rs:1:1\n";
        assert_eq!(
            error_spans(output),
            vec![
                (
                    "error: postcondition not satisfied".into(),
                    "src/a.rs".into(),
                    6
                ),
                (
                    "error[E0308]: mismatched types".into(),
                    "src/b.rs".into(),
                    13
                )
            ]
        );
    }

    #[test]
    fn a_failed_constant_is_located_inside_the_function_it_failed_in() {
        // rustc 1.96: the primary span is the `const` item; the `inside` note
        // names the failing line of the const fn.
        let output = "error: mut-* features are planted\n  --> app/src/lib.rs:1:1\n\nerror[E0080]: evaluation panicked: pins\n --> app/src/lib.rs:51:19\n  |\n51 |     const _: () = pins();\n  |\nnote: inside `pins`\n --> app/src/lib.rs:49:9\n  |\n49 |         assert!(N == 10);\n  |         ^^^ the failure occurred here\n\nerror: aborting due to 2 previous errors\n";
        assert_eq!(
            error_spans(output)
                .into_iter()
                .map(|(_, f, l)| (f, l))
                .collect::<Vec<_>>(),
            vec![
                ("app/src/lib.rs".to_string(), 1),
                ("app/src/lib.rs".to_string(), 51),
                ("app/src/lib.rs".to_string(), 49)
            ]
        );
        let dir = workspace();
        let site = Site::parse("app/src/lib.rs::pins").unwrap();
        let (hit, seen) = refusal_matches(dir.path(), output, &site, |_| true);
        assert!(hit, "{seen:?}");
        assert_eq!(seen[2], "app/src/lib.rs:49 in fn pins");
    }

    #[test]
    fn other_notes_and_later_diagnostics_do_not_locate_an_error() {
        // negative controls: a note that is not a const-evaluation frame (a
        // Verus note at a callee's ensures), and an `inside` note of the next
        // diagnostic (a warning), add no location to the error.
        let other = "error: postcondition not satisfied\n --> app/src/lib.rs:26:5\nnote: failed this postcondition\n --> app/src/lib.rs:49:9\n";
        let site = Site::parse("app/src/lib.rs::pins").unwrap();
        let dir = workspace();
        assert!(!refusal_matches(dir.path(), other, &site, |_| true).0);
        let later = "error: x\n --> app/src/lib.rs:26:5\nwarning: y\n --> app/src/lib.rs:1:1\nnote: inside `pins`\n --> app/src/lib.rs:49:9\n";
        assert_eq!(error_spans(later).len(), 1);
        assert!(!refusal_matches(dir.path(), later, &site, |_| true).0);
    }

    /// A trait's promise that the body of an `impl` breaks, as rustc renders it: the clause is in the trait's file, the exit in the impl's.
    #[test]
    fn a_broken_promise_is_refused_at_the_promise_and_at_the_body() {
        let dir = workspace();
        std::fs::write(
            dir.path().join("app/src/kind.rs"),
            "pub trait Kind {\n    fn told() -> (r: bool)\n        ensures\n            r == false,\n    ;\n}\n",
        )
        .unwrap();
        let report = |label: &str| {
            format!(
                "error: postcondition not satisfied\n  --> app/src/kind.rs:4:13\n   |\n4  |             r == false,\n   |             ^^^^^^^^^^ failed this postcondition\n   |\n  ::: app/src/lib.rs:13:5\n   |\n13 | /     x\n14 | |     y\n   | |_____- {label}\n\nerror: aborting due to 1 previous error\n"
            )
        };
        let hit = |text: &str, output: &str| {
            refusal_matches(dir.path(), output, &Site::parse(text).unwrap(), |_| true).0
        };
        for label in ["at the end of the function body", "at this exit"] {
            assert!(
                hit("app/src/kind.rs::Kind::told", &report(label)),
                "the promise"
            );
            assert!(hit("app/src/lib.rs::S::method", &report(label)), "the body");
            assert!(
                !hit("app/src/lib.rs::R::method", &report(label)),
                "another type's"
            );
        }
        // negative controls: another label there, and another error that carries the same one
        assert!(!hit("app/src/lib.rs::S::method", &report("a note")));
        let other = report("at this exit").replace("postcondition not", "invariant not");
        assert!(!hit("app/src/lib.rs::S::method", &other));
    }

    /// Two reports of Verus as they were printed (Coral, 2026-12-25): the clause and the body in two files, and in one.
    #[test]
    fn the_end_of_the_body_is_read_from_real_reports() {
        let places = |report: &str| -> Vec<(String, usize)> {
            let spans = error_spans(report).into_iter();
            spans.map(|(_, file, row)| (file, row)).collect()
        };
        let two_files = "\
error: postcondition not satisfied
  --> std/engine/plan-values/src/stores.rs:35:13
   |
35 |               r == Self::is_about(*a),
   |               ^^^^^^^^^^^^^^^^^^^^^^^ failed this postcondition
   |
  ::: std/engine/plan-values/src/std_stores.rs:72:65
   |
72 |       fn is_about_x(a: &AssertData, steps: &mut u64) -> (r: bool) {
   |  _________________________________________________________________-
73 | |         true
74 | |     }
   | |_____- at the end of the function body

note: automatically chose triggers for this expression:
   --> std/engine/plan-values/src/reindex_gather.rs:220:9
    |
220 |         forall|k: int| 0 <= k < w.va.rank ==> aug(m, args, pt, w.at)[k] == pt[k],
";
        assert_eq!(
            places(two_files),
            [
                ("std/engine/plan-values/src/stores.rs".to_owned(), 35),
                ("std/engine/plan-values/src/std_stores.rs".to_owned(), 74)
            ]
        );
        let one_file = "\
error: postcondition not satisfied
   --> std/engine/engine-facts/src/store_driver.rs:251:13
    |
251 |             ok == self.takes(*rows, after),
    |             ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ failed this postcondition
...
383 |         self.first.check(&rows.first, after)
    |         ------------------------------------ at the end of the function body

note: verifying module store_driver::multi_cell
";
        let file = "std/engine/engine-facts/src/store_driver.rs".to_owned();
        let both = [(file.clone(), 251), (file.clone(), 383)];
        assert_eq!(places(one_file), both);
        // The words in the source itself are no label.
        let comment = one_file.replace(
            "rows.first, after)\n",
            "rows.first, after) // at this exit\n",
        );
        let unlabeled = comment.replace(" at the end of the function body", "");
        assert!(unlabeled.contains("// at this exit") && !unlabeled.contains("function body"));
        assert_eq!(places(&unlabeled), [(file, 251)]);
    }

    #[test]
    fn a_refusal_matches_only_at_the_expected_function() {
        let dir = workspace();
        let at = |line: usize| format!("error: assertion failed\n --> app/src/lib.rs:{line}:1\n");
        let site = |text: &str| Site::parse(text).unwrap();
        assert!(
            refusal_matches(dir.path(), &at(6), &site("app/src/lib.rs::outer"), |_| true).0,
            "the ensures clause"
        );
        assert!(
            refusal_matches(
                dir.path(),
                &at(13),
                &site("app/src/lib.rs::S::method"),
                |_| true
            )
            .0
        );
        let (hit, seen) = refusal_matches(
            dir.path(),
            &at(19),
            &site("app/src/lib.rs::S::method"),
            |_| true,
        );
        assert!(!hit, "a same-named method of another type");
        assert_eq!(seen, vec!["app/src/lib.rs:19 in fn R::method".to_string()]);
        assert!(
            refusal_matches(dir.path(), &at(26), &site("app/src/lib.rs::plain"), |_| {
                true
            })
            .0,
            "outside verus!"
        );
        assert!(
            refusal_matches(
                dir.path(),
                &at(36),
                &site("app/src/lib.rs::swapped"),
                |_| true
            )
            .0,
            "the planted #[cfg] alternative"
        );
        assert!(
            !refusal_matches(dir.path(), &at(6), &site("app/src/other.rs::outer"), |_| {
                true
            })
            .0,
            "same name, other file"
        );
        let absolute = format!(
            "error: assertion failed\n --> {}:6:1\n",
            dir.path().join("app/src/lib.rs").display()
        );
        assert!(
            refusal_matches(
                dir.path(),
                &absolute,
                &site("app/src/lib.rs::outer"),
                |_| true
            )
            .0,
            "an absolute path"
        );
        let (hit, seen) = refusal_matches(
            dir.path(),
            "error: x\n --> app/src/broken.rs:1:1\n",
            &site("app/src/broken.rs::broken"),
            |_| true,
        );
        assert!(
            !hit && seen == vec!["app/src/broken.rs:1 in fn ?".to_string()],
            "unparsable: fail closed"
        );
    }
}
