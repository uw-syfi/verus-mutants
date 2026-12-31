use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use proc_macro2::{LineColumn, Span};
use sha2::{Digest, Sha256};
use verus_syn::punctuated::Punctuated;
use verus_syn::spanned::Spanned;
use verus_syn::visit::{self, Visit};
use verus_syn::{
    Assert, AssertForall, Assume, BinOp, Block, Expr, ExprBinary, ExprCall, ExprClosure, ExprIf,
    ExprLit, ExprMatch, ExprStruct, ExprUnary, ExprWhile, FnMode, ImplItemFn, ItemFn, ItemImpl,
    ItemMacro, ItemMod, Lit, Local, Meta, Pat, ReturnType, RevealHide, Signature, Stmt, Token,
    Type, UnOp, Visibility,
};
use walkdir::WalkDir;

mod branches;

use crate::cargo::WorkspacePackage;
use crate::config::{Config, ManualOracleConfig, OperatorsConfig};
use crate::gate;
use crate::model::{Campaign, Mutant, OracleKind, OracleSpec};

pub fn automatic_mutants(
    root: &Path,
    packages: &[WorkspacePackage],
    config: &Config,
) -> Result<Vec<Mutant>> {
    mutants_in(root, packages, config, &config.operators, None)
}

/// The mutants of the Verus packages' `files` (relative to `root`) with the vacuity operator on, as a vacuity run finds
/// them. No other file is read.
pub fn vacuity_probes(
    root: &Path,
    packages: &[WorkspacePackage],
    config: &Config,
    files: &BTreeSet<PathBuf>,
) -> Result<Vec<Mutant>> {
    let verified: Vec<_> = packages.iter().filter(|p| p.is_verus).cloned().collect();
    let operators = OperatorsConfig {
        vacuous_requires: true,
        ..config.operators.clone()
    };
    mutants_in(root, &verified, config, &operators, Some(files))
}

fn mutants_in(
    root: &Path,
    packages: &[WorkspacePackage],
    config: &Config,
    operators: &OperatorsConfig,
    only: Option<&BTreeSet<PathBuf>>,
) -> Result<Vec<Mutant>> {
    let excludes = build_globs(&config.project.exclude_globs)?;
    let excluded_functions = build_globs(&config.project.exclude_functions)?;
    let mut mutants = Vec::new();
    let mut left_out = LeftOut::default();
    let mut visited = BTreeSet::new();
    for package in packages {
        if !config.project.include_packages.is_empty()
            && !config.project.include_packages.contains(&package.name)
        {
            continue;
        }
        for source_root in &package.source_roots {
            for entry in WalkDir::new(source_root).follow_links(false) {
                let entry = entry?;
                let path = entry.path();
                if !entry.file_type().is_file() || path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let absolute = path.canonicalize()?;
                if !visited.insert((package.name.clone(), absolute.clone())) {
                    continue;
                }
                let relative = absolute
                    .strip_prefix(root)
                    .with_context(|| {
                        format!(
                            "{} is outside project root {}",
                            absolute.display(),
                            root.display()
                        )
                    })?
                    .to_path_buf();
                if excludes.is_match(&relative)
                    || only.is_some_and(|only| !only.contains(&relative))
                {
                    continue;
                }
                discover_file(
                    root,
                    package,
                    &relative,
                    operators,
                    &config.operator_oracles,
                    &excluded_functions,
                    &mut mutants,
                )?;
                if operators.vacuous_requires && only.is_none() {
                    left_out.add(&absolute)?;
                }
            }
        }
    }
    if operators.vacuous_requires && only.is_none() {
        eprintln!(
            "vacuity: not probed, since no Verus build has them: {} function(s) with a requires under cfg(test), {} under a Cargo feature",
            left_out.test, left_out.feature
        );
    }
    mutants.sort_by(|a, b| a.id.cmp(&b.id));
    mutants.dedup_by(|a, b| a.id == b.id);
    Ok(mutants)
}

fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let normalized = if pattern.ends_with('/') {
            format!("{}**", pattern)
        } else {
            pattern.clone()
        };
        builder.add(
            Glob::new(&normalized).with_context(|| format!("invalid exclude glob {pattern}"))?,
        );
    }
    Ok(builder.build()?)
}

fn discover_file(
    root: &Path,
    package: &WorkspacePackage,
    relative: &Path,
    operators: &OperatorsConfig,
    operator_oracles: &std::collections::BTreeMap<String, ManualOracleConfig>,
    excluded_functions: &GlobSet,
    mutants: &mut Vec<Mutant>,
) -> Result<()> {
    let source = fs::read_to_string(root.join(relative))?;
    let syntax = match gate::parse(&source) {
        Ok(syntax) => syntax,
        Err(error) => {
            not_read(relative, &error);
            return Ok(());
        }
    };
    let mut macros = VerusMacroVisitor {
        package,
        relative,
        source: &source,
        operators,
        operator_oracles,
        excluded_functions,
        mutants,
        inline: Vec::new(),
    };
    macros.visit_file(&syntax);
    Ok(())
}

/// Names a file with code that discovery could not read, on a line of its own whose form a caller can count on: what is
/// in that code has no mutant and no probe.
fn not_read(file: &Path, error: &verus_syn::Error) {
    let at = error.span().start();
    eprintln!(
        "warning: not read: {}: line {}, column {}: {error}",
        file.display(),
        at.line,
        at.column + 1
    );
}

struct VerusMacroVisitor<'a> {
    package: &'a WorkspacePackage,
    relative: &'a Path,
    source: &'a str,
    operators: &'a OperatorsConfig,
    operator_oracles: &'a std::collections::BTreeMap<String, ManualOracleConfig>,
    excluded_functions: &'a GlobSet,
    mutants: &'a mut Vec<Mutant>,
    /// The inline modules around the item visited (`Mutant::inline`).
    inline: Vec<String>,
}

impl<'ast> Visit<'ast> for VerusMacroVisitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !is_cfg_gated(&node.attrs) {
            self.inline.push(gate::module_name(node));
            visit::visit_item_mod(self, node);
            self.inline.pop();
        }
    }

    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        let is_verus = node
            .mac
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "verus");
        if is_verus {
            match verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
                Ok(file) => {
                    let mut visitor = ExecVisitor {
                        package: self.package,
                        relative: self.relative,
                        source: self.source,
                        operators: self.operators,
                        operator_oracles: self.operator_oracles,
                        excluded_functions: self.excluded_functions,
                        mutants: self.mutants,
                        function: None,
                        needs_package: !self.inline.is_empty(),
                        inline: self.inline.clone(),
                        code: Code::Verified,
                        unread: None,
                    };
                    visitor.visit_file(&file);
                }
                Err(error) => not_read(self.relative, &error),
            }
        } else {
            visit::visit_item_macro(self, node);
        }
    }
}

/// The edits of one file's code outside `verus!`: the bodies of its functions and the values of its constants,
/// as far as the build the tests run holds them (`gate::left_out`). `external_bodies`: also the bodies of the exec
/// functions Verus is told not to read (`#[verifier::external_body]`). A file that does not parse is an error: its
/// code would otherwise go unsampled in silence.
pub fn plain_mutants(
    root: &Path,
    package: &WorkspacePackage,
    relative: &Path,
    operators: &OperatorsConfig,
    external_bodies: bool,
) -> Result<Vec<Mutant>> {
    let source = fs::read_to_string(root.join(relative))
        .with_context(|| format!("reading {}", relative.display()))?;
    let syntax = gate::parse(&source)
        .map_err(|error| anyhow::anyhow!("parsing {}: {error}", relative.display()))?;
    let mut mutants = Vec::new();
    let mut visitor = ExecVisitor {
        package,
        relative,
        source: &source,
        operators,
        operator_oracles: &std::collections::BTreeMap::new(),
        excluded_functions: &GlobSet::empty(),
        mutants: &mut mutants,
        function: None,
        needs_package: false,
        inline: Vec::new(),
        code: Code::Plain { external_bodies },
        unread: None,
    };
    visitor.visit_file(&syntax);
    if let Some(error) = visitor.unread {
        anyhow::bail!("parsing verus! in {}: {error}", relative.display());
    }
    mutants.sort_by(|a, b| a.id.cmp(&b.id));
    mutants.dedup_by(|a, b| a.id == b.id);
    Ok(mutants)
}

struct ExecVisitor<'a> {
    package: &'a WorkspacePackage,
    relative: &'a Path,
    source: &'a str,
    operators: &'a OperatorsConfig,
    operator_oracles: &'a std::collections::BTreeMap<String, ManualOracleConfig>,
    excluded_functions: &'a GlobSet,
    mutants: &'a mut Vec<Mutant>,
    function: Option<String>,
    /// `Mutant::needs_package` of the mutants found here.
    needs_package: bool,
    /// `Mutant::inline` of the mutants found here.
    inline: Vec<String>,
    code: Code,
    /// Why a `verus!` body met in plain code could not be read.
    unread: Option<String>,
}

/// What stands behind a function's contract.
#[derive(Clone, Copy)]
enum Body<'a> {
    Block(&'a Block),
    /// The `;` of a trait's method without a body.
    Missing(Span),
}

/// Which code an `ExecVisitor` edits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Code {
    /// What Verus verifies: inside `verus!`, without the `external_body` functions.
    Verified,
    /// What is outside `verus!` (`plain_mutants`).
    Plain { external_bodies: bool },
    /// Inside a `verus!` met in plain code: the `external_body` functions alone.
    ExternalBodies,
}

