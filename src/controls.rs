//! Planted controls in the source: the values of the compiler cfg `cfg_key` (`verus_mutant`).
//!
//! One form is accepted, inside a `cfg`, `cfg_attr` or `cfg!`: `all(feature = "mutant", verus_mutant = "mut-x")`. The
//! value alone then turns nothing on, whatever `not`, `any` or `all` stands around it. The source is read as Rust
//! tokens: comments, documentation and string literals never count, macro bodies do.

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::slots::SWITCH;

/// What a control is called in the source: the cfg, and what every name starts with.
#[derive(Clone, Copy, Debug)]
pub struct Naming<'a> {
    pub key: &'a str,
    pub prefix: &'a str,
}

/// What one file says: each control named in it, and each use of the cfg in another form, by line. `code` has, for each of
/// `names`, the tokens that it switches, with the control's own name left out: the same text says that it is the same place.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub names: Vec<(usize, String)>,
    pub code: Vec<String>,
    /// For each of `names`, whether a `use` is in what it switches.
    pub imports: Vec<bool>,
    pub faults: Vec<(usize, String)>,
}

/// Whether `name` can name a control: `prefix`, then `[a-z0-9-]+`.
pub fn is_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|own| {
        !own.is_empty()
            && own
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    })
}

/// Reads one source file. `Err`: its text cannot be split into tokens.
pub fn read(text: &str, naming: Naming<'_>) -> Result<Found, String> {
    let mut found = Found::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let tokens: TokenStream = text
        .parse()
        .map_err(|error: proc_macro2::LexError| error.to_string())?;
    let mut reader = Reader {
        naming,
        found: &mut found,
    };
    reader.code(&trees(tokens));
    Ok(found)
}

struct Reader<'a> {
    naming: Naming<'a>,
    found: &'a mut Found,
}

