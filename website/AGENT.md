# This Nimbus docs site

> `CLAUDE.md` delegates here. Keep project instructions canonical in this file.

Astro-based docs. The documentation pages are the repository's `docs/` folder, read in place, so GitHub and the site show the same files and nothing in `website/` repeats their prose. The `nimbus-docs` package handles content schemas, sidebar/TOC, MDX→markdown, build hooks, and the `nimbus-docs` CLI. Install dependencies first, then run it as `npx @cloudflare/nimbus-docs <command>`: npx uses the project's installed version. Before an install, npx fetches the latest release instead, which may differ from the site's version and give different results. The scoped name keeps npx from fetching the unrelated `nimbus-docs` package. Everything in `src/` is yours to edit.

## File layout

```
astro.config.ts              # imports nimbus + defineNimbusConfig
nimbus.json                  # records the last reviewed Nimbus package version
src/
├── components.ts            # MDX globals — components every .mdx can use without an import
├── components/              # AgentDirective, Header, Logo (drawn from logo.ts), Render + ui/<slug>/
├── content/
│   └── partials/*.mdx       # site-only snippets for src/pages, via <Render file="..." />
├── content.config.ts        # the docs collection (../docs/ through lib/docs-loader.ts) + partials
├── layouts/                 # BaseLayout (NimbusHead), DocsLayout (sidebar/TOC/breadcrumbs)
├── lib/
│   ├── cn.ts                # Tailwind className merger
│   ├── docs-manifest.ts     # the public docs/ pages: ids, sidebar labels, sources, image dirs
│   ├── docs-source.ts       # publication boundary, AST link and image rewriting, joined pages
│   ├── docs-loader.ts       # reads and renders exactly the manifest's pages
│   ├── docs-markdown.ts     # HTML plugin that drops the duplicate H1; image copy for exports
│   └── mermaid-fence.ts     # HTML plugin that turns ```mermaid fences into diagram elements
├── pages/
│   ├── [...slug].astro
│   ├── [...slug]/index.md.ts   # Markdown version of every page, all collections
│   ├── [...slug]/index.mdx.ts  # authored source of every page, all collections
│   ├── [...section]/llms.txt.ts  # per-section llms.txt, nested sections included
│   ├── 404.astro
│   ├── llms.txt.ts
│   ├── llms-full.txt.ts
│   ├── nimbus-api/coordinates.json.ts  # API citation manifest
│   ├── og.png.ts                # site-level OG card
│   ├── og/
│   │   ├── _card.ts             # the card's look, shared by both routes (underscore = not a route)
│   │   ├── _fonts/              # the card's fonts
│   │   └── [...slug].ts         # per-page OG cards
│   └── robots.txt.ts
├── scripts/mermaid.ts       # renders diagrams in the browser (Nimbus `mermaid` feature)
└── styles/                  # globals.css, prose.css, mermaid.css
```

Cloudflare deploys also have `wrangler.jsonc` at the project root. `tests/` holds the
publication-boundary, link-rewriting and Mermaid fence tests (`pnpm run test`), and
`scripts/check-dist.ts` checks a finished build (`pnpm run check:dist`). `pnpm run deploy`
runs the type check, the tests, a build and this check before `wrangler deploy`, so a build
with a broken link or anchor never ships.

## Writing docs

Pages live in the repository's `docs/` folder as plain GitHub Markdown (`.md`, no MDX or components), so they read the same on GitHub and here. Publication is opt-in. `src/lib/docs-manifest.ts` lists every public page with its route, sidebar label and source files, and the loader reads nothing else, so `docs/README.md`, the contributor and maintainer guides, `ROADMAP.md`, `plans/`, `specs/`, raw benchmark records and any new unlisted file stay GitHub-only. A manifest source must be a regular file in `docs/`, and a symbolic link may only point at another listed source. A page starts with a `description` and its title as the first heading:

```md
---
description: One-line summary.
---

# My page

Content here.

