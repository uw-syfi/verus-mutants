# Changelog

## 0.26.0

- `run --clean-proved PACKAGE=WHERE`: the clean code of this package is proved already, so its automatic and manual mutants are asked with no baseline first. The caller answers for it that it is the same source under the same Verus; the
  report and `baselines` in the summary (`proved_at`) say where. For a campaign that is spread over several jobs: each proved the same crate anew, 320 s for one change of 200 s.

## 0.25.1

- `run -p PACKAGE --operator NAME`, where another package alone has edits of that operator, is an empty selection again. 0.25.0 read the package alone and refused the name as one that no operator has.

## 0.25.0

- `run --automatic-only -p PACKAGE` looks for edits in that package alone. Before, it parsed every file of the workspace and then dropped what stood elsewhere, a minute in one of 4,600 files. What it selects is the same. A run with the
  vacuity probes and no `--file` still reads all, for the check of `vacuity_before_reveals`.

## 0.24.1

- `compile --mutant ID` finds and judges the named controls alone, as `run --mutant ID` does. Before, it planted every control of the workspace first: 70 processor seconds for 2,700 of them, to build two. `list`, and `compile`
  without names, still judge all of them.

## 0.24.0

- `run --automatic-only --operator vacuous-requires --file ..` reads the named files alone, as `--select-only` did. Before, each such run parsed every file of the workspace first, a minute in one of 4,600 files. So it no longer says
  how many functions of the workspace a `cfg` leaves out, and names only its own files as not read; a run without `--file` does both.

## 0.23.0

- `vacuous-requires` also asks the methods of a trait. One without a body gets one for its probe: `{ assert(false); }`, with a value of `::vstd::pervasive::proof_from_false()` when it returns one, and for an exec method `{ proof { assert(false); } ::vstd::pervasive::unreached() }`. One with a body is
  opened like any function. Before, neither had a probe, so a contradictory requires in a trait was found by nobody, though each implementation is proved under it.

## 0.22.0

- New probe `--operator unreached-branch`: an assertion of `false` at the entry of each `match` arm, `if` or `else` block and `else` of a `let`, in exec and proof functions. One that verifies is `unreached`: nothing reaches the
  branch, so what is proved in it is proved of nothing. All branches of a file are asked in one run. Never implied; a run with such a finding ends with 5, as one with a vacuous requires does. A branch that says itself that
  nothing reaches it (`unreached()`, `assert(false)`) is printed and not asked.

## 0.21.0

- Discovery reads a file whose plain code has one of Verus's keywords for a name (a field `exec`), as `plain` did already. Before, `run` and `list` skipped such a file whole, with a warning, so no requires in it was probed.
- A file, or a `verus!` body, that does not parse is named in one form, `warning: not read: PATH: line L, column C: why`, in place of two. The run goes on; a caller that wants every requires asked fails on that line.
- `run --select-only` says how many mutants a selection has and builds, runs and writes nothing. Asked for the vacuity probes of named files it reads no other file. A caller that put a file where the log folder belongs, to stop a run before its first build, got an error instead of an answer since 0.20.0,
  because a run first removes the verdicts of the one before.

## 0.20.10

