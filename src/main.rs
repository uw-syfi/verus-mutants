mod adapters;
mod baseline;
mod cargo;
mod config;
mod discover;
mod materialize;
mod model;
mod oracle;
mod planted;
mod process;
mod report;
mod runner;
mod rust;
mod site;

use std::path::PathBuf;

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
    List(CommonArgs),
    /// Execute mutants. This is the default command.
    Run(Box<RunArgs>),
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
    #[arg(long)]
    redundancy: bool,
    /// Also discover planted negative controls: every Cargo feature whose name
    /// starts with PREFIX (for example `mut-`) must make its package's build
    /// fail. Overrides `[planted_features] prefix`.
    #[arg(long, value_name = "PREFIX")]
    feature_prefix: Option<String>,
    /// Only mutants of this workspace package. May be repeated.
    #[arg(short = 'p', long = "package", value_name = "NAME")]
    packages: Vec<String>,
    /// Only the planted features (needs a prefix).
    #[arg(long)]
    planted_only: bool,
}

#[derive(Debug, clap::Args)]
struct RunArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Run only manually configured mutants.
    #[arg(long, conflicts_with_all = ["automatic_only", "planted_only"])]
    manual_only: bool,
    /// Run only automatically discovered exec mutants.
    #[arg(long, conflicts_with_all = ["manual_only", "planted_only"])]
    automatic_only: bool,
    /// Stop after the first survivor or infrastructure failure.
    #[arg(long)]
    fail_fast: bool,
    /// Run at most this many mutants after deterministic sorting.
    #[arg(long)]
    limit: Option<usize>,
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
    /// Keep each worker's source copy and Cargo target directory in DIR/worker-N across runs, so unchanged
    /// dependencies stay built; every Verus baseline still verifies its own package. One campaign at a time per DIR.
    #[arg(long, value_name = "DIR")]
    worker_root: Option<PathBuf>,
    /// Run only shard K of N (0-based): whole packages, split by build-closure size so each shard's cold build is
    /// similar; `--limit` then applies within the shard. N jobs with K = 0..N cover every package once.
    #[arg(long, value_name = "K/N", value_parser = shard_arg)]
    shard: Option<(usize, usize)>,
}

/// `--shard K/N` with `0 <= K < N`.
fn shard_arg(v: &str) -> Result<(usize, usize), String> {
    let parsed = v
        .split_once('/')
        .and_then(|(k, n)| Some((k.parse::<usize>().ok()?, n.parse::<usize>().ok()?)))
        .filter(|(k, n)| k < n);
    parsed.ok_or_else(|| format!("`--shard {v}`: expected K/N with 0 <= K < N"))
}

fn main() -> Result<()> {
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
    let cli = Cli::from_arg_matches(&matches)?;
    match cli.command.unwrap_or_else(|| {
        Command::Run(Box::new(RunArgs {
            common: CommonArgs {
                manifest_path: PathBuf::from("."),
                json: false,
                redundancy: false,
                feature_prefix: None,
                packages: Vec::new(),
                planted_only: false,
            },
            manual_only: false,
            automatic_only: false,
            fail_fast: false,
            limit: None,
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
            worker_root: None,
            shard: None,
        }))
    }) {
        Command::List(args) => runner::list(
            &args.manifest_path,
            args.json,
            args.redundancy,
            args.feature_prefix.as_deref(),
            &args.packages,
            if args.planted_only {
                runner::Selection::PlantedOnly
            } else {
                runner::Selection::All
            },
        ),
        Command::Run(args) => runner::run(runner::RunOptions {
            manifest: &args.common.manifest_path,
            json: args.common.json,
            redundancy: args.common.redundancy,
            selection: if args.common.planted_only {
                runner::Selection::PlantedOnly
            } else if args.manual_only {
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
            worker_root: args.worker_root.as_deref(),
            shard: args.shard,
        }),
    }
}