## Section heading
```

The `description` is metadata for search results, link previews and agent exports, and the page does not show it. A page shows a line under its title only when its frontmatter sets `subtitle`, which is rare and stays within twelve words.

Rules:

- **Title comes from the `# Heading`.** The loader copies it into the entry's `title`, and the layout renders it, so the site drops the body's own H1. A `title:` in frontmatter overrides it.
- **Links are ordinary relative links** such as `[Usage](USAGE.md#python)` or `[source](../crates/sparkles/src/lib.rs)`. Published pages use site routes. In HTML, Markdown exports and `llms-full.txt`, public repository references approved by `repositoryReference` and other non-Markdown files link to GitHub. Private working notes and other unpublished Markdown links become plain text. The loader finds link destinations with a Markdown parser, so link examples in code spans and code blocks are left as written. Same-page `#anchor` links become absolute in the Markdown versions, so they keep pointing at their own page inside `llms-full.txt`. Reference-style links and images (`[text][label]`, `![alt][label]`) become inline ones with their own source's definition, and the definitions are dropped, so a label that two joined sources or two pages define never points at the other's target.
- **Diagrams are ```mermaid fences.** GitHub renders them, and the site turns each one into a `<pre class="mermaid">` element that `src/scripts/mermaid.ts` draws as an SVG in the light or dark palette, with an expand button for a full-screen view. The Mermaid bundle loads only on pages with a diagram, and the Markdown versions keep the fences as written. Quote a node label that contains parentheses or brackets, and keep HTML tags out of labels, since GitHub and the site both reject them.
- **Routes come from the manifest.** Each entry id is its route: `getting-started` is `/getting-started/` and `querying/index` is `/querying/`. `BENCHMARKS.md` takes `/benchmarks/`, and the workload index `benchmarks/README.md` is `/benchmarks/workloads/`.
- **A benchmark workload is one page.** The loader joins `benchmarks/<workload>/README.md` and `RESULTS.md` at `/benchmarks/<workload>/`, with `## Results` before `## Workload method` in HTML and Markdown. The README supplies the page title and metadata. Both sections nest their headings one level deeper. The render form fixes the report heading ids to preserve published fragments when the sources share a heading. Both files stay as they are on disk. A link to `RESULTS.md` goes to `#results`, and a link to one of its headings goes to that heading's id on the joined page.
- **Images** are relative Markdown images (`![Alt](images/x.png)`) from a directory in `PUBLIC_ASSET_DIRS` (`docs/images/` and the synthetic suite's generated figures). An asset directory must be a real directory at its declared place in `docs/`, not a symbolic link or under one. Any other local image, such as one under `docs/plans/` or a benchmark `runs/` folder, fails the build before Astro imports it. Astro optimizes and serves the HTML's copy, and the build copies the original to `/docs-assets/` for the Markdown versions.
- **Partials are for site-only copy.** `src/content/partials/<slug>.mdx` holds short MDX that `src/pages` renders with `<Render file="..." />`, such as the landing page's status note. `nimbus-docs lint` reads these `.mdx` files and checks their links against the routes built from `docs/`. Documentation prose never goes here.
- **Icons use Nimbus's `Icon` + Phosphor.** `<Icon name="ph:<glyph>" class="w-4 h-4" />` from `@cloudflare/nimbus-docs/components/Icon.astro` in `.astro` files. Glyphs: [phosphoricons.com](https://phosphoricons.com).
- **Don't remove `<AgentDirective />` from `BaseLayout.astro`.** It points agents at `/llms.txt`.

## Adding things

| Goal | Action |
|---|---|
| New doc page | Create `docs/<NAME>.md` (or `docs/<area>/README.md`) with a `description`, then add it to a section of `DOC_SECTIONS` in `src/lib/docs-manifest.ts` with its entry id, sidebar label and source. An unlisted file stays GitHub-only. |
| UI from registry | `npx @cloudflare/nimbus-docs add <slug>`. Register in `src/components.ts` if used in MDX. |
| Feature recipe | `npx @cloudflare/nimbus-docs add <feature-slug> --print`. Prints the recipe for you to follow; it changes no files itself. |
| Check it builds | `npx @cloudflare/nimbus-docs check` — build-free preflight (env + structure + authoring + types). `--json` for an agent loop, `--fix` to repair what's safe. It does not inspect the docs collection, whose loader is the site's own, and lint reads only `.mdx`, so `pnpm run build` followed by `pnpm run check:dist` validates every page. `mise run website:check` runs all of these with `pnpm run test`. |
| Custom page route | Add a file under `src/pages/`. |
| Custom OG style | Edit `src/pages/og/_card.ts`. The card draws the logo from `src/components/logo.ts`, the same drawing as the header. |
| Check for updates | `npx @cloudflare/nimbus-docs outdated` — starter files behind their tag + registry components behind. |
| Upgrade Nimbus | Update the package, then run `npx @cloudflare/nimbus-docs migrate --dry-run --diff`. Review every change and required manual step before applying. |
| Upgrade a starter file | `npx @cloudflare/nimbus-docs diff <file>` to review, `diff --apply <file>` to pull a clean upstream change. |
| Upgrade a registry component | `npx @cloudflare/nimbus-docs add <slug> --overwrite`, then review with `git diff`. Components you edited are kept and listed. To compare one with upstream, commit, run the `--overwrite --yes` command it prints, and read `git diff`; unless the user decided to discard their edits, undo the whole run with `git checkout -- . && git clean -fd`, since it also rewrote `nimbus.json`. |

Sätteri is Nimbus's default Markdown and MDX processor. Extend it using `markdown.mdastPlugins` for Markdown AST transformations or `markdown.hastPlugins` for HTML AST transformations.
If the site replaces Sätteri with another processor, set `admonitions: false` and keep that processor's existing callout implementation.

List installable items: `npx @cloudflare/nimbus-docs list`.

## Sidebar

The manifest drives the sidebar and the three header destinations, Docs, Benchmarks and Compare. `DESTINATIONS` maps header links to sections, while the sidebar shows all seven top-level sections (`Get started`, `Learn`, `Guides`, `Deploy`, `Reference`, `Benchmarks`, `Compare`) so Benchmarks and Compare remain navigable alongside Docs. Docs has five sections, each opening with a landing page, and `docs/contributing/documentation-map.md` names the pages a section owns. The header matches the exact route of every descendant and reserves the current page marker for the destination itself. Keep existing IDs when regrouping. Benchmarks places the comparison rules before five workload groups and the operator instructions last.

The museum tutorials at `/examples/museum/`, `/examples/museum/ontology-and-validation/`, and `/examples/museum/memory-and-evidence/` publish `docs/examples/museum/README.md`, `ontology-and-validation.md`, and `memory-and-evidence.md`. The six inputs remain repository links. Keep `MUSEUM_TASKS` aligned with the main guide headings. Its ordered steps and quoted catalog list render as cards on the tutorial page. The homepage uses the one-book quickstart from the root README for its CLI and server examples. The homepage takes its three figures from the headlines of the overview charts, and its WatDiv figure is the all-templates row in `benchmarks/watdiv/RESULTS.md`. Review the selection, units, cohort and answer checks when changing that report.

Joined workloads have separate edit links and omit the single-file timestamp. The loader includes chart summaries and values in Markdown and agent exports. For each new Mermaid diagram, add a short accessible description in `src/lib/mermaid-fence.ts`. The original source remains readable without scripts.

Everything else: <https://nimbus-docs.com/navigation/sidebar/>.

## Agent interfaces

Read the release-matched guide at [`node_modules/@cloudflare/nimbus-docs/dist/docs-for-agents.md`](node_modules/@cloudflare/nimbus-docs/dist/docs-for-agents.md), especially for preview packages. Nimbus publishes discovery automatically; add project-owned Skills under `skills/<name>/SKILL.md`. Keep `<WebMCP />` in `BaseLayout.astro` for browser-agent search with default Pagefind, and render `<ConnectMcp />` in `DocsLayout.astro` only when `capabilities.mcpUrl` is set (`agents: { mcp: true }`; needs a server adapter and `@modelcontextprotocol/server`). Markdown negotiation applies to request-rendered pages; static hosting and response headers follow the deployment target's setup.

## Upgrading Nimbus

Keep `nimbus.json` committed. Its `lastReviewedNimbusVersion` is the baseline Nimbus uses to select the versioned reviews crossed by a package upgrade; state-detected migrations come from the current project files. It is not a package pin and should not be edited by hand.

1. Update `@cloudflare/nimbus-docs` with the project's package manager.
2. Preview the complete plan with `npx @cloudflare/nimbus-docs migrate --dry-run --diff`. If no baseline exists yet, add `--from <previous-version>`.
3. Review every versioned entry and resolve each blocked/manual item.
4. Apply safe edits only with explicit consent: `npx @cloudflare/nimbus-docs migrate --yes`. Review the resulting diff, then rerun the preview.
5. When no migration remains, run `npx @cloudflare/nimbus-docs migrate --yes` again to record the completed review in `nimbus.json`.
6. Pull in starter fixes: `npx @cloudflare/nimbus-docs outdated` lists starter files that changed upstream. For each one, review it with `npx @cloudflare/nimbus-docs diff <file>`, and take a clean update with `diff --apply <file>`. Merge files you've edited by hand. `migrate` doesn't cover these.
7. Run the project's typecheck and production build, then run `npx @cloudflare/nimbus-docs check` again for post-build coverage.

Except for task-printing mode (`--print`), `migrate` exits nonzero while work or review remains; that is a pending-upgrade signal, not necessarily a command failure. Never skip versions by changing `nimbus.json` directly.

## Audit this site

First set `site` in `astro.config.ts` to the production URL; a fresh site still has the placeholder. Ask the user for the URL if you don't know it, and never make one up.

Then run `npx @cloudflare/nimbus-docs check --json`. It runs the environment, structural, authoring, and type checks build-free — config validity, `site` placeholder, route collisions, MDX component resolution, the lint rules, and a `tsc` type-check — and returns three top-level signals plus per-scope detail:

- **`status`** (`passed` | `failed` | `partial`) and **`readiness`** (`buildable` | `blocked` | `unknown`) are the primary signals. `status` is the whole-run verdict; `readiness` answers "does env + structure say it builds?". `ok` (=== zero errors) is kept for back-compat only.
- **`findings[{scope,code,severity,file,line,message,fixable,fix}]`** are problems we evaluated. Apply each `fix` (or `check --fix`).
- **`scopes[].notes[{code,reason,requiresBuild?,requiresInput?}]`** are checks we *couldn't* evaluate yet (e.g. types before a build). A note is never a finding and never carries a `fix` — you resolve it by making the missing thing exist (usually a build), not by `--fix`. `summary.notes` counts them.

Loop until `status !== "failed"` and no finding has a `fix` without `fix.requiresInput` — `summary.fixable` also counts fixes that need input (a placeholder `site`), which `--fix` can't apply for you. An error with no `fix` (such as `nimbus/dependencies-missing`) ends the loop too: do what its message says (install dependencies), then run `check` again, or stop and report it. A `partial` run with nothing left to fix is a **stop** (optionally build, then re-check), not a `--fix` retry. Exit is `1` only when `status` is `"failed"`. For full coverage (types + link-checking) run a build first, then `check` again. With server output, `check` stays `partial` with the note `nimbus/request-rendering-build-required` even after a build: it doesn't verify request-rendered pages, so a passing production build is the gate.

Then walk the categories below for what `check` doesn't cover yet — route-file existence, registry hygiene, the AI surface, post-build search, and Cloudflare config. Emit findings as:

```
- [error|warn|info] FILE:LINE — what + why + fix.
```

End with `Summary: N errors, N warnings.`

- **Config** — `astro.config.ts` calls `nimbus(defineNimbusConfig({ ... }))`; `site` is set; `editPattern` (if set) contains `{path}`; `output:` matches the deploy target.
- **Content** — `content.config.ts` registers the docs collection over `../docs/` with `docsCollection()`'s schema; every public `docs/` page has a `description` and a leading `# Title`; frontmatter validates.
- **Sidebar** — every sidebar ref resolves to a content entry; no orphans; no slug collisions.
- **Links** — after a build, `pnpm run check:dist` passes: every internal link and anchor in `dist/` resolves, the Markdown versions carry no relative links or GitHub viewer image URLs, `llms-full.txt` has no fragment-only links, the built pages match the manifest, and nothing mentions `docs/plans/`.
- **Routes** — `llms.txt.ts`, `robots.txt.ts`, `[...slug]/index.md.ts`, `og.png.ts`, `og/[...slug].ts` all exist.
- **Registry hygiene** — every `src/components/ui/<slug>/` is either MDX-registered or imported in `src/`; transitive deps (`lib/cn.ts`, etc.) exist.
- **AI surface** — `<AgentDirective />` renders in `BaseLayout.astro`; doc `<head>` has `<link rel="alternate" type="text/markdown" ...>`.
- **Search** — `data-pagefind-body` is on the docs main wrapper; after a production build, `dist/pagefind/` exists with ≥1 indexed page.
- **Cloudflare** (if applicable) — `wrangler.jsonc` has `name` and `compatibility_date`. Static output: `assets.directory = "./dist"` and `assets.not_found_handling = "404-page"`. Server output (`@astrojs/cloudflare`): no `assets.directory` or `main`; the adapter writes the deploy config to `dist/server/wrangler.json` at build time, so check that file after a build.

## Don't

- Hand-add components under `src/components/ui/` that exists in the Nimbus registry — use `npx @cloudflare/nimbus-docs add <slug>` so deps resolve.
- Copy prose from `docs/` into `website/`. Change the page in `docs/` instead.
- Import `.mdx` files directly — use `<Render file="..." />`.
- Remove `<AgentDirective />` unless asked.

## Project home

[nimbus-docs.com](https://nimbus-docs.com)
