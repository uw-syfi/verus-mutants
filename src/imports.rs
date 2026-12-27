//! Whether a planted text imports a name that is there already. The compiler refuses such a file at the `use`, so no
//! proof is asked and the control tests nothing. Plain cargo does not see it when the `use` is behind `verus_keep_ghost`.
//!
//! What counts as there: another `use` of the name, or a type or trait of that name, in the same module or the same block,
//! both in the build that Verus checks. `verus!` is no scope of its own. What comes by `*` does not count: a `use` by name
//! stands before it. A name that the clean text has as often already is no finding, since the clean text compiles: a macro
//! and a type can share a name.

use std::collections::BTreeMap;

use verus_syn::visit::{self, Visit};
use verus_syn::{
    Attribute, Block, Ident, ImplItemFn, Item, ItemFn, ItemImpl, ItemMacro, ItemMod, ItemTrait,
    ItemUse, TraitItemFn, UseTree,
};

use crate::gate::{self, Build};

/// The lines that bring one name into one scope: those of a `use`, and those of a type or trait.
#[derive(Debug, Default)]
struct Bound {
    imported: Vec<usize>,
    defined: Vec<usize>,
}

impl Bound {
    fn count(&self) -> usize {
        self.imported.len() + self.defined.len()
    }
}

/// The names that a `use` and something else bring into one scope, by scope (its modules and functions, by name) and name.
type Doubled = BTreeMap<(String, String), Bound>;

/// The names that `planted`, built as `with`, imports although they are there, each as the rest of a sentence about the
/// file. `clean` is the same file without the control, built as `without`. `Err`: a text does not parse, so its imports
/// cannot be read.
pub fn twice(
    (clean, without): (&str, &Build),
    (planted, with): (&str, &Build),
) -> Result<Vec<String>, String> {
    let now = doubled(planted, with).map_err(|why| format!("the planted text {why}"))?;
    if now.is_empty() {
        return Ok(Vec::new());
    }
    let before = doubled(clean, without).map_err(|why| format!("the clean text {why}"))?;
    let more = |(at, bound): &(&(String, String), &Bound)| {
        bound.count() > before.get(*at).map_or(0, Bound::count)
    };
    let shown = |((_, name), bound): (&(String, String), &Bound)| {
        let (last, earlier) = bound.imported.split_last().expect("an import doubles it");
        let (line, how) = match (bound.defined.first(), earlier.first()) {
            (Some(line), _) => (line, "defines"),
            (None, Some(line)) => (line, "imports"),
            (None, None) => unreachable!("one import alone doubles nothing"),
        };
        format!(
            "line {last} of the planted text imports `{name}`, and line {line} {how} it already: the compiler refuses that, \
             so no proof is asked"
        )
    };
    Ok(now.iter().filter(more).map(shown).collect())
}

fn doubled(source: &str, build: &Build) -> Result<Doubled, String> {
    let fault = |why: verus_syn::Error| {
        let line = why.span().start().line;
        format!("does not parse at line {line} ({why}), so its imports cannot be read")
    };
    let file = gate::parse(source).map_err(fault)?;
    let mut reader = Reader {
        build,
        scope: Vec::new(),
        here: BTreeMap::new(),
        found: Doubled::new(),
        fault: None,
    };
    reader.visit_file(&file);
    reader.close();
    match reader.fault {
        Some(why) => Err(fault(why)),
        None => Ok(reader.found),
    }
}

struct Reader<'b> {
    build: &'b Build,
    /// The modules and functions around.
    scope: Vec<String>,
    /// The names of the module or block at hand.
    here: BTreeMap<String, Bound>,
    found: Doubled,
    fault: Option<verus_syn::Error>,
}

