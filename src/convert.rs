//! Moves planted controls out of the source: each `#[cfg(all(feature = "mutant", <cfg_key> = "mut-x"))]` block becomes
//! edits in the control's own expect entry, and the source keeps the clean code only.
//!
//! Nothing is written unless two comparisons hold for every converted control, by Rust tokens: the old source with no
//! converted control on equals the new source, and the old source with this one on equals the new source with its edits
//! made (`crate::edits::plant`, the way a run makes them). The nodes that a `cfg` governs come from the Verus parser.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::cargo;
use crate::config::{self, ExpectEntry, LoadedConfig};
use crate::controls::{self, Naming};
use crate::discover;
use crate::edits;
use crate::find;
use crate::model::{Edit, RefusedBy};
use crate::planted;
use crate::site::Site;

/// Which controls `convert-planted` moves: any of these that names one.
#[derive(Default)]
pub struct Choice<'a> {
    pub packages: &'a [String],
    pub files: &'a [PathBuf],
    pub ids: BTreeSet<String>,
}

/// A `cfg` predicate, as far as the controls go.
enum Predicate {
    Control(String),
    Not(Box<Predicate>),
    All(Vec<Predicate>),
    Any(Vec<Predicate>),
    Other(String),
}

/// What a predicate is once the converted controls are known: decided, or what is left of it.
#[derive(Clone, PartialEq, Eq)]
enum Value {
    True,
    False,
    Left(String),
}

impl Predicate {
    fn parse(tokens: &[TokenTree], key: &str) -> Predicate {
        let text = || {
            let stream: TokenStream = tokens.iter().cloned().collect();
            stream.to_string()
        };
        let [TokenTree::Ident(name), TokenTree::Group(group)] = tokens else {
            return Predicate::Other(text());
        };
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        if name == "all" {
            let plain = group.stream().to_string().replace(' ', "");
            let start = format!("feature=\"mutant\",{key}=\"");
            if let Some(control) = plain
                .strip_prefix(&start)
                .and_then(|rest| rest.trim_end_matches(',').strip_suffix('"'))
            {
                return Predicate::Control(control.to_owned());
            }
        }
        let parts = || {
            inner
                .split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
                .filter(|part| !part.is_empty())
                .map(|part| Predicate::parse(part, key))
                .collect::<Vec<_>>()
        };
        match name.to_string().as_str() {
            "not" => Predicate::Not(Box::new(Predicate::parse(&inner, key))),
            "all" => Predicate::All(parts()),
            "any" => Predicate::Any(parts()),
            _ => Predicate::Other(text()),
        }
    }

    fn controls<'a>(&'a self, into: &mut BTreeSet<&'a str>) {
        match self {
            Predicate::Control(name) => {
                into.insert(name);
            }
            Predicate::Not(inner) => inner.controls(into),
            Predicate::All(parts) | Predicate::Any(parts) => {
                parts.iter().for_each(|part| part.controls(into));
            }
            Predicate::Other(_) => {}
        }
    }

    /// `converted`: the controls that are decided; `on`: the one of them that is on, if any.
    fn value(&self, converted: &BTreeSet<&str>, on: Option<&str>, key: &str) -> Value {
        let join = |parts: &[Predicate], word: &str, stops: Value, skips: Value| {
            let mut left = Vec::new();
            for part in parts {
                match part.value(converted, on, key) {
                    value if value == stops => return stops,
                    value if value == skips => {}
                    Value::Left(text) => left.push(text),
                    _ => unreachable!("a value is one of three"),
                }
            }
            match left.len() {
                0 => skips,
                1 => Value::Left(left.remove(0)),
                _ => Value::Left(format!("{word}({})", left.join(", "))),
            }
        };
        match self {
            Predicate::Control(name) if converted.contains(name.as_str()) => {
                if on == Some(name) {
                    Value::True
                } else {
                    Value::False
                }
            }
            Predicate::Control(name) => {
                Value::Left(format!("all(feature = \"mutant\", {key} = \"{name}\")"))
            }
            Predicate::Not(inner) => match inner.value(converted, on, key) {
                Value::True => Value::False,
                Value::False => Value::True,
                Value::Left(text) => Value::Left(format!("not({text})")),
            },
            Predicate::All(parts) => join(parts, "all", Value::False, Value::True),
            Predicate::Any(parts) => join(parts, "any", Value::True, Value::False),
            Predicate::Other(text) => Value::Left(text.clone()),
        }
    }
}

/// One `#[cfg(..)]` that names a control, in bytes of the source.
struct Attribute {
    start: usize,
    end: usize,
    predicate: Predicate,
}

/// A piece of source under such attributes; its range starts at its first attribute or doc comment.
struct Node {
    start: usize,
    end: usize,
    attributes: Vec<Attribute>,
}

/// The attributes at the start of the text of `source` from `at`: their byte ranges, and where they end.
fn leading_attributes(tokens: &[(usize, usize)], source: &str, at: usize) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut i = tokens.partition_point(|t| t.0 < at);
    let text = |i: usize| tokens.get(i).map(|t| &source[t.0..t.1]);
    while text(i) == Some("#") && text(i + 1) == Some("[") {
        let start = tokens[i].0;
        let mut depth = 0usize;
        i += 1;
        while let Some(token) = text(i) {
            match token {
                "[" => depth += 1,
                "]" => depth -= 1,
                _ => {}
            }
            i += 1;
            if depth == 0 {
                break;
            }
        }
        found.push((start, tokens[i - 1].1));
    }
    found
}

/// The nodes of `source` under a `cfg` that names a control. `Err`: one that the parser puts at no node, such as an
/// attribute inside another macro than `verus!`.
fn nodes(source: &str, key: &str) -> Result<Vec<Node>, String> {
    let tokens = find::token_ranges(source)?;
    let mut nodes: Vec<Node> = Vec::new();
    let mut placed = BTreeSet::new();
    let mut ranges = discover::attributed(source)?;
    // Of the nodes that start at one attribute the widest one is meant: the statement, not its first expression.
    ranges.sort_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
    for (start, end) in ranges {
        let mut attributes = Vec::new();
        for (from, to) in leading_attributes(&tokens, source, start) {
            let text = &source[from..to];
            // The text of a doc comment is a node of its own, with nothing of what follows in it.
            if to > end || !text.contains(key) || placed.contains(&from) {
                continue;
            }
            let stream: TokenStream = text.parse().map_err(|e| format!("{text}: {e}"))?;
            let Some(TokenTree::Group(group)) = stream.into_iter().nth(1) else {
                continue;
            };
            let parts: Vec<TokenTree> = group.stream().into_iter().collect();
            let [TokenTree::Ident(name), TokenTree::Group(inner)] = parts.as_slice() else {
                return Err(format!("{text}: not of the form #[cfg(..)]"));
            };
            if name != "cfg" || inner.delimiter() != Delimiter::Parenthesis {
                return Err(format!("{text}: not of the form #[cfg(..)]"));
            }
            let inner: Vec<TokenTree> = inner.stream().into_iter().collect();
            placed.insert(from);
            attributes.push(Attribute {
                start: from,
                end: to,
                predicate: Predicate::parse(&inner, key),
            });
        }
        if !attributes.is_empty() {
            nodes.push(Node {
                start,
                end,
                attributes,
            });
        }
    }
    let named = tokens
        .iter()
        .filter(|t| &source[t.0..t.1] == key)
        .map(|t| t.0);
    for at in named {
        let inside = |n: &Node| n.attributes.iter().any(|a| a.start <= at && at < a.end);
        if !nodes.iter().any(inside) {
            let line = source[..at].matches('\n').count() + 1;
            return Err(format!(
                "line {line}: `{key}` stands where no item, statement, expression, arm, field or parameter starts"
            ));
        }
    }
    Ok(nodes)
}

