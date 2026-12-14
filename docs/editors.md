---
description: Format and lint SPARQL, RDF and SHACL Compact Syntax in an editor through the sparkles language server or the sparkles fmt command.
---

# Editor integration

Sparkles formats and lints SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax via `sparkles lsp` (stdio LSP server) or `sparkles fmt --stdin-filepath`. Both require `sparkles` on `PATH` (default `fmt` feature) and read the nearest `.sparklesfmt.toml`.

| Mode | Capabilities | Best for |
|---|---|---|
| `sparkles lsp` | Formatting, live syntax/lint diagnostics, quick fixes, prefix completion. | Neovim, Helix, LSP editors. |
| `sparkles fmt` | Format-on-save via stdin/stdout or `--write`, honoring `.sparklesfmtignore`. | Format-only plugins (`conform.nvim`, `apheleia`, VS Code Run on Save). |

## The language server

`sparkles lsp` uses stdio (`--stdio` is a no-op) and exits `0` after `shutdown`/`exit`, or `1` on abrupt disconnect.

### Capabilities

- **Formatting:** `textDocument/formatting` emits one minimal edit for changed lines (preserving undo, folds, marks) or none if formatted. `textDocument/rangeFormatting` formats the full document.
- **Formatter diagnostics:** Published on open/change, cleared on fix/close. Syntax errors (`syntax`) block formatting without an LSP error; warnings do not. Codes: `config`, `comment-moved`, `undeclared-prefix`, `option-not-implemented`, `unsafe-format`, `unstable-format`.
- **Linter diagnostics:** `sparkles lint` reports rules (`unused-prefix`, `cartesian-product`, etc.) using `[lint]` severities in `.sparklesfmt.toml`, including SPARQL inside `sh:select`, `sh:ask`, `sh:construct`, and `sh:update`. `undefined-prefix` supersedes `undeclared-prefix`.
- **Quick fixes:** `unused-prefix`, `language-tag-case`, and `redundant-datatype` offer `quickfix` actions and `source.fixAll.sparkles`. Known `undefined-prefix` entries offer individual declaration inserts (excluded from `source.fixAll.sparkles`).
- **Config and detection:** `.sparklesfmt.toml` re-reads per request; unsaved pathless buffers use defaults. Detection checks language ID (`sparql`, `turtle`, `ttl`, `trig`, `ntriples`, `nquads`, `jsonld`, `json-ld`, `shaclc`), extension, then content. Unsupported languages return `"… formatting is not available yet"`.
- **Positions and endings:** UTF-16 by default or UTF-8 when negotiated. Accepts `\n`, `\r\n`, `\r`; outputs `\n`.

### Prefixes

In SPARQL, Turtle, and TriG, `sparkles lsp` completes known prefixes (`textDocument/completion`): full declarations after `PREFIX`/`@prefix` (adding ` .` for `@prefix`), or prefix names with auto-inserted declarations after the last `PREFIX`/`BASE`/`@prefix`/`@base` line (matching `@prefix` in Turtle/TriG, `PREFIX` otherwise). Suppressed inside IRIs, strings, comments, and `?`/`$` variables.

Merge priority (later wins): (1) built-ins (`rdf`, `xsd`, `schema`, `prov`, `mem`, etc.), (2) remote `GET /$/prefixes/{dataset}` via `[lsp]`, (3) `[prefixes]` in `.sparklesfmt.toml`. `sparkles fmt` and `sparkles lint` validate both tables and otherwise ignore them:

```toml
[prefixes]
kclj = "https://kclj.io/sparkles/"
memory = "https://kclj.io/sparkles/memory/"

[lsp]
server = "https://sparkles.example.org"
dataset = "slurp"
```

Prefix names must be `""` or start with a letter followed by letters, digits, `_`, `-`, or `.` (no trailing `.`); IRIs must be absolute. Invalid entries emit `config` in LSP and fail `sparkles fmt`.

