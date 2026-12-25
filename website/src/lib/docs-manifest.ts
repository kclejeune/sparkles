/**
 * The explicit list of documentation pages the site publishes.
 *
 * Publication is opt-in. Only the files named here are read, rendered,
 * indexed for search or written to the Markdown versions and `llms-full.txt`.
 * A new file in `docs/` stays GitHub-only until it is added to this list, so
 * contributor notes, design specs, working notes and raw benchmark records
 * never reach the site by accident.
 *
 * Each page names its entry id, which is also its route (`querying/index`
 * serves `/querying/`), its sidebar label and its source files relative to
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

/** A sidebar group of pages, optionally with nested groups after its pages. */
export interface DocSection {
  readonly label: string;
  readonly icon?: string;
  readonly collapsed?: boolean;
  readonly pages: readonly DocPage[];
  readonly groups?: readonly DocSection[];
  /** Additional pages that follow the nested groups in reading order. */
  readonly afterGroups?: readonly DocPage[];
}

/** A top-level sidebar section, which the site home also lists. */
export interface TopSection extends DocSection {
  readonly icon: string;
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

export const MUSEUM_ID = "examples/museum";
export const MUSEUM_TASKS = [
  { label: "Review the identity link", anchor: "review-the-identity-link" },
  { label: "Test the catalog query", anchor: "test-the-catalog-query" },
  { label: "Cite a retained attribution", anchor: "cite-a-retained-attribution" },
] as const;

/** The archived worked example. */
const MUSEUM_PAGES: readonly DocPage[] = [
  page(MUSEUM_ID, "Museum tutorial", "examples/museum/README.md", {
    description: "Review two artist names, test a SPARQL query and trace a corrected credit to its source.",
  }),
  page(
    "examples/museum/ontology-and-validation",
    "Museum ontology & validation",
    "examples/museum/ontology-and-validation.md",
  ),
  page(
    "examples/museum/memory-and-evidence",
    "Museum memory & evidence",
    "examples/museum/memory-and-evidence.md",
  ),
];

const GET_STARTED: TopSection = {
  label: "Get started",
  icon: "ph:rocket-launch",
  summary: "See what it is and run a first query.",
  pages: [
    page("get-started/index", "Sparkles overview", "get-started/README.md"),
    page("getting-started", "Quick start", "GETTING-STARTED.md"),
    page("get-started/install", "Installation", "get-started/install.md"),
    page("get-started/how-it-works", "Architecture overview", "get-started/how-it-works.md"),
  ],
};

const USE_CASES: DocSection = {
  label: "Use cases",
  pages: [
    page("use-cases/index", "Use cases", "use-cases/README.md"),
    page("use-cases/agent-memory", "Cited agent memory", "use-cases/agent-memory.md"),
    page("use-cases/software-operations", "Software operations", "use-cases/software-operations.md"),
    page("use-cases/document-qa-graphrag", "Document QA and GraphRAG", "use-cases/document-qa-graphrag.md"),
    page("use-cases/biomedical-ontology", "Biomedical ontologies", "use-cases/biomedical-ontology.md"),
    page("use-cases/geospatial-network", "Geospatial networks", "use-cases/geospatial-network.md"),
  ],
  groups: [{ label: "Archived example", collapsed: true, pages: MUSEUM_PAGES }],
};

const LEARN: TopSection = {
  label: "Learn",
  icon: "ph:graduation-cap",
  summary: "Learn RDF, SPARQL and OWL, then find a use case.",
  pages: [
    page("learn/index", "Learn the Semantic Web", "learn/README.md"),
    page("learn/rdf-graphs", "RDF graphs", "learn/rdf-graphs.md"),
    page("learn/sparql", "SPARQL", "learn/sparql.md"),
    page("learn/ontologies-and-reasoning", "Ontologies and reasoning", "learn/ontologies-and-reasoning.md"),
  ],
  groups: [USE_CASES],
};

const GUIDES: TopSection = {
  label: "Guides",
  icon: "ph:book-open-text",
  summary: "Load, query, reason, validate and connect agents.",
  pages: [page("guides/index", "Guides", "guides/README.md")],
  groups: [
    {
      label: "Model and load",
      pages: [
        page("concepts", "Core concepts", "CONCEPTS.md"),
        page("storage/index", "Storage and loading", "storage/README.md"),
      ],
    },
    {
      label: "Query and profile",
      pages: [
        page("querying/index", "SPARQL and execution", "querying/README.md"),
        page("querying/incremental-views", "Incremental views", "querying/incremental-views.md"),
      ],
    },
    {
      label: "Reason and explain",
      pages: [
        page("reasoning/index", "Reasoning and rules", "reasoning/README.md"),
        page("reasoning/owl-classification", "OWL 2 classification", "reasoning/owl-classification.md"),
      ],
    },
    { label: "Validate", pages: [page("reasoning/validation", "SHACL and ShEx", "reasoning/validation.md")] },
    { label: "Search", pages: [page("search/index", "Text, vector and spatial search", "search/README.md")] },
    {
      label: "Version and review",
      pages: [page("storage/versioning", "Versions and branches", "storage/versioning.md")],
    },
    {
      label: "Agents and AI",
      pages: [
        page("ai/index", "MCP, Ask and memory", "ai/README.md"),
        page("ai/graphrag-and-ingestion", "GraphRAG and ingestion", "ai/graphrag-and-ingestion.md"),
      ],
    },
    { label: "Analyze", pages: [page("guides/analyze", "Paths and graph algorithms", "guides/analyze.md")] },
    {
      label: "Workbench & Console",
      pages: [
        page("visualization/ui-tour", "UI tour & gallery", "visualization/ui-tour.md"),
        page("guides/workbench", "Feature catalog", "guides/workbench.md"),
        page("visualization/ontology-workbench", "Ontology workbench", "visualization/ontology-workbench.md"),
        page("visualization/explore-and-query", "Explore, query and map", "visualization/explore-and-query.md"),
      ],
    },
    {
      label: "CLI & Developer Tooling",
      pages: [
        page("guides/developer-tooling", "Command line and tools", "guides/developer-tooling.md"),
        page("editors", "Editor integration", "editors.md"),
        page("querying/formats-and-tooling", "Formats and tooling", "querying/formats-and-tooling.md"),
      ],
    },
  ],
};

const DEPLOY: TopSection = {
  label: "Deploy",
  icon: "ph:hard-drives",
  summary: "Run, secure, back up and upgrade a server.",
  pages: [
    page("deploy/index", "Deploy", "deploy/README.md"),
    page("deploy/choose-a-deployment", "Deployment options", "deploy/choose-a-deployment.md"),
    page("deploy/configure", "Configuration", "deploy/configure.md"),
    page("deploy/access-control", "Access control", "deploy/access-control.md"),
    page("deploy/backup-and-restore", "Backup and restore", "deploy/backup-and-restore.md"),
    page("deploy/replication", "Replication", "deploy/replication.md"),
    page("deploy/monitoring", "Monitoring", "deploy/monitoring.md"),
    page("deploy/sizing", "Sizing and scale", "deploy/sizing.md"),
    page("deploy/upgrading", "Upgrading", "deploy/upgrading.md"),
    page("operations/index", "Server operations", "operations/README.md"),
    page("reference/deployment", "Server & deployment options", "reference/deployment.md"),
    page("server/index", "Access control and protocols", "server/README.md"),
  ],
};

const ARCHITECTURE: DocSection = {
  label: "Architecture",
  pages: [
    page("architecture", "System design", "ARCHITECTURE.md"),
    page("internals/reasoning", "Reasoning optimizations", "reasoning/optimizations.md"),
    page("internals/optimizations", "Query optimizations", "internals/OPTIMIZATIONS.md"),
  ],
};

const REFERENCE: TopSection = {
  label: "Reference",
  icon: "ph:code",
  summary: "Look up commands, endpoints, settings and limits.",
  pages: [
    page("reference/index", "Reference", "reference/README.md"),
    page("reference/cli", "CLI reference", "reference/cli.md"),
    page("reference/http-api", "HTTP API", "reference/http-api.md"),
    page("environment", "Environment variables", "ENVIRONMENT.md"),
  ],
  groups: [
    {
      label: "Libraries",
      pages: [
        page("integrations/index", "Libraries and clients", "integrations/README.md"),
        page("reference/bindings", "Language bindings & clients", "reference/bindings.md"),
      ],
    },
    {
      label: "Limits",
      pages: [
        page("guides-limitations", "Feature limitations", "guides-limitations.md"),
        page("architecture-limitations", "Storage limitations", "architecture-limitations.md"),
      ],
    },
    ARCHITECTURE,
    {
      label: "Status",
      pages: [
        page("features", "Feature index", "FEATURES.md"),
        page("capabilities", "Standards & compatibility", "CAPABILITIES.md"),
      ],
    },
    {
      label: "Full specifications",
      collapsed: true,
      pages: [
        page("usage", "Complete CLI & usage manual", "USAGE.md"),
        page("api", "Complete HTTP API specification", "API.md"),
      ],
    },
  ],
};

const BENCHMARKS: TopSection = {
  label: "Benchmarks",
  icon: "ph:chart-bar",
  summary: "See the charts, then the workloads behind them.",
  pages: [
    page("benchmarks/index", "Benchmark results", "BENCHMARKS.md", { title: "Benchmarks" }),
    page("benchmarks/reference", "Reference setup", "benchmarks/reference/README.md"),
    page("benchmarks/workloads", "Benchmark workloads", "benchmarks/README.md", "Benchmark workloads"),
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
      label: "Search, spatial and graph",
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
      label: "Loading, writes and memory",
      collapsed: true,
      pages: [
        workload("loading", "Loading and index builds"),
        workload("writes", "Writes and updates"),
        workload("memory", "Memory and disk"),
      ],
    },
    {
      label: "Client libraries and Ask",
      collapsed: true,
      pages: [
        workload("bindings", "Language bindings"),
        workload("natural-language", "Natural language"),
      ],
    },
  ],
  afterGroups: [
    page("benchmarks/methodology", "Running benchmarks", "BENCHMARKING.md", {
      description: "Choose a host, build comparison engines, run the benchmark harnesses and verify records.",
    }),
  ],
};