fn first_token(tokens: &[(usize, usize)], at: usize) -> usize {
    tokens
        .get(tokens.partition_point(|t| t.0 < at))
        .map_or(at, |t| t.0)
}

/// A change of the old text: the bytes `start..end` become `text`.
#[derive(Clone, Debug)]
struct Cut {
    start: usize,
    end: usize,
    text: String,
}

/// The cuts that leave the source with the control `on`, and no other converted one.
fn cuts(nodes: &[Node], converted: &BTreeSet<&str>, on: Option<&str>, key: &str) -> Vec<Cut> {
    let mut cuts = Vec::new();
    for node in nodes {
        let mut own = Vec::new();
        let mut gone = false;
        for attribute in &node.attributes {
            let mut names = BTreeSet::new();
            attribute.predicate.controls(&mut names);
            if names.is_disjoint(converted) {
                continue;
            }
            let text = match attribute.predicate.value(converted, on, key) {
                Value::False => {
                    gone = true;
                    break;
                }
                Value::True => String::new(),
                Value::Left(text) => format!("#[cfg({text})]"),
            };
            own.push(Cut {
                start: attribute.start,
                end: attribute.end,
                text,
            });
        }
        if gone {
            cuts.push(Cut {
                start: node.start,
                end: node.end,
                text: String::new(),
            });
        } else {
            cuts.extend(own);
        }
    }
    cuts.sort_by_key(|c| (c.start, std::cmp::Reverse(c.end)));
    // What lies inside a cut goes with it.
    let mut outer: Vec<Cut> = Vec::new();
    for cut in cuts {
        if outer.last().is_none_or(|last| cut.start >= last.end) {
            outer.push(cut);
        }
    }
    outer
}

fn render(source: &str, cuts: &[Cut], range: (usize, usize)) -> String {
    let mut out = String::new();
    let mut at = range.0;
    for cut in cuts
        .iter()
        .filter(|c| range.0 <= c.start && c.end <= range.1)
    {
        out.push_str(&source[at..cut.start]);
        out.push_str(&cut.text);
        at = cut.end;
    }
    out.push_str(&source[at..range.1]);
    out
}

/// `cuts` with the whole line of each attribute that stood alone on it, for the text that ends at `until`.
fn whole_lines(source: &str, cuts: &[Cut], until: usize) -> Vec<Cut> {
    let wide = |cut: &Cut| {
        let mut cut = cut.clone();
        let line = source[..cut.start].rfind('\n').map_or(0, |n| n + 1);
        let after = source[cut.end..].find('\n').map(|n| cut.end + n);
        if let Some(after) = after.filter(|after| cut.text.is_empty() && *after < until) {
            if source[line..cut.start].trim().is_empty() && source[cut.end..after].trim().is_empty()
            {
                (cut.start, cut.end) = (line, after + 1);
            }
        }
        cut
    };
    cuts.iter().map(wide).collect()
}

/// The clean text as a person would leave it: a cut that empties its lines takes them along, and so does the comment
/// right above it that speaks of a control. Returns those comments, each with the byte it stood at in `source`.
fn tidy(source: &str, cuts: &[Cut]) -> (Vec<Cut>, Vec<(usize, String)>) {
    let mut wide = Vec::new();
    let mut comments = Vec::new();
    for cut in cuts {
        let mut cut = cut.clone();
        let line = source[..cut.start].rfind('\n').map_or(0, |n| n + 1);
        let rest = &source[cut.end..];
        let after = rest.find('\n').unwrap_or(rest.len());
        let alone = source[line..cut.start].trim().is_empty() && cut.text.is_empty();
        if alone && rest[..after].trim().is_empty() {
            cut.start = line;
            cut.end = (cut.end + after + 1).min(source.len());
            let (from, text) = comment_above(source, line);
            if let Some(text) = text {
                comments.push((cut.end, text));
                cut.start = from;
            }
            // Between two empty lines, or after an opening line, one empty line goes too.
            let before = &source[..cut.start];
            let opens = before.ends_with("{\n") || before.ends_with("\n\n");
            if opens && source[cut.end..].starts_with('\n') {
                cut.end += 1;
            }
        } else if alone {
            // Code follows on the attribute's own line.
            cut.end += rest.len() - rest.trim_start().len();
        }
        wide.push(cut);
    }
    (wide, comments)
}

/// The comment lines right above `line` from the first one that speaks of a control on.
fn comment_above(source: &str, line: usize) -> (usize, Option<String>) {
    let mut starts = Vec::new();
    let mut at = line;
    while at > 0 {
        let above = source[..at - 1].rfind('\n').map_or(0, |n| n + 1);
        let text = source[above..at].trim();
        if !text.starts_with("//") || text.starts_with("///") || text.starts_with("//!") {
            break;
        }
        starts.push(above);
        at = above;
    }
    starts.reverse();
    let speaks = |at: usize| {
        let end = source[at..].find('\n').map_or(source.len(), |n| at + n);
        let text = source[at..end].to_lowercase();
        text.contains("planted") || text.contains("`mut-") || text.contains("control")
    };
    let Some(first) = starts.into_iter().find(|&at| speaks(at)) else {
        return (line, None);
    };
    let text: Vec<&str> = source[first..line]
        .lines()
        .map(|l| l.trim().trim_start_matches('/').trim())
        .filter(|l| !l.starts_with("----"))
        .collect();
    (first, Some(text.join("\n")))
}

/// Where the bytes of the old text went: `old` to the first byte of the new text that stands for it or what follows.
struct Moved<'a>(&'a [Cut]);

impl Moved<'_> {
    fn to(&self, old: usize) -> usize {
        let mut shift = 0isize;
        for cut in self.0 {
            if cut.end <= old {
                shift += cut.text.len() as isize - (cut.end - cut.start) as isize;
            } else if cut.start < old {
                shift += cut.start as isize - old as isize;
                break;
            }
        }
        (old as isize + shift) as usize
    }
}

/// A change of the new text that a control makes: `start..end` becomes `text`; an insertion stands at the next token.
#[derive(Clone, Debug)]
struct Change {
    start: usize,
    end: usize,
    text: String,
}

