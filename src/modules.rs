//! **The module tree of a crate**: which Verus module each source file is.
//!
//! `--verify-module` takes a module path, not a file. A file's path below
//! `src/` names its module only when no `#[path]` attribute moves it:
//! `theorem/premises.rs` declaring `#[path = "compose.rs"] mod compose;` makes
//! `theorem/compose.rs` the module `theorem::premises::compose`, not
//! `theorem::compose`. So the map walks the crate from its root file the way
//! rustc loads it: every `mod name;` (at the top level, inside inline modules
//! and inside `verus!`), with or without `#[path]`.
//!
//! The walk ignores `#[cfg]`: a module compiled only under a feature is still
//! that module, and a run without the feature reports it missing.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use verus_syn::{Expr, ExprLit, Item, ItemMod, Lit, Meta};

/// Each file reachable from `crate_root` (canonical path) and its module path
/// (`a::b`; empty for the crate root itself). A file that does not parse ends
/// its branch; a file loaded twice keeps its first module.
pub fn module_map(crate_root: &Path) -> BTreeMap<PathBuf, String> {
    let mut map = BTreeMap::new();
    let Ok(root) = crate_root.canonicalize() else {
        return map;
    };
    let directory = root.parent().map(Path::to_path_buf).unwrap_or_default();
    load(&root, &directory, &mut Vec::new(), &mut map);
    map
}

/// Loads `file` as the module `path`. `children` is the directory its
/// `mod name;` items resolve in without `#[path]`.
fn load(file: &Path, children: &Path, path: &mut Vec<String>, map: &mut BTreeMap<PathBuf, String>) {
    if map.contains_key(file) {
        return;
    }
    map.insert(file.to_path_buf(), path.join("::"));
    let Some(syntax) = fs::read_to_string(file)
        .ok()
        .and_then(|source| verus_syn::parse_file(&source).ok())
    else {
        return;
    };
    let file_directory = file.parent().map(Path::to_path_buf).unwrap_or_default();
    let scope = Scope {
        file_directory: &file_directory,
        children: children.to_path_buf(),
        inline: false,
    };
    items(&syntax.items, &scope, path, map);
}

/// Where the `mod` items of one module body resolve.
struct Scope<'a> {
    /// The directory of the file the items are written in: a top-level
    /// `#[path]` resolves here.
    file_directory: &'a Path,
    /// The directory of this body's child module files (`name.rs`,
    /// `name/mod.rs`), and of an inline module's `#[path]`.
    children: PathBuf,
    /// Whether this is the body of an inline module (`mod name { .. }`).
    inline: bool,
}

fn items(
    items: &[Item],
    scope: &Scope,
    path: &mut Vec<String>,
    map: &mut BTreeMap<PathBuf, String>,
) {
    for item in items {
        match item {
            Item::Mod(module) => item_mod(module, scope, path, map),
            Item::Macro(mac)
                if mac
                    .mac
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "verus") =>
            {
                if let Ok(body) = verus_syn::parse2::<verus_syn::File>(mac.mac.tokens.clone()) {
                    self::items(&body.items, scope, path, map);
                }
            }
            _ => {}
        }
    }
}

