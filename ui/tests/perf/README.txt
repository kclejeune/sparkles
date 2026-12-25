Scale measurements of the Workbench and Explore (ROADMAP item 725).

1. Serve the datasets (loads them once into ~/.cache/sparkles-ui-seed/perf-data):

     SPARKLES_BIN=/path/to/sparkles-release SPARKLES_UI_DIR=/path/to/ui/build \
       node scripts/perf-seed.mjs                 # prints "ready http://127.0.0.1:PORT"

   Datasets: chebi (ChEBI lite), taxon (synthetic, NCBITaxon-shaped, 2.6 M classes), hub
   (Explore: a 90-ary tree and a resource with 20,000 neighbours), unesco (thesaurus).
   SPARKLES_UI_DIR picks the UI build under test without rebuilding the server.

2. Run (one build, label = the name of its output directory):

     PERF_URL=http://127.0.0.1:PORT PERF_OUT=DIR PERF_LABEL=after PERF_COMMIT=abc123 \
       pnpm exec playwright test --config playwright.perf.config.ts [workbench|explore]

   PERF_REPEAT (default 3), PERF_ONLY=open-chebi,... (workbench cases),
   PERF_EXPLORE_TARGETS=1000,5000,20000, PERF_LOAD_TIMEOUT_MS, PERF_NOTE.

3. Tables of medians, builds side by side:

     node scripts/perf-summary.mjs DIR/baseline DIR/after

The pages' structure is known only to tests/perf/adapter.ts. The changed UI needs
  - rows as [role=tree] li[role=treeitem][data-id=IRI] with aria-rowcount on the tree,
  - window.__perfHook (nodeCount, drawnCount, nodeIds, expand, renderer) on Explore.
The baseline builds the hook from the Cytoscape instance.

Frame times of the linked views on a GPU (docs/specs/U11-linked-views.md, A9)

     GPU_CHROMIUM=/path/to/chromium PERF_OUT=DIR mise run ui:perf:gpu

It builds the UI, serves it against the mock backend with 50,000 points and needs no server.
The checks are 30 frames per second or more in a pan with density shading, and at most 100 ms
from the release of a lasso over 20,000 points to the next painted frame, as medians of five
runs. A WebGL renderer in software fails the run instead of being measured. GPU_ANGLE names
ANGLE's back end where the default (gl-egl, or metal on macOS) finds no GPU.