/// The edits of the control `on` in one file.
struct Planter<'a> {
    file: &'a Path,
    new: &'a str,
    tokens: Vec<(usize, usize)>,
    functions: Vec<discover::FnSpan>,
}

impl Planter<'_> {
    /// The innermost function whose item holds `start..end`, and more than that, by a name that picks it out.
    fn function(&self, start: usize, end: usize) -> Option<(String, (usize, usize))> {
        let holds = |f: &&discover::FnSpan| {
            let first = first_token(&self.tokens, f.bytes.0);
            f.bytes.0 <= start
                && end <= f.bytes.1
                && (first < start || end < f.bytes.1 && start < end)
        };
        let inner = self
            .functions
            .iter()
            .filter(holds)
            .max_by_key(|f| f.bytes.0)?;
        Some((self.name(inner)?, inner.bytes))
    }

    fn name(&self, f: &discover::FnSpan) -> Option<String> {
        let one = |name: &str| find::function(self.new, name).is_ok_and(|bytes| bytes == f.bytes);
        [Some(&f.name), f.qualified.as_ref()]
            .into_iter()
            .flatten()
            .find(|name| one(name))
            .cloned()
    }

    /// All of `changes` as one, with the text between them.
    fn merged(&self, changes: &mut [Change]) -> Change {
        changes.sort_by_key(|c| (c.start, c.end));
        let start = changes[0].start;
        let mut text = String::new();
        let mut at = start;
        for change in changes.iter() {
            text.push_str(&self.new[at..change.start]);
            text.push_str(&change.text);
            if change.start == change.end {
                text.push('\n');
            }
            at = change.end;
        }
        // An insertion at the end stands before a token: that token closes the text.
        let next = self.tokens.partition_point(|t| t.0 < at);
        let end = match changes.last() {
            Some(last) if last.start == last.end => self.tokens.get(next).map_or(at, |t| t.1),
            _ => at,
        };
        text.push_str(&self.new[at..end]);
        Change { start, end, text }
    }

    /// `change` as an edit that is found exactly once, and only there.
    fn edit(&self, change: &Change) -> Option<Edit> {
        let edit = |function: Option<String>, replace: Option<String>, with: String| Edit {
            file: self.file.to_path_buf(),
            function,
            replace,
            before: None,
            after: None,
            with,
        };
        let holder = self.function(change.start, change.end);
        if change.start == change.end {
            let previous =
                self.tokens[..self.tokens.partition_point(|t| t.0 < change.start)].last();
            for f in &self.functions {
                let first = first_token(&self.tokens, f.bytes.0);
                let inside = first < change.start && change.start < f.bytes.1;
                let beside = first == change.start;
                let behind = previous.is_some_and(|t| t.1 == f.bytes.1);
                if inside || !(beside || behind) {
                    continue;
                }
                if let Some(name) = self.name(f) {
                    let mut own = edit(None, None, change.text.trim().to_owned());
                    *(if beside {
                        &mut own.before
                    } else {
                        &mut own.after
                    }) = Some(name);
                    return Some(own);
                }
            }
        }
        let (name, bytes) = match holder {
            Some((name, bytes)) => (Some(name), bytes),
            None => (None, (0, self.new.len())),
        };
        let unique = |start: usize, end: usize| {
            let text = &self.new[start..end];
            // Brackets alone name no place that a reader would know again.
            if !text.contains(char::is_alphanumeric) {
                return None;
            }
            let found = find::spans(self.new, text, name.as_deref(), 1).ok()?;
            let first = first_token(&self.tokens, start);
            (found[0].0 == first).then(|| text.to_owned())
        };
        let with = |start: usize, end: usize| {
            let line = self.new[..change.start].rfind('\n').map_or(0, |n| n + 1);
            let indent = &self.new[line..change.start];
            let gap = match change.start == change.end {
                true if indent.trim().is_empty() => format!("\n{indent}"),
                true => "\n".into(),
                false => String::new(),
            };
            format!(
                "{}{}{gap}{}",
                &self.new[start..change.start],
                change.text,
                &self.new[change.end..end]
            )
        };
        if change.start < change.end {
            if let Some(text) = unique(change.start, change.end) {
                return Some(edit(name, Some(text), change.text.clone()));
            }
        }
        // Whole lines around it, few first; a line that only closes a block says little, so the one above goes first there.
        let lines: Vec<(usize, usize)> = self
            .new
            .split_inclusive('\n')
            .scan(0, |at, line| {
                let start = *at;
                *at += line.len();
                Some((start, *at))
            })
            .filter(|&(start, end)| {
                bytes.0 < end && start < bytes.1 && !self.new[start..end].trim().is_empty()
            })
            .collect();
        let first = lines.partition_point(|l| l.1 <= change.start);
        let last = if change.start == change.end {
            first
        } else {
            lines.partition_point(|l| l.0 < change.end)
        };
        let closes = lines
            .get(first)
            .is_some_and(|&(s, e)| self.new[s..e].trim_start().starts_with(['}', ')', ']']));
        let mut around: Vec<(usize, usize)> = (0..=8usize)
            .flat_map(|n| (0..=n).map(move |above| (above, n - above)))
            .collect();
        around.sort_by_key(|&(above, below)| (above + below, if closes { below } else { above }));
        for (above, below) in around {
            let from = first.checked_sub(above);
            let (Some(from), to) = (from, last + below) else {
                continue;
            };
            if to > lines.len() || from >= to {
                continue;
            }
            let (start, end) = (lines[from].0.max(bytes.0), lines[to - 1].1.min(bytes.1));
            let (start, end) = (start.min(change.start), end.max(change.end));
            if let Some(text) = unique(start, end) {
                return Some(edit(name, Some(text), with(start, end)));
            }
        }
        None
    }
}

/// The controls of one file moved out: the new text, and each control's edits and comments.
struct Moving {
    new: String,
    edits: BTreeMap<String, Vec<Edit>>,
    comments: BTreeMap<String, Vec<String>>,
}

