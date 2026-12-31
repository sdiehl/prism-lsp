mod analysis;
mod compiler;
mod lines;
mod syntax;

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use lsp_server::{Connection, ExtractError, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{
    DocumentSymbolRequest, Formatting, GotoDefinition, HoverRequest, References,
};
use lsp_types::{
    DocumentSymbol, DocumentSymbolResponse, GotoDefinitionResponse, Hover, HoverContents,
    HoverProviderCapability, Location, MarkupContent, MarkupKind, OneOf, Position,
    PublishDiagnosticsParams, ServerCapabilities, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextEdit, Url,
};

use analysis::{Analysis, Checker, Def, Modules};
use lines::Lines;
use syntax::{Sense, doc_above};

type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

// Edits arriving within this window are checked once, at their final text.
const SETTLE: Duration = Duration::from_millis(150);
// How long a question about text still being checked waits for the answer.
const PATIENCE: Duration = Duration::from_secs(10);
// A hovered span longer than this is shown by its type alone.
const LABEL_MAX: usize = 40;

fn main() -> Res<()> {
    if let Some(answer) = compiler::answer_probe() {
        return answer;
    }
    if std::env::args().any(|a| a == "--version") {
        println!("prism-lsp {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    serve()
}

fn serve() -> Res<()> {
    let (conn, io) = Connection::stdio();
    let caps = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        ..ServerCapabilities::default()
    };
    conn.initialize(serde_json::to_value(caps)?)?;
    let analyses = Arc::<Analyses>::default();
    let (jobs, rx) = crossbeam_channel::unbounded();
    {
        let (sender, analyses) = (conn.sender.clone(), Arc::clone(&analyses));
        thread::spawn(move || worker(&rx, &sender, &analyses));
    }
    let mut server = Server {
        docs: HashMap::new(),
        modules: Modules::default(),
        analyses,
        jobs,
    };
    for msg in &conn.receiver {
        match msg {
            Message::Request(req) => {
                if conn.handle_shutdown(&req)? {
                    break;
                }
                let id = req.id.clone();
                let resp = match server.request(req) {
                    Ok(value) => Response::new_ok(id, value),
                    Err(e) => Response::new_err(
                        id,
                        lsp_server::ErrorCode::RequestFailed as i32,
                        e.to_string(),
                    ),
                };
                conn.sender.send(resp.into())?;
            }
            Message::Notification(n) => server.notify(n)?,
            Message::Response(_) => {}
        }
    }
    // The writer thread ends once every sender is gone, the worker's included.
    drop(server);
    drop(conn);
    io.join()?;
    Ok(())
}

struct Doc {
    version: i32,
    text: String,
}

struct Job {
    uri: Url,
    version: i32,
    text: Option<String>,
}

#[derive(Default)]
struct Analyses {
    done: Mutex<HashMap<Url, Arc<Analysis>>>,
    more: Condvar,
}

struct Server {
    docs: HashMap<Url, Doc>,
    modules: Modules,
    analyses: Arc<Analyses>,
    jobs: Sender<Job>,
}

impl Server {
    fn notify(&mut self, n: Notification) -> Res<()> {
        match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let p: lsp_types::DidOpenTextDocumentParams = serde_json::from_value(n.params)?;
                let doc = p.text_document;
                self.update(doc.uri, doc.version, doc.text)
            }
            DidChangeTextDocument::METHOD => {
                let p: lsp_types::DidChangeTextDocumentParams = serde_json::from_value(n.params)?;
                let Some(change) = p.content_changes.into_iter().last() else {
                    return Ok(());
                };
                self.update(p.text_document.uri, p.text_document.version, change.text)
            }
            DidCloseTextDocument::METHOD => {
                let p: lsp_types::DidCloseTextDocumentParams = serde_json::from_value(n.params)?;
                let Some(doc) = self.docs.remove(&p.text_document.uri) else {
                    return Ok(());
                };
                let job = Job {
                    uri: p.text_document.uri,
                    version: doc.version,
                    text: None,
                };
                Ok(self.jobs.send(job)?)
            }
            _ => Ok(()),
        }
    }

    fn update(&mut self, uri: Url, version: i32, text: String) -> Res<()> {
        self.jobs.send(Job {
            uri: uri.clone(),
            version,
            text: Some(text.clone()),
        })?;
        self.docs.insert(uri, Doc { version, text });
        Ok(())
    }

    fn request(&mut self, req: Request) -> Res<serde_json::Value> {
        let req = match cast::<HoverRequest>(req) {
            Ok((_, p)) => {
                let at = p.text_document_position_params;
                return json(self.hover(&at.text_document.uri, at.position));
            }
            Err(req) => req,
        };
        let req = match cast::<GotoDefinition>(req) {
            Ok((_, p)) => {
                let at = p.text_document_position_params;
                let loc = self.definition(&at.text_document.uri, at.position);
                return json(loc.map(GotoDefinitionResponse::Scalar));
            }
            Err(req) => req,
        };
        let req = match cast::<References>(req) {
            Ok((_, p)) => {
                let at = p.text_document_position;
                return json(self.references(
                    &at.text_document.uri,
                    at.position,
                    p.context.include_declaration,
                ));
            }
            Err(req) => req,
        };
        let req = match cast::<DocumentSymbolRequest>(req) {
            Ok((_, p)) => {
                return json(
                    self.symbols(&p.text_document.uri)
                        .map(DocumentSymbolResponse::Nested),
                );
            }
            Err(req) => req,
        };
        match cast::<Formatting>(req) {
            Ok((_, p)) => self.format(&p.text_document.uri).and_then(json),
            Err(req) => Err(format!("unsupported request {}", req.method).into()),
        }
    }

    // The analysis of a document's current text, once the checker has caught up.
    fn current(&self, uri: &Url) -> Option<(&Doc, Arc<Analysis>)> {
        let doc = self.docs.get(uri)?;
        let behind = |done: &mut HashMap<Url, Arc<Analysis>>| {
            done.get(uri).is_none_or(|a| a.version != doc.version)
        };
        let done = self.analyses.done.lock().ok()?;
        let wait = self
            .analyses
            .more
            .wait_timeout_while(done, PATIENCE, behind);
        let analysis = wait.ok()?.0.get(uri).cloned()?;
        (analysis.version == doc.version).then_some((doc, analysis))
    }

    fn hover(&mut self, uri: &Url, pos: Position) -> Option<Hover> {
        let (doc, analysis) = self.current(uri)?;
        let text = doc.text.clone();
        let lines = Lines::new(&text);
        let at = lines.offset(pos);
        let (word, span, def, ty) = if let Some(name) = analysis.syntax.name_at(at) {
            let local = matches!(name.sense, Sense::Local(_));
            let def = self
                .modules
                .definition(&analysis, name)
                .filter(|_| !local && name.sense != Sense::Module);
            let word = name.text.rsplit('.').next()?;
            let scheme = def
                .as_ref()
                .and_then(|d| analysis.scheme(d.file.as_deref(), word));
            let ty = scheme.or_else(|| analysis.name_type(name));
            (word, (name.start, name.end), def, ty)
        } else if let Some((name, sel)) = analysis.syntax.declared_at(at) {
            let def = Def {
                file: None,
                start: sel.0,
                end: sel.1,
            };
            (name, sel, Some(def), analysis.scheme(None, name))
        } else {
            let (ty, span) = analysis.type_at(at)?;
            (&text[span.0..span.1], span, None, Some(ty))
        };
        let code = ty.map(|ty| {
            if is_label(word) {
                format!("```prism\n{word} : {ty}\n```")
            } else {
                format!("```prism\n{ty}\n```")
            }
        });
        let docs = def.and_then(|d| docs_of(&text, &d));
        let parts: Vec<String> = code.into_iter().chain(docs).collect();
        (!parts.is_empty()).then(|| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: parts.join("\n\n---\n\n"),
            }),
            range: Some(lines.range(span.0, span.1)),
        })
    }

    // The definition of the name at an offset, which may be the name itself.
    fn target(&mut self, analysis: &Analysis, at: usize) -> Option<Def> {
        if let Some(name) = analysis.syntax.name_at(at) {
            return self.modules.definition(analysis, name);
        }
        let (_, (start, end)) = analysis.syntax.declared_at(at)?;
        Some(Def {
            file: None,
            start,
            end,
        })
    }

    fn definition(&mut self, uri: &Url, pos: Position) -> Option<Location> {
        let (doc, analysis) = self.current(uri)?;
        let text = doc.text.clone();
        let def = self.target(&analysis, Lines::new(&text).offset(pos))?;
        location(uri, &text, &def)
    }

    fn references(&mut self, uri: &Url, pos: Position, with_decl: bool) -> Option<Vec<Location>> {
        let (doc, analysis) = self.current(uri)?;
        let text = doc.text.clone();
        let lines = Lines::new(&text);
        let at = lines.offset(pos);
        let last = |text: &str| text.rsplit('.').next().map(str::to_string);
        let syntax = &analysis.syntax;
        let word = match syntax.name_at(at) {
            Some(name) => last(&name.text),
            None => syntax.declared_at(at).map(|(name, _)| name.to_string()),
        };
        let def = self.target(&analysis, at)?;
        let mut locs = Vec::new();
        if with_decl {
            locs.extend(location(uri, &text, &def));
        }
        for name in syntax.names.iter().filter(|n| last(&n.text) == word) {
            let binder = def.file.is_none() && name.start == def.start;
            if !binder && self.modules.definition(&analysis, name).as_ref() == Some(&def) {
                locs.push(Location::new(
                    uri.clone(),
                    lines.range(name.start, name.end),
                ));
            }
        }
        Some(locs)
    }

    fn symbols(&self, uri: &Url) -> Option<Vec<DocumentSymbol>> {
        let (doc, analysis) = self.current(uri)?;
        let lines = Lines::new(&doc.text);
        #[allow(deprecated)]
        let sym = |name: &str, kind, span: (usize, usize), sel: (usize, usize), children| {
            DocumentSymbol {
                name: name.to_string(),
                detail: None,
                kind,
                tags: None,
                deprecated: None,
                range: lines.range(span.0, span.1),
                selection_range: lines.range(sel.0, sel.1),
                children,
            }
        };
        Some(
            analysis
                .syntax
                .items
                .iter()
                .map(|i| {
                    let members = i
                        .members
                        .iter()
                        .map(|m| sym(&m.name, m.kind, m.sel, m.sel, None))
                        .collect::<Vec<_>>();
                    sym(
                        &i.name,
                        i.kind,
                        i.span,
                        i.sel,
                        (!members.is_empty()).then_some(members),
                    )
                })
                .collect(),
        )
    }

    fn format(&self, uri: &Url) -> Res<Option<Vec<TextEdit>>> {
        let Some(doc) = self.docs.get(uri) else {
            return Ok(None);
        };
        let formatted = compiler::format(&doc.text)?;
        if formatted == doc.text {
            return Ok(Some(Vec::new()));
        }
        let range = lsp_types::Range::new(Position::new(0, 0), Lines::new(&doc.text).end());
        Ok(Some(vec![TextEdit::new(range, formatted)]))
    }
}

