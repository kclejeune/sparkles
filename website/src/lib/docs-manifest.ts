/**
 * The explicit list of documentation pages the site publishes.
 *
 * Publication is opt-in. Only the files named here are read, rendered,
 * indexed for search or written to the Markdown versions and `llms-full.txt`.
 * A new file in `docs/` stays GitHub-only until it is added to this list, so
 * contributor notes, design specs, working notes and raw benchmark records
 * never reach the site by accident.
 *
 * Each page names its entry id, which is also its route (`features/index`
 * serves `/features/`), its sidebar label and its source files relative to
 * `docs/`. A benchmark workload page has two sources, the methodology in
 * `README.md` followed by the results in `RESULTS.md`, which the loader joins
 * into one page. The sidebar in `astro.config.ts` is built from the same list.
 */

/** One published page. */
export interface DocPage {
  /** Content entry id. A trailing `/index` is dropped from the route. */
  readonly id: string;
  /** Sidebar label, with the project's own spelling of each name. */
  readonly label: string;
  /**
   * Source files relative to `docs/`. The first file gives the page its
   * title and description. A second file is appended as a `Results` section.
   */
  readonly sources: readonly [string] | readonly [string, string];
  /** Page title when the first heading of the first source does not suit the site. */
  readonly title?: string;
  /** Fallback page description when the first source has no frontmatter description. */
  readonly description?: string;
}

/** A sidebar group of pages, optionally with an overview landing page and nested groups. */
export interface DocSection {
  readonly label: string;
  readonly icon?: string;
  readonly collapsed?: boolean;
  /** Landing page for this group; rendered as a uniform leading "Overview" leaf in the sidebar. */
  readonly overview?: DocPage;
  readonly pages: readonly DocPage[];
  readonly groups?: readonly DocSection[];
  /** Additional pages that follow the nested groups in reading order. */
  readonly afterGroups?: readonly DocPage[];
}

/** A top-level sidebar section, which the site home also lists. */
export interface TopSection extends DocSection {
  readonly icon: string;
  readonly overview: DocPage;
  /** One short sentence for the site home. */
  readonly summary: string;
}

/** A quick link in the header. Every top-level section stays navigable in the sidebar. */
export interface Destination {
  readonly label: string;
  readonly sections: readonly TopSection[];
}

const page = (
  id: string,
  label: string,
  source: string,
  options?: string | { title?: string; description?: string },
): DocPage => {
  const opts = typeof options === "string" ? { title: options } : options;
  return {
    id,
    label,
    sources: [source],
    ...(opts?.title !== undefined ? { title: opts.title } : {}),
    ...(opts?.description !== undefined ? { description: opts.description } : {}),
  };
};

/** A benchmark workload: its methodology and results joined into one page. */
const workload = (dir: string, label: string): DocPage => ({
  id: `benchmarks/${dir}`,
  label,
  sources: [`benchmarks/${dir}/README.md`, `benchmarks/${dir}/RESULTS.md`],
});

const GET_STARTED: TopSection = {
  label: "Get Started",
  icon: "ph:rocket-launch",
  summary: "See what Sparkles is, install it, run a first query, or plan a migration.",
  overview: page("get-started/index", "Sparkles overview", "get-started/README.md"),
  pages: [
    page("get-started/why-sparkles", "Why Sparkles", "get-started/why-sparkles.md"),
    page("get-started/install", "Installation", "get-started/install.md"),
    page("get-started/quick-start", "Quick start", "get-started/quick-start.md"),
  ],
  groups: [
    {
      label: "Migrating to Sparkles",
      collapsed: true,
      overview: page("get-started/migration/index", "Migration overview", "get-started/migration/README.md"),
      pages: [
        page("get-started/migration/fuseki-and-jena", "Apache Jena and Fuseki", "get-started/migration/fuseki-and-jena.md"),
        page("get-started/migration/qlever-and-oxigraph", "QLever and Oxigraph", "get-started/migration/qlever-and-oxigraph.md"),
        page("get-started/migration/blazegraph-and-graphdb", "Blazegraph and GraphDB", "get-started/migration/blazegraph-and-graphdb.md"),
        page("get-started/migration/stardog", "Stardog", "get-started/migration/stardog.md"),
        page("get-started/migration/property-graphs", "Property graphs and Neo4j", "get-started/migration/property-graphs.md"),
      ],
    },
  ],
};