/// Moves the controls `converted` (names) out of `source`, the text of the workspace-relative `file`.
fn convert_file(
    file: &Path,
    source: &str,
    converted: &BTreeSet<&str>,
    key: &str,
) -> Result<Moving, String> {
    let nodes = nodes(source, key)?;
    let clean = cuts(&nodes, converted, None, key);
    let (wide, comments) = tidy(source, &clean);
    let whole = (0, source.len());
    let new = render(source, &wide, whole);
    let old_clean = render(source, &clean, whole);
    if !find::same_tokens(&old_clean, &new)? {
        return Err("the clean source changed (a fault of this tool)".into());
    }
    let moved = Moved(&wide);
    let planter = Planter {
        file,
        new: &new,
        tokens: find::token_ranges(&new)?,
        functions: discover::functions(&new).ok_or("its clean source does not parse")?,
    };
    let old_tokens = find::token_ranges(source)?;
    let mut moving = Moving {
        new: new.clone(),
        edits: BTreeMap::new(),
        comments: BTreeMap::new(),
    };
    for &name in converted {
        let on = cuts(&nodes, converted, Some(name), key);
        let named = |node: &Node| {
            let mut names = BTreeSet::new();
            node.attributes
                .iter()
                .for_each(|a| a.predicate.controls(&mut names));
            names.contains(name)
        };
        let mut changes: Vec<Change> = Vec::new();
        let mut until = 0;
        for node in nodes.iter().filter(|n| named(n)) {
            if node.start < until {
                continue; // inside a node of the same control
            }
            until = node.end;
            let range = (node.start, node.end);
            // From the start of the node's line, so that its first attribute can go with the line.
            let line = source[..node.start].rfind('\n').map_or(0, |n| n + 1);
            let lead = source[line..node.start].trim().is_empty();
            let shown = (if lead { line } else { node.start }, node.end);
            let was = render(source, &clean, range);
            let is = render(source, &whole_lines(source, &on, node.end), shown);
            if find::same_tokens(&was, &is)? {
                continue;
            }
            let kept = !was.trim().is_empty();
            let next = first_token(&old_tokens, node.end);
            let start = if kept {
                first_token(&planter.tokens, moved.to(node.start))
            } else {
                first_token(&planter.tokens, moved.to(next))
            };
            let end = if kept {
                let last = planter
                    .tokens
                    .partition_point(|t| t.1 <= moved.to(node.end));
                planter.tokens[last - 1].1
            } else {
                start
            };
            let text = is.trim().to_owned();
            // A block in place of another is written as two neighbours: one change.
            let beside = |c: &Change| {
                let between = (c.end.min(end), start.max(c.start));
                between.0 <= between.1 && new[between.0..between.1].trim().is_empty()
                    || c.start == start
            };
            match changes.last_mut().filter(|c| beside(c)) {
                Some(c) => {
                    let both = [c.text.trim(), &text]
                        .iter()
                        .filter(|t| !t.is_empty())
                        .copied()
                        .collect::<Vec<_>>();
                    c.text = both.join("\n");
                    (c.start, c.end) = match (c.start == c.end, start == end) {
                        (true, _) => (start, end),
                        (_, true) => (c.start, c.end),
                        _ => (c.start.min(start), c.end.max(end)),
                    };
                }
                None => changes.push(Change { start, end, text }),
            }
            let own = comments.iter().filter(|(at, text)| {
                let stood = *at >= node.start && *at <= node.end + 1;
                stood
                    && !moving
                        .comments
                        .get(name)
                        .is_some_and(|all| all.contains(text))
            });
            let own: Vec<String> = own.map(|(_, text)| text.clone()).collect();
            moving
                .comments
                .entry(name.to_owned())
                .or_default()
                .extend(own);
        }
        let edits_of = |changes: &[Change]| {
            changes
                .iter()
                .map(|change| planter.edit(change).ok_or(change))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|change| {
                    format!(
                        "control {name}: found no text that picks out the place of {:?}",
                        change.text
                    )
                })
        };
        let plant = |edits: &[Edit]| edits::plant(edits, |_| Ok(new.clone()));
        let mut edits = edits_of(&changes)?;
        let mut planted = plant(&edits);
        if planted.is_err() && changes.len() > 1 {
            // Two changes so near that the texts around them meet: one edit from the first to the last.
            edits = edits_of(&[planter.merged(&mut changes)])?;
            planted = plant(&edits);
        }
        let planted = planted.map_err(|why| format!("control {name}: {why}"))?;
        let planted = planted
            .get(file)
            .ok_or(format!("control {name}: changes nothing"))?;
        if !find::same_tokens(&render(source, &on, whole), planted)? {
            return Err(format!(
                "control {name}: its edits do not give the source it planted before (a fault of this tool)"
            ));
        }
        moving.edits.insert(name.to_owned(), edits);
    }
    Ok(moving)
}

fn quoted(text: &str) -> String {
    if text.contains('\n') && !text.contains("'''") && !text.contains('\r') {
        format!("'''\n{}\n'''", text.trim_matches('\n').trim_end())
    } else if !text.contains(['\'', '\n']) {
        format!("'{text}'")
    } else {
        toml::Value::String(text.to_owned()).to_string()
    }
}

/// The file of the control `id`: the comments it had, then its entry.
fn entry_text(
    id: &str,
    old: &str,
    entry: &ExpectEntry,
    comments: &[String],
    edits: &[Edit],
) -> String {
    let mut out = String::new();
    for line in old
        .lines()
        .take_while(|l| l.starts_with('#') || l.trim().is_empty())
    {
        out.push_str(line);
        out.push('\n');
    }
    for line in comments.iter().flat_map(|c| c.lines()) {
        if !old.contains(line) {
            out.push_str(&format!("# {line}\n"));
        }
    }
    let table = format!(
        "planted_features.expect.{}",
        toml::Value::String(id.to_owned())
    );
    out.push_str(&format!(
        "[{table}]\nsite = {}\n",
        toml::Value::String(entry.site().to_owned())
    ));
    if entry.by() == RefusedBy::Compiler {
        out.push_str("by = \"compiler\"\n");
    }
    if let Some(obligation) = entry.obligation() {
        let mut parts = Vec::new();
        parts.extend(
            obligation
                .kind
                .iter()
                .map(|kind| format!("kind = {}", toml::Value::String(kind.clone()))),
        );
        if !obligation.says.is_empty() {
            let says: Vec<_> = obligation
                .says
                .iter()
                .map(|said| toml::Value::String(said.clone()).to_string())
                .collect();
            parts.push(format!("says = [{}]", says.join(", ")));
        }
        out.push_str(&format!("obligation = {{ {} }}\n", parts.join(", ")));
    }
    for edit in edits {
        out.push_str(&format!(
            "[[{table}.edit]]\nfile = \"{}\"\n",
            edit.file.display()
        ));
        for (key, value) in [
            ("fn", &edit.function),
            ("before", &edit.before),
            ("after", &edit.after),
        ] {
            if let Some(value) = value {
                out.push_str(&format!("{key} = \"{value}\"\n"));
            }
        }
        if let Some(replace) = &edit.replace {
            out.push_str(&format!("replace = {}\n", quoted(replace)));
        }
        out.push_str(&format!("with = {}\n", quoted(&edit.with)));
    }
    out
}

