//! Where a manual mutant's `replace` text occurs in its file.
//!
//! The text is compared as Rust tokens, not bytes: whitespace, line breaks
//! and comments between tokens do not matter, so a `replace` written on one
//! line still matches the same code after `rustfmt` splits it over three. Each
//! occurrence must start and end on token boundaries (`a.b` does not match
//! inside `xa.b`). With `fn` set, only occurrences inside that function's item
//! (its attributes, signature, contract and body) count; the same text
//! elsewhere in the file is neither matched nor edited.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use crate::discover::{functions, functions_kept, parse_error};
use crate::site::named;

/// One token: its byte range in the text it was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Token {
    start: usize,
    end: usize,
}

/// Rust's multi-character operators, longest first, so `>>=` is read as one
/// token and `&&` is not `& &` (as rustc's lexer reads them).
const OPERATORS: &[&str] = &[
    "<<=", ">>=", "...", "..=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=",
    "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>", "..",
];

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// The tokens of `text`, skipping whitespace and comments (doc comments
/// too). Identifiers and keywords, lifetimes, numbers, string, byte-string,
/// raw-string and character literals are one token each; so are the
/// operators of [`OPERATORS`]; any other character is a token of its own. An
/// unterminated literal or block comment is an error.
fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let bytes = text.as_bytes();
    let char_at = |i: usize| text[i..].chars().next();
    let mut found = Vec::new();
    let mut i = 0;
    while let Some(c) = char_at(i) {
        let start = i;
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if text[i..].starts_with("//") {
            i = text[i..].find('\n').map_or(text.len(), |n| i + n);
            continue;
        }
        if text[i..].starts_with("/*") {
            let mut depth = 0usize;
            loop {
                if text[i..].starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if text[i..].starts_with("*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else if let Some(c) = char_at(i) {
                    i += c.len_utf8();
                } else {
                    return Err(format!("unterminated block comment at byte {start}"));
                }
            }
            continue;
        }
        if is_ident_start(c) {
            while let Some(c) = char_at(i).filter(|c| is_ident_continue(*c)) {
                i += c.len_utf8();
            }
            let word = &text[start..i];
            let next = char_at(i);
            let raw = matches!(word, "r" | "br" | "cr") && matches!(next, Some('"' | '#'));
            if raw && text[i..].trim_start_matches('#').starts_with('"') {
                i = raw_string_end(text, i)
                    .ok_or_else(|| format!("unterminated raw string at byte {start}"))?;
            } else if word == "r" && next == Some('#') {
                // A raw identifier, `r#name`.
                i += 1;
                while let Some(c) = char_at(i).filter(|c| is_ident_continue(*c)) {
                    i += c.len_utf8();
                }
            } else if matches!(word, "b" | "c") && next == Some('"') {
                i = quoted_end(text, i, '"')
                    .ok_or_else(|| format!("unterminated string at byte {start}"))?;
            } else if word == "b" && next == Some('\'') {
                i = quoted_end(text, i, '\'')
                    .ok_or_else(|| format!("unterminated byte literal at byte {start}"))?;
            }
        } else if c.is_ascii_digit() {
            i += 1;
            let mut seen_dot = false;
            while let Some(c) = char_at(i) {
                let after = char_at(i + c.len_utf8());
                if is_ident_continue(c) {
                    let exponent = matches!(c, 'e' | 'E')
                        && matches!(after, Some('+' | '-'))
                        && text[i + 2..].starts_with(|d: char| d.is_ascii_digit());
                    i += if exponent { 2 } else { c.len_utf8() };
                } else if c == '.' && !seen_dot && after.is_some_and(|d| d.is_ascii_digit()) {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
        } else if c == '"' {
            i = quoted_end(text, i, '"')
                .ok_or_else(|| format!("unterminated string at byte {start}"))?;
        } else if c == '\'' {
            // `'x'` or `'\n'` is a character literal; `'a` is a lifetime or label.
            let next = char_at(i + 1);
            let char_literal = next == Some('\\')
                || next.is_some_and(|n| char_at(i + 1 + n.len_utf8()) == Some('\''));
            if char_literal {
                i = quoted_end(text, i, '\'')
                    .ok_or_else(|| format!("unterminated character literal at byte {start}"))?;
            } else {
                i += 1;
                while let Some(c) = char_at(i).filter(|c| is_ident_continue(*c)) {
                    i += c.len_utf8();
                }
            }
        } else if let Some(op) = OPERATORS.iter().find(|op| text[i..].starts_with(**op)) {
            i += op.len();
        } else {
            i += c.len_utf8();
        }
        debug_assert!(i > start && i <= bytes.len());
        found.push(Token { start, end: i });
    }
    Ok(found)
}

/// [`tokens`] of a clean source file, read once however many controls edit it.
fn tokens_kept(text: &str) -> Result<Arc<Vec<Token>>, String> {
    type Kept = HashMap<String, Result<Arc<Vec<Token>>, String>>;
    static KEPT: LazyLock<Mutex<Kept>> = LazyLock::new(Mutex::default);
    let kept = || KEPT.lock().expect("a reader panicked");
    if let Some(known) = kept().get(text) {
        return known.clone();
    }
    // Two threads may read one text side by side; both read the same.
    let found = tokens(text).map(Arc::new);
    kept().insert(text.to_owned(), found.clone());
    found
}

/// The end of the literal quoted by `quote` that opens at `open`, honoring
/// backslash escapes.
fn quoted_end(text: &str, open: usize, quote: char) -> Option<usize> {
    let mut chars = text[open + 1..].char_indices();
    while let Some((at, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == quote {
            return Some(open + 1 + at + 1);
        }
    }
    None
}

/// The end of the raw string whose `#`s (or opening quote) start at `at`.
fn raw_string_end(text: &str, at: usize) -> Option<usize> {
    let hashes = text[at..].len() - text[at..].trim_start_matches('#').len();
    let body = at + hashes + 1;
    let close = format!("\"{}", "#".repeat(hashes));
    text[body..].find(&close).map(|n| body + n + close.len())
}

/// The byte ranges of the non-overlapping occurrences, left to right, of
/// `find`'s tokens in `source`, counting only the source tokens that lie in
/// one of `within` (each a byte range) when given.
fn occurrences(
    source: &str,
    find: &str,
    within: Option<&[(usize, usize)]>,
) -> Result<Vec<(usize, usize)>, String> {
    let wanted =
        tokens(find).map_err(|why| format!("has a replace text that does not lex: {why}"))?;
    if wanted.is_empty() {
        return Err("has a replace text with no tokens".into());
    }
    let have = tokens_kept(source).map_err(|why| format!("has a file that does not lex: {why}"))?;
    let text = |t: &Token, of: &str| of[t.start..t.end].to_owned();
    let wanted: Vec<String> = wanted.iter().map(|t| text(t, find)).collect();
    let inside = |t: &Token| {
        within.is_none_or(|ranges| ranges.iter().any(|(s, e)| *s <= t.start && t.end <= *e))
    };
    let mut found = Vec::new();
    let mut i = 0;
    while i + wanted.len() <= have.len() {
        let window = &have[i..i + wanted.len()];
        if window.iter().all(inside)
            && window
                .iter()
                .zip(&wanted)
                .all(|(t, w)| source[t.start..t.end] == **w)
        {
            found.push((window[0].start, window[wanted.len() - 1].end));
            i += wanted.len();
        } else {
            i += 1;
        }
    }
    Ok(found)
}

/// The byte ranges of the items of the function `function` (a name, or
/// `Type::method`) in `source`: one, or several same-named `#[cfg]`
/// alternatives of one function (see [`crate::site::named`]).
fn function_ranges(source: &str, function: &str) -> Result<Vec<(usize, usize)>, String> {
    let fns = functions_kept(source)
        .or_else(|| plain_rust_functions(source, function).map(Arc::new))
        .ok_or_else(|| {
            let why = parse_error(source).unwrap_or_default();
            format!("names fn {function}, but its file does not parse ({why})")
        })?;
    let found = named(&fns, function).map_err(|why| format!("names fn {function}: {why}"))?;
    Ok(found.iter().map(|f| f.bytes).collect())
}

/// The words the Verus parser reserves that plain Rust does not (a field
/// named `exec` or a method named `open` is ordinary Rust).
const VERUS_KEYWORDS: &[&str] = &[
    "spec",
    "proof",
    "axiom",
    "exec",
    "open",
    "closed",
    "uninterp",
    "ghost",
    "tracked",
    "requires",
    "recommends",
    "ensures",
    "default_ensures",
    "returns",
    "decreases",
    "with",
    "opens_invariants",
    "invariant_except_break",
    "no_unwind",
    "invariant",
    "invariant_ensures",
    "assert",
    "assume",
    "reveal",
    "reveal_with_fuel",
    "hide",
    "implies",
    "by",
    "forall",
    "exists",
    "choose",
    "is",
    "isnt",
    "FnSpec",
    "spec_fn",
    "proof_fn",
    "via",
    "when",
    "any",
    "none",
    "has",
    "hasnt",
    "global",
    "size_of",
    "layout",
    "matches",
    "broadcast",
    "group",
    "assume_specification",
    "atomically",
    "outer_mask",
    "inner_mask",
    "no_abort",
];

/// The functions of a plain Rust file (no `verus!`) that the Verus parser
/// refuses because it uses a Verus keyword as a name: each such word, except
/// the parts of `function`, is replaced by a placeholder of the same length,
/// so every line, column and byte offset stays where it was. `None` for a
/// Verus file or one that still does not parse.
fn plain_rust_functions(source: &str, function: &str) -> Option<Vec<crate::discover::FnSpan>> {
    if source.contains("verus!") {
        return None;
    }
    let keep: Vec<&str> = function.split("::").collect();
    let mut masked = source.to_owned();
    for t in tokens(source).ok()? {
        let word = &source[t.start..t.end];
        if VERUS_KEYWORDS.contains(&word) && !keep.contains(&word) {
            let placeholder = format!("z{}", "_".repeat(word.len() - 1));
            masked.replace_range(t.start..t.end, &placeholder);
        }
    }
    functions(&masked)
}

/// The byte range of the item of the one function `function` (a name, or `Type::method`) in `source`.
pub fn function(source: &str, function: &str) -> Result<(usize, usize), String> {
    match function_ranges(source, function)?.as_slice() {
        [range] => Ok(*range),
        ranges => Err(format!("names fn {function}: found {} times", ranges.len())),
    }
}

/// The byte ranges of the Rust tokens of `text`, comments left out.
pub fn token_ranges(text: &str) -> Result<Vec<(usize, usize)>, String> {
    Ok(tokens(text)?.iter().map(|t| (t.start, t.end)).collect())
}

/// Whether two texts are the same Rust tokens: whitespace and comments do not count.
pub fn same_tokens(a: &str, b: &str) -> Result<bool, String> {
    same(a, &tokens(a).map_err(no_lex)?, b)
}

/// [`same_tokens`] of a clean source file, whose tokens are kept, and a planted text of it.
pub fn same_as_clean(clean: &str, planted: &str) -> Result<bool, String> {
    same(clean, &tokens_kept(clean).map_err(no_lex)?, planted)
}

fn same(a: &str, left: &[Token], b: &str) -> Result<bool, String> {
    let right = tokens(b).map_err(no_lex)?;
    let texts = left.iter().map(|t| &a[t.start..t.end]);
    Ok(texts.eq(right.iter().map(|t| &b[t.start..t.end])))
}

fn no_lex(why: String) -> String {
    format!("has a text that does not lex: {why}")
}

/// Where a manual mutant's replace text `find` occurs in `source`: inside the
/// function `function` when given, else anywhere. Exactly `expected`
/// occurrences must be found; otherwise the error says how many there are and,
/// for a scoped mutant, where the text lies outside the function. Each error
/// reads as the rest of a sentence that starts with "manual mutant <id> ".
pub fn spans(
    source: &str,
    find: &str,
    function: Option<&str>,
    expected: usize,
) -> Result<Vec<(usize, usize)>, String> {
    let within = function
        .map(|function| function_ranges(source, function))
        .transpose()?;
    let found = occurrences(source, find, within.as_deref())?;
    if found.len() == expected {
        return Ok(found);
    }
    let line = |at: usize| source[..at].matches('\n').count() + 1;
    let Some(function) = function else {
        return Err(format!(
            "expected {expected} occurrence(s), found {}",
            found.len()
        ));
    };
    let all = occurrences(source, find, None)?;
    let outside: Vec<String> = all
        .iter()
        .filter(|span| !found.contains(span))
        .map(|(start, _)| format!("line {}", line(*start)))
        .collect();
    let elsewhere = if outside.is_empty() {
        String::new()
    } else {
        format!(
            "; outside it at {} (not counted: the mutant names fn {function})",
            outside.join(", ")
        )
    };
    Err(format!(
        "expected {expected} occurrence(s) in fn {function}, found {}{elsewhere}",
        found.len()
    ))
}

/// `replacement` trimmed of the leading (trailing) whitespace that `find`
/// also starts (ends) with: a match spans tokens only, so the whitespace
/// around `find` is not replaced and must not be inserted twice.
pub fn replacement<'a>(find: &str, replacement: &'a str) -> &'a str {
    let mut out = replacement;
    if find.starts_with(char::is_whitespace) {
        out = out.trim_start();
    }
    if find.ends_with(char::is_whitespace) {
        out = out.trim_end();
    }
    out
}