const FEATURES: TopSection = {
  label: "Features",
  icon: "ph:sparkle",
  summary: "Explore the web workbench, storage, versioning, SPARQL, search, reasoning, AI, and CLI.",
  overview: page("features/index", "Features overview", "features/README.md"),
  pages: [],
  groups: [
    {
      label: "Web UI and workbench",
      pages: [
        page("features/ui-tour", "UI tour and gallery", "features/ui-tour.md"),
        page("features/ui-query-and-explore", "Query, explore, and analytics", "features/ui-query-and-explore.md"),
        page("features/ui-ontology-workbench", "Ontology and schema workbench", "features/ui-ontology-workbench.md"),
        page("features/ui-datasets-and-admin", "Datasets, branches, and admin", "features/ui-datasets-and-admin.md"),
      ],
    },
    {
      label: "Data and storage",
      pages: [
        page("features/storage-and-loading", "Storage, loading, and mappings", "features/storage-and-loading.md"),
        page("features/versions-and-branches", "Versions and branches", "features/versions-and-branches.md"),
      ],
    },
    {
      label: "Query and analytics",
      pages: [
        page("features/sparql-and-execution", "SPARQL, protocols, and execution", "features/sparql-and-execution.md"),
        page("features/incremental-views", "Incremental views and live queries", "features/incremental-views.md"),
        page("features/search-and-spatial", "Text, vector, entity, and spatial search", "features/search-and-spatial.md"),
        page("features/paths-and-graph-algorithms", "Paths and graph algorithms", "features/paths-and-graph-algorithms.md"),
      ],
    },
    {
      label: "Reasoning and validation",
      pages: [
        page("features/reasoning-and-rules", "Reasoning and rules", "features/reasoning-and-rules.md"),
        page("features/owl-classification", "OWL 2 classification", "features/owl-classification.md"),
        page("features/validation-and-guards", "SHACL, ShEx, and write guards", "features/validation-and-guards.md"),
      ],
    },
    {
      label: "AI and agents",
      pages: [
        page("features/mcp-and-ask", "MCP server and grounded Ask", "features/mcp-and-ask.md"),
        page("features/agent-memory-and-graphrag", "Agent memory, GraphRAG, and ingestion", "features/agent-memory-and-graphrag.md"),
      ],
    },
    {
      label: "CLI and editors",
      pages: [
        page("features/cli-and-formatting", "CLI, formatting, and linting", "features/cli-and-formatting.md"),
        page("features/editor-integration", "Editor integration and LSP", "features/editor-integration.md"),
      ],
    },
  ],
};

const DEPLOY: TopSection = {
  label: "Deployment & Configuration",
  icon: "ph:hard-drives",
  summary: "Configure, deploy, secure, back up, replicate, monitor, and upgrade Sparkles.",
  overview: page("deploy/index", "Deployment overview", "deploy/README.md"),
  pages: [
    page("deploy/choose-a-deployment", "Deployment options", "deploy/choose-a-deployment.md"),
    page("deploy/configure", "Configuration and sizing", "deploy/configure.md"),
    page("deploy/access-control", "Access control and security", "deploy/access-control.md"),
    page("deploy/backup-and-replication", "Backup, restore, and replication", "deploy/backup-and-replication.md"),
    page("deploy/monitoring-and-upgrades", "Monitoring and upgrades", "deploy/monitoring-and-upgrades.md"),
  ],
};

const REFERENCE: TopSection = {
  label: "Reference",
  icon: "ph:code",
  summary: "Look up CLI commands, HTTP endpoints, settings, libraries, architecture, standards, and limits.",
  overview: page("reference/index", "Reference overview", "reference/README.md"),
  pages: [],
  groups: [
    {
      label: "CLI, HTTP, and config",
      pages: [
        page("reference/cli", "CLI reference", "reference/cli.md"),
        page("reference/http-api", "HTTP and protocol API", "reference/http-api.md"),
        page("reference/configuration", "Config, flags, and environment", "reference/configuration.md"),
      ],
    },
    {
      label: "Libraries and bindings",
      overview: page("reference/libraries/index", "Libraries overview", "reference/libraries/README.md"),
      pages: [
        page("reference/libraries/rust", "Rust", "reference/libraries/rust.md"),
        page("reference/libraries/python", "Python", "reference/libraries/python.md"),
        page("reference/libraries/node", "Node.js and TypeScript", "reference/libraries/node.md"),
        page("reference/libraries/jvm", "JVM and Apache Jena", "reference/libraries/jvm.md"),
      ],
    },
    {
      label: "Architecture and internals",
      pages: [
        page("reference/architecture/overview", "System architecture", "reference/architecture/overview.md"),
        page("reference/architecture/storage-engine", "Storage engine", "reference/architecture/storage-engine.md"),
        page("reference/architecture/query-engine", "Query planner and executor", "reference/architecture/query-engine.md"),
        page("reference/architecture/reasoning-engine", "Reasoning and validation engine", "reference/architecture/reasoning-engine.md"),
        page("reference/architecture/correctness", "Correctness and verification", "reference/architecture/correctness.md"),
      ],
    },
    {
      label: "Standards and limits",
      pages: [
        page("reference/features-index", "Feature index", "FEATURES.md"),
        page("reference/standards", "Standards and compatibility", "CAPABILITIES.md"),
        page("reference/limits", "Limits and tradeoffs", "reference/limits.md"),
      ],
    },
    {
      label: "Full specifications",
      collapsed: true,
      pages: [
        page("reference/usage-manual", "Complete CLI and usage manual", "USAGE.md"),
        page("reference/api-spec", "Complete HTTP API specification", "API.md"),
      ],
    },
  ],
};