// The doc comment above a definition.
fn docs_of(text: &str, def: &Def) -> Option<String> {
    match &def.file {
        None => doc_above(text, def.start),
        Some(file) => doc_above(&std::fs::read_to_string(file).ok()?, def.start),
    }
}

fn location(uri: &Url, text: &str, def: &Def) -> Option<Location> {
    let Some(file) = &def.file else {
        let range = Lines::new(text).range(def.start, def.end);
        return Some(Location::new(uri.clone(), range));
    };
    let text = std::fs::read_to_string(file).ok()?;
    let range = Lines::new(&text).range(def.start, def.end);
    Some(Location::new(Url::from_file_path(file).ok()?, range))
}

fn is_label(text: &str) -> bool {
    text.len() <= LABEL_MAX && !text.contains(char::is_whitespace)
}

fn worker(rx: &Receiver<Job>, sender: &Sender<Message>, analyses: &Analyses) {
    let done = || analyses.done.lock().unwrap_or_else(PoisonError::into_inner);
    let mut checker = Checker::default();
    while let Ok(first) = rx.recv() {
        let mut pending = HashMap::from([(first.uri.clone(), first)]);
        while let Ok(job) = rx.recv_timeout(SETTLE) {
            pending.insert(job.uri.clone(), job);
        }
        for job in pending.into_values() {
            let old = done().remove(&job.uri);
            let mut diagnostics = Vec::new();
            if let Some(text) = &job.text {
                let analysis = checker.check(&job.uri, job.version, text, old.as_deref());
                diagnostics.clone_from(&analysis.diagnostics);
                done().insert(job.uri.clone(), Arc::new(analysis));
                analyses.more.notify_all();
            }
            let params = PublishDiagnosticsParams {
                uri: job.uri,
                diagnostics,
                version: Some(job.version),
            };
            let note = Notification::new(PublishDiagnostics::METHOD.to_string(), params);
            if sender.send(note.into()).is_err() {
                return;
            }
        }
    }
}

fn cast<R: lsp_types::request::Request>(req: Request) -> Result<(RequestId, R::Params), Request> {
    req.extract(R::METHOD).map_err(|e| match e {
        ExtractError::MethodMismatch(req) => req,
        ExtractError::JsonError { method, error } => Request::new(
            RequestId::from(0),
            format!("{method}: {error}"),
            serde_json::Value::Null,
        ),
    })
}

fn json<T: serde::Serialize>(value: T) -> Res<serde_json::Value> {
    Ok(serde_json::to_value(value)?)
}
