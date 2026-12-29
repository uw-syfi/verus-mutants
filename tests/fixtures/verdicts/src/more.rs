//! Obligations that are rarer: invariants that are open at once, calls that may unwind, a type's invariant, a call through a
//! closure's own contract.
use vstd::invariant::{InvariantPredicate, LocalInvariant};
use vstd::open_local_invariant;
use vstd::prelude::*;

verus! {

pub struct Any;

impl InvariantPredicate<(), u8> for Any {
    open spec fn inv(k: (), v: u8) -> bool {
        true
    }
}

pub fn both_open(
    Tracked(a): Tracked<&LocalInvariant<(), u8, Any>>,
    Tracked(b): Tracked<&LocalInvariant<(), u8, Any>>,
)
    requires a.namespace() != b.namespace(),
{
    open_local_invariant!(a => u => {
        open_local_invariant!(b => v => { });
    });
}

pub fn masked(Tracked(a): Tracked<&LocalInvariant<(), u8, Any>>)
    requires a.namespace() == 3,
    opens_invariants [ 3int ]
{
    open_local_invariant!(a => u => { });
}

pub fn calls_masked(Tracked(a): Tracked<&LocalInvariant<(), u8, Any>>)
    requires a.namespace() == 3,
    opens_invariants [ 3int ]
{
    masked(Tracked(a));
}

pub fn silent()
    no_unwind
{
}

pub fn calls_silent()
    no_unwind
{
    silent();
}

pub struct Small {
    n: u8,
}

impl Small {
    #[verifier::type_invariant]
    spec fn wf(self) -> bool {
        self.n < 10
    }

    pub fn new() -> Small {
        Small { n: 9 }
    }
}

pub fn applies<F: Fn(u8) -> u8>(f: F)
    requires f.requires((3u8,)),
{
    f(3);
}

pub fn indexed(a: [u8; 4], i: usize) -> (r: u8)
    requires i < 4,
{
    a[i]
}

pub fn closure_ensures() {
    let f = |x: u8| -> (r: u8)
        requires x < 10,
        ensures r == x,
        { x };
}

pub proof fn transition(x: int)
    requires x > 3,
{
    vstd::state_machine_internal::assert_add_option(x > 3);
}

} // verus!