impl Reader<'_> {
    fn out(&self, attributes: &[Attribute]) -> bool {
        gate::left_out_of(attributes, self.build)
    }

    fn bound(&mut self, name: &Ident) -> &mut Bound {
        let name = gate::name(&name.to_string()).to_owned();
        self.here.entry(name).or_default()
    }

    /// The module or block at hand ends.
    fn close(&mut self) {
        let scope = self.scope.join("::");
        for (name, bound) in std::mem::take(&mut self.here) {
            if bound.imported.is_empty() || bound.count() < 2 {
                continue;
            }
            // Two blocks of one function have one scope name: the one with more counts.
            let known = self.found.entry((scope.clone(), name)).or_default();
            if known.count() < bound.count() {
                *known = bound;
            }
        }
    }

    /// Reads a module or a block, which has names of its own.
    fn apart(&mut self, read: impl FnOnce(&mut Self)) {
        let outer = std::mem::take(&mut self.here);
        read(self);
        self.close();
        self.here = outer;
    }

    fn named(&mut self, name: String, read: impl FnOnce(&mut Self)) {
        self.scope.push(name);
        read(self);
        self.scope.pop();
    }

    /// The body of a `verus!`, in the scope around it.
    fn body(&mut self, node: &ItemMacro) {
        match verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
            Ok(body) => self.visit_file(&body),
            Err(why) => self.fault = self.fault.take().or(Some(why)),
        }
    }

    /// `parent`: the last name on the way to `tree`, which `self` stands for.
    fn imports(&mut self, tree: &UseTree, parent: Option<&Ident>) {
        match tree {
            UseTree::Path(path) => self.imports(&path.tree, Some(&path.ident)),
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.imports(tree, parent);
                }
            }
            UseTree::Name(leaf) => {
                let own = Some(&leaf.ident).filter(|name| *name != "self");
                if let Some(name) = own.or(parent) {
                    let line = leaf.ident.span().start().line;
                    self.bound(name).imported.push(line);
                }
            }
            UseTree::Rename(leaf) if leaf.rename != "_" => {
                let line = leaf.rename.span().start().line;
                self.bound(&leaf.rename).imported.push(line);
            }
            UseTree::Rename(_) | UseTree::Glob(_) => {}
        }
    }
}