impl ExecVisitor<'_> {
    /// Whether the build that judges the mutants leaves an item with these attributes out.
    fn gated(&self, attributes: &[verus_syn::Attribute]) -> bool {
        if self.code == Code::Verified {
            is_cfg_gated(attributes)
        } else {
            gate::left_out(attributes)
        }
    }

    fn plain(&self) -> bool {
        matches!(self.code, Code::Plain { .. })
    }

    /// Whether the body of a function with these attributes is this visitor's to edit.
    fn edits_body(&self, attributes: &[verus_syn::Attribute]) -> bool {
        has_external_body(attributes) == (self.code == Code::ExternalBodies)
    }

    /// The value of a constant outside `verus!`, under the constant's name.
    fn constant(
        &mut self,
        attributes: &[verus_syn::Attribute],
        name: &verus_syn::Ident,
        value: Option<&Expr>,
    ) {
        if let (true, false, Some(value)) = (self.plain(), self.gated(attributes), value) {
            let previous = self.function.replace(name.to_string());
            self.visit_expr(value);
            self.function = previous;
        }
    }

    fn in_exec(mode: &FnMode) -> bool {
        matches!(mode, FnMode::Default | FnMode::Exec(_))
    }

    fn in_spec(mode: &FnMode) -> bool {
        matches!(mode, FnMode::Spec(_) | FnMode::SpecChecked(_))
    }

    fn add(&mut self, span: Span, operator: &str, replacement: String) {
        let Some((start, end)) = byte_range(self.source, span) else {
            return;
        };
        self.add_range(start, end, operator, replacement, None);
    }

    fn add_range(
        &mut self,
        start: usize,
        end: usize,
        operator: &str,
        replacement: String,
        detail: Option<String>,
    ) {
        if self.function.is_none() {
            return;
        }
        if start >= end || end > self.source.len() {
            return;
        }
        let original = self.source[start..end].to_string();
        if original == replacement {
            return;
        }
        let function = self
            .function
            .as_ref()
            .map(|name| gate::name(name).to_owned());
        let identity = format!(
            "{}\0{}\0{}\0{}\0{}\0{}",
            self.package.name,
            self.relative.display(),
            function.as_deref().unwrap_or("<unknown>"),
            operator,
            original,
            start
        );
        let id = format!(
            "VM-{}",
            &hex::encode(Sha256::digest(identity.as_bytes()))[..16]
        );
        let oracle = self.operator_oracles.get(operator).map_or_else(
            || OracleSpec {
                kind: OracleKind::Verus,
                package: Some(self.package.name.clone()),
                command: Vec::new(),
                expected_pattern: None,
                refused_by: None,
                obligation: None,
                invalid_pattern: None,
                required_test_count: None,
                site_module: None,
            },
            |override_spec| override_spec.to_spec(&self.package.name),
        );
        self.mutants.push(Mutant {
            id,
            campaign: Campaign::Exec,
            operator: operator.into(),
            package: self.package.name.clone(),
            file: self.relative.to_path_buf(),
            function,
            start,
            end,
            original,
            replacement,
            expected_occurrences: 1,
            detail,
            scope: None,
            branch: None,
            before_reveals: None,
            needs_package: self.needs_package,
            inline: self.inline.clone(),
            edits: Vec::new(),
            oracle,
        });
    }

    /// `vacuous-requires`: open the body of a function with a non-empty
    /// `requires` with `assert(false);` (inside `proof { }` for an exec
    /// function). Verus then checks exactly "requires implies false" for the
    /// function's own parameters, generics and requires. A probe that verifies
    /// means the requires prove false; one refused at its own assertion means
    /// they are satisfiable as far as the solver can tell. Spec functions have
    /// no proof obligations and `external_body` functions are not verified, so
    /// neither is probed. An `axiom fn ..;` has no body to open: its probe is the
    /// same signature as a `proof fn` whose body is the assertion. A trait's method
    /// without a body gets one for its probe, with the assertion: Verus then asks
    /// the question for any implementation of the trait.
    fn discover_vacuity(
        &mut self,
        attrs: &[verus_syn::Attribute],
        sig: &verus_syn::Signature,
        body: Body<'_>,
        item: Span,
    ) {
        if !self.operators.vacuous_requires || Self::in_spec(&sig.mode) || has_external_body(attrs)
        {
            return;
        }
        let Some(requires) = &sig.spec.requires else {
            return;
        };
        if requires.exprs.exprs.is_empty() {
            return;
        }
        let probe = if Self::in_exec(&sig.mode) {
            "proof { assert(false); }"
        } else {
            "assert(false);"
        };
        // Verus requires `hide(..)` (and a function-level `broadcast use`) to open the body, so the
        // probe goes right after the leading run of such statements, else right after the brace. After
        // leading `reveal(..)`s it also sees what they unfold, and so finds more; when that is more than
        // the solver's limit takes, the probe is asked again before them (`before_reveals`).
        let given = match (&sig.mode, body) {
            (FnMode::ProofAxiom(mode), Body::Block(block)) => {
                self.axiom_probe(mode.axiom_token.span, block)
            }
            (_, Body::Missing(semicolon)) => {
                // What the method returns, never reached behind the assertion.
                let returns = !matches!(sig.output, ReturnType::Default);
                let rest = match (Self::in_exec(&sig.mode), returns) {
                    (true, _) => " ::vstd::pervasive::unreached()",
                    (false, true) => " ::vstd::pervasive::proof_from_false()",
                    (false, false) => "",
                };
                byte_range(self.source, semicolon)
                    .map(|(start, end)| (start, end, format!(" {{ {probe}{rest} }}")))
            }
            _ => None,
        };
        let none = Vec::new();
        let stmts = match body {
            Body::Block(block) => &block.stmts,
            Body::Missing(_) => &none,
        };
        let place = |headers: usize| -> Option<(usize, usize, String)> {
            let Some(last) = headers.checked_sub(1) else {
                let Body::Block(block) = body else {
                    return None;
                };
                let (start, end) = byte_range(self.source, block.brace_token.span.open())?;
                return Some((start, end, format!("{{ {probe}")));
            };
            let (start, end) = byte_range(self.source, stmts[last].span())?;
            Some((start, end, format!("{} {probe}", &self.source[start..end])))
        };
        let headers = stmts.iter().take_while(|s| is_body_header(s)).count();
        let unrevealed = stmts[..headers]
            .iter()
            .take_while(|s| !is_reveal(s))
            .count();
        let Some((start, end, replacement)) = given.or_else(|| place(headers)) else {
            return;
        };
        let clauses = requires.exprs.exprs.len();
        let before = self.mutants.len();
        self.add_range(
            start,
            end,
            crate::model::VACUITY_OPERATOR,
            replacement,
            Some(format!(
                "requires ({clauses} clause{})",
                if clauses == 1 { "" } else { "s" }
            )),
        );
        if self.mutants.len() > before {
            if let (Some(probe), Some(scope)) =
                (self.mutants.last_mut(), byte_range(self.source, item))
            {
                probe.scope = Some(scope);
                if unrevealed < headers {
                    probe.before_reveals = place(unrevealed);
                }
            }
        }
    }

    /// `unreached-branch`: an assertion of `false` at the entry of each branch of the function's body (`branches`).
    /// A branch that says itself that nothing reaches it is counted, and not asked: Verus proves what it says.
    fn discover_branches(
        &mut self,
        attrs: &[verus_syn::Attribute],
        sig: &verus_syn::Signature,
        block: &Block,
        item: Span,
    ) {
        if !self.operators.unreached_branch
            || Self::in_spec(&sig.mode)
            || matches!(sig.mode, FnMode::ProofAxiom(_))
            || has_external_body(attrs)
        {
            return;
        }
        let found = branches::of(self.source, block, !Self::in_exec(&sig.mode));
        let name = self.function.as_deref().unwrap_or("?");
        for label in &found.said {
            eprintln!(
                "branch that says nothing reaches it: {}::{name}: {label}",
                self.relative.display()
            );
        }
        for site in found.asked {
            let before = self.mutants.len();
            self.add_range(
                site.start,
                site.end,
                crate::model::BRANCH_OPERATOR,
                site.replacement,
                Some(site.label),
            );
            if self.mutants.len() > before {
                if let Some(probe) = self.mutants.last_mut() {
                    probe.scope = byte_range(self.source, item);
                    probe.branch = Some(site.branch);
                }
            }
        }
    }

    /// The vacuity probe of an `axiom fn ..;`: the text from `axiom` to the `;`,
    /// as a `proof fn` with the assertion for its body, on the `;`'s own line.
    fn axiom_probe(&self, axiom: Span, block: &Block) -> Option<(usize, usize, String)> {
        let (start, name) = byte_range(self.source, axiom)?;
        let (body, end) = byte_range(self.source, block.brace_token.span.open())?;
        (self.source.get(body..end)? == ";").then(|| {
            let signature = &self.source[name..body];
            (start, end, format!("proof{signature}{{ assert(false); }}"))
        })
    }

    /// `drop-requires` and `drop-ensures`: delete one clause of the function's
    /// contract. Survival means no verified caller needs it (`requires`) or
    /// uses it (`ensures`).
    fn discover_contract(&mut self, sig: &verus_syn::Signature) {
        let spec = &sig.spec;
        if self.operators.drop_requires {
            if let Some(requires) = &spec.requires {
                self.drop_clauses(
                    "drop-requires",
                    requires.token.span(),
                    &requires.exprs.exprs,
                );
            }
        }
        if self.operators.drop_ensures {
            if let Some(ensures) = &spec.ensures {
                self.drop_clauses("drop-ensures", ensures.token.span(), &ensures.exprs.exprs);
            }
        }
    }

    fn drop_clauses(&mut self, operator: &str, keyword: Span, exprs: &Punctuated<Expr, Token![,]>) {
        let count = exprs.len();
        let ranges: Vec<_> = exprs
            .pairs()
            .map(|pair| {
                let expr = byte_range(self.source, pair.value().span())?;
                let comma = pair
                    .punct()
                    .and_then(|comma| byte_range(self.source, comma.span()));
                Some((expr, comma))
            })
            .collect();
        let Some((keyword_start, _)) = byte_range(self.source, keyword) else {
            return;
        };
        for index in 0..count {
            let Some(((start, end), comma)) = ranges[index] else {
                continue;
            };
            // Delete through the next clause's start, so the remaining
            // clauses keep their separators. The last clause leaves its
            // predecessor's comma behind, which Verus accepts as a trailing
            // comma. A sole clause takes its keyword with it.
            let (from, to) = if count == 1 {
                (keyword_start, comma.map_or(end, |(_, comma_end)| comma_end))
            } else if let Some(Some(((next, _), _))) =
                ranges.get(index + 1).map(|r| r.map(|r| (r.0, r.1)))
            {
                (start, next)
            } else {
                (start, comma.map_or(end, |(_, comma_end)| comma_end))
            };
            let text = self.source[start..end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let keyword_name = operator.trim_start_matches("drop-");
            self.add_range(
                from,
                to,
                operator,
                String::new(),
                Some(format!("{keyword_name} {}", truncate(&text, 160))),
            );
        }
    }

    fn is_refusal(&self, block: &Block) -> bool {
        block.stmts.iter().any(|statement| {
            let Stmt::Expr(Expr::Return(returned), _) = statement else {
                return false;
            };
            self.is_refusal_return(returned)
        })
    }

    fn is_refusal_return(&self, returned: &verus_syn::ExprReturn) -> bool {
        let Some((start, end)) = byte_range(self.source, returned.span()) else {
            return false;
        };
        let text: String = self.source[start..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        self.operators.refusal_patterns.iter().any(|pattern| {
            let pattern: String = pattern.chars().filter(|c| !c.is_whitespace()).collect();
            !pattern.is_empty() && text.contains(&pattern)
        })
    }

    /// `dead-refusal`: open a refusal block with `assert(false);`. Survival
    /// means Verus proves the branch unreachable, so its run-time check can
    /// become a proof obligation.
    fn dead_refusal_block(&mut self, block: &Block, label: String) {
        if !self.operators.dead_refusal || !self.is_refusal(block) {
            return;
        }
        let Some((start, end)) = byte_range(self.source, block.brace_token.span.open()) else {
            return;
        };
        self.add_range(
            start,
            end,
            "dead-refusal",
            "{ assert(false);".into(),
            Some(label),
        );
    }

    fn dead_refusal_arm(&mut self, arm: &verus_syn::Arm) {
        let label = format!(
            "match arm `{}`",
            truncate(&span_text(self.source, arm.pat.span()), 80)
        );
        match &*arm.body {
            Expr::Block(block) => self.dead_refusal_block(&block.block, label),
            Expr::Return(returned)
                if self.operators.dead_refusal && self.is_refusal_return(returned) =>
            {
                if let Some((start, end)) = byte_range(self.source, returned.span()) {
                    let original = self.source[start..end].to_string();
                    self.add_range(
                        start,
                        end,
                        "dead-refusal",
                        format!("{{ assert(false); {original} }}"),
                        Some(label),
                    );
                }
            }
            _ => {}
        }
    }

    fn add_condition(&mut self, expr: &Expr) {
        // `if let Some(x) = y` with a constant for its condition leaves `x` unbound. Verus code rarely has one and the
        // `run` campaign counts it as invalid; a draw of few edits judged by slow suites should not spend one on it.
        if self.code != Code::Verified && has_let(expr) {
            return;
        }
        if self.operators.condition_to_true {
            self.add(expr.span(), "condition-to-true", "true".into());
        }
        if self.operators.condition_to_false {
            self.add(expr.span(), "condition-to-false", "false".into());
        }
    }

    fn widen_external_body_visibility(
        &mut self,
        attributes: &[verus_syn::Attribute],
        visibility: &Visibility,
        fn_span: Span,
    ) {
        if !self.operators.external_body_visibility_widening || !has_external_body(attributes) {
            return;
        }
        match visibility {
            Visibility::Public(_) => {}
            Visibility::Restricted(_) => {
                self.add(
                    visibility.span(),
                    "widen-external-body-visibility",
                    "pub".into(),
                );
            }
            Visibility::Inherited => {
                self.add(fn_span, "widen-external-body-visibility", "pub fn".into());
            }
        }
    }
}

impl<'ast> Visit<'ast> for ExecVisitor<'_> {
    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        let external = Code::Plain {
            external_bodies: true,
        };
        if self.code != external || !node.mac.path.is_ident("verus") {
            return visit::visit_item_macro(self, node);
        }
        match verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
            Ok(file) => {
                self.code = Code::ExternalBodies;
                self.visit_file(&file);
                self.code = external;
            }
            Err(error) => self.unread = Some(error.to_string()),
        }
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !self.gated(&node.attrs) {
            let outer = std::mem::replace(&mut self.needs_package, true);
            self.inline.push(gate::module_name(node));
            visit::visit_item_mod(self, node);
            self.inline.pop();
            self.needs_package = outer;
        }
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if !self.gated(&node.attrs) {
            let outer = self.needs_package;
            self.needs_package |= may_derive_a_spec(&node.attrs);
            visit::visit_item_impl(self, node);
            self.needs_package = outer;
        }
    }

    fn visit_item_const(&mut self, node: &'ast verus_syn::ItemConst) {
        if self.code != Code::Verified {
            self.constant(&node.attrs, &node.ident, node.expr.as_deref());
        } else {
            visit::visit_item_const(self, node);
        }
    }

    fn visit_item_static(&mut self, node: &'ast verus_syn::ItemStatic) {
        if self.code != Code::Verified {
            self.constant(&node.attrs, &node.ident, node.expr.as_deref());
        } else {
            visit::visit_item_static(self, node);
        }
    }

    fn visit_impl_item_const(&mut self, node: &'ast verus_syn::ImplItemConst) {
        if self.code != Code::Verified {
            self.constant(&node.attrs, &node.ident, node.expr.as_deref());
        } else {
            visit::visit_impl_item_const(self, node);
        }
    }

    fn visit_local(&mut self, node: &'ast Local) {
        if self.code != Code::Verified && self.gated(&node.attrs) {
            return;
        }
        // `let ghost` / `let tracked` bindings and `Ghost<T>` / `Tracked<T>`
        // values are erased before execution: mutating them tests no
        // executable behavior and is not a meaningful signal.
        if node.ghost.is_some()
            || node.tracked.is_some()
            || is_ghost_pattern(&node.pat)
            || node
                .init
                .as_ref()
                .is_some_and(|init| is_ghost_wrapper(&init.expr))
        {
            return;
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if is_ghost_wrapper(&Expr::Call(node.clone())) {
            return;
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast verus_syn::TraitItemFn) {
        if !self.gated(&node.attrs) && !self.excluded_functions.is_match(node.sig.ident.to_string())
        {
            let previous = self.function.replace(node.sig.ident.to_string());
            self.discover_contract(&node.sig);
            let body = node.default.as_ref().map(Body::Block);
            let body = body.or_else(|| node.semi_token.map(|t| Body::Missing(t.span())));
            if let (Code::Verified, Some(body)) = (self.code, body) {
                self.discover_vacuity(&node.attrs, &node.sig, body, node.span());
            }
            self.function = previous;
        }
        if self.code != Code::Verified {
            // A default body: outside `verus!` it is code like any other.
            if self.plain() && !self.gated(&node.attrs) {
                let previous = self.function.replace(node.sig.ident.to_string());
                visit::visit_trait_item_fn(self, node);
                self.function = previous;
            }
            return;
        }
        visit::visit_trait_item_fn(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if self.gated(&node.attrs) {
            return;
        }
        if !self.excluded_functions.is_match(node.sig.ident.to_string()) {
            let previous = self.function.replace(node.sig.ident.to_string());
            self.discover_contract(&node.sig);
            self.discover_vacuity(
                &node.attrs,
                &node.sig,
                Body::Block(&node.block),
                node.span(),
            );
            self.discover_branches(&node.attrs, &node.sig, &node.block, node.span());
            self.function = previous;
        }
        if !(Self::in_exec(&node.sig.mode)
            || self.operators.mutate_spec_functions && Self::in_spec(&node.sig.mode))
            || self.excluded_functions.is_match(node.sig.ident.to_string())
        {
            return;
        }
        let previous = self.function.replace(node.sig.ident.to_string());
        self.widen_external_body_visibility(&node.attrs, &node.vis, node.sig.fn_token.span());
        let external = has_external_body(&node.attrs);
        if self.operators.external_body_insertion && !external {
            self.add(
                node.sig.fn_token.span(),
                "insert-external-body",
                "#[verifier::external_body]\nfn".into(),
            );
        }
        if self.operators.mutate_contracts {
            visit::visit_signature(self, &node.sig);
        }
        if self.edits_body(&node.attrs) {
            let outer = self.needs_package;
            self.needs_package |= node.sig.constness.is_some() || may_derive_a_spec(&node.attrs);
            visit::visit_block(self, &node.block);
            self.needs_package = outer;
        }
        self.function = previous;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if self.gated(&node.attrs) {
            return;
        }
        if !self.excluded_functions.is_match(node.sig.ident.to_string()) {
            let previous = self.function.replace(node.sig.ident.to_string());
            self.discover_contract(&node.sig);
            self.discover_vacuity(
                &node.attrs,
                &node.sig,
                Body::Block(&node.block),
                node.span(),
            );
            self.discover_branches(&node.attrs, &node.sig, &node.block, node.span());
            self.function = previous;
        }
        if !(Self::in_exec(&node.sig.mode)
            || self.operators.mutate_spec_functions && Self::in_spec(&node.sig.mode))
            || self.excluded_functions.is_match(node.sig.ident.to_string())
        {
            return;
        }
        let previous = self.function.replace(node.sig.ident.to_string());
        self.widen_external_body_visibility(&node.attrs, &node.vis, node.sig.fn_token.span());
        let external = has_external_body(&node.attrs);
        if self.operators.external_body_insertion && !external {
            self.add(
                node.sig.fn_token.span(),
                "insert-external-body",
                "#[verifier::external_body]\nfn".into(),
            );
        }
        if self.operators.mutate_contracts {
            visit::visit_signature(self, &node.sig);
        }
        if self.edits_body(&node.attrs) {
            let outer = self.needs_package;
            self.needs_package |= node.sig.constness.is_some() || may_derive_a_spec(&node.attrs);
            visit::visit_block(self, &node.block);
            self.needs_package = outer;
        }
        self.function = previous;
    }

    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        self.add_condition(&node.cond);
        let condition = truncate(&span_text(self.source, node.cond.span()), 120);
        self.dead_refusal_block(&node.then_branch, format!("if {condition}"));
        if let Some((_, otherwise)) = &node.else_branch {
            if let Expr::Block(block) = &**otherwise {
                self.dead_refusal_block(&block.block, format!("else of if {condition}"));
            }
        }
        visit::visit_expr_if(self, node);
    }

    fn visit_expr_while(&mut self, node: &'ast ExprWhile) {
        self.add_condition(&node.cond);
        // Invariants, decreases, and ensures are spec/proof material attached
        // to an executable loop. The exec campaign mutates only the condition
        // and executable body.
        self.visit_expr(&node.cond);
        self.visit_block(&node.body);
    }

    fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
        match &node.op {
            BinOp::And(_) | BinOp::Or(_) if self.operators.logical_clause_deletion => {
                if let Some((start, end)) = byte_range(self.source, node.left.span()) {
                    self.add(
                        node.span(),
                        "delete-right-logical-clause",
                        self.source[start..end].into(),
                    );
                }
                if let Some((start, end)) = byte_range(self.source, node.right.span()) {
                    self.add(
                        node.span(),
                        "delete-left-logical-clause",
                        self.source[start..end].into(),
                    );
                }
            }
            _ => {}
        }
        if self.operators.relational_replacement {
            let replacement = match &node.op {
                BinOp::Lt(_) => Some("<="),
                BinOp::Le(_) => Some("<"),
                BinOp::Gt(_) => Some(">="),
                BinOp::Ge(_) => Some(">"),
                BinOp::Eq(_) => Some("!="),
                BinOp::Ne(_) => Some("=="),
                _ => None,
            };
            if let Some(replacement) = replacement {
                self.add(
                    node.op.span(),
                    "replace-relational-operator",
                    replacement.into(),
                );
            }
        }
        if self.operators.arithmetic_replacement {
            let replacement = match &node.op {
                BinOp::Add(_) => Some("-"),
                BinOp::Sub(_) => Some("+"),
                BinOp::AddAssign(_) => Some("-="),
                BinOp::SubAssign(_) => Some("+="),
                _ => None,
            };
            if let Some(replacement) = replacement {
                self.add(
                    node.op.span(),
                    "replace-arithmetic-operator",
                    replacement.into(),
                );
            }
        }
        visit::visit_expr_binary(self, node);
    }

    fn visit_expr_lit(&mut self, node: &'ast ExprLit) {
        match &node.lit {
            Lit::Bool(value) if self.operators.boolean_literal_replacement => {
                self.add(
                    node.span(),
                    "replace-boolean-literal",
                    (!value.value).to_string(),
                );
            }
            Lit::Int(value) if self.operators.integer_literal_replacement => {
                let digits = value.base10_digits();
                let replacement = if digits == "0" { "1" } else { "0" };
                self.add(
                    node.span(),
                    "replace-integer-literal",
                    format!("{replacement}{}", value.suffix()),
                );
            }
            _ => {}
        }
        visit::visit_expr_lit(self, node);
    }

    fn visit_stmt(&mut self, node: &'ast Stmt) {
        if self.operators.statement_deletion {
            // Only statements terminated by `;` are deleted: the replacement
            // keeps the terminator so the result is again a statement. A tail
            // expression carries the block's value and cannot become `()`.
            if let Stmt::Expr(expression, Some(_)) = node {
                if matches!(
                    expression,
                    Expr::Call(_) | Expr::MethodCall(_) | Expr::Assign(_)
                ) {
                    self.add(node.span(), "delete-executable-statement", "();".into());
                }
            }
        }
        visit::visit_stmt(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast ExprStruct) {
        if self.operators.struct_field_value_substitution && node.fields.len() > 1 {
            for (index, field) in node.fields.iter().enumerate() {
                let other = &node.fields[(index + 1) % node.fields.len()];
                // Without type information a swap is only known to type-check
                // when both values have a syntactically evident, equal type.
                // Shorthand fields (`S { a, b }`) are skipped: the swapped
                // text would name the same field twice.
                if field.colon_token.is_none()
                    || other.colon_token.is_none()
                    || !evidently_same_type(&field.expr, &other.expr, self.source)
                {
                    continue;
                }
                if let Some((start, end)) = byte_range(self.source, other.expr.span()) {
                    self.add(
                        field.expr.span(),
                        "substitute-struct-field-value",
                        self.source[start..end].into(),
                    );
                }
            }
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        for arm in &node.arms {
            self.dead_refusal_arm(arm);
        }
        if self.operators.match_arm_body_substitution && node.arms.len() > 1 {
            for (index, arm) in node.arms.iter().enumerate() {
                let next = &node.arms[(index + 1) % node.arms.len()];
                let replacement = &next.body;
                // A body that names its own arm's bindings (`Some(x) => x`)
                // does not compile in an arm that does not bind them.
                let needed = pattern_bindings(&next.pat);
                let available = pattern_bindings(&arm.pat);
                let body = span_text(self.source, replacement.span());
                if identifiers(&body).any(|name| needed.contains(name) && !available.contains(name))
                {
                    continue;
                }
                if let Some((start, end)) = byte_range(self.source, replacement.span()) {
                    let text = &self.source[start..end];
                    // An arm whose body is a block needs no comma after it; any other body does.
                    let bare = arm.comma.is_none()
                        && index + 1 < node.arms.len()
                        && !matches!(**replacement, Expr::Block(_));
                    self.add(
                        arm.body.span(),
                        "substitute-match-arm-body",
                        if bare {
                            format!("{{ {text} }}")
                        } else {
                            text.into()
                        },
                    );
                }
            }
        }
        visit::visit_expr_match(self, node);
    }

    fn visit_expr_unary(&mut self, node: &'ast ExprUnary) {
        if matches!(
            node.op,
            UnOp::Proof(_) | UnOp::Forall(_) | UnOp::Exists(_) | UnOp::Choose(_)
        ) {
            return;
        }
        visit::visit_expr_unary(self, node);
    }

    fn visit_expr_closure(&mut self, node: &'ast ExprClosure) {
        if node.proof_fn.is_none() {
            self.visit_expr(&node.body);
        }
    }

    fn visit_assert(&mut self, _node: &'ast Assert) {}

    fn visit_assert_forall(&mut self, _node: &'ast AssertForall) {}

    fn visit_assume(&mut self, _node: &'ast Assume) {}

    fn visit_reveal_hide(&mut self, _node: &'ast RevealHide) {}

    /// Other macro bodies are opaque token trees, except the executable
    /// invariant-opening macros: their block runs in exec mode and usually
    /// holds an object's atomic linearization point, so it is mutated like any
    /// other exec block. The `*_in_proof` variants only occur in proof code,
    /// which is never visited.
    fn visit_macro(&mut self, node: &'ast verus_syn::Macro) {
        if self.function.is_some() && is_exec_invariant_macro(&node.path) {
            if let Some(block) = invariant_macro_block(&node.tokens) {
                self.visit_block(&block);
            }
        }
    }
}

/// `open_atomic_invariant!` and `open_local_invariant!`, under any path prefix.
fn is_exec_invariant_macro(path: &verus_syn::Path) -> bool {
    path.segments.last().is_some_and(|segment| {
        segment.ident == "open_atomic_invariant" || segment.ident == "open_local_invariant"
    })
}

/// The block of an invariant-opening macro, `[credit =>] inv => binding => { .. }`:
/// the token trees after the last top-level `=>`. The tokens keep their source
/// spans, so mutants inside map back to the file.
fn invariant_macro_block(tokens: &proc_macro2::TokenStream) -> Option<Block> {
    use proc_macro2::{Spacing, TokenTree};
    let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
    let arrow = trees.windows(2).rposition(|pair| {
        matches!(&pair[0], TokenTree::Punct(p) if p.as_char() == '=' && p.spacing() == Spacing::Joint)
            && matches!(&pair[1], TokenTree::Punct(p) if p.as_char() == '>')
    })?;
    let body: proc_macro2::TokenStream = trees[arrow + 2..].iter().cloned().collect();
    verus_syn::parse2::<Block>(body).ok()
}

/// True when two expressions have the same type by syntax alone: literals of
/// one kind and suffix, or `as` casts to the same type.
fn evidently_same_type(left: &Expr, right: &Expr, source: &str) -> bool {
    fn literal_kind(expression: &Expr) -> Option<String> {
        let Expr::Lit(literal) = expression else {
            return None;
        };
        Some(match &literal.lit {
            Lit::Int(value) => format!("int:{}", value.suffix()),
            Lit::Float(value) => format!("float:{}", value.suffix()),
            Lit::Bool(_) => "bool".into(),
            Lit::Str(_) => "str".into(),
            Lit::Char(_) => "char".into(),
            _ => return None,
        })
    }
    fn cast_type(expression: &Expr, source: &str) -> Option<String> {
        let Expr::Cast(cast) = expression else {
            return None;
        };
        let (start, end) = byte_range(source, cast.ty.span())?;
        Some(source[start..end].split_whitespace().collect())
    }
    if let (Some(a), Some(b)) = (literal_kind(left), literal_kind(right)) {
        return a == b;
    }
    matches!((cast_type(left, source), cast_type(right, source)), (Some(a), Some(b)) if a == b)
}

/// `let` in a condition, alone or in a chain of `&&`.
fn has_let(condition: &Expr) -> bool {
    match condition {
        Expr::Let(_) => true,
        Expr::Binary(binary) => has_let(&binary.left) || has_let(&binary.right),
        _ => false,
    }
}

/// Names a match pattern binds. Capitalized identifiers are taken for unit
/// variants and constants (`None`, `MAX`), as rustc's lint convention has it.
fn pattern_bindings(pattern: &Pat) -> BTreeSet<String> {
    struct Bindings(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Bindings {
        fn visit_pat_ident(&mut self, node: &'ast verus_syn::PatIdent) {
            let name = node.ident.to_string();
            if !name.starts_with(|c: char| c.is_uppercase()) {
                self.0.insert(name);
            }
            visit::visit_pat_ident(self, node);
        }
    }
    let mut bindings = Bindings(BTreeSet::new());
    bindings.visit_pat(pattern);
    bindings.0
}

/// Identifier-like words of a source text.
fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with(|c: char| c.is_alphabetic() || c == '_'))
}

/// `Ghost(..)` and `Tracked(..)` constructor calls.
fn is_ghost_wrapper(expression: &Expr) -> bool {
    let Expr::Call(call) = expression else {
        return false;
    };
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    path.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "Ghost" || segment.ident == "Tracked")
}

/// A `let x: Ghost<T>` or `let x: Tracked<T>` pattern.
fn is_ghost_pattern(pattern: &Pat) -> bool {
    let Pat::Type(typed) = pattern else {
        return false;
    };
    let Type::Path(path) = &*typed.ty else {
        return false;
    };
    path.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "Ghost" || segment.ident == "Tracked")
}

/// Whether an attribute may turn an exec body into something other modules
/// see, as `vstd::contrib::auto_spec` does: any attribute but the compiler's,
/// a tool's lints and Verus's own `verifier` ones that do not.
fn may_derive_a_spec(attributes: &[verus_syn::Attribute]) -> bool {
    const PLAIN: &[&str] = &[
        "allow",
        "cfg",
        "cold",
        "deny",
        "deprecated",
        "doc",
        "expect",
        "forbid",
        "inline",
        "must_use",
        "track_caller",
        "warn",
    ];
    const VERIFIER: &[&str] = &[
        "exec_allows_no_decreases_clause",
        "external_body",
        "loop_isolation",
        "rlimit",
        "spinoff_prover",
        "when_used_as_spec",
    ];
    attributes.iter().any(|attribute| {
        let names: Vec<_> = attribute
            .path()
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        match names.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [name] => !PLAIN.contains(&name),
            ["verifier", name] => !VERIFIER.contains(&name),
            _ => true,
        }
    })
}

/// True when the item is compiled only under `cfg(test)` or a Cargo feature,
/// so the default build never verifies it and a mutant there could only
/// survive vacuously. `not(..)` is treated as ungated and `any(..)` is gated
/// only when every alternative is.
fn is_cfg_gated(attributes: &[verus_syn::Attribute]) -> bool {
    gating(attributes).is_some()
}

/// The first `cfg` of `attributes` that `is_cfg_gated` goes by.
fn gating(attributes: &[verus_syn::Attribute]) -> Option<&verus_syn::Attribute> {
    attributes.iter().find(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|args| args.iter().any(meta_requires_test_or_feature))
    })
}

