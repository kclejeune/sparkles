---
description: Ownership of the six documentation sections, page layout rules, and how to move or retire pages without breaking links.
---

# Documentation map

The documentation is organized into six top-level sections: Get Started, Features, Deployment
and Configuration, Reference, Benchmarks, and Learn. Each fact has one canonical home. The
[style guide](style-guide.md) sets the prose and structural rules, and
[the site manifest](../../website/src/lib/docs-manifest.ts) controls what publishes to the
site.

## Site areas

### Site home

The home page at `website/src/pages/index.astro` introduces Sparkles, links fast paths,
previews the workbench, and highlights benchmark charts without repeating guide prose.

### Get Started

- Owns `docs/get-started/` (`README.md`, `why-sparkles.md`, `install.md`, `quick-start.md`)
  and the migration playbooks under `docs/get-started/migration/`.
- Provides user-type fast paths, direct install commands, a three-minute quick start, and
  per-engine migration checklists.

### Features

- Owns `docs/features/`, organized into Web UI and workbench, Data and storage, Query and
  analytics, Reasoning and validation, AI and agents, and CLI and editors.
- Each feature page stays between 400 and 1,200 words, opens with a runnable example or
  workbench view, and links to Reference for exhaustive flags, payloads, and limits.

### Deployment and Configuration

- Owns `docs/deploy/` (`README.md`, `choose-a-deployment.md`, `configure.md`,
  `access-control.md`, `backup-and-replication.md`, `monitoring-and-upgrades.md`).
- Covers operational procedures and sizing guidance while delegating exhaustive flag and
  environment tables to `docs/reference/configuration.md`.

### Reference

- Owns `docs/reference/` (CLI, HTTP API, configuration, per-language libraries under
  `reference/libraries/`, architecture essays under `reference/architecture/`, and unified
  limits in `reference/limits.md`).
- Also owns `docs/FEATURES.md` (feature index), `docs/CAPABILITIES.md` (standards and
  compatibility), `docs/ROADMAP.md` (repository-only), and the collapsed legacy full manuals
  `docs/USAGE.md` and `docs/API.md`.

### Benchmarks

- Owns `docs/BENCHMARKS.md`, `docs/COMPARISON.md`, `docs/BENCHMARKING.md`, and
  `docs/benchmarks/`.
- `docs/BENCHMARKS.md` provides the headline overview, `docs/COMPARISON.md` provides the
  four-category peer comparison, and each workload combines plain-English takeaways with
  retained run records and charts.

### Learn

- Owns `docs/learn/` (a six-chapter sequential Semantic Web book on one running operations
  graph) and `docs/learn/use-cases/` (Chapter 7 applied architectures), plus
  `docs/examples/resource-catalog/`.

## Moving or retiring pages

When moving content or retiring legacy sections from `docs/USAGE.md` and `docs/API.md`:

1. Create or update the canonical page from its [template](style-guide.md#page-types) and
   register it in the site manifest.
2. Move the text rather than keeping duplicate copies.
3. Update internal links across `README.md`, `docs/`, `website/`, and `scripts/`.
4. Run the style, link, path, benchmark, and website checks before committing:

```sh
python3 scripts/check-doc-style.py
python3 scripts/check-doc-links.py
python3 scripts/check-doc-paths.py
python3 scripts/bench-docs.py --check
pnpm --dir website run test
pnpm --dir website run build
pnpm --dir website run check:dist
```
