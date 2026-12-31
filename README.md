# prism-lsp

A language server for [Prism](https://github.com/sdiehl/prism). It runs the `prism` on your `PATH` and answers from the same checker that `prism check` runs, so it always agrees with the compiler you have installed.

- **Diagnostics** with error codes and related locations, refreshed as you type.
- **Hover** shows the inferred type of an expression or a variable, plus the `-- |` doc comment of the name under the cursor.
- **Go to definition** for top-level names, constructors, effect operations, and class methods: in the current file, in project modules, and in the prelude and standard library.
- **Find references** to top-level names and locals within a file.
- **Document symbols** with constructors and operations nested under their declarations.
- **Formatting** with the canonical `prism fmt` layout.

Projects are found by walking up to the nearest `prism.pr` or `prism.toml`. Imports look beside the open file first, then in the package and its dependencies. A file outside a project resolves imports against its own directory.

## Install

Prebuilt binaries for macOS arm64 and Linux x64/arm64, and the VS Code extension, are attached to each [GitHub release](https://github.com/sdiehl/prism-lsp/releases). Put `prism-lsp` on your `PATH`, next to [`prism`](https://github.com/sdiehl/prism/releases) 0.42 or later. To use a `prism` from elsewhere, set `PRISM_LSP_PRISM` to its path.

To build from source with Rust 1.100:

```sh
cargo install --git https://github.com/sdiehl/prism-lsp
```

or from a checkout, `cargo install --path .`.

## Claude Code

With `prism-lsp` and `prism` on your `PATH`, add this repository as a plugin marketplace and install the plugin:

```
/plugin marketplace add sdiehl/prism-lsp
/plugin install prism-lsp@prism
```

Claude then sees type errors after each edit to a `.pr` file, and can ask for hovers, definitions, references and document symbols. If the server does not start, the Errors tab of `/plugin` says why.

## Codex

Codex has no language server client, so `editors/codex` holds a hook that runs `prism check` on the files each patch touched and hands any errors back to the model. It needs `python3` and `prism` on your `PATH`. From a checkout of this repository, copy it into your project, which must be a git repository:

```sh
mkdir -p /path/to/project/.codex/hooks
cp -n editors/codex/hooks.json /path/to/project/.codex/
cp editors/codex/hooks/prism-check.py /path/to/project/.codex/hooks/
```

If the project already has a `.codex/hooks.json`, merge the `PostToolUse` entry into it by hand. Then start Codex in the project and trust the hook with `/hooks`. Codex skips it until you do, and asks again if the hook changes. Edits made through shell commands are not checked.

## Neovim

Neovim 0.11 or later:

```lua
vim.filetype.add({ extension = { pr = "prism" } })

vim.lsp.config("prism", {
  cmd = { "prism-lsp" },
  filetypes = { "prism" },
  root_markers = { "prism.pr", "prism.toml", ".git" },
})
vim.lsp.enable("prism")
```

Formatting on save:

```lua
vim.api.nvim_create_autocmd("BufWritePre", {
  pattern = "*.pr",
  callback = function() vim.lsp.buf.format() end,
})
```

Syntax highlighting comes from `scripts/nvim` in the Prism repository.

## Emacs

`prism-mode` (Emacs 29 or later) provides highlighting and indentation and registers the server with eglot, the built-in LSP client. Emacs 30, with `use-package`:

```elisp
(use-package prism-mode
  :vc (:url "https://github.com/sdiehl/prism-lsp" :lisp-dir "editors/emacs")
  :hook (prism-mode . eglot-ensure))
```

Emacs 29:

```elisp
(package-vc-install
 '(prism-mode :url "https://github.com/sdiehl/prism-lsp" :lisp-dir "editors/emacs"))
(add-hook 'prism-mode-hook #'eglot-ensure)
```

To format on save, add `eglot-format-buffer` to `before-save-hook` in Prism buffers:

```elisp
(add-hook 'prism-mode-hook
          (lambda () (add-hook 'before-save-hook #'eglot-format-buffer nil t)))
```

## VS Code

Download `prism-lsp.vsix` from the latest release and install it:

```sh
code --install-extension prism-lsp.vsix
```

To build it from source:

```sh
git clone https://github.com/sdiehl/prism-lsp
cd prism-lsp/editors/vscode
npm install
npm run compile
npx vsce package -o prism-lsp.vsix
```

The extension starts `prism-lsp` from `PATH`. Set `prism.server.path` to use another binary.