/// How many functions with a `requires` discovery leaves out, by the outermost
/// `cfg` over them: one that names a Cargo feature, else `cfg(test)`.
#[derive(Default)]
struct LeftOut {
    under: Option<bool>,
    test: usize,
    feature: usize,
}

impl LeftOut {
    /// Adds the functions of `file`. One that does not parse is named by `discover_file`.
    fn add(&mut self, file: &Path) -> Result<()> {
        let source = fs::read_to_string(file)?;
        if source.contains("requires") && source.contains("cfg(") {
            if let Ok(syntax) = gate::parse(&source) {
                self.visit_file(&syntax);
            }
        }
        Ok(())
    }

    fn within(&mut self, attributes: &[verus_syn::Attribute], visit: impl FnOnce(&mut Self)) {
        let outer = self.under;
        if let (None, Some(cfg)) = (outer, gating(attributes)) {
            let names_feature = matches!(&cfg.meta, Meta::List(list) if words(&list.tokens).any(|word| word == "feature"));
            self.under = Some(names_feature);
        }
        visit(self);
        self.under = outer;
    }

    fn count(&mut self, sig: &verus_syn::Signature) {
        if sig.spec.requires.is_some() {
            match self.under {
                Some(true) => self.feature += 1,
                Some(false) => self.test += 1,
                None => {}
            }
        }
    }
}

