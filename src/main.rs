mod adapters;
mod baseline;
mod cargo;
mod compiled;
mod config;
mod controls;
mod convert;
mod discover;
mod edits;
mod find;
mod gate;
mod imports;
mod inside;
mod materialize;
mod model;
mod modules;
mod oracle;
mod parallel;
mod plain;
mod planted;
mod process;
mod reading;
mod replay;
mod report;
mod runner;
mod rust;
mod site;
mod slots;
mod suites;
mod together;
mod verdict;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "cargo-verus-mutants",
    bin_name = "cargo verus-mutants",
    version
)]
#[command(about = "Mutation analysis for Verus Cargo projects")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Discover mutants without executing their oracles.
    List(ListArgs),
    /// Execute mutants. This is the default command.
    Run(Box<RunArgs>),
    /// Move planted controls from the source into their expect entries, as edits. Nothing is written unless the clean
    /// source and every planted source stay the same, token by token.
    ConvertPlanted(ConvertArgs),
    /// Check that every planted control of an earlier commit is still there with its site, and that one that left the
    /// source since plants what it planted.
    Kept(KeptArgs),
    /// Check that the planted controls kept outside the source still compile under plain cargo, or are refused by the
    /// compiler where their entry says so. No Verus runs.
    Compile(CompileArgs),
    /// Read the kept runs of an earlier campaign again by today's rule, running nothing: which verdicts change, and which runs do
    /// not hold enough to say.
    Replay(ReplayArgs),
    /// Edit code outside `verus!` in the files `[plain_code]` names, and report which edits no test notices.
    Plain(PlainArgs),
}

/// `PACKAGE=WHERE`, neither of them empty.
fn clean_proved(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((package, place)) if !package.is_empty() && !place.trim().is_empty() => {
            Ok((package.to_owned(), place.to_owned()))
        }
        _ => {
            Err("expected PACKAGE=WHERE: which package, and where its clean code was proved".into())
        }
    }
}