const BENCHMARKS: TopSection = {
  label: "Benchmarks",
  icon: "ph:chart-bar",
  summary: "See headline numbers, engine comparisons, and per-workload results.",
  overview: page("benchmarks/index", "Benchmark results", "BENCHMARKS.md", { title: "Benchmarks" }),
  pages: [
    page("benchmarks/comparison", "Engine comparison", "COMPARISON.md"),
    page("benchmarks/reference", "Reference setup", "benchmarks/reference/README.md"),
    page("benchmarks/workloads", "Workload index", "benchmarks/README.md", "Benchmark workloads"),
  ],
  groups: [
    {
      label: "SPARQL",
      collapsed: true,
      pages: [
        workload("synthetic", "Synthetic"),
        workload("watdiv", "WatDiv"),
        workload("sp2bench", "SP²Bench"),
        workload("dbpedia", "DBpedia"),
        workload("bsbm", "BSBM"),
      ],
    },
    {
      label: "Reasoning and ontologies",
      collapsed: true,
      pages: [
        page("benchmarks/owl-el", "OWL 2 EL classification", "benchmarks/owl-el.md"),
        page("benchmarks/owl-dl", "OWL 2 DL classification", "benchmarks/owl-dl.md"),
        page("benchmarks/owl-rl-ql", "OWL 2 RL and QL", "benchmarks/owl-rl-ql.md"),
      ],
    },
    {
      label: "Search, spatial, and graph",
      collapsed: true,
      pages: [
        workload("full-text", "Full-text search"),
        workload("entity-search", "Entity search"),
        workload("vector", "Vector search"),
        workload("spatial", "GeoSPARQL"),
        workload("graph", "Graph algorithms"),
      ],
    },
    {
      label: "Loading, writes, and memory",
      collapsed: true,
      pages: [
        workload("loading", "Loading and index builds"),
        workload("writes", "Writes and updates"),
        workload("memory", "Memory and disk"),
        workload("engine", "Engine overheads"),
      ],
    },
    {
      label: "Client libraries and Ask",
      collapsed: true,
      pages: [
        workload("bindings", "Language bindings"),
        workload("natural-language", "Natural language (Ask)"),
      ],
    },
  ],
  afterGroups: [
    page("benchmarks/methodology", "Running benchmarks", "BENCHMARKING.md", {
      description: "Choose a host, build comparison engines, run the benchmark harnesses and verify records.",
    }),
  ],
};

const LEARN: TopSection = {
  label: "Learn",
  icon: "ph:graduation-cap",
  summary: "Read the sequential Semantic Web book and applied knowledge graph designs.",
  overview: page("learn/index", "The Semantic Web book", "learn/README.md"),
  pages: [
    page("learn/rdf-graphs", "1. Graphs, IRIs, and triples", "learn/rdf-graphs.md"),
    page("learn/statements-and-provenance", "2. RDF 1.2, provenance, and time", "learn/statements-and-provenance.md"),
    page("learn/sparql", "3. Querying and updating with SPARQL", "learn/sparql.md"),
    page("learn/vocabularies-and-ontologies", "4. Vocabularies, RDFS, and OWL", "learn/vocabularies-and-ontologies.md"),
    page("learn/logic-foundations", "5. Logic foundations", "learn/logic-foundations.md"),
    page("learn/reasoning-and-proofs", "6. Inference, profiles, and proofs", "learn/reasoning-and-proofs.md"),
    page("learn/validation-and-shapes", "7. Validation with SHACL and ShEx", "learn/validation-and-shapes.md"),
    page("learn/ontology-alignment", "8. Ontology alignment", "learn/ontology-alignment.md"),
  ],
  groups: [
    {
      label: "9. Applied use cases",
      collapsed: true,
      overview: page("learn/use-cases/index", "Applied use cases", "learn/use-cases/README.md"),
      pages: [
        page("learn/use-cases/agent-memory", "Cited agent memory", "learn/use-cases/agent-memory.md"),
        page("learn/use-cases/document-qa-graphrag", "Document QA and GraphRAG", "learn/use-cases/document-qa-graphrag.md"),
        page("learn/use-cases/software-operations", "Software operations", "learn/use-cases/software-operations.md"),
        page("learn/use-cases/biomedical-ontology", "Biomedical ontologies", "learn/use-cases/biomedical-ontology.md"),
        page("learn/use-cases/geospatial-network", "Geospatial networks", "learn/use-cases/geospatial-network.md"),
      ],
    },
  ],
};