impl Reader<'_> {
    /// Code, or the tokens a macro takes: the cfg has no place here but in an attribute or a `cfg!`.
    fn code(&mut self, tokens: &[TokenTree]) {
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(group) => {
                    let inner = trees(group.stream());
                    let before = |back: usize| at.checked_sub(back).map(|i| &tokens[i]);
                    let punct = |back, c| before(back).is_some_and(|t| is_punct(t, c));
                    let attribute = group.delimiter() == Delimiter::Bracket
                        && (punct(1, '#') || punct(1, '!') && punct(2, '#'));
                    if attribute {
                        self.attributes(&inner);
                    } else if punct(1, '!') && before(2).is_some_and(|t| is_ident(t, "cfg")) {
                        self.predicate(&inner);
                    } else {
                        self.code(&inner);
                    }
                    let new = &self.found.names[self.found.code.len()..];
                    let code = switched(&tokens[at + 1..]);
                    let imports = !new.is_empty() && has_use(code);
                    let new_imports = new.iter().map(|_| imports);
                    self.found.imports.extend(new_imports);
                    let code: Vec<_> = new.iter().map(|(_, name)| unnamed(code, name)).collect();
                    self.found.code.extend(code);
                }
                _ if self.is_key(token) => self.fault(
                    tokens,
                    at,
                    Some("stands outside a cfg, cfg_attr or cfg!".into()),
                ),
                _ => {}
            }
        }
    }

    /// The attributes between `#[` and `]`, or after the predicate of a `cfg_attr`.
    fn attributes(&mut self, tokens: &[TokenTree]) {
        for attribute in tokens.split(|t| is_punct(t, ',')) {
            match attribute {
                [name, arguments] if is_ident(name, "cfg") => match in_parentheses(arguments) {
                    Some(inner) => self.predicate(&inner),
                    None => self.code(attribute),
                },
                [name, arguments] if is_ident(name, "cfg_attr") => {
                    let Some(inner) = in_parentheses(arguments) else {
                        self.code(attribute);
                        continue;
                    };
                    let end = inner
                        .iter()
                        .position(|t| is_punct(t, ','))
                        .unwrap_or(inner.len());
                    self.predicate(&inner[..end]);
                    self.attributes(inner.get(end + 1..).unwrap_or_default());
                }
                _ => self.code(attribute),
            }
        }
    }

    /// One cfg predicate, a comma after it allowed.
    fn predicate(&mut self, tokens: &[TokenTree]) {
        let predicate = match tokens {
            [before @ .., comma] if is_punct(comma, ',') => before,
            _ => tokens,
        };
        if let [name, arguments] = predicate {
            let combines = ["all", "any", "not"].iter().any(|n| is_ident(name, n));
            if let Some(inner) = in_parentheses(arguments).filter(|_| combines) {
                if is_ident(name, "all") {
                    if let Some(control) = self.control(&inner) {
                        let line = name.span().start().line;
                        self.found.names.push((line, control));
                        return;
                    }
                }
                for part in inner.split(|t| is_punct(t, ',')) {
                    self.predicate(part);
                }
                return;
            }
        }
        self.faults(predicate);
    }

    /// The control of `feature = "mutant", verus_mutant = "mut-x"`, exactly, a comma after it allowed.
    fn control(&self, inner: &[TokenTree]) -> Option<String> {
        let [feature, is, switch, comma, key, equals, value, rest @ ..] = inner else {
            return None;
        };
        let exact = is_ident(feature, "feature")
            && is_punct(is, '=')
            && switch.to_string() == format!("\"{SWITCH}\"")
            && is_punct(comma, ',')
            && is_ident(key, self.naming.key)
            && is_punct(equals, '=')
            && (rest.is_empty() || matches!(rest, [last] if is_punct(last, ',')));
        exact.then(|| self.name(value)).flatten()
    }

    /// The control name a plain string literal holds: the prefix, then `[a-z0-9-]+`.
    fn name(&self, value: &TokenTree) -> Option<String> {
        let TokenTree::Literal(literal) = value else {
            return None;
        };
        let text = literal.to_string();
        let name = text.strip_prefix('"')?.strip_suffix('"')?;
        is_name(name, self.naming.prefix).then(|| name.to_owned())
    }

    fn faults(&mut self, tokens: &[TokenTree]) {
        for (at, token) in tokens.iter().enumerate() {
            if let TokenTree::Group(group) = token {
                self.faults(&trees(group.stream()));
            } else if self.is_key(token) {
                self.fault(tokens, at, None);
            }
        }
    }

    /// Reports the cfg at `tokens[at]`: `why`, or what is wrong with its value or with what stands beside it.
    fn fault(&mut self, tokens: &[TokenTree], at: usize, why: Option<String>) {
        let Naming { key, prefix } = self.naming;
        let value = tokens
            .get(at + 1)
            .filter(|t| is_punct(t, '='))
            .and_then(|_| tokens.get(at + 2));
        let why = why.unwrap_or_else(|| match value {
            Some(value) => match self.name(value) {
                Some(name) => {
                    format!("must be written all(feature = \"{SWITCH}\", {key} = \"{name}\")")
                }
                None => format!("= {value} names no control (\"{prefix}[a-z0-9-]+\")"),
            },
            None => "has no value, so it names no control".into(),
        });
        let line = tokens[at].span().start().line;
        self.found.faults.push((line, format!("`{key}` {why}")));
    }

    /// The cfg, also as a raw identifier: rustc takes `r#verus_mutant` for the same one.
    fn is_key(&self, token: &TokenTree) -> bool {
        matches!(token, TokenTree::Ident(ident)
            if ident.to_string().trim_start_matches("r#") == self.naming.key)
    }
}

/// Of the tokens behind a cfg, those of the one item, statement, arm, field or expression that it switches. A block ends it
/// unless an operator, another block or `else` follows; a comma does unless it is an item, whose clauses have commas too.
fn switched(tokens: &[TokenTree]) -> &[TokenTree] {
    const ITEMS: [&str; 8] = [
        "fn",
        "impl",
        "trait",
        "mod",
        "struct",
        "enum",
        "union",
        "macro_rules",
    ];
    let mut item = false;
    for (at, token) in tokens.iter().enumerate() {
        let ends = match token {
            TokenTree::Ident(name) => {
                item |= ITEMS.iter().any(|word| name == word);
                false
            }
            TokenTree::Punct(punct) => punct.as_char() == ';' || punct.as_char() == ',' && !item,
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                match tokens.get(at + 1) {
                    Some(TokenTree::Punct(next)) => next.as_char() == '#',
                    Some(TokenTree::Group(next)) => next.delimiter() != Delimiter::Brace,
                    Some(next) => !is_ident(next, "else"),
                    None => true,
                }
            }
            _ => false,
        };
        if ends {
            return &tokens[..=at];
        }
    }
    tokens
}

/// The text of `tokens` without the control's `name`: its string and, in an identifier, its words (`mut-a-b`: `a_b`).
fn unnamed(tokens: &[TokenTree], name: &str) -> String {
    let words = name.split_once('-').map_or(name, |(_, own)| own);
    let words = words.replace('-', "_");
    let mut text = String::new();
    write_unnamed(
        tokens.iter().cloned(),
        &format!("\"{name}\""),
        &words,
        &mut text,
    );
    text
}