/// The identifiers in `tokens`, in groups too.
fn words(tokens: &proc_macro2::TokenStream) -> impl Iterator<Item = String> {
    let mut found = Vec::new();
    let mut open = vec![tokens.clone()];
    while let Some(tokens) = open.pop() {
        for tree in tokens {
            match tree {
                proc_macro2::TokenTree::Ident(word) => found.push(word.to_string()),
                proc_macro2::TokenTree::Group(group) => open.push(group.stream()),
                _ => {}
            }
        }
    }
    found.into_iter()
}

impl<'ast> Visit<'ast> for LeftOut {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        self.within(&node.attrs, |s| visit::visit_item_mod(s, node));
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        self.within(&node.attrs, |s| visit::visit_item_impl(s, node));
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        self.within(&node.attrs, |s| s.count(&node.sig));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        self.within(&node.attrs, |s| s.count(&node.sig));
    }

    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        let name = node.mac.path.segments.last();
        if name.is_some_and(|segment| segment.ident == "verus") {
            if let Ok(file) = verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
                self.within(&node.attrs, |s| s.visit_file(&file));
            }
        }
    }
}

fn meta_requires_test_or_feature(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::NameValue(pair) => pair.path.is_ident("feature"),
        Meta::List(list) => {
            let nested = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
            let Ok(nested) = nested else {
                return false;
            };
            if list.path.is_ident("all") {
                nested.iter().any(meta_requires_test_or_feature)
            } else if list.path.is_ident("any") {
                !nested.is_empty() && nested.iter().all(meta_requires_test_or_feature)
            } else {
                false
            }
        }
    }
}