/**
 * The 6 header destinations, in order. Each docs section runs from its landing
 * page to focused pages and then to deep reference, and collapses what few
 * readers need. `DOC_SECTIONS` is the single source of truth for the sidebar,
 * header navigation, `llms.txt`, and `llms-full.txt`.
 */
export const DESTINATIONS: readonly Destination[] = [
  { label: "Get started", sections: [GET_STARTED] },
  { label: "Learn", sections: [LEARN] },
  { label: "Features", sections: [FEATURES] },
  { label: "Deploy", sections: [DEPLOY] },
  { label: "Reference", sections: [REFERENCE] },
  { label: "Benchmarks", sections: [BENCHMARKS] },
];

/** Every top-level section, in reading order. */
export const DOC_SECTIONS: readonly TopSection[] = DESTINATIONS.flatMap(({ sections }) => sections);

/**
 * Directories, relative to `docs/`, whose files published pages may embed as
 * images. Every other local image fails the build, so a screenshot from
 * `docs/plans/` or a raw benchmark run never reaches `dist/`.
 */
export const PUBLIC_ASSET_DIRS: readonly string[] = ["images", "benchmarks/synthetic/figures"];

function flatten(section: DocSection): DocPage[] {
  return [
    ...(section.overview ? [section.overview] : []),
    ...section.pages,
    ...(section.groups ?? []).flatMap(flatten),
    ...(section.afterGroups ?? []),
  ];
}

/** Every published page, in sidebar order. */
export const DOC_PAGES: readonly DocPage[] = DOC_SECTIONS.flatMap(flatten);

/** The site route of an entry id: `features/index` is `/features/`. */
export function routeOf(id: string): string {
  const slug = id.replace(/(^|\/)index$/, "");
  return slug === "" ? "/" : `/${slug}/`;
}

const routesIn = (section: DocSection) => flatten(section).map(({ id }) => routeOf(id));
const withSlash = (pathname: string) => pathname.replace(/\/?$/, "/");

/** The route of a section's landing page. */
export function sectionRoute(section: DocSection): string {
  return routesIn(section)[0]!;
}

/** Use exact routes even when siblings share a URL prefix. */
export function primaryNavigation(pathname: string) {
  const current = withSlash(pathname);
  return DESTINATIONS.map(({ label, sections }) => {
    const routes = sections.flatMap(routesIn);
    return { label, href: routes[0]!, active: routes.includes(current), current: routes[0] === current };
  });
}

type SidebarConfigItem =
  | string
  | { label: string; items: SidebarConfigItem[]; icon?: string; collapsed?: boolean; landing?: string };

function sidebarGroup(section: DocSection): SidebarConfigItem {
  return {
    label: section.label,
    ...(section.icon ? { icon: section.icon } : {}),
    ...(section.collapsed ? { collapsed: true } : {}),
    ...(section.overview ? { landing: routeOf(section.overview.id) } : {}),
    items: [
      ...section.pages.map((p) => p.id),
      ...(section.groups ?? []).map(sidebarGroup),
      ...(section.afterGroups ?? []).map((p) => p.id),
    ],
  };
}

/** `sidebar.items` for the Nimbus config. Labels come from each entry's `sidebar.label`. */
export function sidebarItems(): SidebarConfigItem[] {
  return DOC_SECTIONS.map(sidebarGroup);
}

function checkManifest(): void {
  const routes = new Set<string>();
  const sources = new Set<string>();
  for (const p of DOC_PAGES) {
    const route = routeOf(p.id);
    if (routes.has(route)) throw new Error(`docs-manifest: duplicate route ${route}`);
    routes.add(route);
    for (const source of p.sources) {
      if (sources.has(source)) throw new Error(`docs-manifest: source "${source}" is listed twice`);
      if (!source.endsWith(".md") || source.startsWith("/") || source.split("/").includes("..")) {
        throw new Error(`docs-manifest: source "${source}" must be a .md path inside docs/`);
      }
      sources.add(source);
    }
  }
}
checkManifest();
