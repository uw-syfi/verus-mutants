//! The module a source file is mounted at, read from the `mod` declarations
//! of its crate. A file's path does not say it: `#[path = "x.rs"]` mounts a
//! file under any parent, and the crate root has no name at all.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use verus_syn::{Expr, ExprLit, Item, Lit, Meta};

use crate::gate;
use crate::parallel;

/// The module path of `file` below its crate root (`a::b`), empty for the
/// root itself. `None` when no `mod` declaration reached from `src/lib.rs` or
/// `src/main.rs` mounts it (or a file on the way does not parse).
pub fn mounted_at(file: &Path) -> Option<String> {
    let wanted = file.canonicalize().ok()?;
    roots(src_of(file)?).find_map(|root| find(&root, &wanted))
}

/// The nearest directory `src` above `file`.
fn src_of(file: &Path) -> Option<&Path> {
    file.ancestors()
        .skip(1)
        .find(|dir| dir.file_name().is_some_and(|name| name == "src"))
}

/// The crate roots in the directory `src`, in the order in which [`mounted_at`] asks them.
fn roots(src: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let roots = ["lib.rs", "main.rs"].into_iter();
    roots
        .map(|root| src.join(root))
        .filter(|root| root.is_file())
}

/// What [`mounted_at`] says of every file below some `src` directories, each crate there read once. By directory: another crate can mount the same file under
/// another name.
#[derive(Default)]
pub struct Mounts(BTreeMap<PathBuf, BTreeMap<PathBuf, String>>);

impl Mounts {
    /// Of the crates that hold `files`.
    pub fn of<'f>(files: impl IntoIterator<Item = &'f Path>) -> Mounts {
        let crates: BTreeSet<&Path> = files.into_iter().filter_map(src_of).collect();
        let crates: Vec<&Path> = crates.into_iter().collect();
        let read = |src: &&Path| {
            let mut mounts = BTreeMap::new();
            for root in roots(src) {
                walk(&root, false, |real, path| {
                    // A file that is mounted twice has its first place, as `mounted_at` says.
                    let place = mounts.entry(real.to_path_buf());
                    place.or_insert_with(|| path.join("::"));
                    true
                });
            }
            (src.to_path_buf(), mounts)
        };
        Mounts(parallel::map(&crates, read).into_iter().collect())
    }

    pub fn at(&self, file: &Path) -> Option<&str> {
        let mounts = self.0.get(src_of(file)?)?;
        mounts.get(&file.canonicalize().ok()?).map(String::as_str)
    }
}

/// A file still to read: where it is, the directory its plain `mod x;` files
/// are in, and its module path.
struct Mounted {
    file: PathBuf,
    children: PathBuf,
    path: Vec<String>,
}

fn find(root: &Path, wanted: &Path) -> Option<String> {
    let mut found = None;
    walk(root, false, |real, path| {
        if real == wanted {
            found = Some(path.join("::"));
        }
        found.is_none()
    });
    found
}

/// The source files of the package at `package`, by whether the build its tests' plain code is in holds them.
#[derive(Default)]
pub struct Sources {
    /// Mounted with every `cfg` on the way true (`gate::left_out`): the code the tests run.
    pub built: BTreeSet<PathBuf>,
    /// Mounted by some `mod` declaration, whatever its `cfg`.
    pub mounted: BTreeSet<PathBuf>,
}

pub fn sources(package: &Path) -> Sources {
    let src = package.join("src");
    let mut roots = vec![src.join("lib.rs"), src.join("main.rs")];
    for entry in fs::read_dir(src.join("bin"))
        .into_iter()
        .flatten()
        .flatten()
    {
        roots.push(entry.path());
        roots.push(entry.path().join("main.rs"));
    }
    let mut sources = Sources::default();
    for root in roots.iter().filter(|root| root.is_file()) {
        walk(root, true, |real, _| {
            sources.built.insert(real.to_path_buf());
            true
        });
        walk(root, false, |real, _| {
            sources.mounted.insert(real.to_path_buf());
            true
        });
    }
    sources
}

/// The module path of the code inside the modules `inline` of a file mounted at `file` (`a::b`, empty for the crate root).
pub fn within(file: &str, inline: &[String]) -> String {
    let file = Some(file).filter(|path| !path.is_empty());
    file.into_iter()
        .chain(inline.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("::")
}

/// The files the library with the crate root `root` mounts, whatever their `cfg`: the root, and every file its `mod`
/// declarations reach. Real paths, as `Path::canonicalize` gives them.
pub fn library(root: &Path) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    walk(root, false, |real, _| {
        files.insert(real.to_path_buf());
        true
    });
    files
}

/// Calls `visit` with each file mounted from the crate root `root` and its module path, until it returns false.
/// `built`: leave out the modules whose `cfg` is false (`gate::left_out`).
fn walk(root: &Path, built: bool, mut visit: impl FnMut(&Path, &[String]) -> bool) {
    let mut seen = BTreeSet::new();
    let mut open = vec![Mounted {
        file: root.to_path_buf(),
        children: root.parent().unwrap_or(root).to_path_buf(),
        path: Vec::new(),
    }];
    while let Some(at) = open.pop() {
        let Ok(real) = at.file.canonicalize() else {
            continue; // a declaration behind a cfg may name no file
        };
        if !visit(&real, &at.path) {
            return;
        }
        if !seen.insert(real) {
            continue;
        }
        let Some(syntax) = fs::read_to_string(&at.file)
            .ok()
            .filter(|text| says_mod(text))
            .and_then(|text| gate::parse(&text).ok())
        else {
            continue;
        };
        let here = at.file.parent().unwrap_or(&at.file).to_path_buf();
        declared(
            &syntax.items,
            built,
            &here,
            &at.children,
            &at.path,
            &mut open,
        );
    }
}