fn write_unnamed(
    tokens: impl Iterator<Item = TokenTree>,
    name: &str,
    words: &str,
    text: &mut String,
) {
    for token in tokens {
        match &token {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                text.push_str(open);
                write_unnamed(group.stream().into_iter(), name, words, text);
                text.push_str(close);
            }
            TokenTree::Ident(ident) => {
                let all = format!("_{ident}_").replace(&format!("_{words}_"), "_-_");
                text.push_str(&all);
            }
            TokenTree::Literal(literal) if literal.to_string() == name => text.push('_'),
            token => text.push_str(&token.to_string()),
        }
        text.push(' ');
    }
}

fn trees(tokens: TokenStream) -> Vec<TokenTree> {
    tokens.into_iter().collect()
}

fn has_use(tokens: &[TokenTree]) -> bool {
    tokens.iter().any(|token| match token {
        TokenTree::Group(group) => has_use(&trees(group.stream())),
        token => is_ident(token, "use"),
    })
}

fn is_punct(token: &TokenTree, c: char) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == c)
}

fn is_ident(token: &TokenTree, name: &str) -> bool {
    matches!(token, TokenTree::Ident(ident) if ident == name)
}

fn in_parentheses(token: &TokenTree) -> Option<Vec<TokenTree>> {
    match token {
        TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
            Some(trees(group.stream()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Found {
        let naming = Naming {
            key: "verus_mutant",
            prefix: "mut-",
        };
        read(text, naming).unwrap()
    }

    const X: &str = r#"all(feature = "mutant", verus_mutant = "mut-x")"#;

    #[test]
    fn the_one_form_names_a_control_wherever_a_cfg_stands() {
        for text in [
            format!("#[cfg({X})] fn f() {{}}"),
            format!("#[cfg(not({X}))] fn f() {{}}"),
            format!("#![cfg(any(unix, not({X}),))]"),
            format!("fn f() {{ #[cfg({X},)] let a = 1; }}"),
            format!("#[cfg_attr({X}, derive(Clone))] struct S;"),
            format!("#[cfg_attr(unix, inline, cfg({X}))] fn f() {{}}"),
            format!("#[cfg_attr(unix, cfg_attr({X}, inline))] fn f() {{}}"),
            format!("fn f() -> bool {{ cfg!({X}) }}"),
            format!("verus! {{ impl S {{ #[cfg({X})] proof fn f() {{}} }} }}"),
            format!("macro_rules! m {{ ($a:ident) => {{ #[cfg({X})] fn $a() {{}} }} }}"),
            "#[cfg(all(\n    feature = \"mutant\",\n    verus_mutant = \"mut-x\",\n))] fn f() {}"
                .into(),
        ] {
            let found = found(&text);
            assert_eq!(found.faults, [], "{text}");
            assert_eq!(found.names, [(1, "mut-x".to_owned())], "{text}");
        }
        let two = found(&format!(
            "#[cfg({X})]\nfn f() {{}}\n#[cfg(not({X}))]\nfn f() {{}}"
        ));
        assert_eq!(two.names, [(1, "mut-x".into()), (3, "mut-x".into())]);
    }

    #[test]
    fn the_code_of_a_place_is_what_the_cfg_switches_without_its_name() {
        let code = |text: &str| found(&text.replace('X', X)).code;
        let same = |a: &str, b: &str| assert_eq!(code(a)[0], code(b)[0], "{a} / {b}");
        // The rest of the block, layout and comments do not count.
        same(
            "fn f() { #[cfg(X)] let r = true; go(); }",
            "fn g() { // why\n #[cfg(X)]\nlet  r = true;\n}",
        );
        same(
            "fn f(#[cfg(X)] a: u8, b: u8) {}",
            "fn f(#[cfg(X)] a: u8, c: u8) {}",
        );
        same(
            "#[cfg(X)] fn f() { a() } fn g() {}",
            "#[cfg(X)] fn f() { a() } #[test] fn h() {}",
        );
        // A renamed control's own names do not count either.
        let renamed = X.replace("mut-x", "mut-long-one");
        assert_eq!(
            code("#[cfg(X)] fn control_x() {}"),
            found(&format!("#[cfg({renamed})] fn control_long_one() {{}}")).code
        );
        let other = |a: &str, b: &str| assert_ne!(code(a)[0], code(b)[0], "{a} / {b}");
        other("#[cfg(X)] let r = true;", "#[cfg(X)] let r = false;");
        // Clauses end with commas; a block in one does not end the item.
        other(
            "#[cfg(X)] fn f() requires a, ensures match b { _ => c }, { one() }",
            "#[cfg(X)] fn f() requires a, ensures match b { _ => c }, { two() }",
        );
        other(
            "#[cfg(X)] if a { b } else { c }",
            "#[cfg(X)] if a { b } else { d }",
        );
        assert_eq!(code("#[cfg(X)] fn f() { #[cfg(X)] a(); }").len(), 2);
    }

    #[test]
    fn every_other_form_is_a_fault() {
        for (text, why) in [
            ("#[cfg(verus_mutant)] fn f() {}", "has no value"),
            (
                "#[cfg(all(feature = \"mutant\", verus_mutant))] fn f() {}",
                "has no value",
            ),
            (
                r#"#[cfg(verus_mutant = "mut-x")] fn f() {}"#,
                "must be written all(",
            ),
            (
                r#"#[cfg(r#verus_mutant = "mut-x")] fn f() {}"#,
                "must be written all(",
            ),
            (
                r#"#[cfg(not(verus_mutant = "mut-x"))] fn f() {}"#,
                "must be written all(",
            ),
            (
                r#"#[cfg(any(feature = "mutant", verus_mutant = "mut-x"))] fn f() {}"#,
                "must be written",
            ),
            (
                r#"#[cfg(not(feature = "mutant", verus_mutant = "mut-x"))] fn f() {}"#,
                "must be written",
            ),
            (
                r#"#[cfg_attr(verus_mutant = "mut-x", inline)] fn f() {}"#,
                "must be written all(",
            ),
            (
                r#"fn f() -> bool { cfg!(verus_mutant = "mut-x") }"#,
                "must be written all(",
            ),
            (
                r#"#[cfg(all(verus_mutant = "mut-x", feature = "mutant"))] fn f() {}"#,
                "must be written",
            ),
            (
                r#"#[cfg(all(feature = "mutant", unix, verus_mutant = "mut-x"))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = "mut-x", unix))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(feature = "mutants", verus_mutant = "mut-x"))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(feature = r"mutant", verus_mutant = "mut-x"))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(not(feature = "mutant"), verus_mutant = "mut-x"))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(feature = "mutant", r#verus_mutant = "mut-x"))] fn f() {}"#,
                "must be",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = "no-prefix"))] fn f() {}"#,
                "names no",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = ""))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = "mut-"))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = "mut_x"))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = "mut-X"))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = r"mut-x"))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[cfg(all(feature = "mutant", verus_mutant = $v))] fn f() {}"#,
                "names no control",
            ),
            (
                r#"#[doc(all(feature = "mutant", verus_mutant = "mut-x"))] fn f() {}"#,
                "outside a cfg",
            ),
            (
                r#"#[cfg_attr(unix, all(feature = "mutant", verus_mutant = "mut-x"))] fn f() {}"#,
                "outside",
            ),
            (
                r#"fn f() { cfg(all(feature = "mutant", verus_mutant = "mut-x")) }"#,
                "outside a cfg",
            ),
            ("fn f() { let verus_mutant = 1; }", "outside a cfg"),
            ("macro_rules! m { () => { verus_mutant } }", "outside a cfg"),
        ] {
            let found = found(text);
            assert_eq!(found.names, [], "{text}");
            assert_eq!(found.code, [""; 0], "{text}");
            assert_eq!(found.faults.len(), 1, "{text}: {found:?}");
            assert!(found.faults[0].1.contains(why), "{text}: {found:?}");
        }
    }

    #[test]
    fn comments_strings_and_longer_names_do_not_count() {
        for text in [
            "// verus_mutant\n/* #[cfg(verus_mutant)] */ fn f() {}",
            "/// `#[cfg(verus_mutant)]`\nfn f() {}\n//! no",
            "const A: &str = \"#[cfg(verus_mutant)]\";",
            "const A: &str = r#\"verus_mutant = \"x\"\"#;",
            "#[doc = \"verus_mutant\"] fn f() {}",
            "#[cfg(not(verus_mutant_check))] fn f() {}",
            "#[cfg(verus_mutantt = \"mut-x\")] fn f() {}",
        ] {
            assert_eq!(found(text), Found::default(), "{text}");
        }
        let naming = Naming {
            key: "verus_mutant",
            prefix: "mut-",
        };
        assert!(read("fn f( { verus_mutant", naming).is_err());
    }
}
