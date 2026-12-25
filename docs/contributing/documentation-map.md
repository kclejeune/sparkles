---
description: What each documentation section owns, which pages it still needs, and how to split or retire a page without breaking links.
---

# Documentation map

The documentation has five sections, and the site adds Benchmarks and Compare beside them in
its header. Each fact has one home. This map names the files that each part owns, so that
two changes do not rewrite the same page, and lists the pages it still needs. The
[style guide](style-guide.md) sets the form of a page, and
[the site manifest](../../website/src/lib/docs-manifest.ts) publishes it.

A new page goes under its section's directory. A page that already exists keeps its path
and site route, since other pages and readers link to it.

## Site areas

### Site home

The home page makes the case for Sparkles, so no section repeats it. It shows the sections,
the preview of a change and three measurements, and lives in `website/src/pages/index.astro`.

### Get started

The section takes a reader from no build to a first answer.

- Owns `docs/get-started/` and `docs/GETTING-STARTED.md`.
- Needs a quick start that ends with a visible consequence of a change, and an install page
  with library examples moved to the bindings reference.

### Learn

The section teaches RDF, SPARQL and OWL to a newcomer, then shows where they apply.

- **Lessons** own `docs/learn/` and `docs/LEARN.md`, an older entry page that stays as a
  pointer. New lessons join the manifest as they land.
- **Use cases** own `docs/use-cases/` and `docs/examples/`. They need `agent-memory.md`,
  `software-operations.md`, `document-questions.md`, `biomedical-ontology.md` and
  `geospatial-network.md`, each with a runnable sample.
- The museum example is archived. It stays runnable, and new pages do not build on it.

### Guides

Each guide covers one task from the common case to its main limit.

- **Model and load** owns `docs/CONCEPTS.md` and `docs/storage/README.md`, and needs
  `guides/load-data.md` from the loading, table and mapping sections of `docs/USAGE.md`.
- **Query and profile** owns `docs/querying/README.md` and
  `docs/querying/incremental-views.md`, and takes stored queries, `DESCRIBE`, GraphQL and
  incremental views from `docs/USAGE.md`.
- **Reason and explain** owns `docs/reasoning/README.md` and
  `docs/reasoning/owl-classification.md`.
- **Validate** owns `docs/reasoning/validation.md`, and takes the SHACL, ShEx and
  write-guard sections from `docs/USAGE.md`.
- **Search** owns `docs/search/README.md`, and takes embeddings and local models from
  `docs/USAGE.md`.
- **Version and review** owns `docs/storage/versioning.md`, and takes write previews,
  commits, history and branches from `docs/USAGE.md`.
- **Agents and AI** owns `docs/ai/`, and takes MCP, agent memory, questions and community
  reports from `docs/USAGE.md`.
- **Analyze** owns `docs/guides/analyze.md`, and takes paths and graph algorithms from
  `docs/USAGE.md`.
- **Workbench & Console** owns `docs/visualization/` and `docs/guides/workbench.md`, and
  takes the Explore, map, Pattern, lens, form and time-slider sections from
  `docs/USAGE.md`. The UI tour comes first and holds every screenshot. The catalog links
  each feature to its guide and does not explain it again.
- **CLI & Developer Tooling** owns `docs/guides/developer-tooling.md`, `docs/editors.md` and
  `docs/querying/formats-and-tooling.md`, and takes the formatting, linting, completion and
  file-tool workflows from `docs/USAGE.md`. Each command's flags stay in Reference.

`docs/guides/README.md` belongs to the section as a whole.

### Deploy

The section puts a server into service and keeps it safe, observable and current.

- Owns `docs/deploy/`, `docs/operations/README.md`, `docs/server/README.md` and
  `docs/reference/deployment.md`.
- Needs `choose-a-deployment.md`, `configure.md`, `access-control.md`, `backup-and-restore.md`,
  `replication.md`, `monitoring.md`, `sizing.md` and `upgrading.md`.
