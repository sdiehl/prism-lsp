use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;
use std::{fs, io};

use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, Location, NumberOrString,
    SymbolKind, Url,
};
use serde::Deserialize;

use crate::Res;
use crate::compiler::{Context, Place, Problem, Scratch, context};
use crate::lines::Lines;
use crate::syntax::{Import, Name, Sense, Syntax, scan};

/// What the compiler says about one version of one document.
#[derive(Default)]
pub struct Analysis {
    pub version: i32,
    pub file: PathBuf,
    pub context: Option<Context>,
    pub diagnostics: Vec<Diagnostic>,
    pub syntax: Syntax,
    types: Vec<Typed>,
    // The general types of top-level names, by module and then name.
    schemes: HashMap<String, HashMap<String, String>>,
}

#[derive(Deserialize)]
struct Typed {
    start: usize,
    end: usize,
    #[serde(rename = "type")]
    ty: String,
}

#[derive(Deserialize)]
struct Types {
    spans: Vec<Typed>,
}

/// Where a name is written: in `file`, or in the document itself when `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    pub file: Option<PathBuf>,
    pub start: usize,
    pub end: usize,
}

impl Analysis {
    /// The type and extent of the innermost expression covering `at`.
    pub fn type_at(&self, at: usize) -> Option<(&str, (usize, usize))> {
        self.types
            .iter()
            .filter(|t| t.start <= at && at < t.end)
            .min_by_key(|t| t.end - t.start)
            .map(|t| (t.ty.as_str(), (t.start, t.end)))
    }

    fn type_of(&self, start: usize, end: usize) -> Option<&str> {
        self.types
            .iter()
            .find(|t| (t.start, t.end) == (start, end))
            .map(|t| t.ty.as_str())
    }

    /// The type of a name in the text. The compiler types expressions only, so
    /// a binder takes its type from a use.
    pub fn name_type(&self, name: &Name) -> Option<&str> {
        self.type_of(name.start, name.end).or_else(|| {
            let uses = self.syntax.names.iter();
            uses.filter(|n| matches!(name.sense, Sense::Local(_)) && n.sense == name.sense)
                .find_map(|n| self.type_of(n.start, n.end))
        })
    }

    /// The declared type of a top-level name in `file`.
    pub fn scheme(&self, file: Option<&Path>, name: &str) -> Option<&str> {
        let module = match (file, &self.context) {
            (None, _) => String::new(),
            (Some(f), Some(cx)) if f == cx.prelude() => "Base".into(),
            (Some(f), Some(cx)) => cx.name_of(f, &self.file)?,
            _ => return None,
        };
        Some(self.schemes.get(&module)?.get(name)?.as_str())
    }
}

type Stamp = Vec<Option<SystemTime>>;

/// Checks documents, asking the driver about a directory only when a manifest
/// above it has changed.
#[derive(Default)]
pub struct Checker {
    contexts: HashMap<PathBuf, (Stamp, Context)>,
}

impl Checker {
    fn context(&mut self, file: &Path) -> Res<Context> {
        let dir = file.parent().unwrap_or(Path::new("/")).to_path_buf();
        let stamp: Stamp = dir
            .ancestors()
            .flat_map(|d| ["prism.pr", "prism.toml"].map(|m| modified(&d.join(m)).ok()))
            .collect();
        if let Some((old, found)) = self.contexts.get(&dir)
            && *old == stamp
            && found.home.is_dir()
        {
            return Ok(found.clone());
        }
        let found = context(file)?;
        self.contexts.insert(dir, (stamp, found.clone()));
        Ok(found)
    }

    /// Checks `text` as the contents of the document at `uri`.
    pub fn check(
        &mut self,
        uri: &Url,
        version: i32,
        text: &str,
        old: Option<&Analysis>,
    ) -> Analysis {
        let file = uri
            .to_file_path()
            .unwrap_or_else(|()| PathBuf::from("untitled.pr"));
        let mut out = Analysis {
            version,
            file,
            ..Analysis::default()
        };
        if let Err(e) = self.run(uri, text, old, &mut out) {
            out.diagnostics.push(Diagnostic {
                severity: Some(DiagnosticSeverity::ERROR),
                source: Some("prism".into()),
                message: e.to_string(),
                ..Diagnostic::default()
            });
        }
        out
    }