- A vacuity run of several files says the verdicts of each file whose probes are all refused by a proof as soon as the run has ended, before it asks the others once more (a probe over the solver's limit, or one that verified).
  Before, it said nothing until the last question was answered, so a clock that ended the run there lost every file of it. Each probe has one line, as before.

## 0.20.9

- `run`: a control whose edit stands in a package below its own starts from the clean builds of `cargo verus focus`. Before, its target directory started empty, so every such control built each dependency again, `vstd` too, inside
  its own time: a site's module ran into its limit there, and the whole package was verified behind it.
- `[planted_features] build_command`, optional, at the top or in a profile: such a control first builds the packages that hold its planted text, with nothing proved and in the baseline's time. It decides nothing.

## 0.20.8

- `compile`: a build that its time limit stopped says `unread`, with the number of its controls. No other build of that package is begun, no control of it is called broken, and the run fails with their names. Before, the
  stop counted as "they fail together": the controls were halved and built again, each time to the same limit, and the last one alone was called `BROKEN`.
- `compile --build-seconds N`: the time of each build, in place of `verification.timeout_seconds`, for a caller with a clock of its own over the whole run.

## 0.20.7

- `compile`: a control with `by = "compiler"` that is refused in its site for a name that is not there (E0425, E0433, E0599, E0609) is broken. Before, one whose name a refactor had taken away passed for rightly refused. An entry whose
  intended refusal is such an error pins its words (`obligation.says`).

## 0.20.6

- `compile --ghost`: a package that held planted text is built again, clean, for a package above it, in the same run and in the next. Before, the planted build was taken for a clean one, since the file that was put back
  had its old time. Each such run builds anew; plain `compile` keeps what it has built, for there cargo sees the difference.

## 0.20.5

- `compile --ghost`: Verus reads the planted code, without its proofs. A name that a refactor took away inside a proof block, a contract or a spec function is found in one build a package; before, only `run` saw it,
  when it asked that control.

## 0.20.4

- `compile` of several packages builds them once as they are, all together, before it plants anything: the crates below them are built side by side, not one package's after another's. The packages are asked in the
  order in which `--mutant` names their controls. `--answered FILE` gets the name of each control as soon as a build has judged it, so a caller whose clock ran out knows which have no answer.

## 0.20.3

- `compile`: controls that hold an error which another one can have made are built again apart from every such other one, all at once. Before, two broken controls in one body, or one beside a
  control that changes a head, sent the whole group through halves: 18 builds where 4 say it. Each line says the seconds of its build.

## 0.20.2

- `compile` names every control whose own text has an error from one build, with the compiler's line, and builds the others again without them. Before, a failed build was halved down to one
  control, a build a half, and a run with a limit on its time ended behind the first name. What two controls do to each other is still no finding: an error counts for a control when no other
  one planted in the same body or changed what the rest of the crate sees.

## 0.20.1

- Four messages of failed proofs that 0.20.0 took for unknown: an index out of bounds (`precondition not met: index in bounds for this access`), a field of a union in another variant, the
  postcondition of a closure, and a pattern that may not match. They are now found where Verus builds an obligation and not by their words. The pinning check is made before any proof,
  so it is a compile error and no kind of proof. `verdict_rule` is 3.

## 0.20.0

- A refusal by the proof is a finding now: a failed obligation of a known kind, in a run that came to its end, at the expected site. Before, any error that Verus counted was one, so a
  message that this tool did not know, an exhausted solver among them, could pass for a refusal. Such a run is an `infrastructure-failure` now.
- `summary.json`: each result has `verdict`, which tells apart what `outcome` puts together (crashed, cut off, an unknown error, a failed command), and `evidence`, the error it rests on;
  `baselines` has Verus's counts for the clean source; `verdict_rule` is the number to keep with a verdict. The words of `outcome` are the same.
- `run --class-exit-codes`: every class of failure has an exit status of its own. Without it they are all 1, as before.
- `replay` reads the kept runs of an earlier campaign again by today's rule, and says which verdicts change.
- Verus's messages for termination, `by (compute)`, `by (bit_vector)`, invariant masks, signed overflow, `Pin` and the safety conditions of `vstd`'s state machines have their kinds. A project names its
  own `custom_err` messages in `verification.proof_messages`.
- `obligation = { kind, says }` beside an expected site: which obligation has to fail there.
- The compiler's JSON is read where the command is `cargo verus` itself (`structured_output = false` turns it off).
- A failed proof in a run without a `verification results::` line behind it is no refusal, and an ordinary mutant whose run exits 0 without that line is no survivor.
- The solver's limit in another function alone is a `timeout`; it was `killed-elsewhere`.
- A manual mutant that does not compile fails the run, and one that changes nothing is refused by `list`.
- `run` takes the summary of an earlier run away when it starts. `--require-verified-baselines` refuses a baseline that verified nothing.
- Verus 0.2026.12.27 is supported. CI runs the end-to-end tests on it and on 0.2026.07.18.

## 0.19.2

- Planted controls are built and asked in one folder, `verus-mutants-sources/copy` in the target directory: the baseline, `--baseline-only`, the shared runs, the controls with
  edits and those behind the cfg alone, and the next run in the same one. `cargo verus` names each package to its driver by the hash of its full path, and Cargo 1.100
  builds a package again when that name changes. Before, the baseline ran in the project and the controls in a copy with a new path each run, so the first control of each
  run built every package below it, inside its own time limit. A second run on the same target directory at the same time has a path of its own.
- So the baseline command runs in the copy too. It holds what the project's root holds, without `.git`, `target` and `.verus-mutants`.

## 0.19.1

- Verus's sentences are read whatever their capitals. Verus 0.2026.12.27 writes `resource limit (rlimit) exceeded` with a small letter, and a control or a probe that only
  ran the solver into its limit was counted as refused by the proof. It is a timeout again: no verdict.

## 0.19.0

- `run --together`: where a shared run has an error too many in the module of one of its controls, that control is asked alone and the others are asked together once
  more. Before, all of them were asked alone.
- `run --together` refuses, as `list --together` does, when no `scoped_command` for one module is set.

## 0.18.1

- `list --together` and `run --together` read each crate's module tree once, not once a control, and look at the controls on up to 8 cores.

## 0.18.0

- `list --planted-only --json --together` says of each control that would share a run in which run of its package (`turn`), so a plan that spreads
  the controls over jobs can keep a run's controls in one job. `--planted-profile` names the run's profile; without a `scoped_command` for one module
  the list refuses.

## 0.17.0

- `run --planted-only --together`: controls of different modules of a package are planted in one Verus run, where each changes only the body of its site, and adds no call there.
  Every error has to lie at the site of exactly one of them; otherwise, and for each control that the run did not refuse, the control is asked alone.

## 0.16.0

- `list` and `run` refuse a planted control that imports a name that is there already, by its name and with both lines. The compiler stops at
  such a `use`, so the run was red and no proof was asked; plain cargo, and so `compile`, does not see one behind `verus_keep_ghost`.
- `run --planted-only --mutant ID` finds and judges the controls it names and no other. Before, each part of a run that is spread over jobs
  placed and parsed every control of the project. A control that is broken is still refused by `list`, which has to come before the parts.
- `list` plants each control once, not twice, and reads the tokens of each source file once.

## 0.15.0

- A planted control that breaks a promise is refused at the promise and at the body that broke it, and may name either as its site. A trait's
  `ensures` stands in the trait, so Verus reports a fault in an `impl` there: a control that named the `impl`'s function was refused as it
  should and counted as refused elsewhere. The body is read from Verus's own label ("at the end of the function body", "at this exit"), so
  a control on one `impl` is not taken for one on another `impl` of the trait.
- `list` refuses a planted control whose package lacks a Cargo feature that the planted commands turn on. Cargo ended such a run before Verus,
  and with it the job's other controls.
- The threads that look for controls have the main thread's stack, so a deeply nested file parses on them too.

## 0.14.1

- A `vacuity_command` with `--verify-only-module {module}` takes the probes of up to 16 files in one run, as one with `--verify-module` does:
  Verus takes both flags more than once. With it a module is verified without those below it, so the probes of a parent module do not pay
  for the whole tree under it.

## 0.14.0

- `run --planted-only --baseline-only -p NAME` runs the baseline of each named package's controls and no control, for a run that is spread over
  jobs and whose clean build fills one of them. It fails as the baseline of a run with controls does, and on a package without a control.

## 0.13.1

- Finding the place of every control kept outside the source, which each command does first, takes a fraction of the time: a source file is
  parsed once however many controls edit it, and the controls are looked at on up to 8 cores. What is found and refused is the same.

## 0.13.0

- The edits of a control may stand in a package that its own package depends on: a definition is changed there, and the package of the proof
  has to refuse it. Such a control builds in an empty target directory inside the private copy, so no build that holds the planted text is
  ever found as a clean one. `compile` builds the package that holds the text. All edits of a control stand in one library.
- `kept` takes a control that moved with its function for the same: the function of its site, and that of each edit, stands in another file
  now, none of that name is left in the old file, and none was in the new one before; judge and planted text are the same. A control under
  another package's name counts as the old one when one control of that name is new. They are printed; anything else still needs its line.

## 0.12.0

- `list --planted-only --none-new-inside REF` refuses a planted control in the source that was not there at the merge base with REF, with an
  example of one kept outside and the command that converts it. It counts the places that name a control, so a second place under an old name
  is refused too. A control that moved, or was renamed with the same planted code, passes; one that left the source makes no room for another.
  No list of the old ones is kept.

## 0.11.1

- `kept` looks at every file that named a control at REF. One that held a part of the control and has no edit now is an error; before, only
  the files that the edits name were compared.
- `kept` refuses a control outside the source whose edits changed, as it refuses another site or judge, unless a line `control-changed:
  <id>, <reason>` names it; that line now covers sites and judges too. A `*` behind the package's dot in such a line stands for any text. What a line
  excuses is printed by name, and so is a control that followed its code (its old text is gone, it plants the same).
- `compile` plants controls whose edits overlap in different builds from the start; halving found them out one by one.
- The README says what `compile` does not look at: text planted in ghost code.

## 0.11.0

- `compile` builds the libraries with the planted controls that are kept outside the source, by plain cargo and without Verus. A control
  whose planted text no longer compiles after a change is refused by name in seconds. One that a proof must refuse has to compile; one that
  the compiler must refuse has to fail inside its expected site, or compile where Verus checks more than rustc does. A package's controls
  are built together, and halved when that fails.
- `kept` reads the controls of REF by REF's own config: a renamed `include` directory hid every control in it. A REF without controls is an
  error.
- `kept` compares a control that left the source by making its edits in REF's source, so another change of the same file neither hides nor
  faults it. A control that plants something else, or whose place REF's source does not have, is an error unless a line
  `control-changed: <id>, <reason>` names it; before, one whose file had changed otherwise was only listed. Controls that were outside the
  source at REF already and whose edits changed are listed by name.
- The private copy is made by several threads, and its time is printed.

## 0.10.0

- A planted control can be kept outside the source: its `[planted_features.expect]` entry holds the edits that plant it (`edit`:
  `file`, and `replace` with or without `fn`, or `before` or `after` a function; `with`). Such a control runs in a private copy of the
  project that keeps every file's time and builds into the same target directory, so what is built stays built. Its id, site, commands,
  scoped run and slot are those of a control behind the cfg, and a package may have both kinds. An edit whose place is not found exactly
  once is an error with the control's name in `list` and `run`, before any build. The expected site may lie in the planted text.
- `convert-planted` moves controls out of the source (by package, file, id or a file of ids). It writes nothing unless the clean source
  and every planted source are the same as before, by Rust tokens.
- `kept --since REF` refuses a control that is gone or has another site than at REF, and one that left the source since and plants
  something else.

## 0.9.4

- A vacuity probe whose function a `cfg` leaves out of the build is `not-in-build`: not judged, printed by name, neither a finding nor a
  pass, and no failure of the run. Until now `assert(false);` in code nobody compiled was refused by nobody, which read as `vacuous`. Before
  a probe is called `vacuous`, and when Verus does not know its module, the tool puts a call of a function that does not exist into the
  function and runs once more: refused there, the verdict stands; compiled, the function is not in the build. `killed-by-proof` never needed
  that: it takes an error at the probe's own line.
- A vacuity run prints how many functions with a `requires` it does not probe because no Verus build has them: under
  `cfg(test)`, and under a Cargo feature.

## 0.9.3

- `list` refuses a stale entry of `[verification] vacuity_before_reveals`, in every form of the command. It reads only
  the files the entries name. Until now only a vacuity run read that list, so a function moved to another file passed
  every earlier check and then stopped each vacuity run before any verdict. All stale entries are named at once.

## 0.9.2

- The default of `[planted_features] cfg_key` is `verus_mutant`; it was `coral_mut`, one project's name. A project that
  wrote `coral_mut` in its sources without setting `cfg_key` must now set `cfg_key = "coral_mut"`.

## 0.9.1

- A vacuity probe is verified in the module that holds its function, also when that is an inline `mod x { .. }` of its
  file. Until now the file's own module was named. Verus lists only modules that hold an item themselves, so a file
  with nothing but inline modules gave `could not find module` and its probes were never judged. In the crate
  root it was worse: `--verify-root` leaves inline modules out, so their sound probes were reported `vacuous`. `{module}`
  in every other command names the inline modules too, and `list --json` gives them as `inline`.

## 0.9.0

- A planted control is a value of one compiler cfg behind one Cargo feature:
  `all(feature = "mutant", coral_mut = "mut-x")`. Cargo features named `mut-*` are no controls any more, so adding a
  control edits no manifest. `[planted_features] cfg_key` names the cfg (default `coral_mut`); in commands `{control}`
  replaces `{feature}`, which is now refused.
- `list` reads the controls from the library sources and refuses every other form of the cfg, a control no control run
  compiles, one in a package without `mutant = []`, and a name without its entry or an entry without its name. The JSON
  fields are unchanged.
- Every planted command holds its package's Cargo slot under a lock and forgets it, so no command can replay another's
  build, also when several processes share a target directory. An exit 0 that verified nothing, or whose slot is not
  found, is an infrastructure failure. No source file is touched, and clean builds stay cache hits. The baseline runs
  with the switch on. `rebuild_baseline` is gone.
- Planted controls build in the target directory `cargo metadata` names, which also honours Cargo config files.
- The log line of a control is `planted <package>: <control>`.

## 0.8.4

- `cargo verus-mutants plain`: edits of the code outside `verus!`, which no proof reads, judged by test suites. `[plain_code]`
  names the project's own inventory of trusted code (read at every run), groups of its files with their share of the edits
  and the suites that must notice one. Every survivor is reported with the suites that ran on it and how many tests passed;
  an edit that did not compile, timed out or was not run is counted apart, never as a kill. A report, no gate. An
  inventory file no group names is reported by name, a named path that is gone is an error. `run` is unchanged.

## 0.8.3

- The solver's limit (`Resource limit (rlimit) exceeded`) is never a kill. Verus gave up on the function, as it also does
  on a correct one, so the mutant was not refused. A planted control or manual mutant whose expected function ran into it, with no failed
  obligation there, and a mutant without an expected site whose only errors are such limits, are `timeout` (no verdict),
  which fails the run. Until now each counted as `killed-by-proof`.

## 0.8.2

- `[verification] vacuity_before_reveals = ["path.rs::name", ..]`: the vacuity probes of these functions go before the
  body's leading `reveal(..)`s at once. After them such a probe runs into the solver's limit, about 150 s on
  coral-engine, and only the second try before them decides; the verdict is the same. The finding's `detail` says so. An
  entry that names no probe with a leading reveal is refused.

## 0.8.1

- `[verification] exec_command`: the command for an automatic exec mutant, meant to verify only the module of its file
  (`-- --verify-module {module}`). The mutant edits a function's body, and other modules are verified against the
  function's contract only. `{module}` is the module the crate mounts the file at, the crate root by `--verify-root`.
  `command` still judges a mutant its module cannot (`needs_package`): in a `const fn`, in a function (or `impl`) with an
  attribute that may derive a spec from the body, or in an inline `mod`, which the flag leaves out. It also runs for a file
  whose module is unknown, and for manual, planted, redundancy and vacuity mutants as before. Refused
  together with `mutate_contracts`, `mutate_spec_functions` or `external_body_visibility_widening`. Not set: `command`,
  as before. `summary.json` and the log line say for each exec mutant what was verified (`verified`: `module a::b` or
  `package`).
- `run --shard K/N`: every N-th mutant of the selection after `--limit-per-operator` and `--limit`, so N jobs together
  run exactly what one run does.

## 0.8.0

- `[[manual_mutant]]` `replace` text is matched as Rust tokens, not bytes: whitespace, line breaks and comments between
  tokens do not matter, so a mutant written on one line still finds its code after `rustfmt` splits it. An occurrence
  starts and ends on token boundaries (`a = y` no longer matches inside `xa = y`), and text inside comments is not
  code. When `replace` starts or ends with whitespace, `with` loses the same leading or trailing whitespace (the match
  covers tokens only).
- `[[manual_mutant]] fn = "name"` (or `Type::method`, or `path.rs::name` for the mutant's own file) confines the match
  to that function's item: its attributes, signature, contract and body. The same text elsewhere in the file is not
  counted or edited; a mutant whose text is only outside the function is refused, with the lines where it is.
  `{function}` expands to it.
- `[manual_mutant.oracle] kind = "verus"` takes `expect = "path.rs::function"`: the mutant is killed only by a proof
  failure located in that function. A proof failure only in other functions is `killed-elsewhere` (a failure), and a
  compile error is `invalid`. The site is checked before any build. The oracle verifies the site's package; with the new
  `[verification] scoped_command` (for example `cargo verus focus -p {package} -- --verify-module {site_module}`) only
  the module that holds the site, read from the crate's `mod` declarations. Without it, or for a site at the crate
  root, it runs `command` on the whole package.
- `[[manual_mutant]]` and oracle tables refuse unknown keys (a misspelled `expect` used to be ignored).

## 0.7.12

- `vacuous-requires`: the probes over the solver's limit get one more run together, not one per way of asking: before the
  leading reveals where a body has them, with `vacuity_retry_command` when it is set. The retry at the first place almost
  never decided a probe with reveals (0 of 16 tries) and cost a run at the limit.

## 0.7.11

- `vacuous-requires`: `[verification] vacuity_retry_command`, a second command for the probes over the solver's limit
  (another solver seed, for example), under the same limit. It runs once, for those probes alone, before the try ahead of
  the reveals, and the verdict's diagnostic says so. Not set: no second try, as before.

## 0.7.10

- `vacuous-requires`: the files of one package share one Verus run, up to 16, when `vacuity_command` names the module as
  `--verify-module {module}`: the flag is repeated per file, so the package is read once. A run of several files that
  reports no results is repeated file by file. A file's `vacuity batch` line now comes with its verdicts, after the run.
- `vacuous-requires`: no clean baseline before the probes. It verified the whole package once per worker and no verdict
  used it: a probe is judged by the error at its own assertion. A probe is `vacuous` only in a run that reported
  results; an exit 0 that reported none (a build taken from the cache) is an `infrastructure-failure`.

## 0.7.9

- `vacuous-requires`: the probe of an `axiom fn ..;` builds. The assertion went in place of its `;`, so the file had an
  unclosed brace and every such probe ended as `infrastructure-failure`. The probe is now the same signature as a
  `proof fn` with the assertion for its body.
- `vacuous-requires`: a probe that ran into the solver's limit after its body's leading `reveal(..)`s is asked once
  more, before them, under the same limit; its diagnostic says so. The assertion goes after leading reveals because it
  finds more there, but in four Coral lemmas what they unfold took more than the limit with each of four solver seeds,
  so those lemmas had no verdict at all. A probe with no verdict there either stays a `timeout`.

## 0.7.8

- `run -p PACKAGE` that finds no mutant in the selected packages is an empty selection (`no mutants in the selected
  packages, files or diff`, success), as a file or diff selection already was. Only a whole-workspace run that
  discovers nothing is still an error. A per-crate CI job over a crate with nothing to mutate failed on it.

## 0.7.7

- `run --operator NAME`: an operator is known when it finds a mutant anywhere in the workspace, so a selected package
  or file where it finds none is an empty selection (`no mutants in the selected files or diff`, success with
  `--file` or `--in-diff`), not "selected automatic operators were not found". A vacuity job over a crate whose only
  requires sit on bodiless trait methods failed on that error. A name no package yields is still refused.

## 0.7.6

- A vacuity batch is scoped to the module its file is mounted at, read from the crate's `mod` declarations. The module
  was derived from the file's path, so Verus answered "could not find module" for a file mounted with `#[path]` and for
  the crate root, and each of their probes was an infrastructure failure. In the crate root `--verify-module {module}`
  becomes `--verify-root`.

## 0.7.5

- `vacuous-requires` with `--in-diff REF`: only the probes of functions the diff adds or changes (the probe's function
  span against the diff's new-side line ranges; an untracked file counts whole), not every function of a changed file.

## 0.7.4

- `vacuous-requires` operator (opt-in, `--operator vacuous-requires`): opens each function that has a `requires`
  with `assert(false);` and verifies its own package. Refused at the probe's assertion: the requires can hold.
  Verified: new outcome `vacuous` (the requires prove false), its own report section, fails the run. A timeout or
  an rlimit is a timeout (unknown), never a pass.

## 0.7.3

- `list --manual-only`: lists only the manual mutants. Discovering them reads each one's file and refuses a
  replace text that does not occur the expected number of times, so this is a build-free anchor check that
  takes well under a second (a full `list` also discovers every automatic mutant). `--manual-only` moved from
  `run`'s own flags to the flags `list` and `run` share; `run --manual-only` is unchanged.

## 0.7.2

- A worker's baselines run dependencies first. All baselines of a worker share its target directory, and
  `cargo verus build -p X` also verifies X's verified dependencies, so a package baselined after a dependent of it
  was already built and verified: Cargo replayed it as fresh, printed no verification summary, and the Verus
  baseline was refused ("completed without a positive verification summary"), failing the campaign whenever the
  key order put a dependent first. Baselines are now ordered by the workspace's Verus dependency edges (key order
  between unrelated packages); the positive-summary requirement is unchanged.

## 0.7.1

- `[planted_features] rebuild_baseline` (also in profiles): a new mtime on
  the package's crate root before its baseline, so a build that left the
  package fresh without verifying it (a `cargo verus focus` of a dependent)
  cannot stand for the baseline. A package without `src/lib.rs` or
  `src/main.rs` is an error.

## 0.7.0

- `[planted_features] scoped_command` with `{site_module}`: a control whose
  expected site is in a module of its package first verifies only that
  module. A refusal at the site by the expected check passes; anything else
  verifies the whole package with `command`, whose verdict stands, so a
  scoped run never passes a dead control and never decides a failure.
- `[planted_features.profiles.NAME]` and `run --planted-profile NAME`: named
  replacements for the planted commands (for example a pre-merge profile that
  does not verify dependencies). An unknown profile or key is an error.

## 0.6.2

- A failed constant evaluation is located inside the function it failed in.
  rustc reports `const _: () = f();` with a panicking `f` at the `const` item
  and names the failing line of `f` only in a `note: inside `f`` frame, so a
  compiler-refused control whose expected site is `f` read as refused at
  `fn ?`. Each such frame now adds its span to the error's locations. Other
  notes still add none (a Verus note can point at a callee's ensures).

## 0.6.1

- `include = ["dir", ...]` at the top of the config reads one
  `[planted_features.expect]` entry per `*.toml` file of each directory, so
  adding a control adds a file and edits none. Each file holds exactly one
  entry and is named `<control id>.toml`; anything else in it is refused. A
  control defined twice, across files or in a file and the main config, is an
  error that names both files.

## 0.6.0

Breaking: a plain expect entry now requires a refusal by verification. A control
the compiler refuses by design needs `by = "compiler"` in its entry.

- An expected site also says how its control must be refused. A plain
  `path.rs::function` entry must be refused by verification; a capability
  control the compiler must refuse is `{ site = "path.rs::function", by =
  "compiler" }`. A control refused by the other check, even inside its
  function, is `killed-elsewhere`, a failure: a sabotage that stopped
  type-checking tests nothing, and a forged capability the type checker
  accepts means its guard is gone.
- An expected site may name a function given as `#[cfg]` alternatives:
  same-named items of one identity, each under a `#[cfg]` on itself or an
  enclosing `impl`, `trait` or `mod` (such as the guarded body and the swapped
  one a planted feature turns on), are one site, and an error in either
  matches. Same-named functions without `#[cfg]` (two modules, two types) are
  still refused as ambiguous.

## 0.5.0

- Planted features can declare where they must be refused:
  `[planted_features.expect]` maps a control id (`PF-<package>.<feature>`) to
  `path.rs::function` (or `path.rs::Type::method`), a workspace-relative
  source file and the function around the rejecting error (the innermost
  `fn`, inside `verus!` blocks too). Each entry must name exactly one function
  of a file that parses, checked before any build. A
  control refused only elsewhere (an unrelated compile error, a different
  proof) is the new outcome `killed-elsewhere`, which fails the run and names
  every site it was refused at. A control without an entry behaves as before.
- `[planted_features] require_sites = true` makes an entry mandatory: a run
  stops before building if a planted control has none. An entry that names no
  control, or is not `path::function`, always stops it.
- For a planted feature, `list --json` shows the expected site as
  `oracle.expected_pattern`.

## 0.4.0

- Planted features: `--feature-prefix PREFIX` (or `[planted_features]
  prefix`) turns every Cargo feature whose name starts with `PREFIX` into a
  negative control that must make its package's build fail; `--planted-only`
  runs just those. They run in place, one at a time, after one clean build
  per package. A failed proof is `killed-by-proof`, a compiler error located in a
  `.rs` file (rustc, or Verus's mode checks) is the
  new outcome `killed-by-compiler`, a clean build is `survived`, and anything else
  (an unknown feature, a manifest error) is an `infrastructure-failure`.
  Commands take a `{feature}` placeholder.
- `-p NAME` (`--package`, repeatable) on `list` and `run` keeps only those
  workspace packages' mutants; an unknown name is an error.
- `--in-diff` and `--file` scope planted features by package: a change to a
  package or to a workspace package it depends on keeps its features.
- `--in-diff REF` in a shallow clone that holds REF but not its merge base
  with HEAD diffs against REF itself instead of failing.
- A diff-scoped run (`--in-diff`, `--file`) with no mutant in scope now
  succeeds with nothing to run instead of failing with "no mutants
  discovered".
- The terminal report lists timed-out and infrastructure-failure mutants with
  their first error and log, as it did survivors.

## 0.3.2

- `[verification] baseline_timeout_seconds` sets a separate wall-clock limit
  for a worker's clean baseline, which builds the worker's dependencies cold
  and can take far longer than one mutant. It defaults to `timeout_seconds`,
  the previous behavior.

## 0.3.1

- A failing or timed-out baseline now writes its whole output to
  `target/verus-mutants/logs/baseline-worker-N-<key>.log`, as a passing one
  always did. The error names the log and quotes the output from its first
  `error` line instead of the last 4000 bytes, which for Verus were often
  only trigger notes printed after the errors.

## 0.3.0

Verus support:

- Supports Verus 0.2026.08.30.b432e82 beside 0.2026.07.18.3a4d30b. The source
  parser is `verus_syn` 0.0.0-2026-08-02-0125 from crates.io (the release that
  ships with 0.2026.08.30), which parses both. `--version` lists the supported
  releases; the README has the table and how to add a release.
- Mutates the exec blocks of `open_atomic_invariant!` and
  `open_local_invariant!`, where atomic linearization points usually are.
  They were opaque macro bodies before.
- Verus output knowledge (proof diagnostics, summary lines, kill locations)
  lives in `src/adapters/`, one adapter per output generation behind one
  dispatch point. `strata.toml` enforces the module layering with
  `cargo strata check` in CI.

Containers and wrappers:

- `{source}` and `{target}` command placeholders: the worker's isolated source
  tree and Cargo target directory, for `docker run -v {source}:{source}`.
  The README documents a container setup.
- Fix: a timed-out oracle command now stops its whole process group
  (`SIGTERM`, then `SIGKILL` after 10 s) instead of killing only the direct
  child. Wrapper scripts and `docker run --init` containers no longer keep
  running and writing into the worker's target directory after a timeout.
  Processes a command leaves behind after it exits are stopped too, and
  Ctrl-C stops every running command.
- Fix: proof failures inside invariant blocks ("Cannot show invariant holds
  at end of block"), of logically atomic functions, of `no_unwind`, "loop
  invariant not satisfied" and every type-invariant failure are recognized
  kills with a location. The type-invariant kill kind is now
  `type-invariant` (was `other`).
- Fix: match-arm substitution skips bodies that name the other arm's
  bindings (`None => x`), which never compiled.
- Fix: a failure in a later crate's `verification results::` line is a proof
  kill. Only the first summary line was read, so a run that verified a
  dependency cleanly first and then failed was classified as invalid.

Since 0.2.0 (previously unreleased):

- Redundancy operators `drop-requires`, `drop-ensures` and `dead-refusal`
  (`--redundancy`), reported as findings rather than failures.
- `--baseline FILE`: accepted-survivor ratchet keyed by stable mutant ids.
- Kill locations (`kill` in `summary.json`): obligation kind, file, line and
  whether the failure was at an `ensures`.
- `{module}`, `{function}` and `{worker}` command placeholders; `{package}` in
  `baseline_command`.
- Ghost values (`let ghost`, `let tracked`, `Ghost(..)`, `Tracked(..)`) and
  `cfg(test)` / `cfg(feature)` code are not mutated.
- Struct-field substitution only swaps evidently same-typed values;
  statement deletion keeps the terminator; all Verus proof diagnostics are
  kills; composed verification test failures are `killed-by-test`.

## 0.2.0

Contract and specification operators, trusted-boundary challenges,
cargo-mutants inventory ingestion, diff and file scoping, isolated parallel
workers, mutation-score gates and deterministic reporting.

## 0.1.0

Initial release.
