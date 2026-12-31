//! The vacuity probe against real Verus: requires that prove false are
//! `vacuous` and fail the run; satisfiable ones are refused at the probe.

mod common;

#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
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
            ("method_contradictory", "vacuous"),
            ("method_gives_contradictory", "vacuous"),
            ("method_gives_sound", "killed-by-proof"),
            ("method_sound", "killed-by-proof"),
            ("method_step_contradictory", "vacuous"),
            ("method_step_sound", "killed-by-proof"),
            ("method_with_body", "killed-by-proof"),
        ],
        "lemma_free has no requires and is not probed"
    );
}

/// A batch scoped to its file's module reaches a file mounted with `#[path]`
/// and the crate root: the contradictions planted there are found.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn a_scoped_batch_judges_the_crate_root_and_a_file_mounted_elsewhere() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let focus = std::env::var("VERUS_FIXTURE_FOCUS").expect("VERUS_FIXTURE_FOCUS");
    let scoped = format!(
        "vacuity_command = [{focus:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n"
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
            ("method_contradictory", "vacuous"),
            ("method_gives_contradictory", "vacuous"),
            ("method_gives_sound", "killed-by-proof"),
            ("method_sound", "killed-by-proof"),
            ("method_step_contradictory", "vacuous"),
            ("method_step_sound", "killed-by-proof"),
            ("method_with_body", "killed-by-proof"),
        ]
    );
}

/// Each way a crate can declare the module of a probed function: a file, a
/// directory, `#[path]`, a declaration inside `verus!`, and inline modules, in
/// a file that holds nothing else, beside other code, nested, inside `verus!`
/// and in the crate root. Every contradiction is found, and every sound
/// `requires` is refused at its probe.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn a_probe_is_judged_however_its_module_is_declared() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let focus = std::env::var("VERUS_FIXTURE_FOCUS").expect("VERUS_FIXTURE_FOCUS");
    let scoped = format!(
        "vacuity_command = [{focus:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n"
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

/// Functions a `cfg` leaves out of the build are not judged, whether their requires hold or not: one item, an inline module and a file. Beside
/// them the same contradiction in the build is found, also under a `cfg` that is on when Verus runs. A planted control in code that is not in
/// the build survives, which fails its run.
#[test]
#[ignore = "needs a Verus toolchain (VERUS_FIXTURE_VERIFY, VERUS_FIXTURE_FOCUS)"]
fn a_function_a_cfg_leaves_out_is_not_judged() {
    let project = common::fixture_project("vacuity");
    let config = project.path().join(".verus-mutants.toml");
    let focus = std::env::var("VERUS_FIXTURE_FOCUS").expect("VERUS_FIXTURE_FOCUS");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text + &format!(
            "vacuity_command = [{focus:?}, \"-p\", \"{{package}}\", \"--\", \"--verify-module\", \"{{module}}\"]\n\
             [planted_features]\nprefix = \"mut-\"\n\
             command = [{focus:?}, \"-p\", \"{{package}}\", \"--features\", \"mutant\", \"--\", \"--cfg\", 'verus_mutant=\"{{control}}\"']\n\
             baseline_command = [{focus:?}, \"-p\", \"{{package}}\", \"--features\", \"mutant\"]\n"
        ),
    )
    .unwrap();
    let manifest = project.path().join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text + "\n[features]\nmutant = []\n").unwrap();
    let pair = |name: &str, cfg: &str| {
        format!(
            "{cfg}\nproof fn {name}_bad(x: nat)\n    requires x < 3, x > 5,\n{{\n}}\n\
             {cfg}\npub fn {name}_ok(x: u32)\n    requires x < 3,\n{{\n}}\n"
        )
    };
    let prelude = "#[allow(unused_imports)]\nuse vstd::prelude::*;\n";
    let code = |body: String| format!("{prelude}verus! {{\n{body}}}\n");
    let source = project.path().join("src");
    let lib = [
        "mod items;\n#[cfg(not_set)]\nmod left_out;\n",
        &code(
            [("there", ""), ("gone", "#[cfg(not_set)]\n")]
                .map(|(name, cfg)| {
                    let on = format!("all(feature = \"mutant\", verus_mutant = \"mut-{name}\")");
                    format!(
                        "{cfg}mod {name} {{\nuse super::*;\n\
                         #[cfg(not({on}))]\nfn one() -> (r: u32)\n    ensures r == 1,\n{{\n    1\n}}\n\
                         #[cfg({on})]\nfn one() -> (r: u32)\n    ensures r == 1,\n{{\n    2\n}}\n}}\n"
                    )
                })
                .concat(),
        ),
    ]
    .concat();
    let items = pair("plain", "")
        + &pair("ghost", "#[cfg(verus_keep_ghost)]")
        + &pair("item", "#[cfg(not_set)]")
        + &format!(
            "#[cfg(not_set)]\nmod inside {{\nuse super::*;\n{}}}\n",
            pair("inline", "")
        );
    for (name, text) in [
        ("lib.rs", lib),
        ("items.rs", code(items)),
        ("left_out.rs", code(pair("file", ""))),
    ] {
        std::fs::write(source.join(name), text).unwrap();
    }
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
            ("file_bad", "not-in-build"),
            ("file_ok", "not-in-build"),
            ("ghost_bad", "vacuous"),
            ("ghost_ok", "killed-by-proof"),
            ("inline_bad", "not-in-build"),
            ("inline_ok", "not-in-build"),
            ("item_bad", "not-in-build"),
            ("item_ok", "not-in-build"),
            ("plain_bad", "vacuous"),
            ("plain_ok", "killed-by-proof"),
        ]
    );
    let (success, results) = common::run(project.path(), &["--planted-only"]);
    assert!(!success, "{results:?}");
    let controls: Vec<_> = results
        .iter()
        .map(|(_, _, label, outcome)| (label.as_str(), outcome.as_str()))
        .collect();
    assert_eq!(controls.len(), 2, "{controls:?}");
    let outcomes: std::collections::BTreeSet<_> = controls.iter().map(|c| c.1).collect();
    assert_eq!(
        outcomes,
        ["killed-by-proof", "survived"].into(),
        "mut-there is refused, mut-gone changes nothing"
    );
}
