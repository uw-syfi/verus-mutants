# cargo-verus-mutants

`cargo-verus-mutants` is an experimental mutation runner for Verus Cargo
projects. It combines source-aware automatic mutations in executable Verus
code with manually specified domain mutations.

The automatic campaign is zero-config. From a Verus workspace or any member
crate, run:

```sh
cargo verus-mutants run
```

The tool resolves the workspace, finds Verus packages from existing Cargo
metadata or `verus!` source, and verifies each package with
`cargo verus build -p {package}`. `.verus-mutants.toml` is optional.

## Supported Verus releases

| Verus release | Source parser | Output adapter |
| --- | --- | --- |
| 0.2026.07.18.3a4d30b | `verus_syn` 0.0.0-2026-08-02-0125 | `adapters::v2026` |
| 0.2026.08.30.b432e82 | `verus_syn` 0.0.0-2026-08-02-0125 | `adapters::v2026` |
| 0.2026.12.27.fb52791 | `verus_syn` 0.0.0-2026-08-02-0125 | `adapters::v2026` |

`cargo verus-mutants --version` prints the same list. CI runs the Verus end-to-end tests on the first and the last of
them, each with its own Rust (`.github/workflows/verus.yml`). Verus syntax only
grows, so one `verus_syn` release parses every supported release. Verus
output carries no release number, so every supported output adapter's
patterns are accepted; see "Adding a Verus release" below.

## Install and use

```sh
cargo install cargo-verus-mutants
cd my-verus-workspace

# Inspect the deterministic mutant inventory without running Verus.
cargo verus-mutants list

# Run the automatic executable-code campaign.
cargo verus-mutants run

# Sample ten automatically generated executable-code mutants.
cargo verus-mutants run --automatic-only --limit 10
```

The tool can also run without installation:

```sh
git clone https://github.com/uw-syfi/verus-mutants
cargo install --path verus-mutants
```

