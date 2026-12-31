use vstd::prelude::*;

verus! {

pub struct Steps {
    pub at_page: Option<u32>,
}

pub struct Request {
    pub steps: Option<Steps>,
    pub count: u32,
}

// What the caller shows says that no request has a state at a page.
pub open spec fn ready(r: Request) -> bool {
    r.count < 100 && (r.steps matches Some(s) ==> s.at_page is None)
}

// A finding: the arm for a state at a page is green only because `ready` shuts it out.
pub fn shut_out(r: &Request) -> (n: u32)
    requires
        ready(*r),
    ensures
        n < 200,
{
    match &r.steps {
        Some(s) => match &s.at_page {
            Some(page) => {
                assert(*page == 7);
                *page
            },
            None => r.count + 1,
        },
        None => r.count,
    }
}

pub open spec fn may_go(r: Request) -> bool {
    r.count < 100 && (r.steps matches Some(s) ==> (s.at_page matches Some(p) ==> p < 100))
}

// The same with a condition that lets such a request in: every arm is reached.
pub fn let_in(r: &Request) -> (n: u32)
    requires
        may_go(*r),
    ensures
        n < 200,
{
    match &r.steps {
        Some(s) => match &s.at_page {
            Some(page) => *page,
            None => r.count + 1,
        },
        None => r.count,
    }
}

// The blocks of an `if`, two on one line, one inside a branch that is reached, and the `else` of a `let`.
pub fn blocks(x: u32, y: Option<u32>) -> (n: u32)
    requires
        x < 10,
        y is Some,
{
    let Some(y) = y else {
        return 1;
    };
    let z = if x < 10 { 2 } else { 3 };
    if x < 5 {
        if x > 7 {
            return z;
        }
        return y;
    } else if x > 20 {
        return 4;
    }
    5
}

// A branch that says itself that nothing reaches it is not asked.
pub fn says_so(y: Option<u32>) -> (n: u32)
    requires
        y is Some,
{
    match y {
        Some(y) => y,
        None => {
            proof {
                assert(false);
            }
            0
        },
    }
}

pub fn says_so_too(y: Option<u32>) -> (n: u32)
    requires
        y is Some,
{
    match y {
        Some(y) => y,
        None => vstd::pervasive::unreached(),
    }
}

// In proof code: a branch that is reached, one that is not, and an empty one, which claims nothing.
pub proof fn lemma_cases(x: nat)
    requires
        x < 3,
    ensures
        x * x < 9,
{
    if x < 2 {
        assert(x * x < 9) by (nonlinear_arith)
            requires
                x < 2,
        ;
    } else if x == 2 {
        assert(2 * 2 == 4);
    } else if x == 3 {
        assert(3 * 3 == 9);
    } else {
    }
    assert(x < 3) by {
        if x > 5 {
            assert(x > 4);
        }
    }
}

} // verus!
