---
description: Format and lint SPARQL, RDF and SHACL Compact Syntax in an editor through the sparkles language server or the sparkles fmt command.
---

# Editor integration

Editors integrate with Sparkles through the stdio language server or the standalone
formatter command. Both tools support SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD
and SHACL Compact Syntax, require `sparkles` on `PATH` (built with the default `fmt`
feature), and read the nearest `.sparklesfmt.toml`.

| Mode | Capabilities | Best for |
|---|---|---|
| Language server | Formatting, live syntax and lint diagnostics, quick fixes, prefix completion. | Neovim, Helix, LSP editors. |
| Formatter command | Format on save through stdin/stdout or in-place writes with ignore rules. | Format-only plugins such as conform or apheleia. |

```mermaid
flowchart TD
    ed["Editor buffer"] --> lsp["sparkles lsp stdio"]
    ed --> fmt["sparkles fmt --stdin-filepath"]
    cfg[".sparklesfmt.toml"] --> lsp
    cfg --> fmt
    lsp --> diag["Minimal edits, diagnostics, fixes, prefixes"]
    fmt --> out["Formatted stdout or exit 2 on syntax error"]
```

## Language server

The language server communicates over standard input and output (passing `--stdio` is a
no-op). It exits cleanly after shutdown and exit, or with status 1 on an abrupt disconnect.

### Server capabilities

- **Formatting:** full-document formatting emits one minimal edit for changed lines, so
  undo history, folds and marks stay intact. Already formatted files produce no edit.
  Range formatting formats the whole document.
- **Formatter diagnostics:** published on open and change, and cleared on fix or close.
  Syntax errors block formatting without an LSP error, while warnings allow formatting.
  Codes are config, comment-moved, undeclared-prefix, option-not-implemented, unsafe-format
  and unstable-format.
- **Linter diagnostics:** reports rules such as unused prefixes and cartesian products,
  respecting `[lint]` severities in `.sparklesfmt.toml`. It also checks embedded SPARQL
  inside SHACL query predicates. An undefined prefix supersedes an undeclared-prefix
  formatter warning.
- **Quick fixes:** offers code actions and `source.fixAll.sparkles` for unused prefixes,
  language-tag casing and redundant string datatypes. Known undefined prefixes offer
  individual declaration inserts excluded from `source.fixAll.sparkles`.
- **Detection and encoding:** detects language from the editor's language ID, file
  extension or content, and re-reads `.sparklesfmt.toml` per request. Unsaved buffers
  without a path use defaults. Positions use UTF-16 by default or UTF-8 when negotiated;
  all line endings are accepted and output uses `\n`.

### Prefixes

In SPARQL, Turtle and TriG, the language server completes known prefixes. After `PREFIX`
or `@prefix`, it inserts a full declaration. Inside a query or graph body, it inserts the
prefix name and adds the missing declaration after the last prefix or base line.
Completion stays quiet inside IRIs, strings, comments and variable names.

Sources merge from lowest to highest priority: built-in vocabularies, remote dataset
prefixes from an optional `[lsp]` section, and explicit `[prefixes]` entries in
`.sparklesfmt.toml`. The formatter and linter validate both tables and ignore them at
runtime.

```toml
[prefixes]
kclj = "https://kclj.io/sparkles/"
memory = "https://kclj.io/sparkles/memory/"

[lsp]
server = "https://sparkles.example.org"
dataset = "slurp"
```

Prefix names must be empty or start with a letter, and IRIs must be absolute. Invalid
entries emit a configuration diagnostic in the editor and fail formatter runs.

When `[lsp]` is present, the server fetches remote prefixes once per server and dataset in
the background using `SPARKLES_TOKEN` or saved login credentials. Plain HTTP is refused
outside loopback addresses, failed fetches fall back to local sources, and builds without
the `auth` feature ignore the table. Without remote configuration, no network calls occur.

Configuration lookup stops at the first `.sparklesfmt.toml` without merging. A user file
at `~/.sparklesfmt.toml` acts as a fallback when no project file sits above the buffer.

### Neovim setup

Neovim 0.11 and later configure the language server with `vim.lsp.config`. Add filetype
mappings so extensions such as `.trig` and `.jsonld` resolve to the right language.

```lua
vim.lsp.config("sparkles", {
  cmd = { "sparkles", "lsp" },
  filetypes = { "sparql", "turtle", "trig", "ntriples", "nquads", "jsonld", "shaclc" },
  root_markers = { ".sparklesfmt.toml", "sparklesfmt.toml", ".git" },
})
vim.lsp.enable("sparkles")

vim.filetype.add({
  extension = {
    ru = "sparql",
    trig = "trig",
    nt = "ntriples",
    nq = "nquads",
    jsonld = "jsonld",
    shaclc = "shaclc",
  },
})
vim.treesitter.language.register("json", "jsonld")
```

Run formatting through `vim.lsp.buf.format()`. When using `conform.nvim`, fallback LSP
formatting delegates unconfigured filetypes to the language server.

### Helix setup

Configure the server entry and attach it to each RDF or SPARQL language block.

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

Format manually with `:format` or let `auto-format = true` run on save.

## Formatter commands

Format-only plugins pipe buffers through the formatter using `--stdin-filepath` to select
the language, ignore file and project configuration without opening the path. Files
matching `.sparklesfmtignore` pass through unchanged. Syntax errors leave stdout empty,
print a line-and-column error to stderr and exit `2`.

```sh
sparkles fmt --stdin-filepath queries/people.rq < queries/people.rq
```

### conform.nvim

Point `conform.nvim` at the formatter on standard input.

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

### Helix command formatter

Use a formatter command instead of the language server when only formatting is needed.

```toml
[[language]]
name = "sparql"
formatter = { command = "sparkles", args = ["fmt", "--language", "sparql"] }
auto-format = true
```

Without a filename argument, the formatter searches upward from the current working
directory for `.sparklesfmt.toml`.

### Emacs with apheleia

Register Sparkles in `apheleia-formatters` and map the SPARQL and Turtle major modes.

```elisp
(with-eval-after-load 'apheleia
  (setf (alist-get 'sparkles apheleia-formatters)
        '("sparkles" "fmt" "--stdin-filepath" filepath))
  (dolist (mode '(sparql-mode ttl-mode))
    (setf (alist-get mode apheleia-mode-alist) 'sparkles)))
```

Enable `apheleia-mode` or `apheleia-global-mode` to format on save.

### VS Code Run on Save

Generic LSP extensions can launch `sparkles lsp`. For command-only formatting, install
[Run on Save](https://marketplace.visualstudio.com/items?itemName=emeraldwalk.RunOnSave)
and configure an in-place rewrite rule.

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

In-place writes touch files only when the formatted output differs.

## Related guides

- [CLI and developer tooling](guides/developer-tooling.md) covers terminal workflows and CI.
- [Formatter and editor support](querying/formats-and-tooling.md#formatter-and-editor-support) lists syntax support.
- [Formatting](USAGE.md#formatting) and [Linting](USAGE.md#linting) document every option and rule.
