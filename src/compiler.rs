//! The installed `prism`, driven as a process.
//!
//! The driver resolves a file's package and then calls the frontend named by
//! `PRISM_FRONTEND`. Naming this server there once per file yields the library
//! and source roots, after which the frontend can be asked about unsaved text.

use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::Res;

const PROBE: &str = "PRISM_LSP_PROBE";
const NEEDS: &str = "prism-lsp needs Prism 0.42 or later";

/// Where a file's imports are found, as the driver resolved them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    pub home: PathBuf,
    pub lib: PathBuf,
    pub roots: Vec<PathBuf>,
}

/// One row of `prism check --json`.
#[derive(Clone, Debug, Deserialize)]
pub struct Problem {
    pub severity: Option<String>,
    pub code: String,
    pub message: String,
    pub primary: Option<Place>,
    pub secondary: Option<Place>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Place {
    pub file: PathBuf,
    pub start: usize,
    pub end: usize,
}

fn prism() -> Command {
    Command::new(env::var_os("PRISM_LSP_PRISM").unwrap_or_else(|| "prism".into()))
}

fn started(result: io::Result<process::Output>) -> Res<process::Output> {
    result.map_err(|e| format!("cannot run prism: {e} ({NEEDS})").into())
}

/// Stands in for the frontend when the driver was started by [`context`].
pub fn answer_probe() -> Option<Res<()>> {
    let out = env::var_os(PROBE)?;
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    Some(probe(Path::new(&out), &args))
}

fn probe(out: &Path, args: &[OsString]) -> Res<()> {
    let home = PathBuf::from(env::var_os("PRISM_HOME").ok_or("PRISM_HOME is not set")?);
    if args.first().is_none_or(|mode| mode != "check-diagnostics") {
        // A manifest is itself a program the driver asks the frontend to evaluate.
        let e = Command::new(home.join("bin/frontend"))
            .args(args)
            .env_remove(PROBE)
            .exec();
        return Err(e.into());
    }
    let after = |flag: &str| {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| PathBuf::from(&w[1]))
            .collect::<Vec<_>>()
    };
    let lib = after("--lib").pop().ok_or("no library")?;
    let context = Context {
        home,
        lib,
        roots: after("--root"),
    };
    fs::write(out, serde_json::to_vec(&context)?)?;
    print!("[]");
    Ok(())
}

/// Asks the driver how it would check `file`. The error is a broken manifest or
/// a missing compiler.
pub fn context(file: &Path) -> Res<Context> {
    let dir = Scratch::new()?;
    let entry = if file.is_file() {
        file.to_path_buf()
    } else {
        dir.write(Path::new("untitled.pr"), "")?
    };
    let answer = dir.0.join("context.json");
    let out = started(
        prism()
            .args(["check", "--json"])
            .arg(entry)
            .env("PRISM_FRONTEND", env::current_exe()?)
            .env(PROBE, &answer)
            .output(),
    )?;
    if let Ok(found) = fs::read(answer) {
        return Ok(serde_json::from_slice(&found)?);
    }
    let problems: Vec<Problem> = serde_json::from_slice(&out.stdout).map_err(|_| NEEDS)?;
    Err(problems
        .first()
        .map_or(NEEDS.to_string(), |p| p.message.clone())
        .into())
}

/// Formats a whole source file.
pub fn format(text: &str) -> Res<String> {
    let mut child = prism()
        .args(["fmt", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run prism: {e} ({NEEDS})"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let input = text.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

impl Context {
    /// Runs the frontend, whose reports are read whatever its exit status is.
    pub fn frontend(&self, args: &[&str], dir: Option<&Path>, file: &Path) -> Res<String> {
        let mut command = Command::new(self.home.join("bin/frontend"));
        command.args(args).env("PRISM_HOME", &self.home);
        if args != ["tokens"] {
            command.arg("--lib").arg(&self.lib);
            for root in dir
                .into_iter()
                .chain(self.roots.iter().map(PathBuf::as_path))
            {
                command.arg("--root").arg(root);
            }
        }
        let out = started(command.arg(file).output())?;
        if out.stdout.is_empty() && !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().into());
        }
        Ok(String::from_utf8(out.stdout)?)
    }

    pub fn tokens(&self, file: &Path) -> Res<Vec<(usize, usize, String)>> {
        Ok(serde_json::from_str(&self.frontend(
            &["tokens"],
            None,
            file,
        )?)?)
    }

    /// The file a module imported from `importer` is read from. The search is
    /// the compiler's, and standard modules see only one another.
    pub fn module(&self, name: &str, importer: &Path) -> Option<PathBuf> {
        let rel = name.replace('.', "/") + ".pr";
        self.dirs(importer)
            .into_iter()
            .map(|dir| dir.join(&rel))
            .find(|p| p != importer && p.is_file())
    }

    /// The name `importer` would import `file` by.
    pub fn name_of(&self, file: &Path, importer: &Path) -> Option<String> {
        let dirs = self.dirs(importer);
        let rel = dirs.iter().find_map(|dir| file.strip_prefix(dir).ok())?;
        let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
        Some(parts.join(".").trim_end_matches(".pr").to_string())
    }

    fn dirs(&self, importer: &Path) -> Vec<PathBuf> {
        let std = self.lib.join("std");
        let mut dirs = Vec::new();
        if !importer.starts_with(&std) && importer != self.prelude() {
            dirs.extend(importer.parent().map(Path::to_path_buf));
            dirs.extend(self.roots.iter().cloned());
            dirs.push(self.lib.join("packages"));
        }
        dirs.push(std);
        dirs
    }

    pub fn prelude(&self) -> PathBuf {
        self.lib.join("prelude.pr")
    }
}

/// A private directory, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Res<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("prism-lsp-{}-{n}", process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    /// Writes text under the name of `file`, which is the module it is checked as.
    pub fn write(&self, file: &Path, text: &str) -> Res<PathBuf> {
        let path = self.0.join(file.file_name().ok_or("no file name")?);
        fs::write(&path, text)?;
        Ok(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
