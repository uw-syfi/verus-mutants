use vstd::prelude::*;

verus! {

pub open spec fn small(x: u8) -> bool {
    x < 8
}

/// The check the manual mutants target.
pub fn clamp(x: u8) -> (r: u8)
    ensures small(r),
{
    if x < 8 { x } else { 7 }
}

/// Another function with the same text in it.
pub fn other(x: u8) -> (r: u8)
    ensures r <= 9,
{
    if x < 8 { x } else { 7 }
}

} // verus!
