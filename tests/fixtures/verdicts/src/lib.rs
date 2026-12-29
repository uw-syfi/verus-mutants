//! One function a way that Verus can answer. The code is clean; `ci/record_verus_output.sh` and `tests/verdict_verus_e2e.rs`
//! plant one fault at a time in it. Every function stands in the module `cases`, so a run can verify it alone.
use vstd::prelude::*;

pub mod cases;
pub mod more;
pub mod other;

verus! {

pub open spec fn double(x: int) -> int {
    x + x
}

} // verus!
