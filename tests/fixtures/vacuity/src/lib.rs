use vstd::prelude::*;

verus! {

// Findings: requires that prove false, so each lemma states nothing.
// A contradiction over nat.
pub proof fn lemma_contradictory(x: nat)
    requires
        x < 3,
        x > 5,
    ensures
        x == 7,
{
}

pub open spec fn refused(r: Result<u32, u32>) -> bool {
    r is Err
}

// A refusal-only premise beside a success premise (a #19263-shaped clause proved only because both hold).
pub proof fn lemma_refusal_only(r: Result<u32, u32>)
    requires
        refused(r),
        r is Ok,
    ensures
        r->Ok_0 == 0,
{
}

// Non-findings: satisfiable requires, a proof and an exec function; no requires is never probed.
pub proof fn lemma_sound(x: nat)
    requires
        x > 3,
    ensures
        x > 2,
{
}

pub fn exec_sound(x: u32) -> (r: u32)
    requires
        x < 100,
    ensures
        r == x + 1,
{
    x + 1
}

// Axioms: a contradictory requires is a finding, a satisfiable one is not.
pub axiom fn axiom_contradictory(x: nat)
    requires
        x < 3,
        x > 5,
    ensures
        x == 7,
;

pub axiom fn axiom_sound(x: nat)
    requires
        x > 3,
    ensures
        x == 7,
;

pub proof fn lemma_free(x: nat)
    ensures
        x + 0 == x,
{
}

} // verus!