/// A statement Verus requires at the start of a function body: `hide(..)`,
/// `reveal(..)` (allowed anywhere, so a leading one may stay before the probe)
/// and a function-level `broadcast use`.
fn is_body_header(statement: &Stmt) -> bool {
    matches!(
        statement,
        Stmt::Expr(Expr::RevealHide(_), _) | Stmt::Item(verus_syn::Item::BroadcastUse(_))
    )
}

fn is_reveal(statement: &Stmt) -> bool {
    matches!(statement, Stmt::Expr(Expr::RevealHide(r), _) if r.hide_token.is_none())
}

fn has_external_body(attributes: &[verus_syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute
            .path()
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "external_body")
    })
}

fn span_text(source: &str, span: Span) -> String {
    byte_range(source, span)
        .map(|(start, end)| {
            source[start..end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        let cut: String = text.chars().take(limit).collect();
        format!("{cut}...")
    }
}

fn byte_range(source: &str, span: Span) -> Option<(usize, usize)> {
    let start = byte_offset(source, span.start())?;
    let end = byte_offset(source, span.end())?;
    (start <= end).then_some((start, end))
}

fn byte_offset(source: &str, location: LineColumn) -> Option<usize> {
    if location.line == 0 {
        return None;
    }
    let line_start = if location.line == 1 {
        0
    } else {
        source.match_indices('\n').nth(location.line - 2)?.0 + 1
    };
    let offset = line_start.checked_add(location.column)?;
    source.is_char_boundary(offset).then_some(offset)
}

/// A function of a source file: its name, `Type::name` for a method of an
/// `impl Type` (or of a trait), the lines its item spans (1-based) and its
/// byte range, and whether a `#[cfg]` attribute on it or on an enclosing
/// `impl`, `trait` or `mod` decides if it is compiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnSpan {
    pub name: String,
    pub qualified: Option<String>,
    pub start: usize,
    pub end: usize,
    pub bytes: (usize, usize),
    pub cfg: bool,
    /// The byte range of its body, braces included, when its own proof alone reads it. `None`: it has no body, or others may read it: a
    /// spec function's, a `const fn`'s, one whose type is `impl ..`, which the body decides, and one with an attribute that is not [`QUIET`], on it or around it.
    pub own_body: Option<(usize, usize)>,
}

/// The byte ranges, attributes included, of every item, statement, expression, match arm, field and parameter of
/// `source` that starts with an attribute, `verus!` bodies too; one of a comma-separated list ends after its comma.
/// `Err`: why the file does not parse.
pub fn attributed(source: &str) -> Result<Vec<(usize, usize)>, String> {
    let syntax = verus_syn::parse_file(source)
        .map_err(|_| parse_error(source).unwrap_or_else(|| "it does not parse".into()))?;
    let lines = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut nodes = Nodes {
        source,
        lines,
        found: std::collections::BTreeSet::new(),
    };
    nodes.visit_file(&syntax);
    Ok(nodes.found.into_iter().collect())
}

struct Nodes<'s> {
    source: &'s str,
    /// Where each line starts.
    lines: Vec<usize>,
    found: std::collections::BTreeSet<(usize, usize)>,
}

impl Nodes<'_> {
    /// `column` counts characters.
    fn offset(&self, at: LineColumn) -> Option<usize> {
        let start = *self.lines.get(at.line.checked_sub(1)?)?;
        let line = &self.source[start..];
        line.char_indices()
            .nth(at.column)
            .map(|(byte, _)| start + byte)
            .or_else(|| (line.chars().count() == at.column).then_some(self.source.len()))
    }

    fn add(&mut self, span: Span, listed: bool) {
        let (Some(start), Some(mut end)) = (self.offset(span.start()), self.offset(span.end()))
        else {
            return;
        };
        let text = &self.source[start..];
        if !["#", "/"].iter().any(|first| text.starts_with(first)) {
            return;
        }
        if listed {
            let rest = &self.source[end..];
            if rest.trim_start().starts_with(',') {
                end += rest.len() - rest.trim_start().len() + 1;
            }
        }
        self.found.insert((start, end));
    }
}

impl<'ast> Visit<'ast> for Nodes<'_> {
    fn visit_item(&mut self, node: &'ast verus_syn::Item) {
        self.add(node.span(), false);
        visit::visit_item(self, node);
    }
    fn visit_impl_item(&mut self, node: &'ast verus_syn::ImplItem) {
        self.add(node.span(), false);
        visit::visit_impl_item(self, node);
    }
    fn visit_trait_item(&mut self, node: &'ast verus_syn::TraitItem) {
        self.add(node.span(), false);
        visit::visit_trait_item(self, node);
    }
    fn visit_stmt(&mut self, node: &'ast verus_syn::Stmt) {
        self.add(node.span(), false);
        visit::visit_stmt(self, node);
    }
    fn visit_expr(&mut self, node: &'ast verus_syn::Expr) {
        self.add(node.span(), true);
        visit::visit_expr(self, node);
    }
    fn visit_arm(&mut self, node: &'ast verus_syn::Arm) {
        self.add(node.span(), true);
        visit::visit_arm(self, node);
    }
    fn visit_field_value(&mut self, node: &'ast verus_syn::FieldValue) {
        self.add(node.span(), true);
        visit::visit_field_value(self, node);
    }
    fn visit_field(&mut self, node: &'ast verus_syn::Field) {
        self.add(node.span(), true);
        visit::visit_field(self, node);
    }
    fn visit_field_pat(&mut self, node: &'ast verus_syn::FieldPat) {
        self.add(node.span(), true);
        visit::visit_field_pat(self, node);
    }
    fn visit_variant(&mut self, node: &'ast verus_syn::Variant) {
        self.add(node.span(), true);
        visit::visit_variant(self, node);
    }
    fn visit_fn_arg(&mut self, node: &'ast verus_syn::FnArg) {
        self.add(node.span(), true);
        visit::visit_fn_arg(self, node);
    }
    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        if is_verus_macro(&node.mac.path) {
            if let Ok(file) = verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
                self.visit_file(&file);
            }
        }
    }
    fn visit_stmt_macro(&mut self, node: &'ast verus_syn::StmtMacro) {
        if is_verus_macro(&node.mac.path) {
            if let Ok(file) = verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
                self.visit_file(&file);
            }
        }
    }
}

/// True when `attributes` hold a `#[cfg(..)]`.
fn has_cfg(attributes: &[verus_syn::Attribute]) -> bool {
    attributes
        .iter()
        .any(|attribute| attribute.path().is_ident("cfg"))
}

/// Why `source` does not parse, as `line L, column C: message`; `None` when
/// it parses.
pub fn parse_error(source: &str) -> Option<String> {
    verus_syn::parse_file(source).err().map(|error| {
        let at = error.span().start();
        format!("line {}, column {}: {error}", at.line, at.column + 1)
    })
}

/// [`functions`] of a text that is asked for again and again, such as a source file that many controls edit: parsed once
/// and kept as long as the process runs.
pub fn functions_kept(source: &str) -> Option<Arc<Vec<FnSpan>>> {
    type Kept = HashMap<String, Option<Arc<Vec<FnSpan>>>>;
    static KEPT: LazyLock<Mutex<Kept>> = LazyLock::new(Mutex::default);
    let kept = || KEPT.lock().expect("a parse panicked");
    if let Some(known) = kept().get(source) {
        return known.clone();
    }
    // Two threads may parse one text side by side; both read the same.
    let found = functions(source).map(Arc::new);
    kept().insert(source.to_owned(), found.clone());
    found
}

/// Every function of `source`, free functions, impl and trait methods,
/// nested functions and those inside `verus!` blocks (item or statement), in
/// source order; `None` when the file does not parse.
pub fn functions(source: &str) -> Option<Vec<FnSpan>> {
    let syntax = verus_syn::parse_file(source).ok()?;
    let mut collector = FnCollector {
        source,
        owner: None,
        in_cfg: false,
        in_spoken: false,
        found: Vec::new(),
    };
    collector.visit_file(&syntax);
    Some(collector.found)
}

/// What the body of one function can reach beyond itself, by its text.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// Each callee, method with its receiver, path that stands for a value, and macro with its arguments.
    pub named: BTreeSet<String>,
    /// The items inside the body, in their order: an `impl` or a `use` there is nobody's own.
    pub items: Vec<String>,
}

/// The [`Reach`] of the function whose item is `item`; `None` when it is no function that parses by itself.
pub fn reach(item: &str) -> Option<Reach> {
    let mut reader = ReachReader {
        source: item,
        found: Reach::default(),
    };
    let block = if let Ok(node) = verus_syn::parse_str::<ItemFn>(item) {
        *node.block
    } else if let Ok(node) = verus_syn::parse_str::<ImplItemFn>(item) {
        node.block
    } else {
        verus_syn::parse_str::<verus_syn::TraitItemFn>(item)
            .ok()?
            .default?
    };
    reader.visit_block(&block);
    Some(reader.found)
}

struct ReachReader<'s> {
    source: &'s str,
    found: Reach,
}

impl ReachReader<'_> {
    /// The text at `span`, whatever its white space.
    fn text(&self, span: Span) -> String {
        let text = byte_range(self.source, span).map_or("", |(from, to)| &self.source[from..to]);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

impl<'ast> Visit<'ast> for ReachReader<'_> {
    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        let callee = self.text(node.func.span());
        self.found.named.insert(format!("{callee}(..)"));
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast verus_syn::ExprMethodCall) {
        let receiver = self.text(node.receiver.span());
        self.found
            .named
            .insert(format!("{receiver}.{}(..)", node.method));
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast verus_syn::ExprPath) {
        let path = self.text(node.span());
        self.found.named.insert(path);
    }

    fn visit_macro(&mut self, node: &'ast verus_syn::Macro) {
        let call = self.text(node.span());
        self.found.named.insert(format!("{call} (macro)"));
    }

    fn visit_item(&mut self, node: &'ast verus_syn::Item) {
        let item = self.text(node.span());
        self.found.items.push(item);
    }
}