Each oracle first runs against one clean isolated source tree. Mutants are
applied and restored one at a time in that tree, reusing its Cargo target so
incremental Verus builds remain effective. Logs and an atomic JSON summary are
written to `target/verus-mutants/` in the analyzed project.
The process exits unsuccessfully for survivors, timeouts, or infrastructure
failures, after publishing the report ([exit status](#exit-status)). Automatic mutants that are invalid remain
visible but do not fail the campaign.

## Layout

The engine is independent of the workspace it analyzes:

```text
src/cargo.rs        Cargo metadata and verified-package discovery
src/config.rs       .verus-mutants.toml schema
src/discover.rs     Verus parsing and automatic operators
src/gate.rs         what the build of the tests holds: parser and cfgs
src/plain.rs        the `plain` campaign's files, shares and draw
src/suites.rs       test suites asked about one edit of plain code
src/planted.rs      planted controls: the checks of `list` and their diff scope
src/imports.rs      names that a planted text imports twice
src/together.rs     which planted controls may share a Verus run
src/controls.rs     the form of a planted control in the source
src/slots.rs        Cargo's fingerprint slots: one command at a time, no replay
src/site.rs         where a planted control was refused, and its expected site
src/materialize.rs  isolated copies and guarded source edits
src/oracle.rs       the commands of the oracles
src/reading.rs      what one run printed: typed errors, and how the run ended
src/verdict.rs      the verdict on a mutant from what its run said
src/replay.rs       kept runs read again by today's rule
src/adapters/       Verus output knowledge, one adapter per output generation
src/process.rs      process groups, timeouts and interrupts
src/runner.rs       baselines, selection, and campaign orchestration
src/report.rs       terminal and JSON reports
```

`strata.toml` states the module layering (for example: only `oracle`,
`reading` and `verdict` consult the adapters, only through `adapters`; adapters never reference each
other; only `discover.rs`, `modules.rs` and `gate.rs` use `verus_syn`; only `process.rs` waits on child
processes). `cargo strata check` enforces it in CI.

Projects use `.verus-mutants.toml` only for overrides or curated domain
mutants.

## Verifying in a container

Verus often runs in a container image (its release binaries need a recent
glibc, and a pinned image keeps the toolchain reproducible). The verification
command can be any program, so a `docker run` works directly. Each worker
runs the command in its isolated copy of the workspace (`{source}`) with its
own Cargo target directory (`{target}`); mount both at the same paths so the
paths in Verus diagnostics are the paths the tool knows:

```toml
[verification]
command = [
  "docker", "run", "--rm", "--init", "--user", "1000:1000",
  "-v", "{source}:{source}", "-v", "{target}:{target}", "-w", "{source}",
  "-e", "CARGO_TARGET_DIR={target}", "-e", "HOME=/tmp",
  "-e", "CARGO_HOME=/cargo", "-v", "/path/to/cargo-cache:/cargo",
  "my-verus-image:tag", "cargo", "verus", "build", "-p", "{package}",
]
timeout_seconds = 600
```

Or keep the container details in a script in the repository; it is copied
into each worker's tree and runs there:

```sh
#!/bin/sh
# verify: run "$@" in the Verus image, current directory and target mounted.
exec docker run --rm --init --user "$(id -u):$(id -g)" -e HOME=/tmp \
  -e CARGO_HOME=/cargo -v "$HOME/.cache/verus-cargo:/cargo" \
  -v "$PWD:$PWD" -w "$PWD" \
  -e CARGO_TARGET_DIR -v "$CARGO_TARGET_DIR:$CARGO_TARGET_DIR" \
  my-verus-image:tag "$@"
```

```toml
[verification]
command = ["./verify", "cargo", "verus", "build", "-p", "{package}"]
```

Notes:

- `--init` matters. On a timeout the tool sends `SIGTERM` to the command's
  whole process group, which `docker run` forwards to the container, and
  `SIGKILL` 10 seconds later. Without an init process, the container's first
  process ignores `SIGTERM`, the container outlives the `docker` client, and
  it keeps writing into the worker's target directory. Processes a command
  leaves running in its group after it exits are stopped too, and Ctrl-C
  stops every running command.
- A host directory the user owns (a named volume is owned by root) as
  `CARGO_HOME` keeps the downloaded `vstd` between runs. Each worker's first build compiles and verifies the
  dependencies once; later mutants rebuild only the mutated package.
- Worker trees live in the system temporary directory; set `TMPDIR` to put
  them elsewhere (for example on a file system the container host shares).
- The image needs `cargo verus` and the Rust toolchain that Verus release
  wants. The crates need `vstd` (and `verus_builtin` and
  `verus_builtin_macros` if they use macros such as
  `try_open_atomic_update!` that expand to them) at the image's Verus
  release, plus `[package.metadata.verus] verify = true`.

Workspaces that are not Cargo packages can still use the tool through a
script that builds them its own way: discovery needs the Cargo workspace to
find packages and sources, and the command decides how to verify.

## Configuration

```toml
[project]
include_packages = ["verified-crate"]
exclude_globs = ["target/**", "generated/**"]
exclude_functions = ["ffi_*", "trusted_boundary"]

[verification]
command = ["cargo", "verus", "build", "-p", "{package}"]
baseline_command = ["cargo", "verus", "build", "--workspace"]
timeout_seconds = 240
# Optional: a worker's clean baseline builds its dependencies cold, so it may
# need longer than one mutant (default: timeout_seconds).
baseline_timeout_seconds = 900

# Optional: the command for an automatic exec mutant. The mutant edits one
# function's body, which other modules do not see, so its own module is enough:
#   exec_command = ["cargo", "verus", "focus", "-p", "{package}", "--", "--verify-module", "{module}"]
# {module} is the module the crate mounts the file at (the root by --verify-root). `command` runs instead when that
# is unknown, and for a mutant in a `const fn`, in a function with an attribute that may derive a spec from its body,
# or in an inline `mod` (the flag leaves it out). `verified` in summary.json says which of the two judged each mutant.

# Command placeholders (verification.command, baseline_command and command
# oracles): {package}; {module}, the Verus module path of the mutated file
# below src/ (a/b.rs gives a::b, lib.rs gives the crate name), with the inline
# modules around the mutated function; {function}, the
# mutated function; {worker}, the zero-based --jobs worker index; {source} and
# {target}, the worker's isolated source tree (the command's working
# directory) and Cargo target directory (also in CARGO_TARGET_DIR). For example
#   command = ["env", "TARGET_VOL=vol-{worker}", "./verify", "cargo", "verus",
#              "build", "-p", "{package}", "--", "--verify-module", "{module}"]

# Default: `cargo verus build`, `focus`, `verify` and `check` are asked for the compiler's JSON (`--message-format=json`),
# and the log holds its text. false: the text alone is read, as it is for a command that is a script.
structured_output = true
# The messages, each whole, that the project itself gives to proof obligations by `#[verifier::custom_err("..")]`.
# An error with one of them is a failed proof (kind `custom`). An unknown message is never one.
proof_messages = ["the queue may be full here"]

[operators]
# Optional assurance-hardening campaigns. Disabled by default because these
# mutate the oracle itself rather than only executable implementation code.
mutate_contracts = false
mutate_spec_functions = false
condition_to_true = true
condition_to_false = true
logical_clause_deletion = true
relational_replacement = true
boolean_literal_replacement = true
integer_literal_replacement = true
arithmetic_replacement = true
statement_deletion = true
struct_field_value_substitution = true
match_arm_body_substitution = true
external_body_insertion = false
external_body_visibility_widening = false

# Route trust-boundary challenges to a structural policy oracle instead of
# treating a successful Verus run as survival.
[operator_oracles.insert-external-body]
kind = "command"
command = ["python3", "ci/check_verified_architecture.py"]
expected_pattern = "verified architecture policy was violated"

# Reuse cargo-mutants for ordinary Rust syntax while retaining this runner's
# custom oracle and outcome classification.
[rust_mutants]
enabled = true
inventory_command = ["cargo", "mutants", "--list", "--json", "--workspace"]

[rust_mutants.oracle]
kind = "command"
command = ["python3", "ci/check_rust_mutant.py", "{package}"]
expected_pattern = "AUTOMATIC_MUTANT_REJECTED"
invalid_pattern = "AUTOMATIC_MUTANT_INVALID"

[[manual_mutant]]
id = "M-DOMAIN-FAULT"
file = "crates/verified-crate/src/lib.rs"
replace = "old source"
with = "mutated source"
```

The manual mutant's package is inferred from its file and its oracle defaults to
Verus. A nonstandard test or command oracle can set `kind`, `command`,
`required_test_count`, and `expected_pattern` under `[manual_mutant.oracle]`.

### Manual mutants: matching, scope and expected site

`replace` is matched as Rust tokens: whitespace, line breaks and comments
between tokens do not matter, and an occurrence starts and ends on token
boundaries. It must occur exactly `expected_occurrences` times (default 1);
`list --manual-only` checks this for every manual mutant without building.

`fn` confines the match to one function's item (attributes, signature,
contract and body), named as in an expected site: `name`, `Type::method`, or
`path.rs::name` for the mutant's own file. The same text elsewhere in the file
is neither counted nor edited.

With `kind = "verus"`, `expect = "path.rs::function"` names the function where
verification must fail. Only a proof failure located there kills the mutant;
a failure only in other functions is `killed-elsewhere`, a failure of the run.
The oracle verifies the site's package (unless the oracle sets `package`). With
`[verification] scoped_command` it verifies only the module holding the site
(`{site_module}`, read from the crate's `mod` declarations); without it, or for
a site at the crate root, it runs `command` on the whole package. Use `cargo
verus focus` there: `cargo verus build` passes `--verify-module` to the
dependencies it verifies too, which have no such module. A site whose failure
Verus reports only while verifying another module (a trait's ensures, failing
in an impl elsewhere) needs an oracle `command` that verifies that module.

```toml
[verification]
scoped_command = ["cargo", "verus", "focus", "-p", "{package}", "--", "--verify-module", "{site_module}"]
```

```toml
[[manual_mutant]]
id = "M-clamp-bound"
file = "crates/verified-crate/src/checks.rs"
fn = "clamp"
replace = "else { 7 }"
with = "else { 8 }"
[manual_mutant.oracle]
kind = "verus"
expect = "crates/verified-crate/src/checks.rs::clamp"
obligation = { kind = "postcondition", says = ["r <= 7"] }   # optional
```

A site says where the proof fails. `obligation` also says which one: one error at the site has to be of that `kind`
([the kinds](#verdicts)) and hold each text of `says` in Verus's report of it, its sentence or the source it quotes (white
space does not matter). When only another obligation fails there, the mutant is `killed-elsewhere`. An entry of
`[planted_features.expect]` takes the same key; with `by = "compiler"` it takes `says` alone.

A manual mutant whose text is the same Rust tokens as before changes nothing, and is an error in `list` and `run`.

## Mutation and oracle semantics

Ghost code is never mutated: `let ghost`, `let tracked`, `Ghost<T>` and
`Tracked<T>` bindings, `Ghost(..)` and `Tracked(..)` calls, `proof` blocks, and
spec and proof functions (the last two only when `mutate_spec_functions` is
off). Items gated by `#[cfg(test)]` or `#[cfg(feature = "...")]`
(including `all(..)` containing one, or an `any(..)` whose alternatives are all
gated) are skipped, since the default build does not verify them.

The automatic campaign parses `verus!` bodies with `verus_syn`. By default it
visits only default or `exec` function bodies, including the blocks of
`open_atomic_invariant!` and `open_local_invariant!`, which are exec code
(usually an object's atomic linearization point). Other macro bodies,
including `open_atomic_invariant_in_proof!` and the atomic-update macros, are
not mutated, nor are the `atomically` specifications of logically atomic
functions. It does not mutate assertions,
assumptions, quantifiers, proof closures, or loop proof clauses. Operators cover
conditions, logical clauses, relational and arithmetic operators, literals,
standalone effect statements (`;`-terminated calls and assignments), struct
field values, and match-arm bodies. Struct-field substitution swaps a field's
value with its successor's only when both are literals of one kind and suffix
or casts to the same type, because the tool has no type information; shorthand
fields are skipped. Match-arm substitution moves each arm's body into the
previous arm, unless the body names a binding of its own pattern that the
receiving pattern does not bind.

`mutate_contracts` and `mutate_spec_functions` enable a separate assurance
hardening campaign. These mutations challenge whether the rest of the proof
actually depends on a precondition, invariant, or model relation. They mutate
the oracle itself, so projects should review survivors as specification gaps,
not ordinary implementation-test gaps.

`external_body_insertion` challenges the trusted boundary automatically.
Projects normally route that operator to an architecture-policy command through
`operator_oracles`, as shown above. The repository-specific input is the trust
policy and its oracle, not a textual mutant.

`external_body_visibility_widening` makes each non-public `external_body`
function public. Route it to the same architecture-policy oracle to check that
foreign-effect settlement functions cannot be exported accidentally.
Bodies of existing `external_body` functions are not mutated because Verus
deliberately does not verify them. Their contracts are still mutated when
`mutate_contracts` is enabled.

`rust_mutants` accepts the JSON inventory emitted by cargo-mutants and converts
it into the same isolated mutation and oracle protocol. This lets projects use
cargo-mutants' mature ordinary-Rust discovery without forcing `cargo test` to
be the only oracle. The inventory command, production feature matrix, and
architecture oracle remain project inputs because a generic mutation engine
cannot infer those policies.

Repeat `-p NAME` (`--package`) to keep only those workspace packages' mutants;
a name that is not a workspace package is an error.
Use repeated `--operator` arguments to focus an operator class, or
`--limit-per-operator N` for a deterministic sample from every package/operator
pair. Repeat `--exhaustive-operator NAME` to keep every mutant for a small,
security-critical operator while sampling the rest of the campaign.
By default any survivor fails the command. `--minimum-kill-rate RATE` enables
the conventional mutation-score mode for broad automatic campaigns, where
equivalent mutants are expected. Invalid mutants are excluded from the rate;
timeouts and infrastructure failures always fail.
Repeat `--require-zero-survivors-for OPERATOR` to keep a critical operator at
100% even when the overall campaign uses a mutation-score threshold.
`--in-diff REF` limits discovery to files changed since `merge-base REF HEAD`,
including uncommitted and untracked files. Operators named by
`--exhaustive-operator` remain repository-wide, which keeps small trust-boundary
campaigns exhaustive while ordinary PR mutations stay diff-scoped.
Use repeated `--file PATH` arguments when a container or remote runner cannot
read the repository's Git metadata. Paths are workspace-relative and have the
same exhaustive-operator behavior as `--in-diff`.
`--jobs N` runs N isolated workers. Each worker owns its source and Cargo target
directories, so concurrent mutations cannot share edited source or stale build
artifacts. Baselines are repeated per worker to preserve that isolation.

### Plain code

`run` edits code inside `verus!`, where a proof can notice. `cargo verus-mutants plain` edits the code outside it, where
only a test can:

```toml
[plain_code]
inventory = "lint/trusted.toml"          # read at every run
inventory_table = "rules.trusted"        # its `include` globs minus its `exclude` globs
edits = 100                              # of one whole run, split by the shares

[[plain_code.group]]
name = "driver"
share = 3
files = ["driver/src/**"]                # a glob that names no file is an error
suites = ["unit", "end-to-end"]          # run in this order until one notices the edit

[[plain_code.unsampled]]
files = ["driver/src/old.rs"]
reason = "nothing opens it"

[plain_code.suites.unit]
command = ["cargo", "test", "-p", "driver"]
timeout_seconds = 60
baseline_timeout_seconds = 300
# build = [..]                           # optional, before the clean run: builds a suite that has a limit of its own
# and [plain_code.suites.end-to-end]
```

It edits function bodies and constants, as the build the tests run holds them: no test code, no Cargo feature, no custom
`cfg`. `external_bodies = true` adds the group's `#[verifier::external_body]` functions inside `verus!`, whose bodies
Verus does not read either. `outside_inventory = true` lets a group name files the inventory does not list. An inventory file with code to edit
that no group and no `unsampled` entry names is reported by name.

Each suite first runs with no edit: it must pass, and its number of passing tests is what a run on an edit must reach. The
verdicts:

- `killed`: a test failed, or a test process died of its own fault (`SIGABRT`, `SIGSEGV` and the like) while it ran
  its tests. One ended from outside (`SIGKILL`, `SIGTERM`: out of memory, a stopped job) is `not-run`;
- `survived`: every suite of the group ran all its tests and they passed; the report names each with its count;
- `did-not-compile`, `timed-out`, `not-run`: no answer, counted apart. A suite that fails with no failing test, or runs
  fewer tests than with no edit, is `not-run`.

The report (`target/verus-mutants/plain.md`, and `plain.json`) is rewritten after every edit. A survivor does not fail the
command: it fails when it could judge nothing. `--seed S` fixes the draw, which takes a second edit of a function only once
every function of the group has one. `--group NAME` and `--shard K/N` split a run into jobs and `--merge FILE..` prints
their reports as one. `--deadline-seconds N` starts no edit that could end later and reports the rest as not run.
`--worker-root DIR` keeps the build across runs. `--list` prints the edits and runs nothing.

### Planted controls

Projects often keep hand-written negative controls: a defect in the source that breaks a property the proofs claim, so
building the package with it on must fail. If one ever builds, the specification no longer rules the defect out (it
became vacuous, or the proof stopped depending on it). A control is a value of one compiler cfg, behind one Cargo
feature:

```rust
#[cfg(not(all(feature = "mutant", verus_mutant = "mut-skip-check")))]
fn checked(..) { .. }
#[cfg(all(feature = "mutant", verus_mutant = "mut-skip-check"))]
fn checked(..) { .. the defect .. }
```

Its package declares `mutant = []` under `[features]`, once for all its controls, so adding a control edits no manifest.
`[planted_features] prefix` (or `--feature-prefix PREFIX`) turns the campaign on and is what every name starts with;
`--planted-only` runs just the controls:

```sh
cargo verus-mutants list --planted-only
cargo verus-mutants run --planted-only
cargo verus-mutants run --planted-only --in-diff origin/main
cargo verus-mutants run --planted-only -p my-crate
```

```toml
[planted_features]
prefix = "mut-"
# Defaults shown; {control} is the control's name, {cfg_key} the cfg's.
cfg_key = "verus_mutant"
command = ["cargo", "verus", "build", "-p", "{package}", "--features", "mutant", "--", "--cfg", '{cfg_key}="{control}"']
baseline_command = ["cargo", "verus", "build", "-p", "{package}", "--features", "mutant"]
# Optional: every control must name where it is refused (see below).
require_sites = false

[planted_features.expect]
# control id = "workspace-relative/path.rs::function"
"PF-my-crate.mut-skip-bounds" = "my-crate/src/lib.rs::checked_get"
"PF-my-crate.mut-forge" = "my-crate/src/cap.rs::Token::mint"
# refused by the compiler (a forged capability), not by verification:
"PF-my-crate.mut-forge-type" = { site = "my-crate/src/cap.rs::use_token", by = "compiler" }
```

`list` and `run` read the controls from the library sources: the files the library root reaches by `mod` declarations.
They read Rust tokens, so comments, documentation and strings never count and macro bodies do. They refuse, naming every
place:

- the cfg in any form but `all(feature = "mutant", verus_mutant = "mut-x")` inside a `cfg`, `cfg_attr` or `cfg!`, with a
  plain string of the prefix and then `[a-z0-9-]+`. The value alone then turns nothing on;
- the cfg in a `.rs` file of the package that its library does not reach (tests, examples, benchmarks, binaries, files
  nobody mounts): no control run compiles it;
- a control in a package without `mutant = []`;
- an `expect` entry whose control is not in that package's library and, with `require_sites`, a control without an entry.

All planted controls run one at a time in one private copy of the project, `verus-mutants-sources/copy` in Cargo's target directory
(`CARGO_TARGET_DIR`, a Cargo config file, else `target/`), and build into that target directory. The copy has the same path in every run and keeps every file's
modification time: from Verus 0.2026.12.27 on, a crate that Verus builds is fresh only in the directory it was built in, so what one run built there the next one finds
built, and the baseline builds the package's dependencies in its own time limit. The project's own tree is never written.
`--jobs` applies to the source-editing campaigns. Each package is first built once with `baseline_command`: the switch
on, no control. It must succeed.

When the controls are spread over several jobs, `run --planted-only --baseline-only -p NAME` runs that first build alone, with no control, so
it can have a job of its own; the other jobs name a profile whose `baseline_command` does not verify again.

#### Controls kept outside the source

A control needs no code in the source: its `expect` entry can hold the edits that plant it.

```toml
[planted_features.expect."PF-my-crate.mut-skip-bounds"]
site = "crates/my-crate/src/checks.rs::in_bounds"
[[planted_features.expect."PF-my-crate.mut-skip-bounds".edit]]
file = "crates/my-crate/src/checks.rs"
fn = "in_bounds"                      # optional: look inside this function only (`name` or `Type::method`)
replace = 'let r = i < n;'            # matched as Rust tokens; must occur exactly once
with = 'let r = true;'                # empty: the text is taken out
```

Instead of `replace` (and `fn`), `before = "f"` or `after = "f"` puts `with` next to the item of the function `f`: a planted function,
which may be the expected site itself. An entry may hold several `edit` tables; all places are found in the clean text. A place that is
gone, or found twice, is an error with the control's name in `list` and `run`: a change of the source never makes a control do nothing.

A control that imports a name that is there already is refused in `list` and `run` by its name, with both lines: the compiler stops at the
`use`, so the run would be red and no proof asked. There already is a `use` of that name, or a type or trait so named, in the same module or
block of the build that Verus checks. `compile` does not see such a `use` behind `verus_keep_ghost`. This holds for a control behind the cfg too.

A `run --planted-only` with `--mutant ID` finds and judges the controls it names and no other, so that the parts of a run that is spread over
jobs do not each repeat the whole listing. List once before them: `list --planted-only` judges every control.

`run --planted-only --together` plants several controls in one Verus run. Verus proves each function against the contracts of the others, so a change in the body of one
function is in that function's proof alone. A control may share a run when a proof has to refuse it, it is kept outside the source, and all it does is to change the
body of the function that is its site. That function is no spec function, no `const fn`, its type is not `impl ..`, and it has no attribute, on it or around it, that could make its
body its contract. The change adds no call, no path that stands for a value, no macro and no item. One run has one control a module at most, and verifies these modules
with the `scoped_command`, its module flag given once for each. What counts:

- A run counts only when it came to its end, Verus verified the program and every error lies at the site of exactly one of the run's controls. A run with an error too many
  counts for nobody, nor does one with an error this tool does not know, or with fewer errors on the page than Verus counted.
- A control that is missing from the refusals is asked alone. The others, each refused at its exact site in a run without an unexplained error, count.
- Controls whose module had an error too many leave the group and are asked alone. The rest is asked together once more. That run counts only if it is exact, with no error
  too many; else each of them is asked alone.
- After an error in another file, an unknown one or one about termination (functions that reach each other are proved to end together), after a compile error, after a
  timeout and after a run that was cut off each is asked alone at once.

So no control survives, and none is refused elsewhere, by the word of a shared run. The output has the same lines for each control, with its share of the run's seconds. `list --planted-only --json
--together` says of each control in which run of its package it would be (`turn`), for the profile that
`--planted-profile` names. What is left is a proof that the solver finds or not by chance: ask
every control alone from time to time, and compare.

The edits of a control stand in one library: its own package's, or that of a package its own depends on (the id names the package that has to
refuse it). In the second case the planted text is in every build between the two, so such a control builds in a target directory of its own
inside the private copy, which starts with the clean builds of `cargo verus focus` and goes with the control. `build_command`
([below](#building-what-holds-the-planted-text)) builds what holds the planted text before the control's own time begins.

The control's commands are the same as those of a control behind the cfg, `--cfg` included (it then names the control in the command and
turns nothing on), and run in the same copy.

`cargo verus-mutants convert-planted` moves controls there: `-p PACKAGE`, `--file PATH`, `--mutant ID`, or `--ids FILE` with one id a line;
`--dry-run` only compares. It writes nothing unless, by Rust tokens, the source without the controls is the same as before with none of them
on, and for each control the same source with its edits is what the old source was with it on. A comment above a block that speaks of the
control moves to the control's file.

`cargo verus-mutants kept --since REF` is the check for such a change, and for every later one: each control of REF is there, with the same
site, the same `by` and the same edits; and one that left the source since REF plants what it planted there: its edits, made in REF's source,
give REF's source with the control on, by Rust tokens. What is meant to differ is named in a text, `--retired FILE` (a pull request's), by a
line `control-retired: <id>, <reason>` or `control-changed: <id>, <reason>`; a `*` behind the package's dot stands for any text, so
`PF-my-crate.*` speaks for a crate that moved. A control that moved with its function needs no line: the function of its site and of each edit stands in
another file now, none of that name is left in the old one and none was in the new one before, and judge and planted text are the same (a function that
the control itself plants stands where its edit does); its id may name
another package, the one that holds the file of its site now. Those are printed by name, and so is a control that
followed its code: only its `replace` is another one, the text it had is gone from the source, and it plants the same text at the same function.
An edit with an empty `with` never counts as that, since the text it takes out is all it plants. Which controls REF has is read from REF's own config.

`cargo verus-mutants list --planted-only --none-new-inside REF` lets the controls in the source only become fewer, without a list of them: it
compares the places that name a control now with those at the merge base of REF and HEAD, and names each one that is new, with an example of a
control outside the source and the command that converts it. Two places under one name are two. These are not new: a place under a name that
had as many places before (it moved to another file or package, or its code changed); a place whose control was renamed, where one with the same
planted code went away; and a file that is byte for byte an earlier version of its own in REF's history (a revert). A control that is kept outside the
source now makes no room for another one in it. What this count cannot see is no control: `list` refuses every other form of the cfg,
and an `expect` entry without edits whose control it does not see. Its limit is code that a macro or an `include!` adds to a control
that is counted already.

`cargo verus-mutants compile [-p PACKAGE] [--mutant ID]` builds the planted code of these controls with plain cargo, without Verus (a
package's library, `--profile check`). An edit can find its place and still plant code that names a function the project has renamed; `run`
says so too, but later. A control that a proof must refuse has to compile. One with `by = "compiler"` has to fail inside its expected site
(for another reason than a name that is not there, unless its `obligation.says` pins the words), or compile, since Verus's own mode and visibility checks refuse more than rustc does; in a package with `verify = false` it has to fail. Lints
do not count. The controls of a package are planted together, those whose edits overlap in different builds. When a build fails, each error in the text of one control
names it at once, unless another control can have made it, and the others are built again without it; where no error names one, they are halved. So each broken
one is named by itself. One that compiles only beside another one passes here, and is caught by `run`.
With `--mutant` the other controls are not looked at, so a place that one of them has lost is not said here: `list` says it.

Plain cargo erases ghost code, so what is planted inside a proof, a `proof` block or a contract is not compiled by it. With `--ghost` Verus reads the
planted code instead and proves nothing (`cargo verus focus --lib -- --no-verify`): a lemma or a field that was renamed there is seen too, by the same rules, and a control with
`by = "compiler"` has to be refused, since nothing else comes after it. A crate whose dependencies such a build has built costs one build more.

#### Which build a result belongs to

All controls of a package share one of Cargo's fingerprint slots, since Cargo hashes the feature but not what comes after
`--`. After a command that exits 0 that slot is fresh, and Cargo would replay it for the next control: exit 0, nothing
verified. The tool therefore holds the package's slot for each command (a lock file in the target directory, so runs of
several processes on one target directory take turns), deletes what an earlier run left in it before the command, and
deletes what the command left after an exit 0. No source file is touched, and the clean builds of the package and of its
dependents stay cache hits.

It fails closed. An exit 0 is an `infrastructure-failure` when a `cargo verus` command without `--no-verify` printed no
`verification results::` line, or when it left any other number of slots than one (Cargo's layout changed, or
`CARGO_BUILD_BUILD_DIR` moves the build directory). A `baseline_command` that is not `cargo`, for example an `echo` that
says where the package was verified, only has to exit 0; it too starts from an empty slot, so a wrapper around cargo
cannot replay an old build.

#### What counts as refused

A control passes only when the build fails for a recognized reason:
`killed-by-proof` (a failed Verus obligation, as for other mutants) or
`killed-by-compiler` (a compiler error located in a `.rs` file: rustc's type,
borrow and ownership checks, or Verus's mode and visibility checks, for
controls that forge a capability or misuse a value). A clean build is `survived`
and fails the run. Any other failure, such as a manifest error or a missing
tool, is an
`infrastructure-failure` and also fails the run: it is never counted as a kill.

The solver's limit at the expected site is
no refusal either: Verus gave up on the function, as it also does on a correct
one. That control is a `timeout` (no verdict), which fails the run. [Verdicts](#verdicts) has the whole rule.

A control that is refused for a reason unrelated to the check it targets (a
compile error elsewhere, another proof) passes that rule while its check may
be dead. `[planted_features.expect]` names where each control must be refused:
`path.rs::function`, or `path.rs::Type::method` where a file has two functions
of one name. Before any build, every entry must name one function of a file
that exists and parses, and a control that exists; same-named items of one
identity that are each under a `#[cfg]` (the guarded body and the swapped one
a control turns on) count as one function. A plain entry must be refused
by verification (a failed obligation); an entry with `by = "compiler"` must be
refused by rustc or Verus's mode and visibility checks. A control refused by
the other check is `killed-elsewhere` even inside its function: a sabotage
that no longer type-checks tests nothing. During the run each
rejecting error's primary span is read under the workspace root (paths as the
tool prints them: workspace-relative or absolute; a crate-relative path never
matches) and the innermost `fn` around it, inside `verus!` too, is compared
with the entry. For a failed precondition the primary span is the call, so
name the caller. For an invariant namespace that a caller may not open it is
the clause of the called function. For a failed postcondition the primary span is the `ensures`
clause; the function whose body Verus says ends without it counts too, so a
fault in an `impl` of a trait may name the `impl`'s function or the trait's. The
`impl`'s says more, since several can share one promise. A control refused only elsewhere is `killed-elsewhere`, a
failure whose report lists every site it was refused at (`fn ?` where the file
does not parse or the line is in no function). With `require_sites = true`
every planted control needs an entry.

So that adding a control adds a file instead of editing a shared one, the
entries can live one per file. A top-level `include` lists directories,
relative to the config file; each `*.toml` file in them (other files are
ignored) holds exactly one `[planted_features.expect]` entry and is named after
its control id:

```toml
# .verus-mutants.toml
include = [".verus-mutants.d"]

# .verus-mutants.d/PF-my-crate.mut-skip-bounds.toml
[planted_features.expect]
"PF-my-crate.mut-skip-bounds" = "my-crate/src/lib.rs::checked_get"
```

The entries merge into the main table. Loading fails on a control defined in
two files (or in a file and the main config; the error names both), on an
included file with any other key or table, with zero or several entries, or
named after another id, and on a missing directory.

#### Verifying only the site's module

A control with an expected site can first verify only the Verus module that
holds the site, which skips the solver work for every other module of the
package:

```toml
[planted_features]
scoped_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg",
                  '{cfg_key}="{control}"', "--verify-module", "{site_module}"]
```

`{site_module}` is the module path of the site's file below its package's
`src/` (`src/a/b.rs` and `src/a/b/mod.rs` give `a::b`). A site in the crate
root (`lib.rs`, `main.rs`), a binary, another package or a path that is not a
module name has no module, and its control runs `command` only.

The scoped run decides a pass only, and only by a refusal at the expected
site by the expected check: that refusal comes from verifying the site's own
function, which the whole-package run verifies the same way, so it would
report it too. Any other result runs `command` on the whole package and that
verdict stands: a refusal that Verus reports at the site while verifying
another module (a trait's `ensures`, whose obligation is checked at an impl
in another module), a clean build, a refusal elsewhere, an unknown module or a
timeout. A dead control is therefore never passed by the scoped run. The
fallback costs one extra scoped run, and the log holds both outputs. Only a scoped
run that exited 0 and cannot be judged (see above) ends there, as the control's
`infrastructure-failure`.

#### Building what holds the planted text

A control may change a package that its own package depends on. Every package between the two is then built with the planted
text before the first proof begins. With `build_command` that has a time of its own, `baseline_timeout_seconds`:

```toml
[planted_features]
build_command = ["cargo", "verus", "focus", "-p", "{package}", "--features", "mutant", "--", "--cfg",
                 '{cfg_key}="{control}"', "--no-verify"]
```

It runs for such a control alone, and before `scoped_command`. It decides nothing: what does not build, or not in time, fails
in the control's own command as well and is judged there.

#### Profiles

`[planted_features.profiles.NAME]` sets any of `command`, `baseline_command`,
`scoped_command` and `build_command`; `run --planted-profile NAME` uses them instead of the
top-level ones. A project can keep one configuration for a pre-merge run that
verifies only each control's package and a post-merge run that verifies its
dependencies too. An unknown profile name or key is an error.

With `--in-diff REF` or `--file`, a control is in scope when its
package, or a workspace package it depends on, owns a changed file. A change
to a build input outside every package (`Cargo.toml`, `Cargo.lock`,
`rust-toolchain*`, `.cargo/`) keeps every control. A diff with no
mutant in scope succeeds with nothing to run.

### Redundancy campaign

Three more operators turn the verifier into a redundancy detector. For them a
mutant that still verifies is a finding about the specification or code, not a
weak check, so it is reported as `redundant` in its own "Redundant" report
section and never fails the run (survivors stay in "Survivors"). They are off
by default. `--redundancy` enables all three; `--operator NAME` enables just
that one (or set `drop_requires`, `drop_ensures`, `dead_refusal` under
`[operators]`).

| Operator | Edit | Redundant means |
| --- | --- | --- |
| `drop-requires` | delete one `requires` clause of a function | the function and all its callers verify without it: the interface is over-constrained |
| `drop-ensures` | delete one `ensures` clause | every caller verifies without it: no caller uses the guarantee |
| `dead-refusal` | insert `assert(false);` at the start of a branch whose own statements `return` a refusal | the branch is unreachable: the run-time check can become a proof |

`drop-*` apply to exec and proof functions, including trait methods. A sole
clause is deleted with its keyword. `dead-refusal` looks at `if` and `else`
blocks and `match` arms (not loops); a `return` expression is a refusal if its
text, ignoring whitespace, contains one of `[operators] refusal_patterns`
(default `return Err(`, `return None`; add named refusal enums such as
`return Refusal::`).

Callers can live anywhere, so a redundancy mutant is verified package by
package: the defining package first, then every Verus workspace package that
transitively depends on it (nearest first), stopping at the first failure. The
mutant is redundant only if all verify, and each finding lists the packages
that were re-verified. The command is `verification.redundancy_command`, else
`baseline_command`, else `command`, with `{package}` set per package. It must
verify the whole package: do not scope it with `{module}`, since callers are in
other modules. Each package is also verified clean once per worker as a
baseline. Sampling (`--limit-per-operator`, `--limit`), `--in-diff`, `--file`,
`--jobs` and `--operator` apply as for other operators; the baseline file only
lists survivors. Each finding also carries `detail` in `summary.json` (the
clause text or branch condition) and `verified_packages`.

A finding is a prompt to look, not an instruction to delete: an unused
`ensures` may document an API, and a dead refusal may guard against a future
caller. Cost per mutant is one whole-package verification per re-verified
package, so it is higher than a module-scoped exec mutant.

### Vacuity probe

`vacuous-requires` asks whether a function's `requires` can hold at all. For
each function with a non-empty `requires` and a verified body (not a spec
function, not `external_body`) it inserts `assert(false);` as the body's first
statement (inside `proof { }` for an exec function), so Verus checks exactly
"requires implies false" with the function's own parameters and generics.
It runs only when named (`--operator vacuous-requires` or `[operators]
vacuous_requires = true`); `--redundancy` does not imply it.

The probes of one file run as one batch, and the files of one package together
(up to 16) when the command names the module as `--verify-module {module}`: all
are inserted at once and one verification runs, without a clean baseline first (`verification.vacuity_command`, else `redundancy_command`,
`baseline_command`, `command`; it may scope to the probed functions' modules with
`{module}`, since callers do not bear on the question: where the crate mounts the
file, then the inline modules around the function (`pub mod x { .. }`), each named
once (a module inside a function's body is not supported: its file's probes get
no verdict); in the crate root `--verify-module {module}` becomes
`--verify-root`). Verus checks each
function on its own, so each probe is judged only by the errors located in
its own function (the function's span is recorded at discovery): an error in
another function, an rlimit included, never changes its verdict.

| Verdict | Means |
| --- | --- |
| killed by Verus (at the probe's own assertion) | the requires are satisfiable as far as the solver can tell |
| `vacuous` | the probe verified: the requires prove false, so the function states nothing; reported in its own "Vacuous requires" section and fails the run |
| `not-in-build` | not judged: a `cfg` leaves the function out of the build. Seen by a second run in which a call of a function that does not exist, put into it, compiled. Printed by name; neither a finding nor a pass |
| timed out (the run timed out, or an rlimit located in this function) | unknown: never a pass; the limit is not raised. A probe over the rlimit is asked once more, all such probes in one run: before its body's leading `reveal(..)`s where it has them, and with `vacuity_retry_command` when it is set; that verdict's diagnostic says so. `vacuity_before_reveals = ["path.rs::name"]` asks a function's probe before its reveals at once; `list` refuses an entry that names no such probe |
| refused away from the expected site | another error located in this function, so the probe's question is unanswered; fails the run |

`--in-diff REF` probes only the functions the diff adds or changes (each probe's
function span against the diff's new-side lines; an untracked file counts
whole). `--file` probes every function with a requires in the named files.

A trait's method is asked in the trait, for any implementation: `Self` and the
trait's generics stay open. One without a body is given `{ assert(false); }`.

A file is read with Verus's keywords as plain names outside `verus!` (a field
named `exec` is ordinary Rust). A file, or a `verus!` body, that still does not
parse has no mutant and no probe: each is named on stderr as `warning: not read:
PATH: line L, column C: why`, and the run goes on. A caller that wants every
requires asked has to fail on that line.

`run .. --select-only` answers which of these a selection has before any build:
it prints `N mutant(s) selected, none run`, or `no mutants in the selected
packages, files or diff`, exits 0, and writes nothing.

With `--automatic-only --operator vacuous-requires --file ..` a run, and this
question, read the named files alone, and name only those as not read.

### Probe of the branches

`unreached-branch` asks whether anything reaches a branch. Verus is content with whatever stands in a branch that a
function's `requires` shut out, so an arm written for a new case can be green while nobody can call it with that case. At
the entry of each branch it plants an assertion of `false` under a condition of its own that nothing decides:
`if arbitrary::<int>() == 1234 { assert(false); }` (inside `proof { }` in exec code). So the code behind it is reached as
before, no probe hides another, and all branches of a file are asked in one run.

Branches are the arms of a `match`, the blocks of an `if` and the `else` of a `let`, in exec and proof functions. An arm
whose expression has branches of its own is asked through those. In proof code only those that stand as a statement or as a
block's value are asked, not those in the value of a `let` (mostly spec expressions), and not the empty ones, which claim
nothing. The body of a closure and of an assertion with a solver of its own (`by (nonlinear_arith)`) is not looked into.

It runs only when named (`--operator unreached-branch` or `[operators] unreached_branch = true`), with the commands, the
batches and the second question of the vacuity probe (`--in-diff` keeps the branches that hold a changed line, their pattern
or condition included), and with `--multiple-errors` set so that Verus says every
error of a function.

| Verdict | Means |
| --- | --- |
| killed by Verus (at the probe's own assertion) | something may reach the branch, as far as the solver can tell |
| `unreached` | the probe verified: nothing reaches the branch; its own "Unreached branches" section, and fails the run |
| `not-in-build`, timed out | as for the vacuity probe |

A branch that is meant to be out of reach says so itself: `unreached()`, `unreachable!()`, `proof_from_false()` or an
`assert(false)` among its own statements. Verus proves that, so it is not asked; discovery prints each such branch.

### Accepted-survivor baseline

`--baseline FILE` (TOML, or JSON when the name ends in `.json`) lists survivors
the project accepts. With it, a run fails only on survivors that are not
listed, on listed entries whose mutants ran and no longer survive, and on
entries that match no discovered mutant (a ratchet: fixed gaps and renamed code
must leave the file). Entries outside the current `--file`, `--in-diff` or
limit scope are ignored. `--minimum-kill-rate` and
`--require-zero-survivors-for` do not count accepted survivors.

```toml
[[mutant]]
file = "crates/x/src/pool.rs"          # workspace-relative
function = "alloc"                      # omit for manual mutants
operator = "condition-to-true"
replacement = "true"
status = "equivalent"                   # or "open"
reason = "the guard is implied by the loop invariant"   # required for equivalent
# owner = "alice"                       # required for open
# original = "n > 0"                    # optional: disambiguates same-key mutants
```

JSON uses the same fields under a top-level `"mutants"` array.

The stable id is the tuple `(file, function, operator, replacement text)`.
Line numbers, byte offsets and the `VM-` hash are excluded, so unrelated edits
do not invalidate entries. An entry covers every mutant with that key in the
function (add `original` to pick one); changing the mutated source text, the
function name, or the file moves the mutant and the entry becomes "no longer
exists". Unlisted survivors are printed as ready-to-edit `[[mutant]]` blocks.

## Verdicts

"Refused by the proof" is a finding, not what is left when nothing else fits: a proof obligation of a known kind failed, in a
run that came to its end, at the expected site and with the expected obligation where the project names them. Everything else has
a class of its own. `summary.json` has it as `verdict`, beside `outcome`, whose words are older and stay as they were:

| `verdict` | `outcome` | Means |
| --- | --- | --- |
| `refused-by-proof` | `killed-by-proof` | the finding above |
| `refused-by-test`, `refused-by-policy` | `killed-by-test`, `killed-by-policy` | a configured dynamic or structural oracle rejected it |
| `refused-by-compiler` | `killed-by-compiler` | a compiler error in a source file, where a planted control asks for one |
| `refused-elsewhere` | `killed-elsewhere` | something refused it, but not there, or not the expected obligation or check |
| `survived` | `survived` | the oracle accepted the mutant. This is the result to inspect |
| `redundant`, `vacuous`, `not-in-build` | the same | see the redundancy campaign and the vacuity probe |
| `invalid` | `invalid`; `killed-elsewhere` for a planted control | it does not compile, so no proof was asked |
| `inconclusive` | `timeout` | the solver's limit (rlimit) or the clock: neither proved nor refused |
| `crashed` | `infrastructure-failure` | Verus, the compiler or the solver died: a panic, a signal |
| `incomplete` | `infrastructure-failure` | the run was cut off: Verus printed no count of errors behind its errors; or it exited 0 and verified nothing |
| `unknown-diagnostic` | `infrastructure-failure` | Verus counted an error whose message this tool does not know |
| `tool-failure` | `infrastructure-failure` | the command failed before it said anything of the program |

What Verus itself does not tell apart, this tool cannot: where the solver answers "unknown" without having reached its limit, Verus
prints the same error as for a proof that is wrong.

### A run that says several things

A run can hold a failed proof, a limit and errors in other functions at once. The first of these that holds decides:

1. The run did not come to its end: `inconclusive` (the clock), `crashed` or `incomplete`, whatever it printed before.
2. The program does not compile: `invalid`.
3. The expected obligation failed at the site: `refused-by-proof`, whatever else the run says.
4. The solver's limit at the site: `inconclusive`.
5. An unknown error at the site: `unknown-diagnostic`.
6. Another obligation at the site, or a proof elsewhere: `refused-elsewhere`.
7. An unknown error elsewhere: `unknown-diagnostic`. The limit elsewhere: `inconclusive`.

A mutant without an expected site has the whole program for its site: the clean source verified, so any failed proof is its doing. A
vacuity probe has its own assertion for its site, and an error in another function never changes its verdict. The shared runs of `--together` are stricter, see there.

### What a verdict rests on

Each result has `evidence` where one error decided: its first line (`message`), its `kind`, and where it is (`file`, `line`,
`column`, `function`). Each `killed-by-proof` result also carries the older `kill` object with `kind`, `file`, `line`, `column` and
`from_ensures` (true when the error is at a postcondition). Both name the error at the site, not the first in the output. The kinds of a
failed proof are `postcondition`, `precondition`, `assertion`, `invariant` (loop invariants and invariant blocks), `invariant-mask` (which
invariants may be open at once), `atomic`, `bit-vector`, `compute` (`by (compute)`), `decreases`, `division`, `arithmetic`, `bounds`,
`unwind`, `type-invariant` and `custom` (a message of `proof_messages`); `evidence.kind` can also be `limit`, `compiler` or
`unknown`. The terminal report counts the kills at an ensures clause and in a body.

### The clean source first

`baselines` in the summary lists every clean run with its command and Verus's counts (`verified`, `errors`), and the report prints them. A
baseline that fails ends the run with no verdict, and the summary of an earlier run is taken away when a run starts. A Verus
baseline must report at least one verified function and no error. The baseline of planted controls and of the redundancy campaign may also be a
command that does not verify (an `echo`, `--no-verify`), for a source that was verified before: its `verified` is `null`, the report says so,
and `--require-verified-baselines` refuses it. `run --clean-proved PACKAGE=WHERE` leaves out the baseline of an automatic or manual
mutant's package that was proved before: the caller answers for the same source and the same Verus, and `proved_at` says where. That the baseline has the flags of the mutants' own commands is up to the configuration; the
built-in commands do. A focused test baseline must pass at least `required_test_count` tests, or one test by default. A vacuity
probe has no baseline and needs none.

### Verdicts that are kept

This tool keeps no verdicts and takes none from an earlier run. Whoever does has to keep `verdict_rule` with them, a number in the summary
and in `--version`, and ask again when it is another one: it grows whenever the same output can get another verdict. A summary
without it is of rule 1 (until 0.19.1), where any error that Verus counted was a refusal, an exhausted solver in some releases too.

### Reading kept runs again

`cargo verus-mutants replay SUMMARY.. [--logs DIR] [--json]` reads the runs of an earlier campaign by today's rule and runs nothing. It needs
each run's `summary.json` whole (the exit status and the mutant stand there), the logs that it names, and the source on the commit that the runs were on, since
an error is a line and a site is a function. It prints how many verdicts change from which class to which, each of them by name, and the runs that do not hold
enough to say: a log that is gone, a shared run that would not count today. Vacuity probes and redundancy mutants are not read again.

### Exit status

0: every mutant was refused as expected (or a survivor was accepted, by `--baseline` or `--minimum-kill-rate`). 2: a wrong argument. Everything else
is 1, and `verdict` in the summary says what it was. With `run --class-exit-codes` each class has a status of its own:

| Status | Means |
| --- | --- |
| 1 | an error of the configuration, the selection or the machine |
| 3 | a survivor |
| 4 | `refused-elsewhere` |
| 5 | `vacuous` |
| 6 | `invalid`, of a manual mutant or a planted control |
| 7 | `inconclusive` |
| 8 | `crashed` |
| 9 | `incomplete` |
| 10 | `unknown-diagnostic` |
| 11 | `tool-failure` |
| 12 | a clean baseline failed, so there is no verdict |

With several of them it is that of the first in this order: 8, 9, 10, 11, 7, 6, 4, 5, 3.

## MVP limits

This is source-aware, not compiler-native. `verus_syn` can identify syntactic
exec regions, but only Verus can resolve all expression modes and types. The
runner therefore filters invalid mutants after generation. Each worker is
sequential and reuse one isolated incremental target. Use package filters,
operator filters, mutant IDs, and deterministic limits for development runs.

The next scalability step is a Verus-side mutation inventory containing stable
IR node IDs, resolved modes and types, followed by process-level parallelism
and content-addressed baseline/build caches. The configuration, oracle, and
report schema can remain the external interface for that implementation.

## Development

```sh
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo install cargo-strata --version 0.4.0 --locked
cargo strata check
```

The end-to-end tests (`tests/*_e2e.rs`) run real Verus and are ignored by
default. `.github/workflows/verus.yml` runs them on two published releases; its steps are the way to run them by hand. They need
`cargo verus` on PATH, `VERUS_FIXTURE_VSTD` (the `vstd` dependency for that release, a TOML value), and `VERUS_FIXTURE_VERIFY` and
`VERUS_FIXTURE_FOCUS`, executables that run `cargo verus build "$@"` and `cargo verus focus "$@"`.

`tests/fixtures/verdicts/faults.toml` lists faults with the verdict that each has to get. `ci/record_verus_output.sh` records what a
release prints for them, as text and as JSON; the unit tests read those records (`tests/recorded/`), and CI compares them with what the
release prints now.

### Adding a Verus release

1. Add it to the matrix of `.github/workflows/verus.yml` (the archive's SHA-256, the Rust version of Verus's
   `rust-toolchain.toml`, the `vstd` that fits) and take the records of its `record` job into `tests/recorded/`. If all is green and
   `cargo verus-mutants list` reports no parse warnings on real code, add the
   release to `adapters::SUPPORTED` and the table at the top.
2. If its syntax needs a newer parser, raise `verus_syn` to the release that
   ships with it (the `dependencies/syn` version in Verus at that commit; it is
   published on crates.io) and check that the older releases' fixtures still
   parse.
3. Compare its messages of failed obligations with the list in `adapters/v2026.rs`, which names the files of Verus that
   hold them. A reworded message is no false refusal, but an `unknown-diagnostic`. If the summary lines change, add an adapter beside
   `adapters/v2026.rs` and consult it from the functions
   in `adapters/mod.rs`. Keep the old adapter for the older releases.
4. When the same output now gets another verdict, raise `VERDICT_RULE` (`src/model.rs`).

Licensed under either the Apache License, Version 2.0 or the MIT License, at
your option.
