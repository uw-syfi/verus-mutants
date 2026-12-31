//! The branches of a verified body that the probe `unreached-branch` asks about: the arms of a `match`, the blocks of an
//! `if` and the `else` of a `let`. Each gets an assertion of `false` at its entry, under a condition of its own that
//! nothing decides: `if arbitrary::<int>() == N { assert(false); }`. So the code behind it is reached as before, and
//! the probe of an outer branch hides none of those inside.

use proc_macro2::Span;
use verus_syn::spanned::Spanned;
use verus_syn::visit::{self, Visit};
use verus_syn::{Block, Expr, Item, Lit, Local, Macro, Stmt, UnOp};

use super::{byte_range, is_ghost_pattern, is_ghost_wrapper, span_text, truncate};

/// A branch to ask, as an edit of the source: `start..end` gets the text `replacement`.
pub struct Site {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    /// The branch with its pattern or condition.
    pub branch: (usize, usize),
    /// What it is: `match arm `Some(x)``, `if a < b`, `else of if a < b`, with `proof:` before one in proof code.
    pub label: String,
}

/// The branches of one body.
#[derive(Default)]
pub struct Branches {
    pub asked: Vec<Site>,
    /// Those whose own statements say that nothing reaches them: `unreached()`, `assert(false)`.
    pub said: Vec<String>,
}

/// The branches of `block`, an exec function's body or a proof function's (`proof`).
pub fn of(source: &str, block: &Block, proof: bool) -> Branches {
    let mut walk = Walk {
        source,
        found: Branches::default(),
    };
    if proof {
        walk.proof_block(block);
    } else {
        walk.visit_block(block);
    }
    walk.found
}

struct Walk<'a> {
    source: &'a str,
    found: Branches,
}

impl Walk<'_> {
    fn probe(proof: bool, number: usize) -> String {
        let ask = format!(
            "if ::vstd::pervasive::arbitrary::<::vstd::prelude::int>() == {number} {{ assert(false); }}"
        );
        if proof {
            ask
        } else {
            format!("proof {{ {ask} }}")
        }
    }

    /// From the start of `first` to the end of `last`.
    fn reach(&self, first: Span, last: Span) -> Option<(usize, usize)> {
        Some((
            byte_range(self.source, first)?.0,
            byte_range(self.source, last)?.1,
        ))
    }

    /// `body`, the block of a branch that begins at `from`, and what is inside.
    fn block(&mut self, body: &Block, proof: bool, from: Span, label: String) {
        let label = named(proof, label);
        if says_so(body) {
            self.found.said.push(label);
            return;
        }
        // An empty branch of a proof claims nothing, whether something reaches it or not.
        if !(proof && body.stmts.is_empty()) {
            if let Some((start, end)) = byte_range(self.source, body.brace_token.span.open()) {
                self.found.asked.push(Site {
                    start,
                    end,
                    replacement: format!("{{ {}", Self::probe(proof, start)),
                    branch: self.reach(from, body.span()).unwrap_or((start, end)),
                    label,
                });
            }
        }
        self.inside(body, proof);
    }

    fn inside(&mut self, body: &Block, proof: bool) {
        if proof {
            self.proof_block(body);
        } else {
            self.visit_block(body);
        }
    }

    /// A branch that is an expression. One with branches inside is asked through those: what reaches one of them reaches it.
    fn expression(&mut self, body: &Expr, proof: bool, from: Span, label: String) {
        match body {
            Expr::Block(block) if block.label.is_none() && block.attrs.is_empty() => {
                return self.block(&block.block, proof, from, label);
            }
            _ if says_so_itself(body) => {
                self.found.said.push(named(proof, label));
                return;
            }
            // `()`
            Expr::Tuple(tuple) if proof && tuple.elems.is_empty() => return,
            _ => {}
        }
        let before = (self.found.asked.len(), self.found.said.len());
        if proof {
            self.proof_expr(body);
        } else {
            self.visit_expr(body);
        }
        if before != (self.found.asked.len(), self.found.said.len()) {
            return;
        }
        if let Some((start, end)) = byte_range(self.source, body.span()) {
            self.found.asked.push(Site {
                start,
                end,
                replacement: format!(
                    "{{ {} {} }}",
                    Self::probe(proof, start),
                    &self.source[start..end]
                ),
                branch: self.reach(from, body.span()).unwrap_or((start, end)),
                label: named(proof, label),
            });
        }
    }

    fn branch_of_if(&mut self, node: &verus_syn::ExprIf, proof: bool) {
        let condition = truncate(&span_text(self.source, node.cond.span()), 120);
        self.block(
            &node.then_branch,
            proof,
            node.if_token.span(),
            format!("if {condition}"),
        );
        match node.else_branch.as_ref().map(|(_, other)| &**other) {
            Some(Expr::If(next)) if proof => self.branch_of_if(next, proof),
            Some(Expr::If(next)) => self.visit_expr_if(next),
            Some(other) => {
                self.expression(
                    other,
                    proof,
                    other.span(),
                    format!("else of if {condition}"),
                );
            }
            None => {}
        }
    }

    fn arms(&mut self, node: &verus_syn::ExprMatch, proof: bool) {
        for arm in &node.arms {
            let pattern = truncate(&span_text(self.source, arm.pat.span()), 80);
            self.expression(
                &arm.body,
                proof,
                arm.pat.span(),
                format!("match arm `{pattern}`"),
            );
        }
    }

    /// In proof code only what stands as a statement, or as the value of the block, is a branch of the proof: one in the
    /// value of a `let` or in an argument is mostly a spec expression, which takes no assertion.
    fn proof_block(&mut self, block: &Block) {
        for statement in &block.stmts {
            if let Stmt::Expr(expression, _) = statement {
                self.proof_expr(expression);
            }
        }
    }

    fn proof_expr(&mut self, expression: &Expr) {
        match expression {
            Expr::If(node) => self.branch_of_if(node, true),
            Expr::Match(node) => self.arms(node, true),
            Expr::Block(node) => self.proof_block(&node.block),
            Expr::While(node) => self.proof_block(&node.body),
            // A solver of its own (`by (nonlinear_arith)`) asks its body by itself, with none of what stands before it.
            Expr::Assert(node) if node.prover.is_none() => {
                if let Some(body) = &node.body {
                    self.proof_block(body);
                }
            }
            Expr::AssertForall(node) => self.proof_block(&node.body),
            _ => {}
        }
    }
}

