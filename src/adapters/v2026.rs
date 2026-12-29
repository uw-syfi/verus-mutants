//! Verus output of the 2026 releases (0.2026.07.18.3a4d30b, 0.2026.08.30.b432e82 and 0.2026.12.27.fb52791): which sentence
//! says what, and the counts at the end of a run. `tests/recorded` holds what two of them print, fault by fault.
//!
//! A sentence that stands in no list here is unknown, and an unknown one is never a refusal.

use crate::model::{Counts, Said};

/// The sentences of a failed proof obligation, with the kind of each. They are found where Verus builds an obligation, not by their
/// words: every `StmX::Assert` and `StmtX::Assert` of `vir`, and each `msg` of an `AssertAssume`. An error is one when its message, normalized
/// ([`normal`]), starts with the sentence. They are from Verus's `vir` crate (`def.rs`, `ast_simplify.rs`, `ast_to_sst.rs`, `sst_to_air.rs`,
/// `inv_masks.rs`, `place_preconditions.rs`, `recursion.rs`, `bitvector_to_air.rs`, `interpreter.rs`) and from the `custom_err`s of `vstd`, which
/// Verus prints in place of its own sentence.
const PROOF: &[(&str, &str)] = &[
    ("postcondition not satisfied", "postcondition"),
    ("split postcondition failure", "postcondition"),
    ("unable to prove post-condition of closure", "postcondition"),
    ("precondition not satisfied", "precondition"),
    ("split precondition failure", "precondition"),
    ("requires not satisfied", "precondition"),
    // A field of a union that may hold another variant.
    ("requirement not met: to access this field", "precondition"),
    (
        "call to non-static function fails to satisfy callee.requires(args)",
        "precondition",
    ),
    // `vstd::state_machine_internal`.
    (
        "unable to prove inherent safety condition: ",
        "precondition",
    ),
    (
        "unable to prove safety condition that the pattern matches",
        "precondition",
    ),
    ("unable to prove assertion safety condition", "assertion"),
    ("invariant not satisfied", "invariant"),
    ("loop invariant not satisfied", "invariant"),
    // The invariant of an `open_atomic_invariant!` or `open_local_invariant!` block.
    ("cannot show invariant holds at end of block", "invariant"),
    // Which invariants may be open at once.
    ("possible invariant collision", "invariant-mask"),
    ("cannot show invariant namespace is in", "invariant-mask"),
    (
        "cannot show this invariant namespace is allowed",
        "invariant-mask",
    ),
    ("callee may open invariants", "invariant-mask"),
    ("atomic update may open invariants", "invariant-mask"),
    (
        "inner mask of atomic update is not contained",
        "invariant-mask",
    ),
    // Logically atomic functions.
    ("cannot show the atomic update", "atomic"),
    ("cannot show atomic", "atomic"),
    ("assertion failed", "assertion"),
    ("assertion failure", "assertion"),
    (
        "unable to prove this pattern will successfully match",
        "assertion",
    ),
    ("split assertion failure", "assertion"),
    ("bitvector assertion not satisfied", "bit-vector"),
    ("bit_vector assertion not satisfied", "bit-vector"),
    // `by (compute)` and `by (compute_only)`.
    ("expression simplifies to", COMPUTE),
    (
        "assert_by_compute_only failed to simplify down to true",
        COMPUTE,
    ),
    ("decreases not satisfied", "decreases"),
    ("could not prove termination", "decreases"),
    ("possible division by zero", "division"),
    ("possible arithmetic underflow/overflow", "arithmetic"),
    ("possible bit shift underflow/overflow", "arithmetic"),
    ("possible overflow case for signed", "arithmetic"),
    ("possible array index out of bounds", "bounds"),
    ("precondition not met: index in bounds", "bounds"),
    ("cannot show this call will not unwind", "unwind"),
    (
        "value may fail to meet its declared type invariant",
        "type-invariant",
    ),
    (
        "constructed value may fail to meet its declared type invariant",
        "type-invariant",
    ),
];

/// The kind of a failed `by (compute)`. Verus stops at it and prints no results line.
const COMPUTE: &str = "compute";