#[derive(Debug, clap::Args)]
#[command(group = clap::ArgGroup::new("which").required(true).multiple(true))]
struct ConvertArgs {
    /// Workspace directory, Cargo.toml, or .verus-mutants.toml.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// Every control of this package.
    #[arg(short = 'p', long = "package", value_name = "NAME", group = "which")]
    packages: Vec<String>,
    /// Every control in this workspace-relative source file.
    #[arg(long = "file", value_name = "PATH", group = "which")]
    files: Vec<PathBuf>,
    /// This control.
    #[arg(long = "mutant", value_name = "ID", group = "which")]
    mutants: Vec<String>,
    /// The controls this file names, one id a line; empty lines and lines that start with `#` do not count.
    #[arg(long, value_name = "FILE", group = "which")]
    ids: Option<PathBuf>,
    /// Compare and say what would leave, and write nothing.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, clap::Args)]
struct KeptArgs {
    /// Workspace directory, Cargo.toml, or .verus-mutants.toml.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// The earlier commit.
    #[arg(long, value_name = "REF")]
    since: String,
    /// A text (a pull request's) whose lines `control-retired: <id>, <reason>` name controls that may be gone, and whose
    /// lines `control-changed: <id>, <reason>` name controls that may differ. A `*` behind the package's dot stands for any text.
    #[arg(long, value_name = "FILE")]
    retired: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct CompileArgs {
    /// Workspace directory, Cargo.toml, or .verus-mutants.toml.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// Only controls of this workspace package. May be repeated.
    #[arg(short = 'p', long = "package", value_name = "NAME")]
    packages: Vec<String>,
    /// Only this control. May be repeated. One that the source holds behind the cfg is an error.
    #[arg(long = "mutant", value_name = "ID")]
    mutants: Vec<String>,
    /// Let Verus read the planted code, without its proofs (`cargo verus focus -- --no-verify`): a name that is gone from a proof block or a
    /// spec function is seen too. Needs `cargo verus`.
    #[arg(long)]
    ghost: bool,
    /// Write the id of each control here as soon as a build has judged it, one a line: when a clock stops the run, the others have
    /// no answer.
    #[arg(long, value_name = "FILE")]
    answered: Option<PathBuf>,

    /// The time of each build in seconds, in place of `verification.timeout_seconds`: for a caller with a clock of its own over the
    /// whole run.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    build_seconds: Option<u64>,
}

#[derive(Debug, clap::Args)]
struct PlainArgs {
    /// Workspace directory, Cargo.toml, or .verus-mutants.toml.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// Which edits are drawn: the same seed on the same tree draws the same ones.
    #[arg(long, default_value = "")]
    seed: String,
    /// Run only this group's edits.
    #[arg(long, value_name = "NAME")]
    group: Option<String>,
    /// The number of edits of the whole run, all groups and shards, instead of the config's.
    #[arg(long)]
    edits: Option<usize>,
    /// Run only every N-th of the edits, from the K-th (from 1).
    #[arg(long, value_name = "K/N", value_parser = runner::parse_shard)]
    shard: Option<(usize, usize)>,
    /// Start no edit that could end more than this many seconds after the start; the rest is reported as not run.
    #[arg(long)]
    deadline_seconds: Option<u64>,
    /// Keep the source copy and target directory in DIR/plain across runs, so dependencies stay built.
    #[arg(long, value_name = "DIR")]
    worker_root: Option<PathBuf>,
    /// Print the edits as JSON and run nothing.
    #[arg(long)]
    list: bool,
    /// Print these jobs' plain.json files as one report and run nothing. May be repeated.
    #[arg(long, value_name = "FILE", num_args = 1..)]
    merge: Vec<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct CommonArgs {
    /// Workspace directory, Cargo.toml, or optional .verus-mutants.toml.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
    /// Also discover the redundancy operators (drop-requires, drop-ensures,
    /// dead-refusal). Naming one with --operator enables just that one.
    /// The probes (`--operator vacuous-requires`, `--operator unreached-branch`) are never implied.
    #[arg(long)]
    redundancy: bool,
    /// Also discover planted negative controls: every value of the cfg
    /// `[planted_features] cfg_key` in a library's source, each starting with
    /// PREFIX (for example `mut-`), must make its package's build fail.
    /// Overrides `[planted_features] prefix`.
    #[arg(long, value_name = "PREFIX")]
    feature_prefix: Option<String>,
    /// Only mutants of this workspace package. May be repeated.
    #[arg(short = 'p', long = "package", value_name = "NAME")]
    packages: Vec<String>,
    /// Only the planted controls (needs a prefix).
    #[arg(long)]
    planted_only: bool,
    /// Only the manually configured mutants. `list --manual-only` reads each
    /// manual mutant's file and checks its replace text occurs the expected
    /// number of times, with no build: a fast anchor check.
    #[arg(long, conflicts_with = "planted_only")]
    manual_only: bool,
}

#[derive(Debug, clap::Args)]
struct ListArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Refuse a planted control in the source that was not there at the merge base with REF: a new one stands outside it.
    #[arg(long, value_name = "REF", requires = "planted_only")]
    none_new_inside: Option<String>,
    /// Say of each planted control that would share a run with others (`run --together`) in which run of its package: `turn`, from 1.
    #[arg(long, requires_all = ["planted_only", "json"])]
    together: bool,
    /// The `--planted-profile` of the run that `--together` speaks of: its commands say whether controls can share one.
    #[arg(long, value_name = "NAME", requires = "together")]
    planted_profile: Option<String>,
}

#[derive(Debug, clap::Args)]
struct RunArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Run only automatically discovered exec mutants.
    #[arg(long, conflicts_with_all = ["manual_only", "planted_only"])]
    automatic_only: bool,
    /// Stop after the first survivor or infrastructure failure.
    #[arg(long)]
    fail_fast: bool,
    /// Run at most this many mutants after deterministic sorting.
    #[arg(long)]
    limit: Option<usize>,
    /// Run only shard K of N (K from 1): every N-th mutant of the selection, after the limits, so the N shards
    /// together run exactly what the run without --shard does.
    #[arg(long, value_name = "K/N", value_parser = runner::parse_shard)]
    shard: Option<(usize, usize)>,
    /// Run only this mutant ID. May be repeated.
    #[arg(long = "mutant")]
    mutants: Vec<String>,
    /// Run only this automatic operator. May be repeated.
    #[arg(long = "operator")]
    operators: Vec<String>,
    /// Retain at most this many mutants per package/operator pair.
    #[arg(long)]
    limit_per_operator: Option<usize>,
    /// Do not apply --limit-per-operator to this operator. May be repeated.
    #[arg(long = "exhaustive-operator")]
    exhaustive_operators: Vec<String>,
    /// Accept survivors when the killed/(killed+survived) ratio meets this value.
    #[arg(long)]
    minimum_kill_rate: Option<f64>,
    /// Require every selected mutant for this operator to be killed. May be repeated.
    #[arg(long = "require-zero-survivors-for")]
    zero_survivor_operators: Vec<String>,
    /// Mutate only files changed since the merge base with this Git revision.
    #[arg(long)]
    in_diff: Option<String>,
    /// Mutate this workspace-relative file. May be repeated.
    #[arg(long = "file")]
    files: Vec<PathBuf>,
    /// TOML or JSON file of accepted surviving mutants. The run fails only on
    /// survivors it does not list, and on entries that no longer survive or
    /// no longer exist.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Number of isolated mutation workers.
    #[arg(long, default_value_t = 1)]
    jobs: usize,
    /// Run the planted controls with the commands of
    /// `[planted_features.profiles.NAME]`.
    #[arg(long, value_name = "NAME")]
    planted_profile: Option<String>,
    /// Run only the baseline of each selected package's planted controls, and no control: for a run spread over jobs
    /// whose clean build takes one by itself. Every package named by -p must have a planted control.
    #[arg(long, requires_all = ["planted_only", "packages"], conflicts_with_all = ["mutants", "in_diff", "files", "operators",
        "limit", "limit_per_operator", "shard", "baseline"])]
    baseline_only: bool,
    /// Plant controls of different modules of a package in one Verus run, where each changes only the body of the function that has to refuse it. A
    /// control counts as refused there only when every error of the run lies at the place of exactly one of them; any other is asked alone.
    #[arg(long, requires = "planted_only", conflicts_with = "fail_fast")]
    together: bool,
    /// Keep each worker's source copy and Cargo target directory in DIR/worker-N across runs, so unchanged
    /// dependencies stay built; every Verus baseline still verifies its own package. One campaign at a time per DIR.
    #[arg(long, value_name = "DIR")]
    worker_root: Option<PathBuf>,
    /// Fail when the baseline of a package passes without Verus's count of what it verified, as an `echo` or a `--no-verify`
    /// does: such a run does not say that the clean source verifies.
    #[arg(long)]
    require_verified_baselines: bool,
    /// The clean code of PACKAGE is proved already, at WHERE: an automatic or manual mutant of it is asked with no baseline first.
    /// The caller answers for it that this is the same source, by the same Verus; the report and the summary say WHERE.
    #[arg(long = "clean-proved", value_name = "PACKAGE=WHERE", value_parser = clean_proved, conflicts_with = "require_verified_baselines")]
    clean_proved: Vec<(String, String)>,
    /// Give each class of failure an exit status of its own (README, "Exit status"). Without it every failed run exits with 1.
    #[arg(long)]
    class_exit_codes: bool,
    /// Say how many mutants the selection has, and build, run and write nothing.
    #[arg(long, conflicts_with = "baseline_only")]
    select_only: bool,
}