/// Whether the word `mod` is in `text`. A file without it declares no module, so it need not be parsed.
fn says_mod(text: &str) -> bool {
    let part = |c: Option<char>| c.is_some_and(|c| c == '_' || c.is_alphanumeric());
    text.match_indices("mod").any(|(at, word)| {
        !part(text[..at].chars().next_back()) && !part(text[at + word.len()..].chars().next())
    })
}

/// Adds the files `items` declare. `here`: the directory a `#[path]` is
/// relative to; `children`: the one a plain `mod x;` is.
fn declared(
    items: &[Item],
    built: bool,
    here: &Path,
    children: &Path,
    path: &[String],
    open: &mut Vec<Mounted>,
) {
    for item in items {
        match item {
            Item::Mod(node) if built && gate::left_out(&node.attrs) => {}
            Item::Mod(node) => {
                let name = gate::module_name(node);
                let mut below = path.to_vec();
                below.push(name.clone());
                let mapped = path_attribute(&node.attrs);
                if let Some((_, inner)) = &node.content {
                    // Below an inline module both kinds are relative to a directory of its name.
                    let dir = match &mapped {
                        Some(to) => here.join(to),
                        None => children.join(&name),
                    };
                    declared(inner, built, &dir, &dir, &below, open);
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
                    declared(&body.items, built, here, children, path, open);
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
    fn the_word_mod_is_found_wherever_a_declaration_has_it() {
        for text in [
            "mod a;",
            "pub mod a { }",
            "x;mod\ta;",
            "pub(crate) mod/**/a;",
            "modern; mod\na;",
        ] {
            assert!(says_mod(text), "{text}");
        }
        for text in ["", "modern", "a_mod", "model::x", "mod_a", "élmod"] {
            assert!(!says_mod(text), "{text}");
        }
    }

    #[test]
    fn a_file_is_where_its_crate_mounts_it() {
        let dir = project(&[
            (
                "src/lib.rs",
                "mod a;\npub mod theorem;\nmod old { mod deep; }\n#[cfg(x)] mod absent;",
            ),
            ("src/a/mod.rs", "verus! { mod b; }\n#[cfg(test)] mod tests;"),
            ("src/a/b.rs", ""),
            ("src/a/tests.rs", ""),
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
        // The crate read once says the same.
        let mounts = Mounts::of([dir.path().join("src/old/deep.rs").as_path()]);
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
            assert_eq!(mounts.at(&dir.path().join(file)), Some(module), "{file}");
        }
        let sources = sources(dir.path());
        let has = |set: &BTreeSet<PathBuf>, name: &str| {
            set.contains(&dir.path().join(name).canonicalize().unwrap())
        };
        assert!(has(&sources.built, "src/theorem/compose_ranks.rs"));
        assert!(!has(&sources.built, "src/a/tests.rs") && has(&sources.mounted, "src/a/tests.rs"));
        assert!(!has(&sources.mounted, "src/stray.rs"));
        assert_eq!(library(&dir.path().join("src/lib.rs")), sources.mounted);
        assert_eq!(at("src/stray.rs"), None);
        assert_eq!(mounts.at(&dir.path().join("src/stray.rs")), None);
        assert_eq!(at("src/missing.rs"), None);
    }

    /// Crates that mount files of each other, a file outside every `src`, a `src` below `src` and links, as the reader read-24373-neon gave them on 2026-12-27:
    /// the crates read once say of each file what `mounted_at` says, whichever other crates are read beside.
    #[test]
    fn crates_read_once_say_what_mounted_at_says_of_shared_files() {
        let dir = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "a/src/lib.rs",
            "#[path = \"../../b/src/x.rs\"]\nmod from_a;\n#[path = \"../../shared/y.rs\"]\nmod shared_y;\nmod own;\nmod src;\n",
        );
        write("a/src/own.rs", "");
        write("a/src/src/mod.rs", "mod foo;\n");
        write("a/src/src/foo.rs", "");
        write("b/src/lib.rs", "mod x;\nmod link;\n");
        write("b/src/main.rs", "mod x;\nmod only_main;\n");
        write("b/src/x.rs", "");
        write("b/src/only_main.rs", "");
        write("shared/y.rs", "");
        let link = |to: &str, at: &str| {
            fs::create_dir_all(dir.path().join(at).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(dir.path().join(to), dir.path().join(at)).unwrap();
        };
        link("a/src/own.rs", "b/src/link.rs");
        link("a/src/own.rs", "other/link.rs");
        let wanted = [
            ("a/src/lib.rs", Some("")),
            ("a/src/own.rs", Some("own")),
            ("a/src/src/foo.rs", None),
            ("b/src/x.rs", Some("x")),
            ("b/src/only_main.rs", Some("only_main")),
            ("b/src/link.rs", Some("link")),
            ("other/link.rs", None),
            ("shared/y.rs", None),
        ];
        let files: Vec<PathBuf> = wanted.iter().map(|(f, _)| dir.path().join(f)).collect();
        let mounts = Mounts::of(files.iter().map(PathBuf::as_path));
        for ((name, module), file) in wanted.iter().zip(&files) {
            assert_eq!(mounted_at(file).as_deref(), *module, "{name}");
            assert_eq!(mounts.at(file), *module, "{name}, read once");
        }
    }
}
