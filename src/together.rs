//! Which planted controls can be asked in one Verus run. Verus proves each function against the contracts of the others, so a change in the body of one
//! function is in that function's proof and in no other. One way is left: functions that reach each other by calls are proved to end together, so a new call
//! could draw a neighbour into its circle, and the neighbour's proof would fail for it. So a change names nothing that its function did not name before: the
//! calls of a run are at most those of the clean text. A run plants one control a module at most, and every refusal has to lie at the place of exactly
//! one of them (`oracle::together`); else each is asked alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::discover::{functions, functions_kept, only_functions, FnSpan};
use crate::edits;
use crate::find;
use crate::model::{Mutant, RefusedBy};
use crate::modules;
use crate::site::{named, Site};

/// Whether `control`, whose site is in the Verus module `module` of its own package, may be planted beside controls of other modules: a proof has to refuse it,
/// and all it changes is the body of the function that has to be refused, which no other proof reads, with no
/// name that was not in that function; or it plants that function, which nobody calls. In doubt it may not.
pub fn may(root: &Path, control: &Mutant, module: &str) -> bool {
    let site = control.oracle.expected_pattern.as_deref();
    let Some(site) = site.and_then(Site::parse) else {
        return false;
    };
    let file = root.join(&site.file);
    let here = |edit: &crate::model::Edit| edit.file == Path::new(&site.file);
    control.oracle.refused_by == Some(RefusedBy::Proof)
        && !control.edits.is_empty()
        && control.edits.iter().all(here)
        && modules::mounted_at(&file).as_deref() == Some(module)
        && std::fs::read_to_string(&file).is_ok_and(|clean| own(control, &site, &clean))
}

/// The one function that `site` names among `fns`, when no other proof reads its body.
fn alone<'a>(fns: &'a [FnSpan], site: &Site) -> Option<&'a FnSpan> {
    match named(fns, &site.function).ok()?.as_slice() {
        [one] if !one.cfg && one.own_body.is_some() => Some(*one),
        _ => None,
    }
}

fn own(control: &Mutant, site: &Site, clean: &str) -> bool {
    let read = |_: &Path| Ok(clean.to_owned());
    let planted = edits::plant(&control.edits, read).ok();
    let planted = planted.and_then(|texts| functions(texts.values().next()?));
    let Some(planted) = planted.filter(|fns| alone(fns, site).is_some()) else {
        return false;
    };
    if let [edit] = control.edits.as_slice() {
        if edit.replace.is_none() {
            return only_functions(&edit.with);
        }
    }
    let Some(before) = functions_kept(clean) else {
        return false;
    };
    let same = |a: &FnSpan, b: &FnSpan| a.name == b.name && a.qualified == b.qualified;
    let (Some(function), Ok(places)) = (alone(&before, site), edits::places(&control.edits, read))
    else {
        return false;
    };
    let (from, to) = function.own_body.expect("asked by `alone`");
    let within = |start: usize, end: usize| {
        let nested = |f: &FnSpan| {
            f.bytes != function.bytes && f.bytes.0 >= from && f.bytes.0 < end && start < f.bytes.1
        };
        from < start && end < to && !before.iter().any(nested)
    };
    let known = &clean[function.bytes.0..function.bytes.1];
    let old =
        |edit: &crate::model::Edit| edit.replace.is_some() && names_nothing_new(&edit.with, known);
    control.edits.iter().all(old)
        && places.iter().all(|(_, start, end)| within(*start, *end))
        && before.len() == planted.len()
        && before.iter().zip(&planted).all(|(a, b)| same(a, b))
}

/// The words of Rust and Verus that name nothing, and the constructors of the prelude.
const PLAIN: &[&str] = &[
    "Err",
    "None",
    "Ok",
    "Some",
    "_",
    "as",
    "assert",
    "assume",
    "bool",
    "break",
    "by",
    "char",
    "continue",
    "decreases",
    "else",
    "ensures",
    "exists",
    "false",
    "for",
    "forall",
    "ghost",
    "i128",
    "i16",
    "i32",
    "i64",
    "i8",
    "if",
    "implies",
    "in",
    "int",
    "invariant",
    "is",
    "isize",
    "let",
    "loop",
    "match",
    "move",
    "mut",
    "nat",
    "proof",
    "ref",
    "requires",
    "return",
    "tracked",
    "true",
    "u128",
    "u16",
    "u32",
    "u64",
    "u8",
    "usize",
    "while",
];