fn item_mod(
    module: &ItemMod,
    scope: &Scope,
    path: &mut Vec<String>,
    map: &mut BTreeMap<PathBuf, String>,
) {
    let name = module.ident.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name).to_owned();
    let attribute = path_attribute(module);
    path.push(name.clone());
    match &module.content {
        Some((_, body)) => {
            // An inline module: its children resolve one directory down.
            let children = scope.children.join(attribute.as_deref().unwrap_or(&name));
            let inner = Scope {
                file_directory: scope.file_directory,
                children,
                inline: true,
            };
            items(body, &inner, path, map);
        }
        None => {
            let file = match &attribute {
                // A top-level `#[path]` is relative to the declaring file's
                // directory; inside an inline module, to that module's
                // directory.
                Some(relative) if scope.inline => scope.children.join(relative),
                Some(relative) => scope.file_directory.join(relative),
                None => {
                    let flat = scope.children.join(format!("{name}.rs"));
                    if flat.is_file() {
                        flat
                    } else {
                        scope.children.join(&name).join("mod.rs")
                    }
                }
            };
            if let Ok(file) = file.canonicalize() {
                let directory = file.parent().map(Path::to_path_buf).unwrap_or_default();
                // A file loaded through `#[path]`, and a `mod.rs`, hold their
                // children beside them; any other file, in the directory of
                // its own name.
                let children =
                    if attribute.is_some() || file.file_name().is_some_and(|f| f == "mod.rs") {
                        directory
                    } else {
                        directory.join(&name)
                    };
                load(&file, &children, path, map);
            }
        }
    }
    path.pop();
}

fn path_attribute(module: &ItemMod) -> Option<String> {
    module
        .attrs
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
    use super::module_map;
    use std::fs;
    use std::path::Path;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn modules_follow_path_attributes_inline_modules_and_verus_blocks() {
        let directory = tempfile::tempdir().unwrap();
        let src = directory.path().join("src");
        write(&src, "lib.rs", "pub mod theorem;\nverus! { mod spec; }\nmod outer { mod inner; #[path = \"far.rs\"] mod far; }\n#[cfg(feature = \"x\")] mod gated;\n");
        // A non-mod-rs file: its plain children live in `theorem/`.
        write(&src, "theorem.rs", "mod premises;\nmod enums;\n");
        write(&src, "theorem/enums.rs", "");
        // A top-level `#[path]` resolves beside the declaring file.
        write(
            &src,
            "theorem/premises.rs",
            "#[path = \"compose.rs\"]\nmod compose;\n",
        );
        // A file loaded through `#[path]` holds its children beside it.
        write(
            &src,
            "theorem/compose.rs",
            "#[path = \"compose_serve.rs\"] mod serve;\nmod facts;\n",
        );
        write(&src, "theorem/compose_serve.rs", "");
        write(&src, "theorem/facts.rs", "");
        write(&src, "spec/mod.rs", "mod leaf;\n");
        write(&src, "spec/leaf.rs", "");
        // An inline module's children, and its `#[path]`, resolve one directory down.
        write(&src, "outer/inner.rs", "");
        write(&src, "outer/far.rs", "");
        write(&src, "gated.rs", "");
        write(&src, "orphan.rs", "");

        let map = module_map(&src.join("lib.rs"));
        let module = |file: &str| map.get(&src.join(file).canonicalize().unwrap()).cloned();
        assert_eq!(module("lib.rs").as_deref(), Some(""));
        assert_eq!(module("theorem.rs").as_deref(), Some("theorem"));
        assert_eq!(
            module("theorem/enums.rs").as_deref(),
            Some("theorem::enums")
        );
        assert_eq!(
            module("theorem/premises.rs").as_deref(),
            Some("theorem::premises")
        );
        assert_eq!(
            module("theorem/compose.rs").as_deref(),
            Some("theorem::premises::compose")
        );
        assert_eq!(
            module("theorem/compose_serve.rs").as_deref(),
            Some("theorem::premises::compose::serve")
        );
        assert_eq!(
            module("theorem/facts.rs").as_deref(),
            Some("theorem::premises::compose::facts")
        );
        assert_eq!(module("spec/mod.rs").as_deref(), Some("spec"));
        assert_eq!(module("spec/leaf.rs").as_deref(), Some("spec::leaf"));
        assert_eq!(module("outer/inner.rs").as_deref(), Some("outer::inner"));
        assert_eq!(module("outer/far.rs").as_deref(), Some("outer::far"));
        assert_eq!(module("gated.rs").as_deref(), Some("gated"));
        assert_eq!(module("orphan.rs"), None);
    }
}