- Draws on the server, compaction, replication, backup, integrity, upgrade, outbound
  request, job, notification, Docker, Helm and Nix sections of `docs/USAGE.md`.

### Reference

The section is complete, and its landing page only routes.

- Owns the rest of `docs/reference/`, `docs/USAGE.md`, `docs/API.md`, `docs/ENVIRONMENT.md`,
  `docs/guides-limitations.md` and `docs/architecture-limitations.md`.
- Owns the architecture pages, which are `docs/ARCHITECTURE.md`, `docs/internals/` and
  `docs/reasoning/optimizations.md`.
- Owns the status pages, which are `docs/FEATURES.md`, `docs/CAPABILITIES.md` and
  `docs/ROADMAP.md`. The site links to the roadmap in the repository and does not publish it.
- Needs `cli/` with a page per command, `http-api/` with a page per route group,
  `libraries/` with a page per language, `vocabulary.md`, `conformance.md` and `limits.md`.
- Generates command pages from the command definitions and endpoint pages from
  `docs/openapi.json`.

### Benchmarks

The overview shows charts first, then leads to one page per workload and its raw results.

- Owns `docs/BENCHMARKS.md`, `docs/BENCHMARKING.md` and `docs/benchmarks/`.
- Needs a short summary under the charts of what the measurements make possible.

### Compare

The section compares engines fairly and plans a move from one of them. It links to
Benchmarks for numbers.

- Owns `docs/COMPARISON.md` and `docs/compare/`.
- Ships `migration.md` alongside source-system guides (`fuseki-and-jena.md`,
  `qlever-and-oxigraph.md`, `blazegraph-and-graphdb.md`, `stardog.md` and
  `property-graphs.md`).

## Page moves

`docs/USAGE.md` and `docs/API.md` have thousands of lines and many inbound links. They
become indexes one section at a time, by the same steps.

1. Create the new page from its [template](style-guide.md#page-types) and add it to the site
   manifest.
2. Move the text. Do not leave a second copy.
3. Keep the old heading, word for word and at the same level, and put one sentence with a
   link to the new page under it. The heading keeps its anchor on GitHub and on the site.
   Subheadings that other pages link to stay as well.
4. Update the links in the repository to point at the new page. Search the code, the web UI
   and the specs too, since they cite these headings.
5. Run the [checks](style-guide.md#automated-check), then build the site and resolve every
   published anchor.

   ```sh
   pnpm --dir website run build
   pnpm --dir website run check:dist
   ```

An old heading can go once nothing in the repository links to it and one release has
carried the pointer.

## Capability matrix retirement

`docs/CAPABILITIES.md` rates about 50 capabilities in tables, apart from the guides that
explain them. A reader has to visit two pages to learn whether a feature fits. The status
of a capability moves into its guide in four steps, and the page keeps its route and
headings throughout.

1. **Keep it as the status index:** the Reference section links to it under Status and
   roadmap. New detail goes into the guides, and a rating changes in the same commit as
   the feature.
2. **Move the detail:** each guide gains a "Status and limits" section with the rating and
   the main limit of its capabilities. Rows under "Querying and storage" move to Query and
   profile, Model and load, and Version and review. "Search and graph analysis" moves to
   Search and Analyze. "Reasoning and validation" moves to Reason and explain, Validate
   and Workbench. "Server and security" moves to Deploy. "Agents and interfaces" moves to
   Agents and AI, Workbench & Console and the library reference. "Evidence and planned
   extensions" moves to Agents and AI, with planned items left to the roadmap.
3. **Replace each table with links:** a heading whose rows have all moved keeps a short
   bulleted list of links to the guide sections.
4. **Move the boundaries:** "Compatibility boundaries" goes to `deploy/upgrading.md` and
   the guides, and "Known gaps" goes to `reference/limits.md` with the two existing
   limitation pages. The old headings stay as pointers.

`docs/FEATURES.md` remains the summary that links to every guide.