fn named(proof: bool, label: String) -> String {
    if proof {
        format!("proof: {label}")
    } else {
        label
    }
}

/// Whether a statement of `block` itself says that nothing reaches it.
fn says_so(block: &Block) -> bool {
    block.stmts.iter().any(|statement| match statement {
        Stmt::Expr(expression, _) => says_so_itself(expression),
        Stmt::Macro(node) => is_unreachable(&node.mac),
        _ => false,
    })
}

fn says_so_itself(expression: &Expr) -> bool {
    match expression {
        Expr::Assert(node) => {
            matches!(&*node.expr, Expr::Lit(lit) if matches!(&lit.lit, Lit::Bool(value) if !value.value))
        }
        Expr::Unary(node) if matches!(node.op, UnOp::Proof(_)) => {
            matches!(&*node.expr, Expr::Block(block) if says_so(&block.block))
        }
        Expr::Call(node) => match &*node.func {
            Expr::Path(path) => path.path.segments.last().is_some_and(|name| {
                ["unreached", "proof_from_false"]
                    .iter()
                    .any(|said| name.ident == said)
            }),
            _ => false,
        },
        Expr::Return(node) => node.expr.as_deref().is_some_and(says_so_itself),
        Expr::Macro(node) => is_unreachable(&node.mac),
        _ => false,
    }
}

fn is_unreachable(node: &Macro) -> bool {
    let name = node.path.segments.last();
    name.is_some_and(|name| name.ident == "unreachable")
}