/// `source` with every span replaced by `with`.
pub fn apply(source: &str, spans: &[(usize, usize)], with: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for (start, end) in spans {
        out.push_str(&source[at..*start]);
        out.push_str(with);
        at = *end;
    }
    out.push_str(&source[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::{apply, occurrences, replacement, spans, tokens};

    fn texts(text: &str) -> Vec<&str> {
        tokens(text)
            .unwrap()
            .iter()
            .map(|t| &text[t.start..t.end])
            .collect()
    }

    #[test]
    fn tokens_skip_whitespace_and_comments_and_keep_literals_whole() {
        assert_eq!(
            texts("a /* x /* y */ */ >>= b // c\n'a: \"s t\" r#\"q\"# 'c' b'\\n' 1.5e-3 x.0 &&"),
            [
                "a", ">>=", "b", "'a", ":", "\"s t\"", "r#\"q\"#", "'c'", "b'\\n'", "1.5e-3", "x",
                ".", "0", "&&"
            ]
        );
        assert_eq!(texts("0..n"), ["0", "..", "n"]);
        assert_eq!(texts("r#type"), ["r#type"]);
        assert!(tokens("\"open").is_err());
        assert!(tokens("/* open").is_err());
    }

    /// Planted case 1: a find written on one line matches the same code that
    /// `rustfmt` broke over several lines, with a comment in between.
    #[test]
    fn a_whitespace_variant_of_the_find_still_matches() {
        let source =
            "fn f() {\n    if a\n        // why\n        && b {\n        go();\n    }\n}\n";
        let found = occurrences(source, "if a && b {", None).unwrap();
        assert_eq!(found.len(), 1);
        let (start, end) = found[0];
        assert!(source[start..end].starts_with("if a") && source[start..end].ends_with("b {"));
        let mutated = apply(source, &found, "if a || b {");
        assert_eq!(
            mutated,
            "fn f() {\n    if a || b {\n        go();\n    }\n}\n"
        );
    }

    #[test]
    fn matches_start_and_end_on_token_boundaries() {
        assert!(occurrences("let xa = y;", "a = y", None)
            .unwrap()
            .is_empty());
        assert_eq!(occurrences("x <= y", "x < y", None).unwrap().len(), 0);
        assert_eq!(occurrences("f(a,&b)", "f(a, &b)", None).unwrap().len(), 1);
        // Non-overlapping, left to right, like `str::matches`.
        assert_eq!(occurrences("a a a", "a a", None).unwrap().len(), 1);
    }

    /// Planted case 2: the same text outside the named function is neither
    /// counted nor edited, and a find that only occurs there is refused.
    #[test]
    fn a_find_outside_the_named_fn_is_refused() {
        let source = "fn checked(n: u8) -> bool {\n    n < 8\n}\n\nfn other(n: u8) -> bool {\n    n < 8 && n > 1\n}\n\nfn third() {}\n";
        assert_eq!(spans(source, "n < 8", None, 2).unwrap().len(), 2);
        let inside = spans(source, "n < 8", Some("checked"), 1).unwrap();
        assert_eq!(&source[..inside[0].0], "fn checked(n: u8) -> bool {\n    ");
        let why = spans(source, "n > 1", Some("checked"), 1).unwrap_err();
        assert!(
            why.contains("expected 1 occurrence(s) in fn checked, found 0; outside it at line 6 (not counted: the mutant names fn checked)"),
            "{why}"
        );
        let why = spans(source, "n < 8", Some("missing"), 1).unwrap_err();
        assert!(why.contains("no function `missing`"), "{why}");
        assert!(spans(source, "n < 8", Some("third"), 1)
            .unwrap_err()
            .contains("found 0; outside it at line 2, line 6"));
    }

    #[test]
    fn a_method_is_named_by_its_type_and_the_contract_is_in_scope() {
        let source = "verus! {\nimpl A {\n    fn get(&self) -> (r: u8)\n        ensures r < 8,\n    { 1 }\n}\nimpl B {\n    fn get(&self) -> (r: u8)\n        ensures r < 8,\n    { 2 }\n}\n}\n";
        assert!(spans(source, "r < 8", Some("get"), 1)
            .unwrap_err()
            .contains("name one as Type::method"));
        let found = spans(source, "ensures r < 8", Some("B::get"), 1).unwrap();
        assert!(source[..found[0].0].contains("impl B"));
    }

    /// A plain Rust file with a field named `exec` (a Verus keyword) still
    /// scopes: the keyword is masked for parsing only.
    #[test]
    fn a_plain_rust_file_using_a_verus_keyword_as_a_name_still_scopes() {
        let source = "struct G {\n    exec: u8,\n}\nimpl G {\n    fn open(&self) -> u8 {\n        self.exec + 1\n    }\n}\nfn other(g: &G) -> u8 {\n    g.exec + 1\n}\n";
        let found = spans(source, "exec + 1", Some("G::open"), 1).unwrap();
        assert_eq!(&source[found[0].0 - 5..found[0].1], "self.exec + 1");
        assert_eq!(
            spans(source, "exec + 1", Some("other"), 1).unwrap().len(),
            1
        );
    }

    #[test]
    fn surrounding_whitespace_of_the_find_is_not_inserted_twice() {
        assert_eq!(replacement("    if x {", "    if y {"), "if y {");
        assert_eq!(replacement("if x {", "  if y {"), "  if y {");
        assert_eq!(replacement("x;\n", "y;\n"), "y;");
    }
}