/// Whether every name in `text` stands in `known` too. A name in a string counts for none; a text that cannot be read has new ones.
fn names_nothing_new(text: &str, known: &str) -> bool {
    let words = |of: &str| -> Option<BTreeSet<String>> {
        let tokens = find::token_ranges(of).ok()?;
        let texts = tokens.into_iter().map(|(from, to)| &of[from..to]);
        let name = |word: &&str| word.starts_with(|c: char| c == '_' || c.is_alphabetic());
        Some(texts.filter(name).map(str::to_owned).collect())
    };
    let (Some(new), Some(old)) = (words(text), words(known)) else {
        return false;
    };
    let is_old = |word: &String| old.contains(word) || PLAIN.contains(&word.as_str());
    new.iter().all(is_old)
}

/// `controls`, each with its module, in runs of one a module: the first of every module, the second, and so on.
pub fn rounds(controls: Vec<(String, Mutant)>) -> Vec<Vec<(String, Mutant)>> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut rounds: Vec<Vec<(String, Mutant)>> = Vec::new();
    for (module, control) in controls {
        let turn = seen.entry(module.clone()).or_default();
        if *turn == rounds.len() {
            rounds.push(Vec::new());
        }
        rounds[*turn].push((module, control));
        *turn += 1;
    }
    rounds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Campaign, Edit, OracleKind, OracleSpec};
    use std::fs;

    const CLEAN: &str = "use vstd::prelude::*;\nverus! {\npub open spec fn told(x: u64) -> bool { x < 9 }\nfn go(x: u64) -> (r: u64)\n    ensures r == x,\n{\n    \
        let y = x;\n    y\n}\nimpl S {\n    fn go2(&self) -> u64 { 7 }\n}\nfn many() -> impl Fn() { || () }\nconst fn size() -> usize { 3 }\n\
        fn outer() { fn inner() -> u64 { 5 } let z = 6; }\n#[cfg(x)] fn two() { 1; }\n#[cfg(not(x))] fn two() { 2; }\n}\n";

    fn control(site: &str, edits: Vec<Edit>) -> Mutant {
        Mutant {
            id: "PF-app.mut-x".into(),
            campaign: Campaign::Planted,
            operator: "planted-feature".into(),
            package: "app".into(),
            file: "app/Cargo.toml".into(),
            function: None,
            start: 0,
            end: 0,
            original: String::new(),
            replacement: "mut-x".into(),
            expected_occurrences: 1,
            detail: None,
            scope: None,
            before_reveals: None,
            needs_package: false,
            inline: Vec::new(),
            edits,
            oracle: OracleSpec {
                kind: OracleKind::Verus,
                package: None,
                command: Vec::new(),
                expected_pattern: Some(format!("app/src/a.rs::{site}")),
                refused_by: Some(RefusedBy::Proof),
                invalid_pattern: None,
                required_test_count: None,
                site_module: None,
            },
        }
    }

    fn replace(function: Option<&str>, text: &str, with: &str) -> Edit {
        Edit {
            file: "app/src/a.rs".into(),
            function: function.map(str::to_owned),
            replace: Some(text.into()),
            before: None,
            after: None,
            with: with.into(),
        }
    }

    fn after(function: &str, with: &str) -> Edit {
        Edit {
            replace: None,
            after: Some(function.into()),
            ..replace(None, "", with)
        }
    }

    fn asked(module: &str, control: &Mutant) -> bool {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("app/src")).unwrap();
        fs::write(dir.path().join("app/src/lib.rs"), "mod a;\n").unwrap();
        fs::write(dir.path().join("app/src/a.rs"), CLEAN).unwrap();
        may(dir.path(), control, module)
    }

    #[test]
    fn a_change_of_its_own_body_or_a_function_of_its_own_may_share() {
        for (site, edits) in [
            ("go", vec![replace(Some("go"), "let y = x;", "let y = 0;")]),
            (
                "go",
                vec![
                    replace(None, "let y = x;", ""),
                    replace(None, "y\n}", "8\n}"),
                ],
            ),
            ("S::go2", vec![replace(Some("S::go2"), "7", "8")]),
            (
                "planted",
                vec![after("go", "proof fn planted() ensures false {}")],
            ),
            (
                "planted",
                vec![after(
                    "go",
                    "spec fn p() -> bool { false }\nproof fn planted() ensures p() {}",
                )],
            ),
        ] {
            // The second edit of the second case takes in the brace that ends the body, so it is no change of the body alone.
            let may = !edits
                .iter()
                .any(|e| e.with.ends_with('}') && e.replace.is_some());
            assert_eq!(asked("a", &control(site, edits)), may, "{site}");
        }
    }

    #[test]
    fn what_another_proof_reads_is_asked_alone() {
        for (why, site, edits) in [
            (
                "a spec function",
                "told",
                vec![replace(Some("told"), "x < 9", "x < 8")],
            ),
            (
                "a contract",
                "go",
                vec![replace(Some("go"), "r == x", "r == 0")],
            ),
            (
                "another function than its site",
                "S::go2",
                vec![replace(Some("go"), "let y = x;", "")],
            ),
            (
                "two functions",
                "go",
                vec![
                    replace(Some("go"), "let y = x;", ""),
                    replace(Some("S::go2"), "7", "8"),
                ],
            ),
            (
                "a type that the body decides",
                "many",
                vec![replace(Some("many"), "|| ()", "|| {}")],
            ),
            (
                "a call that its function did not have",
                "go",
                vec![replace(Some("go"), "let y = x;", "let y = told(x);")],
            ),
            (
                "another function as a value",
                "go",
                vec![replace(Some("go"), "let y = x;", "let y = many;")],
            ),
            (
                "a macro",
                "go",
                vec![replace(Some("go"), "let y = x;", "let y = x; go_on!();")],
            ),
            (
                "a constant's value",
                "size",
                vec![replace(Some("size"), "3", "4")],
            ),
            (
                "a function inside the body",
                "outer",
                vec![replace(Some("outer"), "5", "4")],
            ),
            (
                "one of two alternatives",
                "two",
                vec![replace(None, "1;", "3;")],
            ),
            (
                "a body that ends and another begins",
                "go",
                vec![replace(
                    Some("go"),
                    "let y = x;",
                    "0 }\nfn more() -> u64 { let y = 1;",
                )],
            ),
            (
                "an import beside the function",
                "planted",
                vec![after("go", "use a::b;\nproof fn planted() {}")],
            ),
            (
                "a broadcast function",
                "planted",
                vec![after("go", "broadcast proof fn planted() ensures true {}")],
            ),
        ] {
            assert!(!asked("a", &control(site, edits)), "{why}");
        }
        assert!(
            asked(
                "a",
                &control("outer", vec![replace(Some("outer"), "6", "4")])
            ),
            "beside the inner function"
        );
        let good = || control("go", vec![replace(Some("go"), "let y = x;", "let y = 0;")]);
        assert!(!asked("b", &good()), "a module that does not hold the file");
        let mut compiler = good();
        compiler.oracle.refused_by = Some(RefusedBy::Compiler);
        assert!(!asked("a", &compiler), "the compiler has to refuse it");
        assert!(
            !asked("a", &control("go", Vec::new())),
            "a control in the source"
        );
    }

    #[test]
    fn a_run_has_one_control_of_a_module() {
        let named = |module: &str, name: &str| {
            let mut c = control("go", Vec::new());
            c.replacement = name.into();
            (module.to_owned(), c)
        };
        let got = rounds(vec![
            named("a", "1"),
            named("b", "2"),
            named("a", "3"),
            named("a", "4"),
            named("b", "5"),
        ]);
        let names: Vec<Vec<&str>> = got
            .iter()
            .map(|r| r.iter().map(|(_, c)| c.control()).collect())
            .collect();
        assert_eq!(names, [vec!["1", "2"], vec!["3", "5"], vec!["4"]]);
    }
}
