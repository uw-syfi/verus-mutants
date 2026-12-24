//! The module a source file is mounted at, read from the `mod` declarations
//! of its crate. A file's path does not say it: `#[path = "x.rs"]` mounts a
//! file under any parent, and the crate root has no name at all.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use verus_syn::{Expr, ExprLit, Item, Lit, Meta};

/// The module path of `file` below its crate root (`a::b`), empty for the
/// root itself. `None` when no `mod` declaration reached from `src/lib.rs` or
/// `src/main.rs` mounts it (or a file on the way does not parse).
pub fn mounted_at(file: &Path) -> Option<String> {
    let src = file
        .ancestors()
        .skip(1)
        .find(|dir| dir.file_name().is_some_and(|name| name == "src"))?;
    let wanted = file.canonicalize().ok()?;
    ["lib.rs", "main.rs"]
        .iter()
        .map(|root| src.join(root))
        .filter(|root| root.is_file())
        .find_map(|root| find(&root, &wanted))
}

/// Whether `file` declares a module in place (`mod x { .. }`, also inside
/// `verus!`), which `--verify-module` of the file's own module leaves out.
/// True for a file that cannot be read.
pub fn has_inline_module(file: &Path) -> bool {
    fn any(items: &[Item]) -> bool {
        items.iter().any(|item| match item {
            Item::Mod(node) => node.content.is_some() && !node.attrs.iter().any(is_cfg_test),
            Item::Macro(node)
                if node
                    .mac
                    .path
                    .segments
                    .last()
                    .is_some_and(|s| s.ident == "verus") =>
            {
                verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone())
                    .map_or(true, |body| any(&body.items))
            }
            _ => false,
        })
    }
    fs::read_to_string(file)
        .ok()
        .and_then(|text| verus_syn::parse_file(&text).ok())
        .is_none_or(|syntax| any(&syntax.items))
}

/// Exactly `#[cfg(test)]`: a module the default build leaves out.
fn is_cfg_test(attribute: &verus_syn::Attribute) -> bool {
    attribute.path().is_ident("cfg")
        && matches!(attribute.parse_args::<Meta>(), Ok(Meta::Path(path)) if path.is_ident("test"))
}

/// A file still to read: where it is, the directory its plain `mod x;` files
/// are in, and its module path.
struct Mounted {
    file: PathBuf,
    children: PathBuf,
    path: Vec<String>,
}

fn find(root: &Path, wanted: &Path) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut open = vec![Mounted {
        file: root.to_path_buf(),
        children: root.parent()?.to_path_buf(),
        path: Vec::new(),
    }];
    while let Some(at) = open.pop() {
        let Ok(real) = at.file.canonicalize() else {
            continue; // a declaration behind a cfg may name no file
        };
        if real == wanted {
            return Some(at.path.join("::"));
        }
        if !seen.insert(real) {
            continue;
        }
        let Some(syntax) = fs::read_to_string(&at.file)
            .ok()
            .and_then(|text| verus_syn::parse_file(&text).ok())
        else {
            continue;
        };
        let here = at.file.parent()?.to_path_buf();
        declared(&syntax.items, &here, &at.children, &at.path, &mut open);
    }
    None
}

/// Adds the files `items` declare. `here`: the directory a `#[path]` is
/// relative to; `children`: the one a plain `mod x;` is.
fn declared(
    items: &[Item],
    here: &Path,
    children: &Path,
    path: &[String],
    open: &mut Vec<Mounted>,
) {
    for item in items {
        match item {
            Item::Mod(node) => {
                let name = node.ident.to_string();
                let name = name.strip_prefix("r#").unwrap_or(&name).to_owned();
                let mut below = path.to_vec();
                below.push(name.clone());
                let mapped = path_attribute(&node.attrs);
                if let Some((_, inner)) = &node.content {
                    // Below an inline module both kinds are relative to a directory of its name.
                    let dir = match &mapped {
                        Some(to) => here.join(to),
                        None => children.join(&name),
                    };
                    declared(inner, &dir, &dir, &below, open);
                } else if let Some(to) = mapped {
                    // A file mounted by #[path] looks for its own modules beside itself.
                    let file = here.join(to);
                    let children = file.parent().unwrap_or(here).to_path_buf();
                    open.push(Mounted {
                        file,
                        children,
                        path: below,
                    });
                } else {
                    for file in [
                        children.join(format!("{name}.rs")),
                        children.join(&name).join("mod.rs"),
                    ] {
                        open.push(Mounted {
                            file,
                            children: children.join(&name),
                            path: below.clone(),
                        });
                    }
                }
            }
            Item::Macro(node)
                if node
                    .mac
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "verus") =>
            {
                if let Ok(body) = verus_syn::parse2::<verus_syn::File>(node.mac.tokens.clone()) {
                    declared(&body.items, here, children, path, open);
                }
            }
            _ => {}
        }
    }
}

fn path_attribute(attributes: &[verus_syn::Attribute]) -> Option<String> {
    attributes
        .iter()
        .find_map(|attribute| match &attribute.meta {
            Meta::NameValue(pair) if pair.path.is_ident("path") => match &pair.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(text),
                    ..
                }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let file = dir.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        dir
    }

    #[test]
    fn a_file_is_where_its_crate_mounts_it() {
        let dir = project(&[
            (
                "src/lib.rs",
                "mod a;\npub mod theorem;\nmod old { mod deep; }\n#[cfg(x)] mod absent;",
            ),
            ("src/a/mod.rs", "verus! { mod b; }"),
            ("src/a/b.rs", ""),
            ("src/old/deep.rs", ""),
            ("src/theorem.rs", "pub mod premises;"),
            (
                "src/theorem/premises.rs",
                "#[path = \"compose.rs\"]\nmod compose;",
            ),
            (
                "src/theorem/compose.rs",
                "#[path = \"compose_ranks.rs\"] mod ranks;\nmod plain;",
            ),
            ("src/theorem/compose_ranks.rs", ""),
            ("src/theorem/plain.rs", ""),
            ("src/stray.rs", ""),
        ]);
        let at = |name: &str| mounted_at(&dir.path().join(name));
        for (file, module) in [
            ("src/lib.rs", ""),
            ("src/a/mod.rs", "a"),
            ("src/a/b.rs", "a::b"),
            ("src/old/deep.rs", "old::deep"),
            ("src/theorem.rs", "theorem"),
            ("src/theorem/premises.rs", "theorem::premises"),
            ("src/theorem/compose.rs", "theorem::premises::compose"),
            (
                "src/theorem/compose_ranks.rs",
                "theorem::premises::compose::ranks",
            ),
            ("src/theorem/plain.rs", "theorem::premises::compose::plain"),
        ] {
            assert_eq!(at(file).as_deref(), Some(module), "{file}");
        }
        assert_eq!(at("src/stray.rs"), None);
        assert_eq!(at("src/missing.rs"), None);
    }
}
