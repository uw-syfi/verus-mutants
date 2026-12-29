use vstd::prelude::*;

verus! {

pub fn postcondition(x: u8) -> (r: u8)
    ensures r <= 9,
{
    if x < 8 { x } else { 7 }
}

pub fn needs_small(x: u8)
    requires x < 10,
{
}

pub fn precondition() {
    needs_small(9);
}

pub proof fn assertion(x: int)
    requires x > 3,
{
    assert(x > 2);
}

pub fn invariant() {
    let mut i: u8 = 0;
    while i < 10
        invariant i <= 10,
        decreases 10 - i,
    {
        i = i + 1;
    }
}

pub fn overflow(x: u8) -> (r: u8)
    requires x < 255,
{
    x + 1
}

pub fn division(x: u8, y: u8) -> (r: u8)
    requires y > 0,
{
    x / y
}

pub open spec fn count(n: nat) -> nat
    decreases n,
{
    if n == 0 { 0 } else { count((n - 1) as nat) }
}

pub proof fn compute() {
    assert(1 + 1 == 2) by (compute_only);
}

pub proof fn bits(x: u8) {
    assert(x & 0 == 0) by (bit_vector);
}


pub open spec fn mixed(a: int, b: int, c: int) -> int {
    a * b * c + b * c * a
}

pub proof fn limit(a: int, b: int, c: int, d: int) {
    assert(true);
}

} // verus!