const COMPARE: TopSection = {
  label: "Compare",
  icon: "ph:scales",
  summary: "Weigh other engines and plan a migration.",
  pages: [
    page("comparison", "Engine comparison", "COMPARISON.md"),
    page("compare/migration", "Migration to Sparkles", "compare/migration.md"),
    page("compare/fuseki-and-jena", "Fuseki and Jena", "compare/fuseki-and-jena.md"),
    page("compare/qlever-and-oxigraph", "QLever and Oxigraph", "compare/qlever-and-oxigraph.md"),
    page("compare/blazegraph-and-graphdb", "Blazegraph and GraphDB", "compare/blazegraph-and-graphdb.md"),
    page("compare/stardog", "Stardog", "compare/stardog.md"),
    page("compare/property-graphs", "Property graphs and Neo4j", "compare/property-graphs.md"),
  ],
};

/**
 * The header links, in order. Each docs section runs from its landing page to
 * focused pages and then to deep reference, and collapses what few readers
 * need. The case for Sparkles is made on the site home, so the documentation
 * holds only what a reader does or looks up. To regroup, move a section or
 * group here. Page ids and routes stay the same.
 * docs/contributing/documentation-map.md names the pages that each section owns
 * and still needs.
 */
export const DESTINATIONS: readonly Destination[] = [
  { label: "Docs", sections: [GET_STARTED, LEARN, GUIDES, DEPLOY, REFERENCE] },
  { label: "Benchmarks", sections: [BENCHMARKS] },
  { label: "Compare", sections: [COMPARE] },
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
  return [...section.pages, ...(section.groups ?? []).flatMap(flatten), ...(section.afterGroups ?? [])];
}

/** Every published page, in sidebar order. */
export const DOC_PAGES: readonly DocPage[] = DOC_SECTIONS.flatMap(flatten);

/** The site route of an entry id: `querying/index` is `/querying/`. */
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

type SidebarConfigItem = string | { label: string; items: SidebarConfigItem[]; icon?: string; collapsed?: boolean };

function sidebarGroup(section: DocSection): SidebarConfigItem {
  return {
    label: section.label,
    ...(section.icon ? { icon: section.icon } : {}),
    ...(section.collapsed ? { collapsed: true } : {}),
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
