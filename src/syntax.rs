//! Declarations, scopes and references read off the compiler's own token stream.

use std::collections::HashMap;

use lsp_types::SymbolKind;

const NONE: usize = usize::MAX;

/// A top-level declaration and the names it introduces.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub kind: SymbolKind,
    pub public: bool,
    /// Exported without its members.
    pub opaque: bool,
    pub span: (usize, usize),
    pub sel: (usize, usize),
    pub members: Vec<Member>,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub name: String,
    pub kind: SymbolKind,
    pub sel: (usize, usize),
}

#[derive(Clone, Debug)]
pub struct Import {
    pub module: String,
    pub alias: Option<String>,
    /// The names listed, or `None` for a glob or a bare import.
    pub names: Option<Vec<String>>,
    pub public: bool,
    pub span: (usize, usize),
}

/// What a name in the text refers to, before other modules are consulted.
#[derive(Clone, Debug, PartialEq)]
pub enum Sense {
    /// A local, by the offset of its binder.
    Local(usize),
    Value,
    Type,
    /// A name in the import list of the module.
    From(String),
    Module,
}

#[derive(Clone, Debug)]
pub struct Name {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub sense: Sense,
}

#[derive(Default, Debug)]
pub struct Syntax {
    pub items: Vec<Item>,
    pub imports: Vec<Import>,
    pub names: Vec<Name>,
}

impl Syntax {
    pub fn name_at(&self, at: usize) -> Option<&Name> {
        self.names.iter().find(|n| n.start <= at && at <= n.end)
    }

    /// The declared name the offset is on. An instance declares none.
    pub fn declared_at(&self, at: usize) -> Option<(&str, (usize, usize))> {
        self.items
            .iter()
            .filter(|i| i.kind != SymbolKind::OBJECT)
            .flat_map(|i| {
                let members = i.members.iter().map(|m| (m.name.as_str(), m.sel));
                std::iter::once((i.name.as_str(), i.sel)).chain(members)
            })
            .find(|(_, (s, e))| *s <= at && at <= *e)
    }
}

/// Reads a file from its text and the `[start, end, class]` rows the compiler lexes it to.
pub fn scan(text: &str, rows: &[(usize, usize, String)]) -> Syntax {
    let mut scan = Scan::new(text, rows);
    scan.items();
    scan.mark_types();
    scan.scopes();
    scan.names();
    scan.out
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Lower,
    Upper,
    Text,
    Other,
}

struct Tok<'a> {
    lo: usize,
    hi: usize,
    text: &'a str,
    class: Class,
    /// The bracket this token sits in. A closing bracket sits beside its opening one.
    nest: usize,
    close: usize,
    col: usize,
    indent: usize,
    first: bool,
    typed: bool,
    // Already accounted for: a declared name, a binder, a label.
    done: bool,
}

struct Binder {
    at: usize,
    from: usize,
    to: usize,
}

struct Scan<'a> {
    toks: Vec<Tok<'a>>,
    binders: HashMap<&'a str, Vec<Binder>>,
    out: Syntax,
}

impl<'a> Scan<'a> {
    fn new(text: &'a str, rows: &[(usize, usize, String)]) -> Self {
        let mut toks: Vec<Tok> = Vec::with_capacity(rows.len());
        let mut open = Vec::new();
        let (mut line, mut indent) = (NONE, 0);
        for (lo, hi, class) in rows {
            let Some(word) = text.get(*lo..*hi).filter(|_| class != "com") else {
                continue;
            };
            let class = match class.as_str() {
                "id" => Class::Lower,
                "ctor" => Class::Upper,
                "str" => Class::Text,
                _ => Class::Other,
            };
            let start = text[..*lo].rfind('\n').map_or(0, |i| i + 1);
            let first = start != line;
            if first {
                (line, indent) = (start, lo - start);
            }
            let i = toks.len();
            // The pieces around an interpolated expression bracket it.
            let piece = class == Class::Text;
            if (matches!(word, ")" | "]" | "}") || piece && word.starts_with('}'))
                && let Some(o) = open.pop()
            {
                let o: usize = o;
                toks[o].close = i;
            }
            toks.push(Tok {
                lo: *lo,
                hi: *hi,
                text: word,
                class,
                nest: open.last().copied().unwrap_or(NONE),
                close: NONE,
                col: lo - start,
                indent,
                first,
                typed: false,
                done: false,
            });
            if matches!(word, "(" | "[" | "{") || piece && word.ends_with('{') {
                open.push(i);
            }
        }
        Self {
            toks,
            binders: HashMap::new(),
            out: Syntax::default(),
        }
    }