/// Sentences of a proof that ran out of its bounds, anywhere in the message: it says neither yes nor no.
const LIMIT: &[&str] = &[
    // `<what>: Resource limit (rlimit) exceeded`, with a small `r` since 0.2026.12.27.
    "resource limit (rlimit) exceeded",
    "assert_by_compute timed out",
    "assert_by_compute exceeded maximum recursion depth",
    "singular did not finish within the time limit",
];

/// Errors that say the verifier or the compiler broke down.
const BROKE: &[&str] = &[
    "internal compiler error",
    "the compiler unexpectedly panicked",
    "internal error",
    "verus internal error",
    "could not execute z3 process",
    "could not execute cvc5 process",
    "integer_ring: singular exited unexpectedly",
];

/// A message as the lists above write it: small letters, no backquotes. Releases differ in both.
fn normal(message: &str) -> String {
    message.to_ascii_lowercase().replace('`', "")
}

pub fn said(message: &str) -> Said {
    let message = normal(message);
    if LIMIT.iter().any(|limit| message.contains(limit)) {
        return Said::Limit;
    }
    if BROKE.iter().any(|broke| message.starts_with(broke)) {
        return Said::Broke;
    }
    let proof = PROOF
        .iter()
        .find(|(sentence, _)| message.starts_with(sentence));
    proof.map_or(Said::Unknown, |(_, kind)| Said::Proof(kind))
}

pub fn ends_the_run(kind: &str) -> bool {
    kind == COMPUTE
}

/// `decreases not satisfied at ..`, `could not prove termination`, `recursive function must have a decreases clause`.
pub fn is_termination(message: &str) -> bool {
    let message = normal(message);
    ["decreases", "recursive", "terminat"]
        .iter()
        .any(|word| message.contains(word))
}

/// The counts of each crate that a run verified: `verification results:: N verified, M errors`, alone or with ` (partial
/// verification with ..)` behind it, and the object that `--output-json` prints in its place. A line with anything else behind
/// it is none: it says something that this reader does not know.
pub fn counts(output: &str) -> Vec<Counts> {
    let lines = output.lines().filter_map(|line| {
        let rest = line.strip_prefix("verification results:: ")?;
        let (verified, rest) = rest.split_once(" verified, ")?;
        let (errors, rest) = rest.split_once(" error")?;
        let rest = rest.strip_prefix('s').unwrap_or(rest).trim_end();
        let known = rest.is_empty() || rest.starts_with(" (partial verification");
        known.then_some(Counts {
            verified: verified.parse().ok()?,
            errors: errors.parse().ok()?,
        })
    });
    lines.chain(objects(output)).collect()
}

/// The `verification-results` of the pretty-printed objects in `output`, each from a line `{` on.
fn objects(output: &str) -> Vec<Counts> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = output[from..].find("{\n").map(|at| from + at) {
        from = at + 1;
        if at > 0 && output.as_bytes()[at - 1] != b'\n' {
            continue;
        }
        let mut values =
            serde_json::Deserializer::from_str(&output[at..]).into_iter::<serde_json::Value>();
        let Some(Ok(value)) = values.next() else {
            continue;
        };
        from = at + values.byte_offset();
        let count = |name: &str| {
            let count = &value["verification-results"][name];
            // Verus appends its counts to the object, which makes a list of each: `"verified": [3]`.
            let count = count.get(0).unwrap_or(count).as_u64()?;
            usize::try_from(count).ok()
        };
        if let (Some(verified), Some(errors)) = (count("verified"), count("errors")) {
            found.push(Counts { verified, errors });
        }
    }
    found
}