    fn run(
        &mut self,
        uri: &Url,
        text: &str,
        old: Option<&Analysis>,
        out: &mut Analysis,
    ) -> Res<()> {
        let cx = self.context(&out.file)?;
        let scratch = Scratch::new()?;
        let staged = scratch.write(&out.file, text)?;
        let rows = cx.tokens(&staged)?;
        out.syntax = scan(text, &rows);
        if rows.is_empty() {
            // Text that does not lex keeps the outline it had.
            out.syntax.items = old.map(|a| a.syntax.items.clone()).unwrap_or_default();
        }
        let dir = out.file.parent();
        let ask = |mode| cx.frontend(&[mode], dir, &staged);
        let (problems, types, schemes) = thread::scope(|s| {
            let types = s.spawn(|| ask("doc-check"));
            let schemes = s.spawn(|| ask("interfaces"));
            (ask("check-diagnostics"), types.join(), schemes.join())
        });
        // A program with errors has no types: these two then report the errors again.
        if let Ok(Ok(types)) = types {
            out.types = serde_json::from_str::<Types>(&types).map_or(Vec::new(), |t| t.spans);
        }
        if let Ok(Ok(schemes)) = schemes {
            for line in schemes.lines() {
                let (module, rest) = line.split_once('\t').unwrap_or(("", line));
                if let Some((name, ty)) = rest.split_once(" : ") {
                    let names = out.schemes.entry(module.into()).or_default();
                    names.insert(name.into(), ty.into());
                }
            }
        }
        let problems = problems?;
        let problems: Vec<Problem> = serde_json::from_str(&problems)
            .map_err(|_| format!("unexpected answer from prism: {}", problems.trim()))?;
        let report = Report {
            uri,
            text,
            staged: &staged,
            file: &out.file,
            cx: &cx,
            imports: &out.syntax.imports,
        };
        out.diagnostics = problems.iter().map(|p| report.diagnostic(p)).collect();
        out.context = Some(cx);
        Ok(())
    }
}

struct Report<'a> {
    uri: &'a Url,
    text: &'a str,
    staged: &'a Path,
    file: &'a Path,
    cx: &'a Context,
    imports: &'a [Import],
}

impl Report<'_> {
    fn diagnostic(&self, p: &Problem) -> Diagnostic {
        let mut message = p.message.clone();
        let mut related = Vec::new();
        let mut relate = |place: &Place, message: &str| {
            related.extend(
                self.location(place)
                    .map(|location| DiagnosticRelatedInformation {
                        location,
                        message: message.into(),
                    }),
            );
        };
        // An error inside an imported module is shown at its import, with a link
        // to the place in the module.
        let (start, end) = match &p.primary {
            Some(at) if at.file == self.staged => (at.start, at.end.max(at.start + 1)),
            Some(at) => {
                relate(at, &p.message);
                let name = self.cx.name_of(&at.file, self.file).unwrap_or_default();
                message = format!("in module {name}: {message}");
                self.import(|i| self.cx.module(&i.module, self.file).as_ref() == Some(&at.file))
            }
            None => {
                let missing = p.message.strip_prefix("missing module ");
                self.import(|i| Some(i.module.as_str()) == missing)
            }
        };
        if let Some(at) = &p.secondary {
            relate(at, "see also");
        }
        let warning = p.severity.as_deref() == Some("warning");
        Diagnostic {
            range: Lines::new(self.text).range(start, end),
            severity: Some(if warning {
                DiagnosticSeverity::WARNING
            } else {
                DiagnosticSeverity::ERROR
            }),
            code: Some(NumberOrString::String(p.code.clone())),
            source: Some("prism".into()),
            message,
            related_information: (!related.is_empty()).then_some(related),
            ..Diagnostic::default()
        }
    }

    fn import(&self, is: impl Fn(&Import) -> bool) -> (usize, usize) {
        let found = self.imports.iter().find(|i| is(i));
        found.map_or((0, 0), |i| i.span)
    }

    fn location(&self, at: &Place) -> Option<Location> {
        if at.file == self.staged {
            let range = Lines::new(self.text).range(at.start, at.end);
            return Some(Location::new(self.uri.clone(), range));
        }
        let text = fs::read_to_string(&at.file).ok()?;
        let range = Lines::new(&text).range(at.start, at.end);
        Some(Location::new(Url::from_file_path(&at.file).ok()?, range))
    }
}

fn modified(file: &Path) -> io::Result<SystemTime> {
    fs::metadata(file)?.modified()
}

/// Finds definitions, reading other modules as they are needed.
#[derive(Default)]
pub struct Modules {
    read: HashMap<PathBuf, (SystemTime, Arc<Syntax>)>,
}

impl Modules {
    fn syntax(&mut self, cx: &Context, file: &Path) -> Option<Arc<Syntax>> {
        let now = modified(file).ok()?;
        if let Some((then, syntax)) = self.read.get(file)
            && *then == now
        {
            return Some(Arc::clone(syntax));
        }
        let text = fs::read_to_string(file).ok()?;
        let syntax = Arc::new(scan(&text, &cx.tokens(file).ok()?));
        self.read
            .insert(file.to_path_buf(), (now, Arc::clone(&syntax)));
        Some(syntax)
    }

