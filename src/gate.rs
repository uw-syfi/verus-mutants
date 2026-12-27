//! Reads a source file as the compiler does when it builds the tests of plain
//! code: `parse` takes Verus's keywords as the names they are outside
//! `verus!`, and `left_out` says whether an item is in that build: a
//! `#[cfg(..)]` evaluated for this host with no Cargo feature, no custom cfg
//! and no `test`. What the build leaves out (test code, `verus_keep_ghost`
//! items, another system's code) holds no line a test could notice.
//! `left_out_of` asks the same of another build, whose cfgs are named.

use proc_macro2::{Delimiter, Group, Ident, TokenStream, TokenTree};
use verus_syn::punctuated::Punctuated;
use verus_syn::{Attribute, Expr, ItemMod, Lit, Meta, Token};

/// The words `verus_syn` reads as keywords and rustc as names (`exec: u64` is an ordinary parameter).
const VERUS_WORDS: &[&str] = &[
    "any",
    "assert",
    "assume",
    "assume_specification",
    "atomically",
    "axiom",
    "broadcast",
    "by",
    "choose",
    "closed",
    "decreases",
    "default_ensures",
    "ensures",
    "exec",
    "exists",
    "forall",
    "ghost",
    "global",
    "group",
    "has",
    "hasnt",
    "hide",
    "implies",
    "inner_mask",
    "invariant",
    "invariant_ensures",
    "invariant_except_break",
    "is",
    "isnt",
    "layout",
    "matches",
    "no_abort",
    "no_unwind",
    "none",
    "open",
    "opens_invariants",
    "outer_mask",
    "proof",
    "proof_fn",
    "recommends",
    "requires",
    "returns",
    "reveal",
    "reveal_with_fuel",
    "size_of",
    "spec",
    "spec_fn",
    "tracked",
    "uninterp",
    "via",
    "when",
    "with",
];

/// A source file with Verus's keywords outside `verus!` as raw identifiers (`r#exec`; `name` drops the prefix). Every
/// token keeps its place in the source.
pub fn parse(source: &str) -> verus_syn::Result<verus_syn::File> {
    if let Ok(file) = verus_syn::parse_file(source) {
        return Ok(file);
    }
    let tokens: TokenStream = source
        .parse()
        .map_err(|error: proc_macro2::LexError| verus_syn::Error::new(error.span(), error))?;
    verus_syn::parse2(as_names(tokens))
}

/// The name behind an identifier of a `parse`d file.
pub fn name(ident: &str) -> &str {
    ident.strip_prefix("r#").unwrap_or(ident)
}

/// The name of the module `node` declares.
pub fn module_name(node: &ItemMod) -> String {
    name(&node.ident.to_string()).to_owned()
}

fn as_names(tokens: TokenStream) -> TokenStream {
    // An attribute's `any(..)` and the body of `verus!` stay as they are.
    let mut last = String::new();
    let mut before = String::new();
    tokens
        .into_iter()
        .map(|tree| {
            let text = match &tree {
                TokenTree::Group(_) => String::new(),
                other => other.to_string(),
            };
            let tree = match tree {
                TokenTree::Ident(ident) if VERUS_WORDS.contains(&text.as_str()) => {
                    TokenTree::Ident(Ident::new_raw(&text, ident.span()))
                }
                TokenTree::Group(group) => {
                    let kept = last == "!" && before == "verus"
                        || group.delimiter() == Delimiter::Bracket
                            && (last == "#" || last == "!" && before == "#");
                    if kept {
                        TokenTree::Group(group)
                    } else {
                        let mut inner = Group::new(group.delimiter(), as_names(group.stream()));
                        inner.set_span(group.span());
                        TokenTree::Group(inner)
                    }
                }
                other => other,
            };
            before = std::mem::replace(&mut last, text);
            tree
        })
        .collect()
}

/// The cfgs that a build turns on beside this host's own. None: the build that runs the tests of plain code.
#[derive(Clone, Debug, Default)]
pub struct Build {
    /// `cfg(word)`.
    pub words: Vec<String>,
    /// `cfg(key = "value")`.
    pub values: Vec<(String, String)>,
}