/// The line by which the verifier, the compiler or a solver says that it died: a panic of its own, or cargo's word for a
/// signal.
pub fn broke_down(output: &str) -> Option<&str> {
    output.lines().find(|line| {
        line.starts_with("thread '") && line.contains(" panicked at ")
            || line.contains("process didn't exit successfully") && line.contains("(signal: ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sentence_is_normalized_and_its_kind_is_in_the_vocabulary() {
        for (sentence, kind) in PROOF {
            assert_eq!(*sentence, normal(sentence));
            assert!(crate::model::PROOF_KINDS.contains(kind), "{kind}");
            assert_eq!(
                said(sentence),
                Said::Proof(kind),
                "{sentence}: an earlier one hides it"
            );
        }
        for sentence in LIMIT.iter().chain(BROKE) {
            assert_eq!(*sentence, normal(sentence));
        }
    }

    /// Each sentence as two releases write it.
    #[test]
    fn a_sentence_is_known_in_the_words_of_each_release() {
        for (message, kind) in [
            ("Cannot show invariant holds at end of block", "invariant"),
            ("cannot show invariant holds at end of block", "invariant"),
            ("bitvector assertion not satisfied", "bit-vector"),
            (
                "`bit_vector` assertion not satisfied (with arch-size set to 32 bits)",
                "bit-vector",
            ),
            (
                "assert_by_compute_only failed to simplify down to true.  Instead got: x.",
                "compute",
            ),
            (
                "`assert_by_compute_only` failed to simplify down to true; instead got: x",
                "compute",
            ),
            ("could not prove termination", "decreases"),
            (
                "possible overflow case for signed i8: cannot prove that ..",
                "arithmetic",
            ),
            (
                "Call to non-static function fails to satisfy `callee.requires(args)`",
                "precondition",
            ),
            (
                "value may fail to meet its declared type invariant after assignment",
                "type-invariant",
            ),
        ] {
            assert_eq!(said(message), Said::Proof(kind), "{message}");
        }
        for message in [
            "function body check: Resource limit (rlimit) exceeded",
            "function body check: resource limit (rlimit) exceeded; consider rerunning with `--profile` for more details",
            "`assert_by_compute` timed out",
            "integer_ring: Singular did not finish within the time limit (10s)",
        ] {
            assert_eq!(said(message), Said::Limit, "{message}");
        }
    }

    /// A known sentence has to stand at the start: one that is only quoted says nothing.
    #[test]
    fn anything_else_is_unknown() {
        for message in [
            "some future diagnostic",
            // A check of the source before any proof.
            "possible safety violation: unable to check that the argument to `Pin::new_unchecked` obeys pinning restrictions",
            "the word of this project",
            "evaluation panicked: assertion failed: N == 10",
            "`x` is not `postcondition not satisfied`",
            "disallowed: constructor for an opaque datatype",
            "",
        ] {
            assert_eq!(said(message), Said::Unknown, "{message}");
        }
    }

    #[test]
    fn counts_are_read_from_whole_lines_and_from_the_object() {
        let of = |output: &str| -> Vec<(usize, usize)> {
            counts(output)
                .iter()
                .map(|c| (c.verified, c.errors))
                .collect()
        };
        assert_eq!(
            of("verification results:: 3 verified, 0 errors\n"),
            [(3, 0)]
        );
        assert_eq!(of("verification results:: 3 verified, 1 error"), [(3, 1)]);
        assert_eq!(
            of("verification results:: 9 verified, 0 errors\nx\nverification results:: 3 verified, 2 errors (partial verification with `--verify-*`)\n"),
            [(9, 0), (3, 2)]
        );
        for other in [
            "note: verification results:: 1 verified, 0 errors",
            "verification results:: 0 verified, 0 errors, and yet no success",
            "verification results:: 12 verified, 0 err",
            "verification results:: 12 verified, ",
        ] {
            assert_eq!(of(other), [], "{other}");
        }
        let object = "    Checking app\n{\n  \"func-details\": {},\n  \"verification-results\": {\n    \"encountered-vir-error\": false,\n    \"errors\": [\n      1\n    ],\n    \"verified\": [\n      13\n    ]\n  }\n}\nerror: could not compile `app` (lib)\n";
        assert_eq!(of(object), [(13, 1)]);
        assert_eq!(of(&object.replace("[\n      1\n    ]", "1")), [(13, 1)]);
        assert_eq!(of(&object[..object.len() / 2]), [], "cut off");
    }

    #[test]
    fn a_breakdown_is_seen() {
        for line in [
            "thread '<unnamed>' (4877) panicked at air/src/smt_process.rs:95:17:",
            "thread 'rustc' panicked at vir/src/ast.rs:1:1:",
            "  process didn't exit successfully: `rustc --crate-name app` (signal: 9, SIGKILL: kill)",
        ] {
            assert_eq!(broke_down(&format!("x\n{line}\ny")), Some(line));
        }
        assert_eq!(broke_down("error[E0080]: evaluation panicked: no"), None);
    }
}