/// `convert-planted`: moves the chosen controls of the workspace out of its source. Writes nothing unless every file
/// converts; `dry` writes nothing at all.
pub fn convert_planted(manifest: &Path, choice: &Choice<'_>, dry: bool) -> Result<()> {
    let loaded = config::load(manifest)?;
    let planted_config = &loaded.config.planted_features;
    let prefix = planted_config
        .prefix
        .as_deref()
        .context("no [planted_features] prefix")?;
    let key = &planted_config.cfg_key;
    let packages = cargo::workspace_packages(&loaded.root)?;
    let known = planted::mutants(&loaded.root, &packages, prefix, planted_config)?;
    let unknown: Vec<_> = choice
        .ids
        .iter()
        .filter(|id| !known.iter().any(|m| &m.id == *id))
        .collect();
    anyhow::ensure!(unknown.is_empty(), "no planted controls: {unknown:?}");
    let mut texts = BTreeMap::new();
    let mut entries: BTreeMap<String, (Vec<Edit>, Vec<String>)> = BTreeMap::new();
    let mut problems = Vec::new();
    let real_root = loaded.root.canonicalize()?;
    for package in &packages {
        let inline: BTreeMap<&str, &str> = known
            .iter()
            .filter(|m| m.package == package.name && m.edits.is_empty())
            .map(|m| (m.control(), m.id.as_str()))
            .collect();
        if inline.is_empty() {
            continue;
        }
        for (path, source) in planted::sources(&package.root, key)? {
            let file = path.strip_prefix(&real_root).unwrap_or(&path).to_path_buf();
            let whole = choice.packages.contains(&package.name) || choice.files.contains(&file);
            let here: BTreeSet<&str> = inline
                .iter()
                .filter(|(name, id)| {
                    source.contains(&format!("\"{name}\"")) && (whole || choice.ids.contains(**id))
                })
                .map(|(name, _)| *name)
                .collect();
            if here.is_empty() {
                continue;
            }
            match convert_file(&file, &source, &here, key) {
                Err(why) => problems.push(format!("{}: {why}", file.display())),
                Ok(moving) => {
                    texts.insert(path, moving.new);
                    for (name, edits) in moving.edits {
                        let id = inline[name.as_str()].to_owned();
                        let comments = moving.comments.get(&name).cloned().unwrap_or_default();
                        let entry = entries.entry(id).or_default();
                        entry.0.extend(edits);
                        entry.1.extend(comments);
                    }
                }
            }
        }
    }
    let mut files = BTreeMap::new();
    for (id, (edits, comments)) in &entries {
        let (Some(entry), Some(path)) = (
            planted_config.expect.get(id),
            planted_config.expect_files.get(id),
        ) else {
            problems.push(format!(
                "control {id} has no file of its own in an `include` directory"
            ));
            continue;
        };
        let old =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        files.insert(path.clone(), entry_text(id, &old, entry, comments, edits));
    }
    anyhow::ensure!(
        problems.is_empty(),
        "nothing written:\n  {}",
        problems.join("\n  ")
    );
    let (gone, count) = (
        texts.len(),
        entries.values().map(|e| e.0.len()).sum::<usize>(),
    );
    if !dry {
        for (path, text) in texts.iter().chain(&files) {
            std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    println!(
        "{} controls ({count} edits) {} {gone} source files; the clean and every planted source are the same as before, by tokens",
        entries.len(),
        if dry { "would leave" } else { "left" },
    );
    Ok(())
}

/// The text of `file` at the commit `at`, `None` when it was not there.
fn text_at(root: &Path, at: &str, file: &Path) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["show", &format!("{at}:./{}", file.display())])
        .output()
        .context("running git show")?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// What the lines `<word>: <id>, <reason>` of `text` name; a `*` in the control's name stands for any text. The package is
/// written out: `PF-app*` would speak for `PF-app-extra` too.
fn named(text: &str, word: &str) -> Result<globset::GlobSet> {
    let mut ids = globset::GlobSetBuilder::new();
    for line in text.lines() {
        let line = line.trim_start_matches(|c: char| c.is_whitespace() || "-*`".contains(c));
        let after = line.strip_prefix(word).and_then(|l| l.strip_prefix(':'));
        let Some((id, reason)) = after.and_then(|l| l.split_once(',')) else {
            continue;
        };
        if reason.trim().trim_matches('`').is_empty() {
            continue;
        }
        let id = id.trim().trim_matches('`');
        let package = id.split_once('.').map_or(id, |(package, _)| package);
        anyhow::ensure!(
            !package.contains(['*', '?', '[', '{']),
            "line `{word}: {id}, ..`: a pattern stands behind the package's dot only (`PF-<package>.*`)"
        );
        ids.add(globset::Glob::new(id).with_context(|| format!("line `{word}: {id}, ..`"))?);
    }
    Ok(ids.build()?)
}

/// `kept`: every control of the commit `since` is there with its site, its judge and its edits, and one that left the source
/// since then plants what it planted there; or a line of `body` names it. The commit's own config says where its controls are and which cfg names them.
pub fn kept(manifest: &Path, since: &str, body: Option<&Path>) -> Result<()> {
    let LoadedConfig { root, config } = config::load(manifest)?;
    let body = body
        .map(|file| {
            std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))
        })
        .transpose()?
        .unwrap_or_default();
    let (retired, changed) = (
        named(&body, "control-retired")?,
        named(&body, "control-changed")?,
    );
    let now = &config.planted_features.expect;
    let earlier = controls_at(&root, since, &config_name(manifest), now)?;
    let prefix = earlier.prefix.as_deref().unwrap_or_default();
    let holding = holding(&root, Some(since), prefix)?;
    let (mut problems, mut moved, mut gone, mut other) = (Vec::new(), 0, Vec::new(), Vec::new());
    let mut followed = Vec::new();
    let mut along = Vec::new();
    let moves = Moves {
        root: &root,
        since,
        texts: RefCell::new(BTreeMap::new()),
        naming: Naming {
            key: &earlier.cfg_key,
            prefix,
        },
        then: &holding,
        today: self::holding(&root, None, prefix)?,
    };
    let packages = cargo::workspace_packages(&root)?;
    let own = |id: &str| id.split_once('.').map(|(_, name)| name.to_owned());
    let mut fresh: BTreeMap<Option<String>, Vec<&String>> = BTreeMap::new();
    for id in now.keys().filter(|id| !earlier.expect.contains_key(*id)) {
        fresh.entry(own(id)).or_default().push(id);
    }
    let mut left: BTreeMap<Option<String>, usize> = BTreeMap::new();
    for id in earlier.expect.keys().filter(|id| !now.contains_key(*id)) {
        *left.entry(own(id)).or_default() += 1;
    }
    for (id, old) in &earlier.expect {
        // The same control under the name of another package, which holds the file of its site now.
        let renamed = match fresh.get(&own(id)).map(Vec::as_slice) {
            Some([only])
                if left.get(&own(id)) == Some(&1)
                    && !now.contains_key(id)
                    && in_package(&root, &packages, only, &now[*only]) =>
            {
                Some(*only)
            }
            _ => None,
        };
        let new_id = renamed.unwrap_or(id);
        if let Some(new) = now.get(new_id) {
            if old != new && moves.moved(old, new) && moves.same_code(id, new_id) {
                along.push(match renamed {
                    Some(new) => format!("{id}, now {new}"),
                    None => id.clone(),
                });
                continue;
            }
        }
        let Some(new) = now.get(id) else {
            if retired.is_match(id) {
                gone.push(id.as_str());
            } else {
                problems.push(format!(
                    "control {id} is gone, and no line `control-retired: {id}, <reason>` says so"
                ));
            }
            continue;
        };
        let mut differs = Vec::new();
        if (old.site(), old.by()) != (new.site(), new.by()) {
            differs.push(format!(
                "refused at {} by {:?} before, now at {} by {:?}",
                old.site(),
                old.by(),
                new.site(),
                new.by()
            ));
        }
        if old.obligation() != new.obligation() {
            differs.push("the obligation that has to fail there is not the one it had".to_owned());
        }
        if old.edits() == new.edits() {
            // Nothing, or the source holds it at both.
        } else if followed_its_code(&root, old.edits(), new.edits()) {
            followed.push(id.as_str());
        } else if !old.edits().is_empty() {
            differs.push("its edits are not those it had".to_owned());
        } else {
            let name = id.split_once('.').map_or(id.as_str(), |(_, name)| name);
            let files = holding.get(id).map_or(&[][..], Vec::as_slice);
            match same_plant(&root, since, name, new.edits(), files, &earlier.cfg_key) {
                Ok(()) => moved += 1,
                Err(why) => differs.push(why),
            }
        }
        if differs.is_empty() {
            continue;
        }
        let differs = differs.join("; ");
        if changed.is_match(id) {
            other.push(format!("{id}: {differs}"));
        } else {
            problems.push(format!(
                "control {id}: {differs}; if it is meant, a line `control-changed: {id}, <reason>` says so"
            ));
        }
    }
    anyhow::ensure!(
        problems.is_empty(),
        "since {since}:\n  {}",
        problems.join("\n  ")
    );
    println!(
        "since {since}: {} controls kept, {} retired, {} changed as said; {moved} left the source and plant what they planted",
        earlier.expect.len() - gone.len(),
        gone.len(),
        other.len()
    );
    for id in along {
        println!("  moved with its function: {id}");
    }
    for id in followed {
        println!("  edits another text now, and plants the same: {id}");
    }
    for id in gone {
        println!("  retired {id}");
    }
    for what in other {
        println!("  changed {what}");
    }
    Ok(())
}

