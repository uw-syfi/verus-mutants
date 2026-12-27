//! The edits of a planted control that is kept outside the source, in its `[planted_features.expect]` entry.
//!
//! Each edit names its file and its place there: `replace`, a text matched as Rust tokens (`crate::find`), inside the
//! function `fn` when given; or `before` or `after`, a function whose item the planted text goes next to. A place must be
//! found exactly once. An edit whose place is gone or ambiguous is an error with the control's name in every command, so
//! a change of the source can never make a control do nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::find;
use crate::model::Edit;

/// Where one edit goes in the clean text of its file, and the text that goes there.
struct Placed<'a> {
    start: usize,
    end: usize,
    with: std::borrow::Cow<'a, str>,
}

fn place<'a>(edit: &'a Edit, source: &str) -> Result<Placed<'a>, String> {
    match (&edit.replace, &edit.before, &edit.after) {
        (Some(replace), None, None) => {
            let spans = find::spans(source, replace, edit.function.as_deref(), 1)?;
            Ok(Placed {
                start: spans[0].0,
                end: spans[0].1,
                with: find::replacement(replace, &edit.with).into(),
            })
        }
        (None, Some(function), None) if edit.function.is_none() => {
            let (start, _) = find::function(source, function)?;
            Ok(Placed {
                start,
                end: start,
                with: format!("{}\n", edit.with.trim()).into(),
            })
        }
        (None, None, Some(function)) if edit.function.is_none() => {
            let (_, end) = find::function(source, function)?;
            Ok(Placed {
                start: end,
                end,
                with: format!("\n{}", edit.with.trim()).into(),
            })
        }
        _ => Err("needs one of `replace` (with or without `fn`), `before` or `after`".into()),
    }
}

/// A file, and the bytes of its clean text that an edit takes the place of.
pub type Place<'e> = (&'e Path, usize, usize);

/// Where `edits` change their files: each file, and the bytes of its clean text that go (none, for text put between).
pub fn places(
    edits: &[Edit],
    mut read: impl FnMut(&Path) -> Result<String, String>,
) -> Result<Vec<Place<'_>>, String> {
    edits
        .iter()
        .map(|edit| {
            let source = read(&edit.file)?;
            let placed = place(edit, &source)?;
            Ok((edit.file.as_path(), placed.start, placed.end))
        })
        .collect()
}

/// The planted texts of the files that `edits` change, read through `read`. All places are found in the clean text, so
/// no edit sees another one. `Err`: the rest of a sentence that starts with the control's name.
pub fn plant(
    edits: &[Edit],
    mut read: impl FnMut(&Path) -> Result<String, String>,
) -> Result<BTreeMap<PathBuf, String>, String> {
    let mut by_file: BTreeMap<&Path, Vec<&Edit>> = BTreeMap::new();
    for edit in edits {
        by_file.entry(&edit.file).or_default().push(edit);
    }
    let mut planted = BTreeMap::new();
    for (file, edits) in by_file {
        let shown = file.display();
        let source = read(file)?;
        let mut placed = edits
            .into_iter()
            .map(|edit| place(edit, &source).map_err(|why| format!("edit of {shown}: {why}")))
            .collect::<Result<Vec<_>, _>>()?;
        placed.sort_by_key(|p| (p.start, p.end));
        if placed.windows(2).any(|p| p[1].start < p[0].end) {
            return Err(format!("edit of {shown}: two edits overlap"));
        }
        let mut text = source.clone();
        for p in placed.iter().rev() {
            text.replace_range(p.start..p.end, &p.with);
        }
        let same =
            find::same_as_clean(&source, &text).map_err(|why| format!("edit of {shown} {why}"))?;
        if same {
            return Err(format!("edit of {shown}: it changes nothing"));
        }
        planted.insert(file.to_path_buf(), text);
    }
    Ok(planted)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "fn a() {\n    go(1);\n}\n\nfn b() {\n    go(1);\n}\n";

    fn edit(replace: Option<&str>, function: Option<&str>, with: &str) -> Edit {
        Edit {
            file: "x.rs".into(),
            function: function.map(str::to_owned),
            replace: replace.map(str::to_owned),
            before: None,
            after: None,
            with: with.to_owned(),
        }
    }

    fn planted(edits: &[Edit]) -> Result<String, String> {
        plant(edits, |_| Ok(SOURCE.to_owned())).map(|mut p| p.remove(Path::new("x.rs")).unwrap())
    }

    #[test]
    fn a_text_is_replaced_in_the_named_function_only() {
        let text = planted(&[edit(Some("go(1);"), Some("b"), "go(2);")]).unwrap();
        assert_eq!(text, "fn a() {\n    go(1);\n}\n\nfn b() {\n    go(2);\n}\n");
    }

    #[test]
    fn a_place_that_is_gone_or_found_twice_is_an_error() {
        let gone = planted(&[edit(Some("go(3);"), Some("b"), "")]).unwrap_err();
        assert!(gone.contains("x.rs") && gone.contains("found 0"), "{gone}");
        let twice = planted(&[edit(Some("go(1);"), None, "")]).unwrap_err();
        assert!(twice.contains("found 2"), "{twice}");
        let nobody = planted(&[edit(Some("go(1);"), Some("c"), "")]).unwrap_err();
        assert!(nobody.contains("no function `c`"), "{nobody}");
    }

    #[test]
    fn an_item_goes_next_to_a_function() {
        let mut before = edit(None, None, "fn p() {}");
        before.before = Some("b".into());
        assert_eq!(
            planted(&[before]).unwrap(),
            "fn a() {\n    go(1);\n}\n\nfn p() {}\nfn b() {\n    go(1);\n}\n"
        );
        let mut after = edit(None, None, "fn p() {}\n");
        after.after = Some("a".into());
        assert_eq!(
            planted(&[after]).unwrap(),
            "fn a() {\n    go(1);\n}\nfn p() {}\n\nfn b() {\n    go(1);\n}\n"
        );
    }

    #[test]
    fn edits_that_overlap_change_nothing_or_name_no_place_are_refused() {
        let over = [
            edit(Some("go(1); }"), Some("a"), "}"),
            edit(Some("go(1);"), Some("a"), ""),
        ];
        assert!(planted(&over).unwrap_err().contains("overlap"));
        let nothing = planted(&[edit(Some("go(1);"), Some("a"), "go( 1 ); // same")]).unwrap_err();
        assert!(nothing.contains("changes nothing"), "{nothing}");
        assert!(planted(&[edit(None, None, "x")])
            .unwrap_err()
            .contains("needs one of"));
        let mut both = edit(Some("go(1);"), None, "");
        both.after = Some("a".into());
        assert!(planted(&[both]).unwrap_err().contains("needs one of"));
    }
}