/// Attributes that say nothing about what other proofs read of a function: any other may make the body its contract (`auto_spec`) or give the function
/// another part (`external_fn_specification`, `via_fn`).
const QUIET: &[&str] = &[
    "allow",
    "cfg",
    "cold",
    "doc",
    "expect",
    "inline",
    "must_use",
    "track_caller",
    "verifier::exec_allows_no_decreases_clause",
    "verifier::loop_isolation",
    "verifier::rlimit",
    "verifier::spinoff_prover",
    "warn",
];

fn speaks(attributes: &[verus_syn::Attribute]) -> bool {
    let quiet = |attribute: &verus_syn::Attribute| {
        let path = attribute.path().segments.iter();
        let path: Vec<String> = path.map(|segment| segment.ident.to_string()).collect();
        QUIET.contains(&path.join("::").as_str())
    };
    !attributes.iter().all(quiet)
}

struct FnCollector<'s> {
    source: &'s str,
    /// The type of the `impl` or the name of the trait being visited.
    owner: Option<String>,
    /// Inside an `impl`, `trait` or `mod` with a `#[cfg]` attribute.
    in_cfg: bool,
    /// Inside an `impl`, `trait` or `mod` with an attribute that is not [`QUIET`].
    in_spoken: bool,
    found: Vec<FnSpan>,
}

impl FnCollector<'_> {
    fn push(
        &mut self,
        span: Span,
        sig: &Signature,
        body: Option<&Block>,
        method: bool,
        attributes: &[verus_syn::Attribute],
    ) {
        let name = sig.ident.to_string();
        let qualified = method
            .then(|| self.owner.as_ref().map(|owner| format!("{owner}::{name}")))
            .flatten();
        self.found.push(FnSpan {
            name,
            qualified,
            start: span.start().line,
            end: span.end().line,
            bytes: byte_range(self.source, span).unwrap_or((0, 0)),
            cfg: has_cfg(attributes) || self.in_cfg,
            own_body: body
                .filter(|_| !(self.in_spoken || speaks(attributes)))
                .and_then(|body| self.own_body(sig, body)),
        });
    }

    fn own_body(&self, sig: &Signature, body: &Block) -> Option<(usize, usize)> {
        let shown = |span: Span| byte_range(self.source, span);
        let read = match &sig.output {
            ReturnType::Type(_, _, _, ty) => {
                let text = shown(ty.span()).map_or("impl", |(from, to)| &self.source[from..to]);
                text.split(|c: char| c != '_' && !c.is_alphanumeric())
                    .any(|word| word == "impl")
            }
            ReturnType::Default => false,
        };
        let spec = matches!(sig.mode, FnMode::Spec(_) | FnMode::SpecChecked(_));
        let private = !(read || spec || sig.constness.is_some() || sig.asyncness.is_some());
        private.then(|| shown(body.span())).flatten()
    }

    /// Visits an item's body with `in_cfg` also set when the item has a `#[cfg]`, and `in_spoken` when it has an attribute that is not [`QUIET`].
    fn with_cfg(&mut self, attributes: &[verus_syn::Attribute], body: impl FnOnce(&mut Self)) {
        let outer = (self.in_cfg, self.in_spoken);
        self.in_cfg |= has_cfg(attributes);
        self.in_spoken |= speaks(attributes);
        body(self);
        (self.in_cfg, self.in_spoken) = outer;
    }

    fn visit_verus_tokens(&mut self, tokens: &proc_macro2::TokenStream) -> bool {
        match verus_syn::parse2::<verus_syn::File>(tokens.clone()) {
            Ok(file) => {
                self.visit_file(&file);
                true
            }
            Err(_) => false,
        }
    }
}

fn is_verus_macro(path: &verus_syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| segment.ident == "verus")
}

