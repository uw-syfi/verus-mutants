use vstd::prelude::*;

verus! {

/// What fails here says nothing of `cases`.
pub fn unrelated(x: u8) -> (r: u8)
    ensures r == x,
{
    x
}

} // verus!