#[derive(Debug, clap::Args)]
struct ReplayArgs {
    /// Workspace directory, Cargo.toml, or .verus-mutants.toml, on the commit that the runs were on.
    #[arg(long, default_value = ".")]
    manifest_path: PathBuf,
    /// The directory of their logs, by file name; without it `logs` beside each summary.
    #[arg(long, value_name = "DIR")]
    logs: Option<PathBuf>,
    /// Print every result as JSON.
    #[arg(long)]
    json: bool,
    /// Kept `summary.json` files.
    #[arg(required = true, value_name = "SUMMARY")]
    summaries: Vec<PathBuf>,
}

fn main() -> ExitCode {
    // Cargo invokes subcommands as `cargo-verus-mutants verus-mutants ...`.
    let mut args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "verus-mutants") {
        args.remove(1);
    }
    // `--version` also names the Verus releases the tool supports.
    let long_version: &'static str = Box::leak(adapters::long_version().into_boxed_str());
    let matches = Cli::command()
        .long_version(long_version)
        .get_matches_from(args);
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let by_class = matches!(&cli.command, Some(Command::Run(args)) if args.class_exit_codes);
    let Err(error) = run(cli) else {
        return ExitCode::SUCCESS;
    };
    eprintln!("Error: {error:?}");
    let failed = error.downcast_ref::<runner::Failed>();
    ExitCode::from(failed.filter(|_| by_class).map_or(1, |failed| failed.code))
}

