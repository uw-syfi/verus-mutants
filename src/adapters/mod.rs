//! The one dispatch point for Verus-release-specific knowledge of the
//! verifier's output. Everything else sees only the normalized answers below
//! (what a message says, counts) and never names an
//! adapter.
//!
//! One adapter per output-format generation lives in a child module. Verus
//! output carries no release number and the command that produced it may run
//! anywhere (a container, a remote host), so the dispatch does not detect a
//! release: every supported generation's patterns are accepted. A new
//! generation becomes a sibling adapter, and each function here consults every
//! adapter. Adapters never reference each other (`strata.toml` enforces it).
//!
//! Source syntax is version-sensitive too. `verus_syn` is the parser, and one
//! of its releases parses every supported Verus release (syntax only grows), so
//! discovery has a single parser; `strata.toml` confines `verus_syn` to
//! `discover.rs`.

mod v2026;

use crate::model::{Counts, Said};

/// A Verus release this tool is tested against.
pub struct Release {
    pub version: &'static str,
}

/// Supported Verus releases, oldest first. The README's table lists the same.
pub const SUPPORTED: &[Release] = &[
    Release {
        version: "0.2026.07.18.3a4d30b",
    },
    Release {
        version: "0.2026.08.30.b432e82",
    },
    Release {
        version: "0.2026.12.27.fb52791",
    },
];

/// `--version` text: the tool version and the supported Verus releases.
pub fn long_version() -> String {
    let releases: Vec<&str> = SUPPORTED.iter().map(|release| release.version).collect();
    format!(
        "{}\nsupported Verus releases: {}\nverdict rule: {}",
        env!("CARGO_PKG_VERSION"),
        releases.join(", "),
        crate::model::VERDICT_RULE
    )
}

/// What a diagnostic without an error code says, by its message.
pub fn said(message: &str) -> Said {
    v2026::said(message)
}

/// Whether Verus stops at a failed obligation of this kind, and prints no results.
pub fn ends_the_run(kind: &str) -> bool {
    v2026::ends_the_run(kind)
}

/// Whether a message says that calls or a loop may not end.
pub fn is_termination(message: &str) -> bool {
    v2026::is_termination(message)
}

/// What Verus counted in each crate that the run which printed `output` verified to its end. Verus prints it only for a
/// program that type-checked.
pub fn counts(output: &str) -> Vec<Counts> {
    v2026::counts(output)
}

/// The line of `output` that says a program of the run died.
pub fn broke_down(output: &str) -> Option<&str> {
    v2026::broke_down(output)
}