/// The branches of exec code.
impl<'ast> Visit<'ast> for Walk<'_> {
    fn visit_expr_if(&mut self, node: &'ast verus_syn::ExprIf) {
        self.visit_expr(&node.cond);
        self.branch_of_if(node, false);
    }

    fn visit_expr_match(&mut self, node: &'ast verus_syn::ExprMatch) {
        self.visit_expr(&node.expr);
        self.arms(node, false);
    }

    fn visit_local(&mut self, node: &'ast Local) {
        let ghost = node.ghost.is_some() || node.tracked.is_some() || is_ghost_pattern(&node.pat);
        let Some(init) = node.init.as_ref().filter(|_| !ghost) else {
            return;
        };
        self.visit_expr(&init.expr);
        if let Some((_, otherwise)) = &init.diverge {
            let pattern = truncate(&span_text(self.source, node.pat.span()), 80);
            self.expression(
                otherwise,
                false,
                node.pat.span(),
                format!("else of let {pattern}"),
            );
        }
    }

    fn visit_expr_call(&mut self, node: &'ast verus_syn::ExprCall) {
        if !is_ghost_wrapper(&Expr::Call(node.clone())) {
            visit::visit_expr_call(self, node);
        }
    }

    fn visit_expr_unary(&mut self, node: &'ast verus_syn::ExprUnary) {
        match (&node.op, &*node.expr) {
            (UnOp::Proof(_), Expr::Block(block)) => self.proof_block(&block.block),
            (UnOp::Proof(_) | UnOp::Forall(_) | UnOp::Exists(_) | UnOp::Choose(_), _) => {}
            _ => visit::visit_expr_unary(self, node),
        }
    }

    fn visit_expr_while(&mut self, node: &'ast verus_syn::ExprWhile) {
        self.visit_expr(&node.cond);
        self.visit_block(&node.body);
    }

    fn visit_expr_loop(&mut self, node: &'ast verus_syn::ExprLoop) {
        self.visit_block(&node.body);
    }

    fn visit_expr_for_loop(&mut self, node: &'ast verus_syn::ExprForLoop) {
        self.visit_expr(&node.expr);
        self.visit_block(&node.body);
    }

    fn visit_assert(&mut self, node: &'ast verus_syn::Assert) {
        self.proof_expr(&Expr::Assert(node.clone()));
    }

    fn visit_assert_forall(&mut self, node: &'ast verus_syn::AssertForall) {
        self.proof_block(&node.body);
    }

    /// A closure's body is a function of its own, and an item inside a body is asked by itself.
    fn visit_expr_closure(&mut self, _: &'ast verus_syn::ExprClosure) {}
    fn visit_item(&mut self, _: &'ast Item) {}
    fn visit_macro(&mut self, _: &'ast Macro) {}
    fn visit_assume(&mut self, _: &'ast verus_syn::Assume) {}
    fn visit_reveal_hide(&mut self, _: &'ast verus_syn::RevealHide) {}
}

#[cfg(test)]
mod tests {
    use super::super::tests::discover_source;
    use crate::config::OperatorsConfig;

    fn labels(source: &str) -> Vec<String> {
        let operators = OperatorsConfig {
            unreached_branch: true,
            ..OperatorsConfig::default()
        };
        let mut probes = discover_source(source, &operators);
        probes.retain(|m| m.is_branch());
        probes.sort_by_key(|m| m.start);
        // All at once, as a run plants them: no two overlap, and the file still parses.
        let mut text = source.to_owned();
        for probe in probes.iter().rev() {
            assert_eq!(&text[probe.start..probe.end], probe.original);
            // Its own lines are those of its pattern or condition and of its body.
            let (from, to) = probe.branch.expect("a branch");
            assert!(from <= probe.start && probe.end <= to);
            let label = probe.detail.as_deref().unwrap();
            let label = label.trim_start_matches("proof: ");
            let named = label
                .trim_start_matches("match arm `")
                .trim_start_matches("else of let ")
                .trim_end_matches('`');
            assert!(
                label.starts_with("else of if") || source[from..to].starts_with(named),
                "{label}: {}",
                &source[from..to]
            );
            text.replace_range(probe.start..probe.end, &probe.replacement);
        }
        verus_syn::parse_file(&text).expect("the probes parse");
        assert_eq!(text.lines().count(), source.lines().count());
        probes.into_iter().map(|m| m.detail.unwrap()).collect()
    }

    #[test]
    fn each_branch_of_exec_code_is_asked_once() {
        let source = "verus! {
fn f(x: Option<u8>) -> u8
    requires match x { Some(_) => true, None => false },
{
    let Some(y) = x else { return 0; };
    let ghost g = if y > 1 { 1int } else { 2int };
    let z = if y > 2 { 1 } else if y > 3 { 2 } else { 3 };
    while z < 4
        invariant if z > 1 { true } else { false },
    {
        match x { Some(a) if a > 1 => h(a), Some(_) => {} None => return 1 }
    }
    match z { 0 => match y { 1 => 5, _ => { 6 } }, _ => 7 }
}
}
";
        assert_eq!(
            labels(source),
            [
                "else of let Some(y)",
                "if y > 2",
                "if y > 3",
                "else of if y > 3",
                "match arm `Some(a)`",
                "match arm `Some(_)`",
                "match arm `None`",
                "match arm `1`",
                "match arm `_`",
                "match arm `_`",
            ],
            "the outer arm `0` is asked through the two inside"
        );
    }

    #[test]
    fn in_proof_code_the_statements_alone_are_branches() {
        let source = "verus! {
proof fn p(x: int) {
    let y = if x > 1 { 1int } else { 2int };
    if y == 1 { lemma(x); } else {}
    assert(x == x) by { match x { 1 => lemma(x), _ => () } }
    assert forall|i: int| i == i by { if i > 0 { lemma(i); } }
    assert(x * x >= 0) by (nonlinear_arith) requires if x > 1 { true } else { true };
}
fn e(x: u8) { proof { if x > 1 { lemma(1); } } }
spec fn s(x: int) -> int { if x > 1 { 1 } else { 2 } }
}
";
        assert_eq!(
            labels(source),
            [
                "proof: if y == 1",
                "proof: match arm `1`",
                "proof: if i > 0",
                "proof: if x > 1",
            ]
        );
    }

    #[test]
    fn a_branch_that_says_that_nothing_reaches_it_is_not_asked() {
        let source = "verus! {
fn f(x: u8) -> u8 {
    if x > 1 { proof { lemma(); assert(false); } return 1; }
    if x > 2 { assert(false) by { lemma(); } }
    match x { 0 => unreached(), 1 => { return unreached(); } 2 => unreachable!(), _ => 1 }
}
proof fn p(x: int) { if x > 1 { lemma(); assert(false); } }
}
";
        assert_eq!(labels(source), ["match arm `_`"]);
    }
}