fn run(cli: Cli) -> Result<()> {
    match cli.command.unwrap_or_else(|| {
        Command::Run(Box::new(RunArgs {
            common: CommonArgs {
                manifest_path: PathBuf::from("."),
                json: false,
                redundancy: false,
                feature_prefix: None,
                packages: Vec::new(),
                planted_only: false,
                manual_only: false,
            },
            automatic_only: false,
            fail_fast: false,
            limit: None,
            shard: None,
            mutants: Vec::new(),
            operators: Vec::new(),
            limit_per_operator: None,
            exhaustive_operators: Vec::new(),
            minimum_kill_rate: None,
            zero_survivor_operators: Vec::new(),
            in_diff: None,
            files: Vec::new(),
            baseline: None,
            jobs: 1,
            planted_profile: None,
            baseline_only: false,
            together: false,
            worker_root: None,
            require_verified_baselines: false,
            clean_proved: Vec::new(),
            class_exit_codes: false,
            select_only: false,
        }))
    }) {
        Command::List(args) => {
            let ListArgs {
                common,
                none_new_inside,
                together,
                planted_profile,
            } = args;
            runner::list(runner::ListOptions {
                manifest: &common.manifest_path,
                json: common.json,
                redundancy: common.redundancy,
                feature_prefix: common.feature_prefix.as_deref(),
                selected_packages: &common.packages,
                selection: if common.planted_only {
                    runner::Selection::PlantedOnly
                } else if common.manual_only {
                    runner::Selection::ManualOnly
                } else {
                    runner::Selection::All
                },
                none_new_inside: none_new_inside.as_deref(),
                together,
                planted_profile: planted_profile.as_deref(),
            })
        }
        Command::ConvertPlanted(args) => {
            let mut ids: std::collections::BTreeSet<String> = args.mutants.into_iter().collect();
            if let Some(file) = &args.ids {
                let text = std::fs::read_to_string(file)
                    .map_err(|error| anyhow::anyhow!("reading {}: {error}", file.display()))?;
                let lines = text.lines().map(str::trim);
                ids.extend(
                    lines
                        .filter(|l| !l.is_empty() && !l.starts_with('#'))
                        .map(str::to_owned),
                );
            }
            let choice = convert::Choice {
                packages: &args.packages,
                files: &args.files,
                ids,
            };
            convert::convert_planted(&args.manifest_path, &choice, args.dry_run)
        }
        Command::Kept(args) => {
            convert::kept(&args.manifest_path, &args.since, args.retired.as_deref())
        }
        Command::Replay(args) => {
            let loaded = config::load(&args.manifest_path)?;
            replay::replay(
                &loaded.root,
                &args.summaries,
                args.logs.as_deref(),
                &loaded.config.verification.proof_messages,
                args.json,
            )
        }
        Command::Compile(args) => runner::compile(
            &args.manifest_path,
            &args.packages,
            &args.mutants,
            if args.ghost {
                oracle::Front::Ghost
            } else {
                oracle::Front::Plain
            },
            args.answered.as_deref(),
            args.build_seconds,
        ),
        Command::Plain(args) => runner::plain(runner::PlainOptions {
            manifest: &args.manifest_path,
            list: args.list,
            merge: &args.merge,
            seed: &args.seed,
            group: args.group.as_deref(),
            edits: args.edits,
            shard: args.shard,
            deadline_seconds: args.deadline_seconds,
            worker_root: args.worker_root.as_deref(),
        }),
        Command::Run(args) => runner::run(runner::RunOptions {
            manifest: &args.common.manifest_path,
            json: args.common.json,
            redundancy: args.common.redundancy,
            selection: if args.common.planted_only {
                runner::Selection::PlantedOnly
            } else if args.common.manual_only {
                runner::Selection::ManualOnly
            } else if args.automatic_only {
                runner::Selection::AutomaticOnly
            } else {
                runner::Selection::All
            },
            feature_prefix: args.common.feature_prefix.as_deref(),
            selected_packages: &args.common.packages,
            fail_fast: args.fail_fast,
            limit: args.limit,
            shard: args.shard,
            selected_ids: &args.mutants,
            selected_operators: &args.operators,
            limit_per_operator: args.limit_per_operator,
            exhaustive_operators: &args.exhaustive_operators,
            minimum_kill_rate: args.minimum_kill_rate,
            zero_survivor_operators: &args.zero_survivor_operators,
            in_diff: args.in_diff.as_deref(),
            selected_files: &args.files,
            baseline: args.baseline.as_deref(),
            jobs: args.jobs,
            planted_profile: args.planted_profile.as_deref(),
            baseline_only: args.baseline_only,
            together: args.together,
            worker_root: args.worker_root.as_deref(),
            verified_baselines: args.require_verified_baselines,
            clean_proved: &args.clean_proved,
            select_only: args.select_only,
        }),
    }
}
