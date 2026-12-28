---
description: Live diagnostics, formatting, quick fixes, and prefix completion in Neovim, Helix, Emacs, and VS Code via sparkles tools lsp or sparkles tools fmt.
---

# Editor integration and LSP

Sparkles integrates with editors through its built-in stdio language server (`sparkles tools lsp`) or standalone formatter (`sparkles tools fmt`). Both tools support SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax, require the `sparkles` binary on `PATH` (compiled with the default fmt feature), and read the nearest `.sparklesfmt.toml`.

| Mode | Capabilities | Target editors |
|---|---|---|
| Language server (`sparkles tools lsp`) | Minimal-edit formatting, live syntax and lint diagnostics, quick fixes, prefix completion. | Neovim, Helix, VS Code, and LSP editors. |
| Formatter command (`sparkles tools fmt`) | Format on save through stdin/stdout or in-place rewrites honoring `.sparklesfmtignore`. | Format-only plugins such as conform or apheleia. |

## Language server

The language server speaks LSP over standard input and output (`--stdio` is accepted as a no-op). It detects file syntax from the editor language ID, file extension, or buffer contents, and re-reads `.sparklesfmt.toml` on each request.

- **Minimal-edit formatting:** full-document formatting emits one minimal edit covering changed lines, preserving undo history, folds, and marks; already formatted buffers emit no edit.
- **Live diagnostics:** syntax errors and formatter warnings publish on open and edit, alongside linter diagnostics (unused prefixes, cartesian products, and embedded SHACL SPARQL checks) respecting `[lint]` severities.
- **Quick fixes:** code actions and `source.fixAll.sparkles` remove unused prefixes, fix language-tag casing, and strip redundant string datatypes; individual actions insert missing declarations for known prefixes.
- **Encoding and line endings:** negotiates UTF-16 (default) or UTF-8 positions, accepts all line endings, and writes `\n`.

## Prefix completion

In SPARQL, Turtle, and TriG buffers, `sparkles tools lsp` completes known prefixes outside strings, comments, IRIs, and variable names. After `PREFIX` or `@prefix`, completion inserts a full declaration; inside a body, it inserts the prefix name and adds the missing declaration after the last prefix or base line.

Prefix sources merge from lowest to highest priority: built-in vocabularies, remote dataset prefixes fetched from an optional `[lsp]` block, and explicit `[prefixes]` entries in `.sparklesfmt.toml`:

```toml
[prefixes]
ops = "https://example.org/ops#"
memory = "https://example.org/memory#"

[lsp]
server = "https://sparkles.example.org"
dataset = "production"
```

When `[lsp]` is configured, the server fetches remote prefixes once per server and dataset in the background using `SPARKLES_TOKEN` or saved credentials. Plain HTTP is refused outside loopback addresses, and without `[lsp]` the language server makes no network calls. Config lookup stops at the nearest `.sparklesfmt.toml` (falling back to `~/.sparklesfmt.toml`) without merging parent files.

## LSP editor setup

### Neovim

Neovim 0.11 and later register the language server with `vim.lsp.config`. Add filetype mappings so extensions like `.ru`, `.trig`, and `.shaclc` attach automatically:

```lua
vim.lsp.config("sparkles", {
  cmd = { "sparkles", "tools", "lsp" },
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
```

Format buffers with `vim.lsp.buf.format()`, or fall back to LSP formatting inside `conform.nvim`.

### Helix

Register the language server in `languages.toml` and attach it to each RDF or SPARQL language block:

```toml
[language-server.sparkles]
command = "sparkles"
args = ["tools", "lsp"]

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

## Format-only plugins

Format-only plugins pipe buffer text to `tools fmt --stdin-filepath` so Sparkles selects the right syntax, project configuration, and `.sparklesfmtignore` rules without opening the file on disk. Syntax errors leave stdout empty and exit with code 2.

### conform.nvim

```lua
require("conform").setup({
  formatters = {
    sparkles = {
      command = "sparkles",
      args = { "tools", "fmt", "--stdin-filepath", "$FILENAME" },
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

### Emacs with apheleia

```elisp
(with-eval-after-load 'apheleia
  (setf (alist-get 'sparkles apheleia-formatters)
        '("sparkles" "tools" "fmt" "--stdin-filepath" filepath))
  (dolist (mode '(sparql-mode ttl-mode))
    (setf (alist-get mode apheleia-mode-alist) 'sparkles)))
```

### VS Code

Generic LSP extensions can launch `sparkles tools lsp` directly. For format-on-save without an LSP client, configure Run on Save to run in-place formatting (files are rewritten only when output changes):

```json
{
  "emeraldwalk.runonsave": {
    "commands": [
      {
        "match": "\\.(rq|ru|sparql|ttl|trig|nt|nq|jsonld|shaclc)$",
        "cmd": "sparkles tools fmt --write \"${file}\""
      }
    ]
  }
}
```

## Tradeoffs and limits

- **Whole-document formatting:** LSP range formatting formats the whole document; partial selection formatting is unsupported.
- **Unsaved buffers:** buffers without a file path use default formatting options until saved under a directory containing `.sparklesfmt.toml`.
- **Remote prefix builds:** builds compiled without the `auth` feature ignore the `[lsp]` remote prefix table.

For terminal formatting, sorting, canonicalization, and CI lint gates, see [CLI, formatting, and linting](cli-and-formatting.md). For full CLI options and `.sparklesfmt.toml` settings, see [CLI reference](../reference/cli.md) and [Config, flags, and environment](../reference/configuration.md).
