//! Which planted controls can be asked in one Verus run. Verus proves each function against the contracts of the others, so a change in the body of one
//! function is in that function's proof and in no other. A run plants one control a module at most, and every refusal has to lie at the place of exactly
//! one of them (`oracle::together`); else each is asked alone.
//!
//! What a body can do to another function's proof is kept out twice. By the text: the change adds no call, no path that stands for a value, no macro and no
//! item, and the function has no attribute that could make its body its contract (`discover::reach`, `FnSpan::own_body`). And by the answer: functions that
//! reach each other by calls are proved to end together, so an error about termination makes the run speak for none.

use std::collections::BTreeMap;
use std::path::Path;

use crate::discover::{functions, functions_kept, reach, FnSpan};
use crate::edits;
use crate::model::{Edit, Mutant, RefusedBy};
use crate::modules::Mounts;
use crate::site::{named, Site};

/// Whether `control`, whose site is in the Verus module `module` of its own package (whose crate `mounts` holds), may be planted beside controls of other modules: a proof has to refuse it,
/// and all it does is to change the body of the function that has to be refused, which no other proof reads, and that body reaches nothing that it did not
/// reach. In doubt it may not.
pub fn may(root: &Path, control: &Mutant, module: &str, mounts: &Mounts) -> bool {
    let site = control.oracle.expected_pattern.as_deref();
    let Some(site) = site.and_then(Site::parse) else {
        return false;
    };
    let file = root.join(&site.file);
    let here = |edit: &Edit| edit.file == Path::new(&site.file) && edit.replace.is_some();
    control.oracle.refused_by == Some(RefusedBy::Proof)
        && !control.edits.is_empty()
        && control.edits.iter().all(here)
        && mounts.at(&file) == Some(module)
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
    let Some(planted) = edits::plant(&control.edits, read)
        .ok()
        .and_then(|texts| texts.into_values().next())
    else {
        return false;
    };
    let (Some(before), Some(after)) = (functions_kept(clean), functions(&planted)) else {
        return false;
    };
    let same = |a: &FnSpan, b: &FnSpan| a.name == b.name && a.qualified == b.qualified;
    let (Some(old), Some(new)) = (alone(&before, site), alone(&after, site)) else {
        return false;
    };
    let Ok(places) = edits::places(&control.edits, read) else {
        return false;
    };
    let (from, to) = old.own_body.expect("asked by `alone`");
    let within = |start: usize, end: usize| from < start && end < to;
    let text = |of: &str, function: &FnSpan| reach(&of[function.bytes.0..function.bytes.1]);
    let (Some(could), Some(can)) = (text(clean, old), text(&planted, new)) else {
        return false;
    };
    places.iter().all(|(_, start, end)| within(*start, *end))
        && before.len() == after.len()
        && before.iter().zip(&after).all(|(a, b)| same(a, b))
        && can.named.is_subset(&could.named)
        && can.items == could.items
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
            branch: None,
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
                obligation: None,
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

    fn beside(function: &str, with: &str) -> Edit {
        Edit {
            replace: None,
            after: Some(function.into()),
            ..replace(None, "", with)
        }
    }

    fn asked_in(clean: &str, module: &str, control: &Mutant) -> bool {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("app/src")).unwrap();
        fs::write(dir.path().join("app/src/lib.rs"), "mod a;\n").unwrap();
        fs::write(dir.path().join("app/src/a.rs"), clean).unwrap();
        let mounts = Mounts::of([dir.path().join("app/src/a.rs").as_path()]);
        may(dir.path(), control, module, &mounts)
    }

    fn asked(module: &str, control: &Mutant) -> bool {
        asked_in(CLEAN, module, control)
    }

    #[test]
    fn a_change_of_its_own_body_may_share() {
        for (site, edits) in [
            ("go", vec![replace(Some("go"), "let y = x;", "let y = 0;")]),
            ("go", vec![replace(None, "let y = x;", "let y = x + 1;")]),
            ("S::go2", vec![replace(Some("S::go2"), "7", "8")]),
            ("outer", vec![replace(Some("outer"), "6", "4")]),
        ] {
            assert!(asked("a", &control(site, edits)), "{site}");
        }
    }

    #[test]
    fn what_another_proof_may_read_is_asked_alone() {
        let one = |site: &str, function: &str, text: &str, with: &str| {
            control(site, vec![replace(Some(function), text, with)])
        };
        for (why, control) in [
            ("a spec function", one("told", "told", "x < 9", "x < 8")),
            ("a contract", one("go", "go", "r == x", "r == 0")),
            (
                "another function than its site",
                one("S::go2", "go", "let y = x;", ""),
            ),
            (
                "a type that the body decides",
                one("many", "many", "|| ()", "|| {}"),
            ),
            ("a constant's value", one("size", "size", "3", "4")),
            (
                "a function inside the body",
                one("outer", "outer", "5", "4"),
            ),
            (
                "an item inside the body",
                one("go", "go", "let y = x;", "impl T for S {} let y = x;"),
            ),
            (
                "a body that ends and another begins",
                one(
                    "go",
                    "go",
                    "let y = x;",
                    "0 }\nfn more() -> u64 { let y = 1;",
                ),
            ),
            (
                "a call that was not there",
                one("go", "go", "let y = x;", "let y = told(x);"),
            ),
            (
                "another function as a value",
                one("go", "go", "let y = x;", "let y = many;"),
            ),
            (
                "a macro",
                one("go", "go", "let y = x;", "let y = x; go_on!();"),
            ),
            (
                "one of two alternatives",
                control("two", vec![replace(None, "1;", "3;")]),
            ),
            (
                "a function of its own",
                control(
                    "planted",
                    vec![beside("go", "proof fn planted() ensures false {}")],
                ),
            ),
            (
                "a broadcast function",
                control(
                    "planted",
                    vec![beside("go", "broadcast proof fn planted() ensures true {}")],
                ),
            ),
        ] {
            assert!(!asked("a", &control), "{why}");
        }
        let good = || one("go", "go", "let y = x;", "let y = 0;");
        let two = [good().edits, one("go", "S::go2", "7", "8").edits].concat();
        assert!(!asked("a", &control("go", two)), "two functions");
        assert!(!asked("b", &good()), "a module that does not hold the file");
        let mut compiler = good();
        compiler.oracle.refused_by = Some(RefusedBy::Compiler);
        assert!(!asked("a", &compiler), "the compiler has to refuse it");
        assert!(
            !asked("a", &control("go", Vec::new())),
            "a control in the source"
        );
    }

    /// The three ways that the reader read-24373-neon found on 2026-12-27, as they stood: each planted control could make a neighbour fail at the neighbour's place.
    #[test]
    fn the_three_ways_to_a_neighbour_that_a_reader_found_are_closed() {
        // 1. A call made of words that the function had: `a::f` and `b::g` come to call each other.
        let fields = "use crate::b::g;\npub struct S { pub g: u64 }\npub fn f(s: S) -> u64 { s.g }\nimpl S {\n    pub fn m(&self) -> u64 { self.g }\n}\n\
                      pub fn h(x: u64, g: u64) -> u64 { crate::b::other(g) }\n";
        for (site, text, with) in [
            ("f", "s.g", "g(s)"),
            ("S::m", "self.g", "self.g()"),
            ("h", "crate::b::other(g)", "crate::b::g(x)"),
        ] {
            assert!(
                !asked_in(
                    fields,
                    "a",
                    &control(site, vec![replace(Some(site), text, with)])
                ),
                "{with}"
            );
        }
        assert!(
            asked_in(
                fields,
                "a",
                &control("f", vec![replace(Some("f"), "s.g", "s.g + 1")])
            ),
            "control: the same function without a call"
        );
        // 2. A planted function that gives another one its contract, or shadows a method.
        for (next_to, with) in [
            ("f", "#[verifier::external_fn_specification]\npub fn ex_other(g: u64) -> u64 requires false { crate::b::other(g) }"),
            ("S::m", "pub fn planted(&self) requires false {}"),
        ] {
            assert!(!asked_in(fields, "a", &control("planted", vec![beside(next_to, with)])), "{with}");
            assert!(!asked_in(fields, "a", &control("ex_other", vec![beside(next_to, with)])), "{with}");
        }
        // 3. An attribute that makes the body the contract, on the function or around it.
        let plain = "verus! {\nimpl S {\n    fn f(&self) -> u64 { 7 }\n}\n}\n";
        let change = control("S::f", vec![replace(Some("S::f"), "7", "8")]);
        assert!(
            asked_in(plain, "a", &change),
            "control: without an attribute"
        );
        for attribute in [
            "#[auto_spec]",
            "#[vstd::contrib::auto_spec]",
            "#[verifier::when_used_as_spec(g)]",
        ] {
            let on = plain.replace("    fn f", &format!("    {attribute}\n    fn f"));
            let around = plain.replace("impl S", &format!("{attribute}\nimpl S"));
            assert!(
                !asked_in(&on, "a", &change) && !asked_in(&around, "a", &change),
                "{attribute}"
            );
        }
        let quiet = plain.replace(
            "    fn f",
            "    /// Seven.\n    #[inline]\n    #[verifier::rlimit(20)]\n    fn f",
        );
        assert!(
            asked_in(&quiet, "a", &change),
            "control: attributes that say nothing of the contract"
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