impl<'ast> Visit<'ast> for Reader<'_> {
    fn visit_item(&mut self, node: &'ast Item) {
        let defined = match node {
            Item::Struct(item) => Some((&item.ident, &item.attrs)),
            Item::Enum(item) => Some((&item.ident, &item.attrs)),
            Item::Union(item) => Some((&item.ident, &item.attrs)),
            Item::Type(item) => Some((&item.ident, &item.attrs)),
            Item::Trait(item) => Some((&item.ident, &item.attrs)),
            _ => None,
        };
        if let Some((name, _)) = defined.filter(|(_, attributes)| !self.out(attributes)) {
            let line = name.span().start().line;
            self.bound(name).defined.push(line);
        }
        visit::visit_item(self, node);
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) {
        if !self.out(&node.attrs) {
            self.imports(&node.tree, None);
        }
    }

    fn visit_item_macro(&mut self, node: &'ast ItemMacro) {
        let last = node.mac.path.segments.last();
        if last.is_some_and(|segment| segment.ident == "verus") && !self.out(&node.attrs) {
            self.body(node);
        }
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !self.out(&node.attrs) {
            self.named(gate::module_name(node), |reader| {
                reader.apart(|reader| visit::visit_item_mod(reader, node))
            });
        }
    }

    fn visit_block(&mut self, node: &'ast Block) {
        self.apart(|reader| visit::visit_block(reader, node));
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if !self.out(&node.attrs) {
            self.named(format!("fn {}", node.sig.ident), |reader| {
                visit::visit_item_fn(reader, node)
            });
        }
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if !self.out(&node.attrs) {
            visit::visit_item_impl(self, node);
        }
    }

    fn visit_item_trait(&mut self, node: &'ast ItemTrait) {
        if !self.out(&node.attrs) {
            visit::visit_item_trait(self, node);
        }
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if !self.out(&node.attrs) {
            self.named(format!("fn {}", node.sig.ident), |reader| {
                visit::visit_impl_item_fn(reader, node)
            });
        }
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        if !self.out(&node.attrs) {
            self.named(format!("fn {}", node.sig.ident), |reader| {
                visit::visit_trait_item_fn(reader, node)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: &str = "use a::Key;\n#[cfg(verus_keep_ghost)]\nuse b::judged;\nuse vstd::prelude::*;\n\n\
        verus! {\n\nuse c::Row;\npub struct Own;\nfn f() { use d::Deep; }\nfn g() { use d::Deep; }\n\n} // verus!\n";

    fn verus() -> Build {
        Build {
            words: vec!["verus_keep_ghost".into()],
            values: vec![("feature".into(), "mutant".into())],
        }
    }

    /// What `text`, planted before everything, imports twice.
    fn planted(text: &str) -> Vec<String> {
        let source = format!("{text}\n{CLEAN}");
        twice((CLEAN, &verus()), (&source, &verus())).unwrap()
    }

    #[test]
    fn a_name_that_is_there_already_is_told_with_both_lines() {
        // Coral's `mut-build-rows-swapped` as it stood on 2026-12-27: the source had come to import the name itself.
        let found = planted("#[cfg(verus_keep_ghost)]\nuse a::Key;");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("line 3 of the planted text imports `Key`, and line 2 imports"),
            "{found:?}"
        );
        for again in [
            "use x::Key;",
            "use x::{y::Z, Key};",
            "use x::Other as Key;",
            "use x::Key::{self};",
            "use x::judged;",
            "use x::Row;",
            "use x::Own;",
            "use x::New;\nuse y::New;",
            "verus! { use x::Key; }",
            "mod m { use x::New; use y::New; }",
            "fn h() { use x::New; use y::New; }",
        ] {
            assert_eq!(planted(again).len(), 1, "{again}");
        }
        assert!(planted("use x::Own;")[0].contains("defines it already"));
    }

    #[test]
    fn a_name_that_is_new_here_or_in_another_build_or_scope_passes() {
        for fine in [
            "use x::New;",
            "use a::Key as Other;",
            "use x::Key as _;",
            "use a::*;",
            "use x::Deep;",
            "#[cfg(test)]\nuse x::Key;",
            "#[cfg(not(verus_keep_ghost))]\nuse x::judged;",
            "#[cfg(not(feature = \"mutant\"))]\nuse x::Key;",
            "mod m { use x::Key; }",
            "fn h() { use x::Key; }",
            "#[cfg(test)]\nmod m { use x::New; use y::New; }",
        ] {
            assert_eq!(planted(fine), Vec::<String>::new(), "{fine}");
        }
    }

    #[test]
    fn what_the_clean_text_has_twice_is_no_finding_but_a_third_is() {
        let clean = "use a::Shape;\nuse b::Shape;\n";
        let build = verus();
        let with = |text: &str| twice((clean, &build), (&format!("{clean}{text}"), &build));
        assert_eq!(with("fn f() {}\n"), Ok(Vec::new()));
        assert_eq!(with("use c::Shape;\n").unwrap().len(), 1);
    }

    /// A control behind the cfg is one text built in two ways.
    #[test]
    fn a_control_in_the_source_is_read_by_its_own_cfg() {
        let text =
            "use a::Key;\n#[cfg(all(feature = \"mutant\", planted = \"mut-one\"))]\nuse b::Key;\n";
        let on = |name: &str| {
            let mut build = verus();
            build.values.push(("planted".into(), name.into()));
            twice((text, &verus()), (text, &build)).unwrap().len()
        };
        assert_eq!((on("mut-one"), on("mut-two")), (1, 0));
    }

    #[test]
    fn a_text_that_does_not_parse_is_an_error() {
        for broken in ["use a::{;", "verus! { fn f( }", "verus! { fn f() -> }"] {
            let why = twice(("", &verus()), (broken, &verus())).unwrap_err();
            assert!(why.contains("planted text does not parse"), "{why}");
        }
    }
}