    fn is(&self, i: usize, text: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.text == text)
    }

    fn lower(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| t.class == Class::Lower)
    }

    fn upper(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| t.class == Class::Upper)
    }

    fn closer(&self, i: usize) -> bool {
        matches!(self.toks[i].text, ")" | "]" | "}")
    }

    fn close(&self, open: usize) -> usize {
        self.toks[open].close.min(self.toks.len())
    }

    // The end of the bracket a token sits in.
    fn limit(&self, i: usize) -> usize {
        match self.toks.get(i).map(|t| t.nest) {
            Some(NONE) | None => self.toks.len(),
            Some(open) => self.close(open),
        }
    }

    // Tokens after `i` in the same bracket, nested brackets' contents left out.
    fn beside(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let nest = self.toks.get(i).map_or(NONE, |t| t.nest);
        (i + 1..self.limit(i)).filter(move |&j| self.toks[j].nest == nest)
    }

    // The first token after `i` that starts a line left of `col`.
    fn dedent(&self, i: usize, col: usize) -> usize {
        self.beside(i)
            .find(|&j| self.toks[j].first && self.toks[j].col < col && !self.closer(j))
            .unwrap_or(self.limit(i))
    }

    // Where the body starting at token `k` ends.
    fn body_end(&self, k: usize) -> usize {
        let Some(t) = self.toks.get(k) else {
            return self.toks.len();
        };
        let col = if t.first { t.col } else { t.indent + 1 };
        let comma = self.beside(k).find(|&j| self.is(j, ","));
        self.dedent(k, col).min(comma.unwrap_or(NONE))
    }

    fn items(&mut self) {
        let starts: Vec<usize> = (0..self.toks.len())
            .filter(|&i| {
                let t = &self.toks[i];
                t.first && t.col == 0 && t.nest == NONE && !self.closer(i)
            })
            .collect();
        for (n, &start) in starts.iter().enumerate() {
            let end = starts.get(n + 1).copied().unwrap_or(self.toks.len());
            self.item(start, end);
        }
    }

    fn item(&mut self, start: usize, end: usize) {
        const HEADS: [&str; 13] = [
            "import",
            "type",
            "newtype",
            "effect",
            "alias",
            "class",
            "instance",
            "canonical",
            "pattern",
            "stable",
            "error",
            "let",
            "fn",
        ];
        let Some(head) = (start..end)
            .take(12)
            .find(|&i| HEADS.contains(&self.toks[i].text))
        else {
            return;
        };
        let public = (start..head).any(|i| matches!(self.toks[i].text, "pub" | "opaque"));
        let opaque = (start..head).any(|i| self.is(i, "opaque"));
        let word = self.toks[head].text;
        if word == "import" {
            return self.import(head, end, public);
        }
        let mut name = head + 1;
        if name >= end {
            return;
        }
        let kind = match word {
            "type" | "newtype" => SymbolKind::ENUM,
            "effect" | "class" => SymbolKind::INTERFACE,
            "alias" => SymbolKind::TYPE_PARAMETER,
            "stable" => SymbolKind::STRUCT,
            "error" => SymbolKind::EVENT,
            "let" => SymbolKind::CONSTANT,
            "instance" => SymbolKind::OBJECT,
            _ => SymbolKind::FUNCTION,
        };
        if !matches!(word, "fn" | "let" | "instance" | "pattern") {
            for t in &mut self.toks[name..end] {
                t.typed = true;
            }
        }
        if word == "canonical" {
            return;
        }
        if word == "instance" {
            // An instance is listed under its class, and its class is a reference.
            self.toks[name].done = true;
            let Some(class) = (name..end).find(|&i| self.upper(i)) else {
                return;
            };
            name = class;
        } else {
            self.toks[name].done = true;
        }
        let members = match word {
            "type" | "newtype" => self.members(name, end, SymbolKind::ENUM_MEMBER),
            "effect" | "class" => self.members(name, end, SymbolKind::METHOD),
            _ => Vec::new(),
        };
        let sel = |i: usize| (self.toks[i].lo, self.toks[i].hi);
        let item = Item {
            name: self.toks[name].text.to_string(),
            kind,
            public,
            opaque,
            span: (self.toks[start].lo, self.toks[end - 1].hi),
            sel: sel(name),
            members: members
                .iter()
                .map(|&i| Member {
                    name: self.toks[i].text.to_string(),
                    kind: if word.ends_with("type") {
                        SymbolKind::ENUM_MEMBER
                    } else {
                        SymbolKind::METHOD
                    },
                    sel: sel(i),
                })
                .collect(),
        };
        for i in members {
            self.toks[i].done = true;
        }
        self.out.items.push(item);
    }

    fn members(&self, name: usize, end: usize, kind: SymbolKind) -> Vec<usize> {
        let outer = self
            .beside(name)
            .take_while(|&i| i < end && !self.is(i, "deriving"));
        if kind == SymbolKind::ENUM_MEMBER {
            return outer
                .filter(|&i| self.upper(i) && matches!(self.toks[i - 1].text, "=" | "|"))
                .collect();
        }
        outer
            .filter(|&i| {
                let head = |j: usize| self.toks[j].first || self.is(j - 1, ",");
                let graded = matches!(self.toks[i - 1].text, "many" | "once" | "never");
                self.lower(i)
                    && (head(i) || graded && head(i - 1))
                    && (self.is(i + 1, "(") || self.is(i + 1, ":"))
            })
            .collect()
    }

    fn import(&mut self, head: usize, end: usize, public: bool) {
        let path = head + 1;
        if path >= end {
            return;
        }
        let module = self.toks[path].text.to_string();
        let alias = self
            .is(path + 1, "as")
            .then(|| self.toks.get(path + 2).map(|t| t.text.to_string()))
            .flatten();
        let listed: Vec<usize> = (path + 1..end)
            .filter(|&i| self.toks[i].nest != NONE && (self.lower(i) || self.upper(i)))
            .collect();
        for t in &mut self.toks[head..end] {
            t.done = true;
        }
        let mut name = |i: usize, sense| {
            let t = &self.toks[i];
            self.out.names.push(Name {
                start: t.lo,
                end: t.hi,
                text: t.text.to_string(),
                sense,
            });
        };
        name(path, Sense::Module);
        for &i in &listed {
            name(i, Sense::From(module.clone()));
        }
        self.out.imports.push(Import {
            alias,
            names: (!listed.is_empty()).then(|| {
                listed
                    .iter()
                    .map(|&i| self.toks[i].text.to_string())
                    .collect()
            }),
            public,
            span: (self.toks[head].lo, self.toks[end - 1].hi),
            module,
        });
    }

    fn mark_types(&mut self) {
        for i in 0..self.toks.len() {
            let given = self.is(i, "given");
            if self.is(i, ":") || given {
                let indent = self.toks[i].indent;
                let end = self
                    .beside(i)
                    .find(|&j| {
                        let t = &self.toks[j];
                        matches!(t.text, "=" | ":=" | "=>" | "fn" | "requires" | "ensures")
                            || t.text == "," && !given
                            || t.text == "decreases"
                            || t.first && t.col <= indent && !self.closer(j)
                    })
                    .unwrap_or(self.limit(i));
                for t in &mut self.toks[i + 1..end] {
                    t.typed = true;
                }
            }
        }
    }

    fn bind(&mut self, at: usize, from: usize, to: usize) {
        let text = self.toks[at].text;
        if text == "_" {
            return;
        }
        let scopes = self.binders.entry(text).or_default();
        // The alternatives of a pattern bind one name between them.
        if scopes.iter().any(|b| b.from == from && b.to == to) {
            return;
        }
        self.toks[at].done = true;
        scopes.push(Binder { at, from, to });
    }

    // Binds the variables of the pattern in tokens `a..b`.
    fn pattern(&mut self, a: usize, b: usize, from: usize, to: usize) {
        for i in a..b.min(self.toks.len()) {
            if !self.lower(i) || self.toks[i].typed || self.soft(i) {
                continue;
            }
            if self.is(i + 1, "=") && i + 1 < b {
                self.toks[i].done = true;
            } else if !self.is(i + 1, "(") {
                self.bind(i, from, to);
            }
        }
    }

    // Binds the parameters in the bracket at `open`, leaving out their defaults.
    fn params(&mut self, open: usize, from: usize, to: usize) {
        let close = self.close(open);
        let mut i = open + 1;
        while i < close {
            let next = |s: &Self, text| {
                (i..close)
                    .find(|&j| s.toks[j].nest == open && s.is(j, text))
                    .unwrap_or(close)
            };
            let comma = next(self, ",");
            self.pattern(i, next(self, ":=").min(comma), from, to);
            i = comma + 1;
        }
    }

    fn scopes(&mut self) {
        let mut functions = Vec::new();
        for i in 0..self.toks.len() {
            if self.toks[i].class != Class::Other && !self.is(i, "with") {
                continue;
            }
            match self.toks[i].text {
                "fn" if i == 0 || !self.is(i - 1, "reflect") => {
                    // Any other `fn` before a name is a closure and its body.
                    let named = self.lower(i + 1)
                        && !self.toks[i + 1].first
                        && (self.toks[i].first || self.toks[i + 1].done);
                    let open = i + 1 + usize::from(named);
                    if !self.is(open, "(") {
                        continue;
                    }
                    let close = self.close(open);
                    let to = if named {
                        self.dedent(open, self.toks[i].indent + 1)
                    } else {
                        self.body_end(close + 1)
                    };
                    self.params(open, open, to);
                    functions.push((open, to));
                }
                "\\" if self.is(i + 1, "(") => {
                    let to = self.body_end(self.close(i + 1) + 2);
                    self.params(i + 1, i + 1, to);
                }
                "let" if self.toks.get(i + 1).is_some_and(|t| !t.done) => self.binding(i, "="),
                "var" => self.binding(i, ":="),
                "with" if self.is(i + 2, "<-") => self.binding(i, "<-"),
                "for" if self.is(i + 2, "in") => {
                    let (from, to) = self.loop_scope(i);
                    self.bind(i + 1, from, to);
                }
                "ensures" if self.is(i + 1, "|") => {
                    let to = self
                        .beside(i)
                        .find(|&j| matches!(self.toks[j].text, "=" | "ensures" | "requires"))
                        .unwrap_or(self.limit(i));
                    self.pattern(i + 2, i + 3, i, to);
                }
                "=>" => self.arm(i),
                "where" => {
                    let Some(&(from, to)) =
                        functions.iter().rfind(|(from, to)| *from < i && i < *to)
                    else {
                        continue;
                    };
                    if i + 1 >= self.toks.len() || self.toks[i].nest != self.toks[from].nest {
                        continue;
                    }
                    let col = self.toks[i + 1].col;
                    let bound: Vec<usize> = std::iter::once(i + 1)
                        .chain(self.beside(i + 1).filter(|&j| self.toks[j].first))
                        .filter(|&j| j < to && self.toks[j].col == col && self.is(j + 1, "="))
                        .collect();
                    for j in bound {
                        self.bind(j, from, to);
                    }
                }
                _ => {}
            }
        }
    }

    // What the generator of the `for` at `i` scopes over: the comprehension it
    // sits in, or the loop's qualifiers and body.
    fn loop_scope(&self, i: usize) -> (usize, usize) {
        match self.beside(i).find(|&j| self.is(j, "do")) {
            Some(body) => (i, self.body_end(body + 1)),
            None if self.toks[i].nest == NONE => (i, self.limit(i)),
            None => (self.toks[i].nest, self.limit(i)),
        }
    }

    // A `let`, `var` or `with` statement: in scope from its next sibling on.
    fn binding(&mut self, i: usize, sign: &str) {
        let Some(eq) = self.beside(i).find(|&j| self.is(j, sign)) else {
            return;
        };
        if self.is(i - 1, ",") {
            let generator = (0..i)
                .rev()
                .find(|&j| self.toks[j].nest == self.toks[i].nest && self.is(j, "for"));
            if let Some(generator) = generator {
                let (from, to) = self.loop_scope(generator);
                return self.pattern(i + 1, eq, from.max(1), to);
            }
        }
        let col = self.toks[i].col;
        let mut looping = false;
        let from = self
            .beside(eq)
            .find(|&j| {
                let t = &self.toks[j];
                looping |= t.text == "for";
                t.text == "in" && !std::mem::take(&mut looping)
                    || t.first && t.col <= col && t.text != "else" && !self.closer(j)
            })
            .unwrap_or(self.limit(i));
        let to = self.dedent(i, col).max(from);
        self.pattern(i + 1, eq, from, to);
    }

    // The arm or handler clause whose arrow is at `i`.
    fn arm(&mut self, i: usize) {
        let nest = self.toks[i].nest;
        let floor = if nest == NONE { 0 } else { nest + 1 };
        let mut start = i;
        for j in (floor..i).rev().filter(|&j| self.toks[j].nest == nest) {
            let word = self.toks[j].text;
            if matches!(word, "," | "of" | "with" | "catch" | "handler" | "partial") {
                break;
            }
            start = j;
            let joins = |w: &str| matches!(w, "|" | "||" | "&&" | "if" | "::" | "==");
            if self.toks[j].first
                && !self.closer(j)
                && !joins(word)
                && !(j > 0 && joins(self.toks[j - 1].text))
            {
                break;
            }
        }
        let guard = (start..i)
            .find(|&j| self.toks[j].nest == nest && self.is(j, "if"))
            .unwrap_or(i);
        let to = self.body_end(i + 1);
        self.pattern(start, guard, start, to);
    }

    // Whether token `i` is a word reserved only where it stands, as `resume` is
    // in a handler clause: no two names are ever side by side.
    fn soft(&self, i: usize) -> bool {
        let Some(next) = self.toks.get(i + 1).filter(|t| !t.first) else {
            return false;
        };
        let called = i > 0 && self.is(i - 1, ".");
        next.class == Class::Lower
            || next.class == Class::Text && !next.text.starts_with('}')
            || next.text == "fn" && !called
            || next.text == "=>" && self.is(i, "finally")
    }

    // Whether token `i` names a field, a label or a hole rather than a binding.
    fn label(&self, i: usize) -> bool {
        let prev = i.checked_sub(1).map_or("", |p| self.toks[p].text);
        let nest = self.toks[i].nest;
        let braced = self.is(nest, "{");
        match prev {
            // A method call names a function, any other selection a field.
            "." => {
                let called = self.is(i + 1, "(") || self.is(i + 1, "fn");
                !called || self.toks[i + 1].first
            }
            "?." | "#" => true,
            "?" => self.toks[i - 1].hi == self.toks[i].lo,
            "(" | "," if self.is(i + 1, ":=") => true,
            "{" | "," | "|" if braced => {
                let updates = self.beside(nest + 1).any(|j| self.is(j, "|"));
                self.is(i + 1, "=")
                    || self.is(i + 1, "~")
                    || prev != "{" && updates && (self.is(i + 1, ".") || self.is(i + 1, "["))
            }
            _ => false,
        }
    }

    fn names(&mut self) {
        for i in 0..self.toks.len() {
            let t = &self.toks[i];
            let sense = match t.class {
                Class::Lower if t.text == "_" || self.soft(i) => continue,
                Class::Lower => {
                    let local = self.binders.get(t.text).and_then(|scopes| {
                        scopes
                            .iter()
                            .filter(|b| b.at == i || b.from <= i && i < b.to)
                            .max_by_key(|b| (b.at == i, b.from, b.at))
                            .map(|b| self.toks[b.at].lo)
                    });
                    match local {
                        Some(at) if at == t.lo => Sense::Local(at),
                        _ if t.done || t.typed || self.label(i) => continue,
                        Some(at) if !self.is(i.wrapping_sub(1), ".") => Sense::Local(at),
                        _ => Sense::Value,
                    }
                }
                Class::Upper if t.done => continue,
                Class::Upper if t.typed => Sense::Type,
                Class::Upper => Sense::Value,
                _ => continue,
            };
            self.out.names.push(Name {
                start: t.lo,
                end: t.hi,
                text: t.text.to_string(),
                sense,
            });
        }
        self.out.names.sort_by_key(|n| n.start);
    }
}

/// The `-- |` doc comment directly above the line containing `at`.
pub fn doc_above(src: &str, at: usize) -> Option<String> {
    let line_start = src[..at.min(src.len())].rfind('\n').map_or(0, |i| i + 1);
    let mut lines: Vec<&str> = src[..line_start]
        .lines()
        .rev()
        .map(str::trim_start)
        .take_while(|l| l.starts_with("--"))
        .collect();
    lines.reverse();
    let first = lines.iter().position(|l| l.starts_with("-- |"))?;
    let body: Vec<&str> = lines[first..]
        .iter()
        .map(|l| l.trim_start_matches("-- |").trim_start_matches("--"))
        .map(|l| l.strip_prefix(' ').unwrap_or(l))
        .collect();
    Some(body.join("\n").trim().to_string()).filter(|d| !d.is_empty())
}