impl<'ast> Visit<'ast> for FnCollector<'_> {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let owner = self.owner.take();
        self.push(
            node.span(),
            &node.sig,
            Some(&node.block),
            false,
            &node.attrs,
        );
        self.with_cfg(&node.attrs, |s| visit::visit_item_fn(s, node));
        self.owner = owner;
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        let ty = match &*node.self_ty {
            Type::Path(path) => path
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string()),
            _ => None,
        };
        let owner = std::mem::replace(&mut self.owner, ty);
        self.with_cfg(&node.attrs, |s| visit::visit_item_impl(s, node));
        self.owner = owner;
    }

    fn visit_item_trait(&mut self, node: &'ast verus_syn::ItemTrait) {
        let owner = self.owner.replace(node.ident.to_string());
        self.with_cfg(&node.attrs, |s| visit::visit_item_trait(s, node));
        self.owner = owner;
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        self.with_cfg(&node.attrs, |s| visit::visit_item_mod(s, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        self.push(node.span(), &node.sig, Some(&node.block), true, &node.attrs);
        self.with_cfg(&node.attrs, |s| visit::visit_impl_item_fn(s, node));
    }

    fn visit_trait_item_fn(&mut self, node: &'ast verus_syn::TraitItemFn) {
        self.push(
            node.span(),
            &node.sig,
            node.default.as_ref(),
            true,
            &node.attrs,
        );
        self.with_cfg(&node.attrs, |s| visit::visit_trait_item_fn(s, node));
    }

    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        if !(is_verus_macro(&node.mac.path) && self.visit_verus_tokens(&node.mac.tokens)) {
            visit::visit_item_macro(self, node);
        }
    }

    fn visit_stmt_macro(&mut self, node: &'ast verus_syn::StmtMacro) {
        if !(is_verus_macro(&node.mac.path) && self.visit_verus_tokens(&node.mac.tokens)) {
            visit::visit_stmt_macro(self, node);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_globs, byte_offset, discover_file, functions};
    use crate::cargo::WorkspacePackage;
    use crate::config::OperatorsConfig;
    use crate::model::Mutant;
    use proc_macro2::LineColumn;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn functions_are_found_with_their_owner_inside_and_outside_verus() {
        let source = "verus! {\nfn free() {}\nimpl A {\n    fn new() {}\n}\nimpl B {\n    fn new() {}\n}\ntrait T {\n    fn dflt() {}\n}\n}\nfn outer() {\n    fn inner() {}\n}\n";
        let fns = functions(source).unwrap();
        let named: Vec<_> = fns
            .iter()
            .map(|f| (f.name.as_str(), f.qualified.as_deref(), f.start))
            .collect();
        assert_eq!(
            named,
            [
                ("free", None, 2),
                ("new", Some("A::new"), 4),
                ("new", Some("B::new"), 7),
                ("dflt", Some("T::dflt"), 10),
                ("outer", None, 13),
                ("inner", None, 14),
            ]
        );
        assert_eq!(
            functions("fn broken( {"),
            None,
            "a file that does not parse"
        );
    }

    #[test]
    fn line_columns_map_to_bytes() {
        let source = "one\ntwo\nthree";
        assert_eq!(
            byte_offset(source, LineColumn { line: 1, column: 1 }),
            Some(1)
        );
        assert_eq!(
            byte_offset(source, LineColumn { line: 2, column: 2 }),
            Some(6)
        );
    }

    #[test]
    fn automatic_discovery_mutates_exec_bodies_not_specs_or_proofs() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("src")).unwrap();
        fs::write(
            directory.path().join("src/lib.rs"),
            r#"
use vstd::prelude::*;
verus! {
spec fn model(x: int) -> bool { x < 10 }
proof fn lemma(x: int) { assert(x < 20); }
#[verifier::external_body]
pub(crate) fn foreign(x: i32) -> i32 { x }
fn ignored(x: i32) -> bool { x < 100 }
fn check(x: i32) -> bool
    requires x < 30,
{
    let y = match x { 0 => 1, _ => 2 };
    if x < 5 { y == 0 } else { false }
}
}
"#,
        )
        .unwrap();
        let package = WorkspacePackage {
            name: "fixture".into(),
            root: directory.path().to_path_buf(),
            source_roots: vec![directory.path().join("src")],
            is_verus: true,
            dependencies: Vec::new(),
            features: Default::default(),
            library: None,
        };
        let mut mutants = Vec::new();
        discover_file(
            directory.path(),
            &package,
            &PathBuf::from("src/lib.rs"),
            &OperatorsConfig::default(),
            &Default::default(),
            &build_globs(&[]).unwrap(),
            &mut mutants,
        )
        .unwrap();
        assert!(!mutants.is_empty());
        assert!(mutants
            .iter()
            .all(|mutant| matches!(mutant.function.as_deref(), Some("check" | "ignored"))));
        assert!(mutants.iter().all(|mutant| mutant.start > 100));
        let operators: BTreeSet<_> = mutants
            .iter()
            .map(|mutant| mutant.operator.as_str())
            .collect();
        assert!(operators.contains("replace-integer-literal"));
        assert!(operators.contains("replace-boolean-literal"));
        assert!(operators.contains("substitute-match-arm-body"));
        let executable_relations = mutants
            .iter()
            .filter(|mutant| {
                mutant.function.as_deref() == Some("check")
                    && mutant.operator == "replace-relational-operator"
            })
            .count();

        let assurance = OperatorsConfig {
            mutate_contracts: true,
            mutate_spec_functions: true,
            external_body_visibility_widening: true,
            ..OperatorsConfig::default()
        };
        let mut assurance_mutants = Vec::new();
        discover_file(
            directory.path(),
            &package,
            &PathBuf::from("src/lib.rs"),
            &assurance,
            &Default::default(),
            &build_globs(&[]).unwrap(),
            &mut assurance_mutants,
        )
        .unwrap();
        assert!(assurance_mutants
            .iter()
            .any(|mutant| mutant.function.as_deref() == Some("model")));
        assert!(assurance_mutants.iter().any(|mutant| {
            mutant.function.as_deref() == Some("foreign")
                && mutant.operator == "widen-external-body-visibility"
                && mutant.original == "pub(crate)"
                && mutant.replacement == "pub"
        }));
        assert!(assurance_mutants.iter().all(|mutant| {
            mutant.function.as_deref() != Some("foreign")
                || mutant.operator == "widen-external-body-visibility"
        }));
        assert!(
            assurance_mutants
                .iter()
                .filter(|mutant| {
                    mutant.function.as_deref() == Some("check")
                        && mutant.operator == "replace-relational-operator"
                })
                .count()
                > executable_relations
        );

        let mut excluded = Vec::new();
        discover_file(
            directory.path(),
            &package,
            &PathBuf::from("src/lib.rs"),
            &OperatorsConfig::default(),
            &Default::default(),
            &build_globs(&["check".into(), "ignored".into()]).unwrap(),
            &mut excluded,
        )
        .unwrap();
        assert!(excluded.is_empty());
    }

    /// Discovers mutants in one `verus!` source string with the given operators.
    pub(super) fn discover_source(source: &str, operators: &OperatorsConfig) -> Vec<Mutant> {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("src")).unwrap();
        fs::write(directory.path().join("src/lib.rs"), source).unwrap();
        let package = WorkspacePackage {
            name: "fixture".into(),
            root: directory.path().to_path_buf(),
            source_roots: vec![directory.path().join("src")],
            is_verus: true,
            dependencies: Vec::new(),
            features: Default::default(),
            library: None,
        };
        let mut mutants = Vec::new();
        discover_file(
            directory.path(),
            &package,
            &PathBuf::from("src/lib.rs"),
            operators,
            &Default::default(),
            &build_globs(&[]).unwrap(),
            &mut mutants,
        )
        .unwrap();
        mutants
    }

    /// The source text after applying one mutant.
    pub(super) fn apply_to(source: &str, mutant: &Mutant) -> String {
        format!(
            "{}{}{}",
            &source[..mutant.start],
            mutant.replacement,
            &source[mutant.end..]
        )
    }

    #[test]
    fn statement_deletion_keeps_the_terminator() {
        let source = "verus! {\nfn f(v: &mut Vec<u8>) {\n    v.push(1);\n    v.push(2)\n}\n}\n";
        let mutants = discover_source(source, &OperatorsConfig::default());
        let deletions: Vec<_> = mutants
            .iter()
            .filter(|m| m.operator == "delete-executable-statement")
            .collect();
        // The tail expression `v.push(2)` has no `;` and is not deleted.
        assert_eq!(deletions.len(), 1);
        assert_eq!(deletions[0].replacement, "();");
        let mutated = apply_to(source, deletions[0]);
        let file: verus_syn::File = verus_syn::parse_file(&mutated).expect("mutant parses");
        let _ = file;
        assert!(mutated.contains("();\n    v.push(2)"));
    }

    #[test]
    fn struct_field_substitution_requires_evidently_equal_types() {
        let source = r#"verus! {
struct P { a: u32, b: u32, c: bool, d: usize }
fn f(x: u32, y: bool, n: u64) -> P {
    let a = x;
    let b = x;
    let _shorthand = P { a, b, c: y, d: 0 };
    let _lits = P { a: 1, b: 2, c: y, d: n as usize };
    let _casts = P { a: n as u32, b: x as u32, c: y, d: 0 };
    P { a: x, b: x, c: y, d: 1 }
}
}
"#;
        let mutants = discover_source(source, &OperatorsConfig::default());
        let swaps: Vec<_> = mutants
            .iter()
            .filter(|m| m.operator == "substitute-struct-field-value")
            .map(|m| (m.original.as_str(), m.replacement.as_str()))
            .collect();
        // Each field is swapped with its cyclic successor only: `a: 1` takes
        // `b`'s `2` and `a: n as u32` takes `b`'s cast. Shorthand fields, `x`/`y`
        // paths and bool-versus-int pairs are skipped.
        assert_eq!(swaps.len(), 2, "{swaps:?}");
        assert!(swaps.contains(&("1", "2")));
        assert!(swaps.contains(&("n as u32", "x as u32")));
    }

    #[test]
    fn ghost_values_and_gated_code_are_not_mutated() {
        let source = r#"verus! {
fn f(x: u32) -> u32 {
    let ghost g = x + 1;
    let tracked t = x + 2;
    let h: Ghost<int> = Ghost(x + 3);
    let k = Ghost(x + 4);
    let real = x + 5;
    real
}
#[cfg(test)]
fn only_test(x: u32) -> u32 { x + 6 }
#[cfg(feature = "extra")]
fn only_feature(x: u32) -> u32 { x + 7 }
#[cfg(not(feature = "extra"))]
fn without_feature(x: u32) -> u32 { x + 8 }
#[cfg(all(unix, feature = "extra"))]
fn all_gated(x: u32) -> u32 { x + 9 }
#[cfg(any(unix, feature = "extra"))]
fn any_open(x: u32) -> u32 { x + 10 }
#[cfg(test)]
mod tests { fn inner(x: u32) -> u32 { x + 11 } }
}
"#;
        let mutants = discover_source(source, &OperatorsConfig::default());
        let touched: BTreeSet<_> = mutants
            .iter()
            .filter(|m| m.operator == "replace-integer-literal")
            .map(|m| m.original.as_str())
            .collect();
        let expected: BTreeSet<_> = ["5", "8", "10"].into_iter().collect();
        assert_eq!(touched, expected);
    }

    /// Current Verus syntax: logically atomic functions (`atomically (au) {..}`
    /// signatures and `atomically |update| {..}` call sites), exec invariant
    /// blocks, `#[verifier::exec_allows_no_decreases_clause]`,
    /// `#[verifier::spinoff_prover]`, and tracked and ghost parameters.
    #[test]
    fn current_verus_syntax_mutates_exec_code_inside_invariant_blocks_only() {
        let source = include_str!("../tests/fixtures/syntax/atomic.rs");
        let mutants = discover_source(source, &OperatorsConfig::default());
        let found: BTreeSet<_> = mutants
            .iter()
            .map(|m| {
                let line = source[..m.start].lines().count();
                (
                    m.function.clone().unwrap(),
                    line,
                    m.operator.as_str(),
                    m.original.as_str(),
                )
            })
            .collect();
        let expected: BTreeSet<_> = [
            ("enq", 19, "replace-integer-literal", "0"),
            // Inside `open_atomic_invariant!`: the load, the guard and the store.
            (
                "enq",
                21,
                "delete-executable-statement",
                "v = q.cell.load(Tracked(&g.perm));",
            ),
            ("enq", 22, "condition-to-true", "v == 3"),
            ("enq", 22, "condition-to-false", "v == 3"),
            ("enq", 22, "replace-relational-operator", "=="),
            ("enq", 22, "replace-integer-literal", "3"),
            (
                "enq",
                23,
                "delete-executable-statement",
                "q.cell.store(Tracked(&mut g.perm), v + 1);",
            ),
            ("enq", 23, "replace-arithmetic-operator", "+"),
            ("enq", 23, "replace-integer-literal", "1"),
            ("spin_wait", 40, "condition-to-true", "q.flag.load() != 0"),
            ("spin_wait", 40, "condition-to-false", "q.flag.load() != 0"),
            ("spin_wait", 40, "replace-relational-operator", "!="),
            ("spin_wait", 40, "replace-integer-literal", "0"),
            ("spin_wait", 43, "delete-executable-statement", "q.hint();"),
            ("heavy", 52, "replace-arithmetic-operator", "+"),
            ("heavy", 52, "replace-integer-literal", "1"),
            // `open_local_invariant!` is exec too; `*_in_proof` is not visited.
            (
                "invariant_in_proof",
                62,
                "delete-executable-statement",
                "q.cell.store(Tracked(&mut g.perm), 7);",
            ),
            ("invariant_in_proof", 62, "replace-integer-literal", "7"),
        ]
        .into_iter()
        .map(|(f, l, o, t)| (f.to_string(), l, o, t))
        .collect();
        assert_eq!(found, expected);
        for mutant in &mutants {
            verus_syn::parse_file(&apply_to(source, mutant)).expect("mutant parses");
        }
    }

    #[test]
    fn a_match_arm_without_a_comma_takes_a_block() {
        let source =
            "verus! {\nfn f(a: bool) -> u32 {\n    match a { true => { 1 } false => 2 }\n}\n}\n";
        let swaps: Vec<_> = discover_source(source, &OperatorsConfig::default())
            .into_iter()
            .filter(|m| m.operator == "substitute-match-arm-body")
            .collect();
        assert_eq!(swaps.len(), 2);
        for swap in &swaps {
            verus_syn::parse_file(&apply_to(source, swap)).expect("mutant parses");
        }
    }

    #[test]
    fn match_arm_substitution_skips_bodies_that_need_other_bindings() {
        let source = r#"verus! {
fn f(o: Option<u32>, r: Result<u32, u32>) -> u32 {
    let a = match o { Some(x) => x, None => 0 };
    let b = match r { Ok(x) => x + 1, Err(x) => x };
    a + b
}
}
"#;
        let swaps: Vec<_> = discover_source(source, &OperatorsConfig::default())
            .into_iter()
            .filter(|m| m.operator == "substitute-match-arm-body")
            .map(|m| (m.original, m.replacement))
            .collect();
        // `None => x` would not compile; `Some(x) => 0` and both `Ok`/`Err`
        // swaps (each binds `x`) do.
        let expected: Vec<(String, String)> = [("x", "0"), ("x + 1", "x"), ("x", "x + 1")]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .to_vec();
        assert_eq!(swaps, expected);
    }

    fn redundancy_operators() -> OperatorsConfig {
        OperatorsConfig {
            drop_requires: true,
            drop_ensures: true,
            dead_refusal: true,
            ..OperatorsConfig::default()
        }
    }

    fn mutated(source: &str, operator: &str) -> Vec<(String, String)> {
        discover_source(source, &redundancy_operators())
            .iter()
            .filter(|m| m.operator == operator)
            .map(|m| (m.detail.clone().unwrap_or_default(), apply_to(source, m)))
            .collect()
    }

    const CONTRACT: &str = "verus! {\npub fn f(x: u32) -> (r: u32)\n    requires\n        x < 100,\n        x < 200,\n    ensures\n        r == x * 2,\n        r % 2 == 0,\n{\n    x * 2\n}\n}\n";

    #[test]
    fn redundancy_operators_are_off_by_default() {
        let mutants = discover_source(CONTRACT, &OperatorsConfig::default());
        assert!(mutants.iter().all(|m| !m.is_redundancy()));
    }

    #[test]
    fn drop_requires_deletes_one_clause_at_a_time() {
        let drops = mutated(CONTRACT, "drop-requires");
        assert_eq!(drops.len(), 2);
        let details: Vec<_> = drops.iter().map(|d| d.0.as_str()).collect();
        assert_eq!(details, ["requires x < 100", "requires x < 200"]);
        assert!(drops[0]
            .1
            .contains("requires\n        x < 200,\n    ensures"));
        assert!(
            drops[1]
                .1
                .contains("requires\n        x < 100,\n        \n    ensures")
                || drops[1].1.contains("x < 100,\n        ensures"),
            "{}",
            drops[1].1
        );
        for (_, source) in &drops {
            verus_syn::parse_file(source).expect("mutant parses");
        }
    }

    #[test]
    fn vacuous_requires_opens_each_body_with_requires_and_no_other() {
        let source = "verus! {\npub proof fn lemma_a(x: nat)\n    requires x < 0 && x > 0,\n    ensures x == 7,\n{\n}\n\
                      pub fn f(x: u32) -> (r: u32)\n    requires x < 5,\n    ensures r == x,\n{\n    x\n}\n\
                      pub proof fn lemma_free(x: nat)\n    ensures x + 0 == x,\n{\n}\n\
                      pub open spec fn s(x: nat) -> bool\n    recommends x > 0,\n{\n    true\n}\n\
                      #[verifier::external_body]\npub fn g(x: u32)\n    requires x < 5,\n{\n}\n}\n";
        let operators = OperatorsConfig {
            vacuous_requires: true,
            ..OperatorsConfig::default()
        };
        let probes: Vec<_> = discover_source(source, &operators)
            .into_iter()
            .filter(|m| m.operator == crate::model::VACUITY_OPERATOR)
            .collect();
        let names: Vec<_> = probes
            .iter()
            .map(|m| m.function.clone().unwrap_or_default())
            .collect();
        assert_eq!(
            names,
            ["lemma_a", "f"],
            "only functions with a requires and a verified body"
        );
        let proof_probe = apply_to(source, &probes[0]);
        assert!(
            proof_probe.contains("ensures x == 7,\n{ assert(false);\n}"),
            "{proof_probe}"
        );
        let exec_probe = apply_to(source, &probes[1]);
        assert!(
            exec_probe.contains("{ proof { assert(false); }\n    x\n}"),
            "{exec_probe}"
        );
        for m in &probes {
            assert!(m.is_vacuity() && !m.is_redundancy());
            verus_syn::parse_file(&apply_to(source, m)).expect("probe parses");
        }
        // an axiom has no body: its probe is a proof fn, on the lines it had
        let axiom = "verus! {\npub axiom fn ax(x: real)\n    requires\n        x >= 0real,\n    ensures\n        x + 1real >= 1real,\n;\n\npub proof fn next() {\n}\n}\n";
        let probe = discover_source(axiom, &operators)
            .into_iter()
            .find(|m| m.operator == crate::model::VACUITY_OPERATOR)
            .expect("probe");
        let applied = apply_to(axiom, &probe);
        assert!(
            applied.starts_with("verus! {\npub proof fn ax(x: real)\n")
                && applied.contains(
                    "        x + 1real >= 1real,\n{ assert(false); }\n\npub proof fn next"
                ),
            "{applied}"
        );
        verus_syn::parse_file(&applied).expect("probe parses");
        // a trait's methods: one without a body gets it for the probe, on the lines it had
        let methods = "verus! {\ntrait T {\n    proof fn law(&self, x: nat)\n        requires x > 1,\n        ensures x > 0,\n    ;\n    fn step(&mut self, x: u32) -> (r: u32)\n        requires x > 1;\n    proof fn gives(&self, x: nat) -> (y: nat)\n        requires x > 1;\n    fn own(&self, x: u32) -> u32\n        requires x > 1,\n    {\n        x\n    }\n    spec fn s(&self) -> bool;\n    fn free(&self);\n}\n}\n";
        let probes: Vec<_> = discover_source(methods, &operators)
            .into_iter()
            .filter(|m| m.operator == crate::model::VACUITY_OPERATOR)
            .collect();
        let of = |name: &str| {
            let found: Vec<_> = probes
                .iter()
                .filter(|m| m.function.as_deref() == Some(name))
                .collect();
            assert_eq!(found.len(), 1, "one probe of {name}");
            let applied = apply_to(methods, found[0]);
            verus_syn::parse_file(&applied).expect("probe parses");
            assert_eq!(applied.lines().count(), methods.lines().count());
            applied
        };
        assert_eq!(probes.len(), 4);
        assert!(of("gives")
            .contains("requires x > 1 { assert(false); ::vstd::pervasive::proof_from_false() }\n"));
        assert!(of("law").contains("ensures x > 0,\n     { assert(false); }\n"));
        assert!(of("step").contains(
            "requires x > 1 { proof { assert(false); } ::vstd::pervasive::unreached() }\n"
        ));
        assert!(of("own").contains("    { proof { assert(false); }\n        x\n"));
        // a body that opens with `hide(..)` keeps it first
        let hidden = "verus! {\npub proof fn lemma_h(x: nat)\n    requires x > 1,\n{\n    hide(f);\n    broadcast use g;\n    assert(x > 0);\n}\n}\n";
        let probe = discover_source(hidden, &operators)
            .into_iter()
            .find(|m| m.operator == crate::model::VACUITY_OPERATOR)
            .expect("probe");
        let applied = apply_to(hidden, &probe);
        assert!(
            applied.contains("hide(f);\n    broadcast use g; assert(false);\n    assert(x > 0);"),
            "{applied}"
        );
        verus_syn::parse_file(&applied).expect("probe parses");
        assert_eq!(probe.before_reveals, None);
        // after a leading reveal, with the place before it kept for a second try
        let revealed = "verus! {\npub proof fn lemma_r(x: nat)\n    requires p(x),\n{\n    hide(f);\n    reveal(p);\n    assert(x > 0);\n}\n}\n";
        let mut probe = discover_source(revealed, &operators)
            .into_iter()
            .find(|m| m.operator == crate::model::VACUITY_OPERATOR)
            .expect("probe");
        assert!(apply_to(revealed, &probe).contains("hide(f);\n    reveal(p); assert(false);\n"));
        (probe.start, probe.end, probe.replacement) =
            probe.before_reveals.take().expect("a reveal");
        assert!(apply_to(revealed, &probe).contains("hide(f); assert(false);\n    reveal(p);\n"));
        // off by default, and not part of the redundancy campaign
        assert!(discover_source(source, &redundancy_operators())
            .iter()
            .all(|m| !m.is_vacuity()));
    }

    #[test]
    fn dropping_the_only_clause_removes_its_keyword() {
        let source = "verus! {\nfn f(x: u32)\n    requires x < 5,\n{\n}\n}\n";
        let drops = mutated(source, "drop-requires");
        assert_eq!(drops.len(), 1);
        assert!(!drops[0].1.contains("requires"), "{}", drops[0].1);
        verus_syn::parse_file(&drops[0].1).expect("mutant parses");
    }

    #[test]
    fn drop_ensures_covers_each_clause_and_proof_fns() {
        let drops = mutated(CONTRACT, "drop-ensures");
        let details: Vec<_> = drops.iter().map(|d| d.0.as_str()).collect();
        assert_eq!(details, ["ensures r == x * 2", "ensures r % 2 == 0"]);
        assert!(!drops[1].1.contains("r % 2"));
        let lemma = "verus! {\nproof fn l(x: int)\n    ensures x == x, x + 0 == x,\n{\n}\n}\n";
        assert_eq!(mutated(lemma, "drop-ensures").len(), 2);
    }

    #[test]
    fn dead_refusal_asserts_false_in_refusal_branches_only() {
        let source = r#"verus! {
fn f(x: u32, o: Option<u32>) -> Result<u32, ()> {
    if x >= 100 {
        return Err(());
    }
    if x == 7 {
        return Ok(1);
    }
    match o {
        None => return Err(()),
        Some(v) => { if v > 3 { return Ok(0); } else { return Ok(v) } }
    }
}
}
"#;
        let found = mutated(source, "dead-refusal");
        let details: Vec<_> = found.iter().map(|d| d.0.as_str()).collect();
        assert_eq!(details, ["if x >= 100", "match arm `None`"], "{details:?}");
        assert!(found[0]
            .1
            .contains("if x >= 100 { assert(false);\n        return Err(());"));
        assert!(found[1]
            .1
            .contains("None => { assert(false); return Err(()) }"));
        for (_, mutated) in &found {
            verus_syn::parse_file(mutated).expect("mutant parses");
        }
    }

    #[test]
    fn refusal_patterns_are_configurable() {
        let source = "verus! {\nfn f(x: u32) -> Refusal {\n    if x > 1 {\n        return Refusal::TooBig;\n    }\n    Refusal::Ok\n}\n}\n";
        assert!(mutated(source, "dead-refusal").is_empty());
        let operators = OperatorsConfig {
            dead_refusal: true,
            refusal_patterns: vec!["return Refusal::".into()],
            ..OperatorsConfig::default()
        };
        let found: Vec<_> = discover_source(source, &operators)
            .into_iter()
            .filter(|m| m.operator == "dead-refusal")
            .collect();
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn a_mutant_its_module_cannot_judge_is_marked() {
        let source = r#"
verus! {
const K: bool = true;
fn plain() -> bool { true }
const fn constant() -> bool { true }
#[verifier::rlimit(20)]
#[inline]
fn known() -> bool { true }
#[vstd::contrib::auto_spec]
fn derived() -> bool { true }
#[verifier::something_new]
fn unknown() -> bool { true }
impl S {
    fn method() -> bool { true }
    const fn constant_method() -> bool { true }
}
#[derived]
impl T { fn in_marked_impl() -> bool { true } }
mod deep { fn in_inline_mod() -> bool { true } }
#[cfg(feature = "planted")]
mod variants { fn gated() -> bool { true } }
fn last() -> bool { true }
}
mod outer { verus! { fn in_outer_inline_mod() -> bool { true } } }
verus! { fn after() -> bool { true } }
"#;
        let mutants = discover_source(source, &OperatorsConfig::default());
        let of = |seen: bool| -> BTreeSet<&str> {
            let of = mutants.iter().filter(|m| m.needs_package == seen);
            of.map(|m| m.function.as_deref().unwrap()).collect()
        };
        assert_eq!(
            of(false),
            BTreeSet::from(["plain", "known", "method", "last", "after"])
        );
        // `K` is in neither: a constant is never mutated.
        assert_eq!(
            of(true),
            BTreeSet::from([
                "constant",
                "derived",
                "unknown",
                "constant_method",
                "in_marked_impl",
                "in_inline_mod",
                "in_outer_inline_mod"
            ])
        );
    }

    #[test]
    fn functions_no_build_has_are_counted_by_what_leaves_them_out() {
        let source = r#"
verus! {
fn plain() requires true {}
#[cfg(test)] fn one() requires true {}
#[cfg(test)] fn without() {}
#[cfg(not(test))] fn kept() requires true {}
#[cfg(verus_keep_ghost)] fn ghost() requires true {}
#[cfg(all(feature = "mutant", planted = "mut-x"))] fn two() requires true {}
#[cfg(feature = "f")] impl S { fn three() requires true {} #[cfg(test)] fn four() requires true {} }
#[cfg(any(test, custom))] fn maybe() requires true {}
}
#[cfg(test)] mod tests { verus! { mod deep { fn five() requires true {} } } }
#[cfg(test)] verus! { fn six() requires true {} }
"#;
        let mut left_out = super::LeftOut::default();
        super::Visit::visit_file(&mut left_out, &verus_syn::parse_file(source).unwrap());
        assert_eq!((left_out.test, left_out.feature), (3, 3));
    }

    #[test]
    fn a_mutant_names_the_inline_modules_around_it() {
        let source = r#"
verus! {
fn first() -> bool { true }
mod a { mod r#b { fn deep() -> bool { true } } fn shallow() -> bool { true } }
fn between() -> bool { true }
}
mod c { verus! { mod d { fn mixed() -> bool { true } } } }
verus! { fn last() -> bool { true } }
"#;
        let mutants = discover_source(source, &OperatorsConfig::default());
        let of = |name: &str| -> BTreeSet<String> {
            let of = mutants
                .iter()
                .filter(|m| m.function.as_deref() == Some(name));
            of.map(|m| m.inline.join("::")).collect()
        };
        for (function, inline) in [
            ("first", ""),
            ("deep", "a::b"),
            ("shallow", "a"),
            ("between", ""),
            ("mixed", "c::d"),
            ("last", ""),
        ] {
            assert_eq!(of(function), BTreeSet::from([inline.into()]), "{function}");
        }
    }
}
