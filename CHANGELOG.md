# Changelog

All notable changes to this project are documented in this file.

## [Unreleased]

## [0.3.0] - 2026-12-31

### Added

- A Claude Code plugin, installed from this repository as a marketplace.
- A Codex hook that checks the Prism files each patch touches.

### Changed

- The server runs the installed `prism` instead of embedding a compiler, so it follows your Prism version and builds without LLVM. It needs Prism 0.42 or later on `PATH`, or named by `PRISM_LSP_PRISM`.
- Requests sent right after a change wait for that change to be checked.
- Diagnostics no longer carry notes and help, which `prism check --json` does not report.
- Hover shows no type for a variable that is never used, or while the file has a type error.

## [0.2.0] - 2026-12-25

### Changed

- Updated the embedded compiler, formatter and standard library to Prism v0.36.0.
- Resolve imports beside the open file and through `prism.pr` and `prism.toml` packages using the same search path as `prism check`.
- Go to definition reads the compiler's definition table instead of scanning outlines, so members whose name appears earlier in their declaration land on the right word.
- Errors inside an imported module are reported on its `import` line, with a link to the place in the module.
- Hover types come straight from the compiler, which now drops silent open rows itself.
- If hover inference rejects an import that passes checking, keep navigation and show declaration types for global references.

### Added

- References and go to definition for local variables and parameters.

## [0.1.0] - 2026-10-05

### Added

- A language server for Prism, built against Prism v0.23.0 as a library, so it reports what `prism check` reports.
- Diagnostics with error codes, notes, help, and related labels, rechecked as the document changes.
- Hover shows the inferred type of an expression, binder, or pattern variable, and the doc comment of the name under the cursor.
- Go to definition for top-level names, constructors, effect operations, and class methods, in the file, project modules, the prelude, and the standard library.
- Same-file references, document symbols with members nested under their declarations, and `prism fmt` formatting.
- Project discovery from `prism.toml`, with its `src` directory and path dependencies on the module search path.
- A VS Code extension with a TextMate grammar, an Emacs major mode registered with eglot, and a Neovim configuration.
- Release binaries for macOS arm64 and Linux x64/arm64, and the VS Code extension, attached to each GitHub release.