/// Which functions stand in another file now than at the commit `since`.
struct Moves<'a> {
    root: &'a Path,
    since: &'a str,
    /// Each file's text now (`true`) or then, when it was there.
    texts: RefCell<BTreeMap<(PathBuf, bool), Option<String>>>,
    naming: Naming<'a>,
    /// The files that hold each control's name, then and now.
    then: &'a BTreeMap<String, Vec<PathBuf>>,
    today: BTreeMap<String, Vec<PathBuf>>,
}

impl Moves<'_> {
    fn text(&self, file: &Path, now: bool) -> Option<String> {
        let mut texts = self.texts.borrow_mut();
        let text = texts.entry((file.to_path_buf(), now)).or_insert_with(|| {
            if now {
                planted::read(self.root, file).ok()
            } else {
                text_at(self.root, self.since, file).ok().flatten()
            }
        });
        text.clone()
    }

    /// Whether the function `name` (`f` or `Type::f`) of `old` is the one in `new`: no function called `f` is left in the old
    /// file, and none was in the new one before. A name that either file has twice proves nothing, and counts as not moved.
    fn function(&self, name: &str, old: &Path, new: &Path) -> bool {
        let short = name.rsplit("::").next().unwrap_or(name);
        let named = |file: &Path, now: bool| {
            self.text(file, now)
                .is_some_and(|text| declares(&text, short))
        };
        !named(old, true) && !named(new, false) && named(new, true) && named(old, false)
    }

    /// The same edit in the file that its function moved to.
    fn edit(&self, old: &Edit, new: &Edit) -> bool {
        let there = Edit {
            file: new.file.clone(),
            ..old.clone()
        };
        let of = old.function.as_ref().or(old.before.as_ref());
        let of = of.or(old.after.as_ref());
        old == new
            || (there == *new && of.is_some_and(|of| self.function(of, &old.file, &new.file)))
    }

    /// Whether the source switches the same code for the control now as it did then, in any files of its package; both
    /// nothing for one that is kept outside. What cannot be read proves nothing.
    fn same_code(&self, old: &str, new: &str) -> bool {
        let code = |files: &BTreeMap<String, Vec<PathBuf>>, id: &str, now: bool| {
            let name = id.split_once('.').map_or(id, |(_, name)| name);
            let mut code = Vec::new();
            for file in files.get(id).into_iter().flatten() {
                let found = controls::read(&self.text(file, now)?, self.naming).ok()?;
                let all = found.names.into_iter().zip(found.code);
                code.extend(all.filter(|((_, n), _)| n == name).map(|(_, code)| code));
            }
            code.sort();
            Some(code)
        };
        let then = code(self.then, old, false);
        then.is_some() && then == code(&self.today, new, true)
    }

    /// Whether `new` is the control `old`, moved with the function it is refused in or the ones it changes.
    fn moved(&self, old: &ExpectEntry, new: &ExpectEntry) -> bool {
        let site = |entry: &ExpectEntry| Site::parse(entry.site());
        let same_site = old.site() == new.site()
            || site(old).zip(site(new)).is_some_and(|(was, is)| {
                // A planted function is in no source: it stands where its edit does.
                let short = was.function.rsplit("::").next().unwrap_or(&was.function);
                let planted = old.edits().iter().zip(new.edits()).any(|(a, b)| {
                    declares(&a.with, short)
                        && a.file == Path::new(&was.file)
                        && b.file == Path::new(&is.file)
                });
                was.function == is.function
                    && (planted
                        || self.function(&was.function, was.file.as_ref(), is.file.as_ref()))
            });
        same_site
            && old.by() == new.by()
            && old.obligation() == new.obligation()
            && old.edits().len() == new.edits().len()
            && old
                .edits()
                .iter()
                .zip(new.edits())
                .all(|(old, new)| self.edit(old, new))
    }
}

/// Whether the file of the site of `id` lies in the package that `id` names.
fn in_package(
    root: &Path,
    packages: &[cargo::WorkspacePackage],
    id: &str,
    entry: &ExpectEntry,
) -> bool {
    let Some(site) = Site::parse(entry.site()) else {
        return false;
    };
    let file = root.join(site.file);
    let holders = packages.iter().filter(|p| file.starts_with(&p.root));
    holders
        .max_by_key(|p| p.root.components().count())
        .is_some_and(|p| id.starts_with(&format!("PF-{}.", p.name)))
}

/// Whether `text` holds a function called `name`, by its words alone.
fn declares(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].trim_end();
        let keyword = before.len() < at
            && before.ends_with("fn")
            && !before[..before.len() - 2].ends_with(word);
        keyword && !text[at + name.len()..].starts_with(word)
    })
}

/// Whether a control only followed its code: its edits plant the same texts at the same functions, and each one that takes
/// the place of another text now had to, since its old text is not in today's source. An edit that only takes a text out
/// never follows: that text is all it plants.
fn followed_its_code(root: &Path, old: &[Edit], new: &[Edit]) -> bool {
    let rest = |edit: &Edit| Edit {
        replace: edit.replace.as_ref().map(|_| String::new()),
        ..edit.clone()
    };
    let gone = |edit: &Edit| {
        edits::places(std::slice::from_ref(edit), |file| planted::read(root, file)).is_err()
    };
    old.len() == new.len()
        && !old.is_empty()
        && old.iter().zip(new).all(|(old, new)| {
            old == new || (rest(old) == rest(new) && !new.with.trim().is_empty() && gone(old))
        })
}