    /// Where a name in the document is defined.
    pub fn definition(&mut self, a: &Analysis, name: &Name) -> Option<Def> {
        let here = |(start, end)| Def {
            file: None,
            start,
            end,
        };
        let module = |file| Def {
            file: Some(file),
            start: 0,
            end: 0,
        };
        let cx = a.context.as_ref();
        match &name.sense {
            Sense::Local(at) => {
                let binder = a.syntax.names.iter().find(|n| n.start == *at)?;
                Some(here((binder.start, binder.end)))
            }
            Sense::Module => cx?.module(&name.text, &a.file).map(module),
            Sense::From(from) => {
                let file = cx?.module(from, &a.file)?;
                let found = self.export(cx?, &file, &name.text, false, &mut Vec::new());
                Some(found?.def)
            }
            Sense::Value | Sense::Type => {
                let ty = name.sense == Sense::Type;
                if let Some((_, sel)) = declared(&a.syntax, &name.text, ty, true) {
                    return Some(here(sel));
                }
                self.imported(cx?, a, &name.text, ty)
            }
        }
    }

    fn imported(&mut self, cx: &Context, a: &Analysis, text: &str, ty: bool) -> Option<Def> {
        let (scope, word) = match text.rsplit_once('.') {
            Some((scope, word)) => (Some(scope), word),
            None => (None, text),
        };
        let imports = a.syntax.imports.iter().filter(|i| {
            scope.is_none_or(|scope| i.alias.as_deref() == Some(scope) || i.module == scope)
        });
        let mut found = None;
        for import in imports {
            let Some(file) = cx.module(&import.module, &a.file) else {
                continue;
            };
            let Some(export) = self.export(cx, &file, word, ty, &mut Vec::new()) else {
                continue;
            };
            // A name that is listed wins over one that a whole module brings.
            match &import.names {
                Some(names) if export.listed(names, word) => return Some(export.def),
                Some(_) if scope.is_none() => {}
                _ => found = found.or(Some(export.def)),
            }
        }
        if found.is_some() || scope.is_some() {
            return found;
        }
        let export = self.export(cx, &cx.prelude(), word, ty, &mut Vec::new())?;
        Some(export.def)
    }

    // The definition a module exports under `name`, its own or passed on. The
    // prelude exports everything it declares or imports.
    fn export(
        &mut self,
        cx: &Context,
        file: &Path,
        name: &str,
        ty: bool,
        seen: &mut Vec<PathBuf>,
    ) -> Option<Export> {
        if seen.iter().any(|f| f == file) {
            return None;
        }
        seen.push(file.to_path_buf());
        let syntax = self.syntax(cx, file)?;
        let open = file == cx.prelude();
        if let Some((owner, (start, end))) = declared(&syntax, name, ty, open) {
            let file = Some(file.to_path_buf());
            return Some(Export {
                owner: owner.to_string(),
                def: Def { file, start, end },
            });
        }
        let mut imports = syntax.imports.iter().filter(|i| i.public || open);
        imports.find_map(|i| {
            let file = cx.module(&i.module, file)?;
            let export = self.export(cx, &file, name, ty, seen)?;
            let listed = |names: &Vec<String>| export.listed(names, name);
            i.names.as_ref().is_none_or(listed).then_some(export)
        })
    }
}

struct Export {
    def: Def,
    // The declaration it belongs to, whose members are imported along with it.
    owner: String,
}

impl Export {
    fn listed(&self, names: &[String], name: &str) -> bool {
        names.iter().any(|n| n == name || *n == self.owner)
    }
}

// The declaration of `name` in a file, with the item it belongs to. A type and
// its constructor may share a name, and `ty` says which is meant.
fn declared<'a>(
    syntax: &'a Syntax,
    name: &str,
    ty: bool,
    private: bool,
) -> Option<(&'a str, (usize, usize))> {
    let items = || {
        let items = syntax.items.iter();
        items.filter(|i| (i.public || private) && i.kind != SymbolKind::OBJECT)
    };
    let item = || {
        let mut items = items();
        items.find(|i| i.name == name).map(|i| (&*i.name, i.sel))
    };
    let member = || {
        items().filter(|i| private || !i.opaque).find_map(|i| {
            let mut members = i.members.iter();
            members.find(|m| m.name == name).map(|m| (&*i.name, m.sel))
        })
    };
    if ty {
        item().or_else(member)
    } else {
        member().or_else(item)
    }
}
