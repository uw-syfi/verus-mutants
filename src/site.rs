//! Where a planted control is refused: the source file and the enclosing
//! function of each error that rejected its build, and the expected site a
//! control declares (`[planted_features.expect]`, `path::function`).
//!
//! A control that is refused somewhere else (an unrelated compile error, a
//! different proof) is not evidence that its check works, so a declared site
//! that no rejecting error falls in is a failure (`KilledElsewhere`).

use std::path::Path;

use verus_syn::spanned::Spanned;
use verus_syn::visit::{self, Visit};
use verus_syn::{ImplItemFn, ItemFn, ItemMacro, TraitItemFn};

/// An expected refusal site: a workspace-relative source file and the name of
/// a function in it (the innermost `fn` around the error's primary span).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub file: String,
    pub function: String,
}

impl Site {
    /// Parses `path::function`; `None` without a `::` or with an empty part.
    pub fn parse(text: &str) -> Option<Site> {
        let (file, function) = text.rsplit_once("::")?;
        (!file.is_empty() && !function.is_empty()).then(|| Site {
            file: file.to_owned(),
            function: function.to_owned(),
        })
    }
}

impl std::fmt::Display for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}::{}", self.file, self.function)
    }
}

/// The primary span (`file`, `line`) of every `error` diagnostic whose span
/// is in a `.rs` file, in output order.
pub fn error_spans(output: &str) -> Vec<(String, usize)> {
    let mut spans = Vec::new();
    let mut lines = output.lines().map(str::trim_start).peekable();
    while let Some(line) = lines.next() {
        if !(line.starts_with("error:") || line.starts_with("error[")) {
            continue;
        }
        let Some(span) = lines.peek().and_then(|next| next.strip_prefix("--> ")) else {
            continue;
        };
        let mut parts = span.trim_end().rsplitn(3, ':');
        let (Some(_column), Some(row), Some(file)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let (true, Ok(row)) = (file.ends_with(".rs"), row.parse::<usize>()) {
            spans.push((file.to_owned(), row));
        }
    }
    spans
}

/// The innermost function of `source` whose body or signature holds `line`
/// (1-based), including functions inside `verus!` blocks.
pub fn enclosing_function(source: &str, line: usize) -> Option<String> {
    let syntax = verus_syn::parse_file(source).ok()?;
    let mut finder = Finder { line, best: None };
    finder.visit_file(&syntax);
    finder.best.map(|(_, name)| name)
}

struct Finder {
    line: usize,
    /// The narrowest enclosing function so far: its line count and name.
    best: Option<(usize, String)>,
}

impl Finder {
    fn consider(&mut self, span: proc_macro2::Span, name: String) {
        let (start, end) = (span.start().line, span.end().line);
        if start <= self.line && self.line <= end {
            let width = end - start;
            if self.best.as_ref().is_none_or(|(w, _)| width <= *w) {
                self.best = Some((width, name));
            }
        }
    }
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        self.consider(node.span(), node.sig.ident.to_string());
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        self.consider(node.span(), node.sig.ident.to_string());
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        self.consider(node.span(), node.sig.ident.to_string());
        visit::visit_trait_item_fn(self, node);
    }

    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        let is_verus = node
            .mac
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "verus");
        match (
            is_verus,
            verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()),
        ) {
            (true, Ok(file)) => self.visit_file(&file),
            _ => visit::visit_item_macro(self, node),
        }
    }
}

/// Where the build was refused, as `file:line in fn name` per error span
/// (`?` when the function cannot be found), and whether one of them is
/// `expected`. Spans are matched by path suffix: tools print paths relative
/// to their working directory, `expected.file` is relative to the workspace.
pub fn refusal_matches(root: &Path, output: &str, expected: &Site) -> (bool, Vec<String>) {
    let mut seen = Vec::new();
    let mut hit = false;
    for (file, line) in error_spans(output) {
        let function = std::fs::read_to_string(root.join(&file))
            .ok()
            .or_else(|| std::fs::read_to_string(&file).ok())
            .and_then(|source| enclosing_function(&source, line));
        let at_file = file == expected.file || file.ends_with(&format!("/{}", expected.file));
        hit |= at_file && function.as_deref() == Some(expected.function.as_str());
        seen.push(format!(
            "{file}:{line} in fn {}",
            function.as_deref().unwrap_or("?")
        ));
    }
    (hit, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "\
use vstd::prelude::*;

verus! {

pub fn outer(x: u64) -> (r: u64)
    ensures r == x,
{
    x
}

impl S {
    fn method(&self) {
        let y = 1;
    }
}

} // verus!

fn plain() {
    let z = 2;
}
";

    #[test]
    fn a_site_is_a_path_and_a_function() {
        assert_eq!(
            Site::parse("runtime/plan/src/reader/lift.rs::read_weights"),
            Some(Site {
                file: "runtime/plan/src/reader/lift.rs".into(),
                function: "read_weights".into()
            })
        );
        assert_eq!(Site::parse("no-function"), None);
        assert_eq!(Site::parse("file.rs::"), None);
    }

    #[test]
    fn errors_are_located_by_their_primary_span() {
        let output = "error: postcondition not satisfied\n   --> src/a.rs:6:5\nerror[E0308]: mismatched types\n --> src/b.rs:13:9\nerror: could not compile `x`\nwarning: unused\n --> src/c.rs:1:1\n";
        assert_eq!(
            error_spans(output),
            vec![("src/a.rs".into(), 6), ("src/b.rs".into(), 13)]
        );
    }

    #[test]
    fn the_innermost_function_holds_the_line_inside_and_outside_verus() {
        assert_eq!(
            enclosing_function(SOURCE, 6).as_deref(),
            Some("outer"),
            "the ensures clause"
        );
        assert_eq!(enclosing_function(SOURCE, 13).as_deref(), Some("method"));
        assert_eq!(enclosing_function(SOURCE, 20).as_deref(), Some("plain"));
        assert_eq!(enclosing_function(SOURCE, 1), None);
    }

    #[test]
    fn a_refusal_matches_only_at_the_expected_function() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::write(dir.path().join("app/src/lib.rs"), SOURCE).unwrap();
        let at = |line: usize| format!("error: assertion failed\n --> app/src/lib.rs:{line}:1\n");
        let expected = Site::parse("app/src/lib.rs::outer").unwrap();
        assert!(refusal_matches(dir.path(), &at(6), &expected).0);
        let (hit, seen) = refusal_matches(dir.path(), &at(13), &expected);
        assert!(!hit, "refused in another function");
        assert_eq!(seen, vec!["app/src/lib.rs:13 in fn method".to_string()]);
        let other_file = Site::parse("app/src/other.rs::outer").unwrap();
        assert!(
            !refusal_matches(dir.path(), &at(6), &other_file).0,
            "same function name, other file"
        );
    }
}