With `[lsp]`, the server fetches remote prefixes once per server/dataset in the background on open using `SPARKLES_TOKEN` or `sparkles auth login` credentials. Non-loopback `http` is refused, failed fetches log to stderr and fall back to local sources, and builds without `auth` ignore `[lsp]`. Without `[lsp]`, no network calls occur and `SPARKLES_SERVER` is ignored.

Lookup stops at the first `.sparklesfmt.toml` without merging: `~/.sparklesfmt.toml` is a user fallback, while a project file overrides it completely.

### Neovim (0.11 or later)

```lua
vim.lsp.config("sparkles", {
  cmd = { "sparkles", "lsp" },
  filetypes = { "sparql", "turtle", "trig", "ntriples", "nquads", "jsonld", "shaclc" },
  root_markers = { ".sparklesfmt.toml", "sparklesfmt.toml", ".git" },
})
vim.lsp.enable("sparkles")

-- Register extensions Neovim may not recognize and separate JSON-LD from plain JSON
vim.filetype.add({
  extension = {
    ru = "sparql", trig = "trig", nt = "ntriples", nq = "nquads", jsonld = "jsonld", shaclc = "shaclc",
  },
})
vim.treesitter.language.register("json", "jsonld")
```

Format via `vim.lsp.buf.format()`. With `conform.nvim`, `lsp_format = "fallback"` delegates unconfigured filetypes to LSP.

### Helix

```toml
[language-server.sparkles]
command = "sparkles"
args = ["lsp"]

[[language]]
name = "sparql"
scope = "source.sparql"
file-types = ["rq", "ru", "sparql"]
language-servers = ["sparkles"]
auto-format = true

[[language]]
name = "turtle"
scope = "source.turtle"
file-types = ["ttl"]
language-servers = ["sparkles"]
auto-format = true
```

Use `:format` or `auto-format = true`.

## Formatter commands

Pipe buffers through `sparkles fmt --stdin-filepath PATH` (not opened; selects language and `.sparklesfmt.toml`). `.sparklesfmtignore` matches pass through unchanged. Syntax errors write nothing to stdout, print `path:LINE:COL: error: …` to stderr, and exit `2`.

### conform.nvim

```lua
require("conform").setup({
  formatters = {
    sparkles = {
      command = "sparkles",
      args = { "fmt", "--stdin-filepath", "$FILENAME" },
      stdin = true,
    },
  },
  formatters_by_ft = {
    sparql = { "sparkles" },
    turtle = { "sparkles" },
    trig = { "sparkles" },
    ntriples = { "sparkles" },
    nquads = { "sparkles" },
    jsonld = { "sparkles" },
    shaclc = { "sparkles" },
  },
  format_on_save = { timeout_ms = 2000, lsp_format = "fallback" },
})
```

### Helix (formatter command instead of the server)

```toml
[[language]]
name = "sparql"
formatter = { command = "sparkles", args = ["fmt", "--language", "sparql"] }
auto-format = true
```

Without a filename, `sparkles fmt` searches upward from cwd for `.sparklesfmt.toml`.

### Emacs (apheleia)

```elisp
(with-eval-after-load 'apheleia
  (setf (alist-get 'sparkles apheleia-formatters)
        '("sparkles" "fmt" "--stdin-filepath" filepath))
  (dolist (mode '(sparql-mode ttl-mode))
    (setf (alist-get mode apheleia-mode-alist) 'sparkles)))
```

Enable `apheleia-mode` or `apheleia-global-mode` for format-on-save.

### VS Code ("Run on Save")

Generic LSP extensions can run `sparkles lsp`. For command formatting, install [Run on Save](https://marketplace.visualstudio.com/items?itemName=emeraldwalk.RunOnSave) (`emeraldwalk.runonsave`):

```json
{
  "emeraldwalk.runonsave": {
    "commands": [
      {
        "match": "\\.(rq|ru|sparql|ttl|trig|nt|nq|jsonld|shaclc)$",
        "cmd": "sparkles fmt --write \"${file}\""
      }
    ]
  }
}
```

`--write` rewrites files only on change.

## Related guides

See [Formatter and editor support](querying/formats-and-tooling.md#formatter-and-editor-support), [Formatting](USAGE.md#formatting), and [Linting](USAGE.md#linting).
