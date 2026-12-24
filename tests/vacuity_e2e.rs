//! The vacuity probe against real Verus: requires that prove false are
//! `vacuous` and fail the run; satisfiable ones are refused at the probe.

mod common;

#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY)"]
fn vacuous_requires_findings_and_non_findings() {
    let project = common::fixture_project("vacuity");
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "vacuous-requires"],
    );
    assert!(!success, "a vacuous probe fails the run: {results:?}");
    let probes: Vec<_> = results
        .iter()
        .filter(|(_, operator, _, _)| operator == "vacuous-requires")
        .map(|(function, _, _, outcome)| (function.as_str(), outcome.as_str()))
        .collect();
    assert_eq!(
        probes,
        [
            ("axiom_contradictory", "vacuous"),
            ("axiom_sound", "killed-by-proof"),
            ("exec_sound", "killed-by-proof"),
            ("lemma_contradictory", "vacuous"),
            ("lemma_refusal_only", "vacuous"),
            ("lemma_sound", "killed-by-proof"),
        ],
        "lemma_free has no requires and is not probed"
    );
}

/// A batch scoped to its file's module reaches a file mounted with `#[path]`
/// and the crate root: the contradictions planted there are found.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY)"]
fn a_scoped_batch_judges_the_crate_root_and_a_file_mounted_elsewhere() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let verify = std::env::var("VERUS_FIXTURE_VERIFY").unwrap();
    let scoped = format!(
        "vacuity_command = [{verify:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text + &scoped).unwrap();
    let source = project.path().join("src");
    let root = std::fs::read_to_string(source.join("lib.rs")).unwrap();
    std::fs::write(
        source.join("lib.rs"),
        root + "\nmod outer {\n    #[path = \"moved.rs\"]\n    mod inner;\n}\n",
    )
    .unwrap();
    std::fs::create_dir(source.join("outer")).unwrap();
    std::fs::write(
        source.join("outer/moved.rs"),
        "use vstd::prelude::*;\nverus! {\nproof fn lemma_moved(x: nat)\n    requires x < 3, x > 5,\n{\n}\n} // verus!\n",
    )
    .unwrap();
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "vacuous-requires"],
    );
    assert!(!success, "{results:?}");
    let probes: Vec<_> = results
        .iter()
        .map(|(function, _, _, outcome)| (function.as_str(), outcome.as_str()))
        .collect();
    assert_eq!(
        probes,
        [
            ("axiom_contradictory", "vacuous"),
            ("axiom_sound", "killed-by-proof"),
            ("exec_sound", "killed-by-proof"),
            ("lemma_contradictory", "vacuous"),
            ("lemma_moved", "vacuous"),
            ("lemma_refusal_only", "vacuous"),
            ("lemma_sound", "killed-by-proof"),
        ]
    );
}

/// Each way a crate can declare the module of a probed function: a file, a
/// directory, `#[path]`, a declaration inside `verus!`, and inline modules, in
/// a file that holds nothing else, beside other code, nested, inside `verus!`
/// and in the crate root. Every contradiction is found, and every sound
/// `requires` is refused at its probe.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY)"]
fn a_probe_is_judged_however_its_module_is_declared() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let verify = std::env::var("VERUS_FIXTURE_VERIFY").unwrap();
    let scoped = format!(
        "vacuity_command = [{verify:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text + &scoped).unwrap();
    let pair = |name: &str| {
        format!(
            "proof fn {name}_bad(x: nat)\n    requires x < 3, x > 5,\n{{\n}}\n\
             proof fn {name}_ok(x: nat)\n    requires x < 3,\n{{\n}}\n"
        )
    };
    let code = |name: &str| format!("verus! {{\n{}}}\n", pair(name));
    let prelude = "#[allow(unused_imports)]\nuse vstd::prelude::*;\n";
    let inline = |module: &str, body: &str| format!("pub mod {module} {{\n{prelude}{body}}}\n");
    let files = [
        (
            "lib.rs",
            format!(
                "{prelude}mod file;\nmod dir;\nmod only;\nmod mixed;\n#[path = \"far.rs\"]\nmod near;\n{}verus! {{\nmod listed;\n}}\n",
                inline("root_inline", &code("root_inline"))
            ),
        ),
        ("file.rs", prelude.to_owned() + &code("file")),
        ("dir/mod.rs", prelude.to_owned() + &code("dir")),
        ("far.rs", prelude.to_owned() + &code("far")),
        ("listed.rs", prelude.to_owned() + &code("listed")),
        (
            "only.rs",
            inline("one", &code("only")) + &inline("two", &inline("deep", &code("nested"))),
        ),
        (
            "mixed.rs",
            format!(
                "{prelude}verus! {{\n{}mod inside {{\nuse super::*;\n{}}}\n}}\n",
                pair("beside"),
                pair("inside")
            ),
        ),
    ];
    let source = project.path().join("src");
    std::fs::create_dir(source.join("dir")).unwrap();
    for (name, text) in files {
        std::fs::write(source.join(name), text).unwrap();
    }
    let (success, results) = common::run(
        project.path(),
        &["--automatic-only", "--operator", "vacuous-requires"],
    );
    assert!(!success, "{results:?}");
    let probes: Vec<_> = results
        .into_iter()
        .map(|(function, _, _, outcome)| (function, outcome))
        .collect();
    let mut expected = Vec::new();
    for name in [
        "beside",
        "dir",
        "far",
        "file",
        "inside",
        "listed",
        "nested",
        "only",
        "root_inline",
    ] {
        expected.push((format!("{name}_bad"), "vacuous".to_owned()));
        expected.push((format!("{name}_ok"), "killed-by-proof".to_owned()));
    }
    assert_eq!(probes, expected);
}