/// True when some `#[cfg(..)]` of `attributes` is false in that build.
pub fn left_out(attributes: &[Attribute]) -> bool {
    left_out_of(attributes, &Build::default())
}

/// True when some `#[cfg(..)]` of `attributes` is false in `build`.
pub fn left_out_of(attributes: &[Attribute], build: &Build) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<Meta>()
                .is_ok_and(|condition| !holds(&condition, build))
    })
}

fn holds(condition: &Meta, build: &Build) -> bool {
    match condition {
        Meta::Path(path) => {
            path.is_ident("unix")
                || path.is_ident("debug_assertions")
                || build.words.iter().any(|word| path.is_ident(word))
        }
        Meta::NameValue(pair) => {
            let Expr::Lit(literal) = &pair.value else {
                return false;
            };
            let Lit::Str(value) = &literal.lit else {
                return false;
            };
            let value = value.value();
            let host = |name: &str| match name {
                "target_os" => Some(std::env::consts::OS),
                "target_arch" => Some(std::env::consts::ARCH),
                "target_family" => Some(std::env::consts::FAMILY),
                "target_env" if cfg!(target_env = "gnu") => Some("gnu"),
                "target_env" if cfg!(target_env = "musl") => Some("musl"),
                "target_pointer_width" => Some("64"),
                "target_endian" => Some("little"),
                _ => None,
            };
            let Some(name) = pair.path.get_ident().map(|name| name.to_string()) else {
                return false;
            };
            let on = |(key, one): &(String, String)| *key == name && *one == value;
            host(&name) == Some(value.as_str()) || build.values.iter().any(on)
        }
        Meta::List(list) => {
            let Ok(nested) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                return false;
            };
            if list.path.is_ident("not") {
                nested.first().is_some_and(|inner| !holds(inner, build))
            } else if list.path.is_ident("any") {
                nested.iter().any(|inner| holds(inner, build))
            } else {
                list.path.is_ident("all") && nested.iter().all(|inner| holds(inner, build))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{left_out, name, parse};

    #[test]
    fn a_verus_word_outside_verus_is_a_name() {
        let source = "#[cfg(any(unix, test))]\nfn open(exec: u64) -> G { let closed = exec < 3; G { exec, closed } }\nstruct G { exec: u64, closed: bool }\nverus! { spec fn s() -> int { 1 } }\n";
        assert!(
            verus_syn::parse_file(source).is_err(),
            "the reason for `parse`"
        );
        let file = parse(source).unwrap();
        let verus_syn::Item::Fn(item) = &file.items[0] else {
            panic!("no function");
        };
        assert_eq!(name(&item.sig.ident.to_string()), "open");
        assert!(!left_out(&item.attrs), "`any` in an attribute is kept");
        let place = item.block.stmts[0..1].iter().map(|s| {
            use verus_syn::spanned::Spanned;
            (s.span().start().line, s.span().start().column)
        });
        assert_eq!(place.collect::<Vec<_>>(), [(2, 26)]);
        assert!(matches!(&file.items[2], verus_syn::Item::Macro(m)
            if verus_syn::parse2::<verus_syn::File>(m.mac.tokens.clone()).is_ok()));
        assert!(parse("fn f( {").is_err());
    }

    #[test]
    fn a_cfg_is_evaluated_for_a_plain_build() {
        let out = |cfg: &str| {
            let item: verus_syn::ItemFn =
                verus_syn::parse_str(&format!("#[cfg({cfg})] fn f() {{}}")).unwrap();
            left_out(&item.attrs)
        };
        for kept in [
            "not(test)",
            "not(feature = \"mut-x\")",
            "not(verus_keep_ghost)",
            "any(test, unix)",
            "all(unix, not(test))",
        ] {
            assert!(!out(kept), "{kept}");
        }
        for gone in [
            "test",
            "verus_keep_ghost",
            "feature = \"mut-x\"",
            "all(unix, test)",
            "any(test, fake_driver)",
            "target_os = \"none-such\"",
            "not(unix)",
        ] {
            assert!(out(gone), "{gone}");
        }
    }
}