/// The folder and the name of each package, at the commit `since` or now: by the first `name` line of its `Cargo.toml`, since
/// Cargo reads no commit.
fn package_folders(root: &Path, since: Option<&str>) -> Result<Vec<(PathBuf, String)>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["grep", "-z", "--no-color"])
        .args(since.is_none().then_some("--untracked"))
        .args(["-E", "^name *= *\"[^\"]+\""])
        .args(since)
        .args(["--", "*Cargo.toml"])
        .output()
        .context("running git grep")?;
    anyhow::ensure!(
        output.status.code().is_some_and(|code| code < 2),
        "git grep for the packages: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut folders: Vec<(PathBuf, String)> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((file, name)) = line.split_once('\0') else {
            continue;
        };
        let file = match since {
            Some(since) => file.strip_prefix(since).and_then(|f| f.strip_prefix(':')),
            None => Some(file),
        };
        let folder = file.and_then(|f| Path::new(f).parent());
        let name = name.split('"').nth(1);
        if let (Some(folder), Some(name)) = (folder, name) {
            if folders.last().is_none_or(|(last, _)| last != folder) {
                folders.push((folder.to_path_buf(), name.to_owned()));
            }
        }
    }
    Ok(folders)
}

/// The source files of the commit `since` that name each control, by its id: the package around the file, then the name.
fn holding(
    root: &Path,
    since: Option<&str>,
    prefix: &str,
) -> Result<BTreeMap<String, Vec<PathBuf>>> {
    let packages = package_folders(root, since)?;
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["grep", "-z", "-o", "--no-color"])
        .args(since.is_none().then_some("--untracked"))
        .args(["-E", &format!("\"{prefix}[a-z0-9-]+\"")])
        .args(since)
        .args(["--", "*.rs"])
        .output()
        .context("running git grep")?;
    // Exit 1: nothing matches.
    anyhow::ensure!(
        output.status.code().is_some_and(|code| code < 2),
        "git grep at {}: {}",
        since.unwrap_or("the files"),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut files: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let named = line.split_once('\0').and_then(|(file, name)| {
            let there = |since| file.strip_prefix(since)?.strip_prefix(':');
            Some((since.map_or(Some(file), there)?, name))
        });
        let (file, name) = named.with_context(|| format!("git grep printed {line:?}"))?;
        let own = packages
            .iter()
            .filter(|(folder, _)| Path::new(file).starts_with(folder))
            .max_by_key(|(folder, _)| folder.components().count());
        if let Some((_, package)) = own {
            let id = format!("PF-{package}.{}", name.trim_matches('"'));
            files.entry(id).or_default().insert(file.into());
        }
    }
    Ok(files
        .into_iter()
        .map(|(id, files)| (id, files.into_iter().collect()))
        .collect())
}

/// The config file that `config::load` reads for `manifest`, beside the workspace's `Cargo.toml`.
fn config_name(manifest: &Path) -> PathBuf {
    match manifest.file_name() {
        Some(name) if !manifest.is_dir() && name != "Cargo.toml" => name.into(),
        _ => ".verus-mutants.toml".into(),
    }
}

/// The planted controls of the commit `since`, by its own config `name`. None at all is an error: nothing would be compared.
/// A control's file that is the same now is not read from there: its entry is the one in `now`.
fn controls_at(
    root: &Path,
    since: &str,
    name: &Path,
    now: &BTreeMap<String, ExpectEntry>,
) -> Result<config::PlantedFeaturesConfig> {
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(root).args(args);
        command
            .output()
            .with_context(|| format!("running git {}", args[0]))
    };
    let commit = format!("{since}^{{commit}}");
    let commit = git(&["rev-parse", "--verify", "--quiet", &commit])?;
    anyhow::ensure!(commit.status.success(), "--since {since}: no such commit");
    let text = text_at(root, since, name)?
        .with_context(|| format!("--since {since}: no {} there", name.display()))?;
    let earlier: config::Config =
        toml::from_str(&text).with_context(|| format!("parsing {since}:{}", name.display()))?;
    let mut planted = earlier.planted_features;
    for directory in &earlier.include {
        let within = format!("./{}/", directory.display());
        let output = git(&["ls-tree", "--name-only", since, &within])?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let files = String::from_utf8_lossy(&output.stdout).into_owned();
        let changed = git(&[
            "diff",
            "--name-only",
            "--no-renames",
            "--relative",
            since,
            "--",
            &within,
        ])?;
        anyhow::ensure!(
            changed.status.success(),
            "{}",
            String::from_utf8_lossy(&changed.stderr)
        );
        let changed = String::from_utf8_lossy(&changed.stdout).into_owned();
        let changed: BTreeSet<&str> = changed.lines().collect();
        for file in files.lines().filter(|f| f.ends_with(".toml")) {
            // A control's file is named after its id.
            let id = Path::new(file).file_stem().and_then(|id| id.to_str());
            if let Some((id, entry)) = id
                .filter(|_| !changed.contains(file))
                .and_then(|id| now.get_key_value(id))
            {
                planted.expect.insert(id.clone(), entry.clone());
                continue;
            }
            let text = text_at(root, since, Path::new(file))?
                .with_context(|| format!("reading {since}:{file}"))?;
            planted
                .expect
                .extend(config::included(&text).with_context(|| format!("{since}:{file}"))?);
        }
    }
    anyhow::ensure!(
        !planted.expect.is_empty(),
        "--since {since}: {} names no planted control there",
        name.display()
    );
    Ok(planted)
}

