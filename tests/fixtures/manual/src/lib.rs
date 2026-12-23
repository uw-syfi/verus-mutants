use vstd::prelude::*;

pub mod checks;

verus! {

fn root_bound(x: u8) -> (r: u8)
    ensures r <= 9,
{
    if x <= 9 { x } else { 9 }
}

} // verus!