/// `Err`: why the edits of `name` are not known to plant what the source held at `since`. They are made in the source of
/// that time, without the controls that left it since, so nothing else that changed in the file counts for or against them.
/// `holding`: the files that named the control then; where it planted something, an edit has to do so too.
fn same_plant(
    root: &Path,
    since: &str,
    name: &str,
    edits: &[Edit],
    holding: &[PathBuf],
    key: &str,
) -> Result<(), String> {
    let (mut clean, mut held) = (BTreeMap::new(), BTreeMap::new());
    let edited = edits.iter().map(|edit| &edit.file);
    for file in edited.chain(holding).collect::<BTreeSet<_>>() {
        let old = text_at(root, since, file).map_err(|e| e.to_string())?;
        let old = old.ok_or(format!("{} was not there", file.display()))?;
        let nodes = nodes(&old, key)?;
        let mut all = BTreeSet::new();
        for attribute in nodes.iter().flat_map(|n| &n.attributes) {
            attribute.predicate.controls(&mut all);
        }
        // What stands in the source now decides which controls left it: only those are off.
        let now = planted::read(root, file).unwrap_or_default();
        let left: BTreeSet<&str> = all
            .into_iter()
            .filter(|c| *c == name || !now.contains(&format!("\"{c}\"")))
            .collect();
        let with = |on| render(&old, &cuts(&nodes, &left, on, key), (0, old.len()));
        clean.insert(file.clone(), with(None));
        held.insert(file.clone(), with(Some(name)));
    }
    let planted = edits::plant(edits, |file| Ok(clean[file].clone()))
        .map_err(|why| format!("in the source of {since}: {why}"))?;
    for file in clean.keys().filter(|file| !planted.contains_key(*file)) {
        if !find::same_tokens(&clean[file], &held[file])? {
            return Err(format!(
                "{} held a part of it at {since}, and no edit is there",
                file.display()
            ));
        }
    }
    for (file, text) in planted {
        if !find::same_tokens(&held[&file], &text)? {
            return Err(format!(
                "{}: its edits do not plant what the source held",
                file.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "verus_mutant";

    fn on(name: &str) -> String {
        format!("#[cfg(all(feature = \"mutant\", {KEY} = \"{name}\"))]")
    }

    fn off(name: &str) -> String {
        format!("#[cfg(not(all(feature = \"mutant\", {KEY} = \"{name}\")))]")
    }

    fn convert(source: &str, names: &[&str]) -> Moving {
        convert_file(
            Path::new("x.rs"),
            source,
            &names.iter().copied().collect(),
            KEY,
        )
        .unwrap()
    }

    #[test]
    fn a_block_in_place_of_another_becomes_one_edit_in_its_function() {
        let source = format!(
            "verus! {{\n\nfn f(n: u64) -> bool {{\n    // Planted control `mut-a`: takes everything.\n    {}\n    let r = n > 4;\n    {}\n    let r = true;\n    r\n}}\n\n}}\n",
            off("mut-a"),
            on("mut-a")
        );
        let moving = convert(&source, &["mut-a"]);
        assert_eq!(
            moving.new,
            "verus! {\n\nfn f(n: u64) -> bool {\n    let r = n > 4;\n    r\n}\n\n}\n"
        );
        let [edit] = moving.edits["mut-a"].as_slice() else {
            panic!("{:?}", moving.edits)
        };
        assert_eq!(edit.function.as_deref(), Some("f"));
        assert_eq!(edit.replace.as_deref(), Some("let r = n > 4;"));
        assert_eq!(edit.with, "let r = true;");
        assert_eq!(
            moving.comments["mut-a"],
            ["Planted control `mut-a`: takes everything."]
        );
    }

    #[test]
    fn a_planted_function_goes_next_to_its_neighbour_and_a_statement_before_the_next_line() {
        let source = format!(
            "verus! {{\nproof fn a() {{\n    one();\n    {}\n    assume(false);\n    two();\n}}\n\n{}\nproof fn control_b() {{\n    a();\n    assert(false);\n}}\n\nproof fn c() {{\n}}\n}}\n",
            on("mut-s"),
            on("mut-b")
        );
        let moving = convert(&source, &["mut-b", "mut-s"]);
        let item = &moving.edits["mut-b"][0];
        assert!(
            item.before.as_deref() == Some("c") || item.after.as_deref() == Some("a"),
            "{item:?}"
        );
        assert!(item.with.starts_with("proof fn control_b()"));
        let statement = &moving.edits["mut-s"][0];
        assert_eq!(statement.function.as_deref(), Some("a"));
        assert_eq!(statement.with, "    assume(false);\n    two();\n");
    }

    #[test]
    fn arms_clauses_and_parameters_move_and_another_control_stays() {
        let source = format!(
            "fn g(x: u8, {} y: u8) -> u8 {{\n    match x {{\n        {}\n        0 => 1,\n        {}\n        0 => 2,\n        _ => 3,\n    }}\n}}\n",
            on("mut-p"),
            off("mut-m"),
            on("mut-m")
        );
        let moving = convert(&source, &["mut-m"]);
        assert!(
            moving.new.contains("mut-p") && !moving.new.contains("mut-m"),
            "{}",
            moving.new
        );
        assert_eq!(moving.edits["mut-m"][0].with, "0 => 2,");
        let both = convert(&source, &["mut-m", "mut-p"]);
        assert!(
            both.new.starts_with("fn g(x: u8, ) -> u8") || both.new.starts_with("fn g(x: u8,"),
            "{}",
            both.new
        );
        assert!(!both.new.contains(KEY));
    }

    #[test]
    fn what_is_left_of_a_condition_stays() {
        let source = format!(
            "fn h() {{\n    {}\n    go();\n    #[cfg(all(verus_keep_ghost, all(feature = \"mutant\", {KEY} = \"mut-g\")))]\n    ghost();\n    end();\n}}\n",
            "#[cfg(not(any(all(feature = \"mutant\", verus_mutant = \"mut-a\"), all(feature = \"mutant\", verus_mutant = \"mut-g\"))))]"
        );
        let moving = convert(&source, &["mut-a", "mut-g"]);
        assert_eq!(moving.new, "fn h() {\n    go();\n    end();\n}\n");
        assert!(
            moving.edits["mut-g"][0]
                .with
                .contains("#[cfg(verus_keep_ghost)]"),
            "{:?}",
            moving.edits["mut-g"]
        );
        assert_eq!(moving.edits["mut-a"][0].with, "");
    }

    #[test]
    fn two_changes_whose_surroundings_meet_become_one_edit() {
        let source = format!(
            "fn f() {{\n    {}\n    a();\n    {}\n    b();\n    x();\n    x();\n    {}\n    c();\n    x();\n}}\n",
            on("mut-t"),
            off("mut-t"),
            on("mut-t")
        );
        let moving = convert(&source, &["mut-t"]);
        assert_eq!(
            moving.new,
            "fn f() {\n    b();\n    x();\n    x();\n    x();\n}\n"
        );
        assert!(!moving.edits["mut-t"].is_empty());
    }

    #[test]
    fn a_doc_comment_goes_with_the_planted_function_under_it() {
        let source = format!(
            "//! The file.\n{}\nuse a::b;\n\n/// What `keep` is.\nfn keep() {{}}\n\n/// Planted: takes all.\n{}\nfn planted() {{}}\n",
            on("mut-u"),
            on("mut-d")
        );
        let moving = convert(&source, &["mut-d", "mut-u"]);
        assert_eq!(
            moving.new,
            "//! The file.\n\n/// What `keep` is.\nfn keep() {}\n\n"
        );
        assert_eq!(
            moving.edits["mut-d"][0].with,
            "/// Planted: takes all.\nfn planted() {}"
        );
        assert_eq!(moving.edits["mut-u"][0].with, "use a::b;");
    }

    #[test]
    fn a_control_inside_another_macro_is_refused_by_its_line() {
        let source = format!("other! {{\n    {}\n    fn a() {{}}\n}}\n", on("mut-a"));
        let why = convert_file(Path::new("x.rs"), &source, &["mut-a"].into(), KEY)
            .err()
            .unwrap();
        assert!(why.contains("line 2"), "{why}");
    }
}
