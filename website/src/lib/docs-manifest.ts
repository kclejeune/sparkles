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
  label: "Get started",
  icon: "ph:rocket-launch",
  summary: "See what it is and run a first query.",
  overview: page("get-started/index", "Sparkles overview", "get-started/README.md"),
  pages: [
    page("getting-started", "Quick start", "GETTING-STARTED.md"),
    page("get-started/install", "Installation", "get-started/install.md"),
    page("get-started/how-it-works", "Architecture overview", "get-started/how-it-works.md"),
  ],
};

const USE_CASES: DocSection = {
  label: "7. Applied use cases",
  collapsed: true,
  overview: page("use-cases/index", "Use cases", "use-cases/README.md"),
  pages: [
    page("use-cases/agent-memory", "Cited agent memory", "use-cases/agent-memory.md"),
    page("use-cases/document-qa-graphrag", "Document QA and GraphRAG", "use-cases/document-qa-graphrag.md"),
    page("use-cases/software-operations", "Software operations", "use-cases/software-operations.md"),
    page("use-cases/biomedical-ontology", "Biomedical ontologies", "use-cases/biomedical-ontology.md"),
    page("use-cases/geospatial-network", "Geospatial networks", "use-cases/geospatial-network.md"),
  ],
};

const LEARN: TopSection = {
  label: "Learn",
  icon: "ph:graduation-cap",
  summary: "Study RDF, queries, reasoning, validation, analytics and storage.",
  overview: page("learn/index", "Introduction to the Semantic Web", "learn/README.md"),
  pages: [],
  groups: [
    {
      label: "1. RDF and knowledge graphs",
      collapsed: true,
      overview: page("learn/rdf-graphs", "RDF graphs", "learn/rdf-graphs.md"),
      pages: [
        page("learn/rdf/serialization-and-syntax", "Serialization and syntax", "learn/rdf/serialization-and-syntax.md"),
        page("learn/rdf/rdf-12-and-provenance", "RDF 1.2 and provenance", "learn/rdf/rdf-12-and-provenance.md"),
        page("learn/rdf/modeling-and-vocabularies", "Identity and vocabularies", "learn/rdf/modeling-and-vocabularies.md"),
      ],
    },
    {
      label: "2. SPARQL queries and updates",
      collapsed: true,
      overview: page("learn/sparql", "SPARQL", "learn/sparql.md"),
      pages: [
        page("learn/sparql/algebra-and-evaluation", "Algebra and evaluation", "learn/sparql/algebra-and-evaluation.md"),
        page("learn/sparql/property-paths-and-aggregates", "Paths and aggregates", "learn/sparql/property-paths-and-aggregates.md"),
        page("learn/sparql/updates-federation-and-time", "Updates, federation and time", "learn/sparql/updates-federation-and-time.md"),
      ],
    },
    {
      label: "3. Ontologies and reasoning",
      collapsed: true,
      overview: page("learn/ontologies-and-reasoning", "Ontologies and reasoning", "learn/ontologies-and-reasoning.md"),
      pages: [
        page("learn/reasoning/profiles-and-complexity", "Profiles and complexity", "learn/reasoning/profiles-and-complexity.md"),
        page("learn/reasoning/tableau-and-classification", "Tableau reasoning and classification", "learn/reasoning/tableau-and-classification.md"),
        page("learn/reasoning/proofs-and-maintenance", "Proofs and maintenance", "learn/reasoning/proofs-and-maintenance.md"),
      ],
    },
    {
      label: "4. Structural validation",
      collapsed: true,
      overview: page("learn/validation/index", "Structural validation", "learn/validation/README.md"),
      pages: [
        page("learn/validation/shacl-shapes-and-constraints", "SHACL shapes and constraints", "learn/validation/shacl-shapes-and-constraints.md"),
        page("learn/validation/shex-and-schema-design", "ShEx and schema design", "learn/validation/shex-and-schema-design.md"),
        page("learn/validation/combining-reasoning-and-validation", "Reasoning and validation", "learn/validation/combining-reasoning-and-validation.md"),
      ],
    },
    {
      label: "5. Search and analytics",
      collapsed: true,
      overview: page("learn/analytics/index", "Search and analytics", "learn/analytics/README.md"),
      pages: [
        page("learn/analytics/full-text-and-vector-search", "Full-text and vector search", "learn/analytics/full-text-and-vector-search.md"),
        page("learn/analytics/geosparql-and-spatial-graphs", "GeoSPARQL and spatial graphs", "learn/analytics/geosparql-and-spatial-graphs.md"),
        page("learn/analytics/graph-algorithms", "Graph algorithms", "learn/analytics/graph-algorithms.md"),
      ],
    },
    {
      label: "6. Storage and governance",
      collapsed: true,
      overview: page("learn/internals/index", "Storage and governance", "learn/internals/README.md"),
      pages: [
        page("learn/internals/indexing-and-query-execution", "Indexes and execution", "learn/internals/indexing-and-query-execution.md"),
        page("learn/internals/mvcc-wal-and-branches", "Snapshots, WAL and branches", "learn/internals/mvcc-wal-and-branches.md"),
        page("learn/internals/incremental-views-and-access-control", "Views and access control", "learn/internals/incremental-views-and-access-control.md"),
      ],
    },
    USE_CASES,
  ],
};

const GUIDES: TopSection = {
  label: "Guides",
  icon: "ph:book-open-text",
  summary: "Load, query, reason, validate and connect agents.",
  overview: page("guides/index", "Guides", "guides/README.md"),
  pages: [],
  groups: [
    {
      label: "Model, load and version",
      pages: [
        page("concepts", "Core concepts", "CONCEPTS.md"),
        page("storage/index", "Storage and loading", "storage/README.md"),
        page("storage/versioning", "Versions and branches", "storage/versioning.md"),
      ],
    },
    {
      label: "Query, search and analyze",
      pages: [
        page("querying/index", "SPARQL and execution", "querying/README.md"),
        page("querying/incremental-views", "Incremental views", "querying/incremental-views.md"),
        page("search/index", "Text, vector and spatial search", "search/README.md"),
        page("guides/analyze", "Paths and graph algorithms", "guides/analyze.md"),
      ],
    },
    {
      label: "Reason and validate",
      pages: [
        page("reasoning/index", "Reasoning and rules", "reasoning/README.md"),
        page("reasoning/owl-classification", "OWL 2 classification", "reasoning/owl-classification.md"),
        page("reasoning/validation", "SHACL and ShEx", "reasoning/validation.md"),
      ],
    },
    {
      label: "Agents and AI",
      pages: [
        page("ai/index", "MCP, Ask and memory", "ai/README.md"),
        page("ai/graphrag-and-ingestion", "GraphRAG and ingestion", "ai/graphrag-and-ingestion.md"),
      ],
    },
    {
      label: "Workbench and console",
      pages: [
        page("visualization/ui-tour", "UI tour and gallery", "visualization/ui-tour.md"),
        page("guides/workbench", "Feature catalog", "guides/workbench.md"),
        page("visualization/ontology-workbench", "Ontology workbench", "visualization/ontology-workbench.md"),
        page("visualization/explore-and-query", "Explore, query and map", "visualization/explore-and-query.md"),
      ],
    },
    {
      label: "CLI and developer tooling",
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
  overview: page("deploy/index", "Deploy", "deploy/README.md"),
  pages: [],
  groups: [
    {
      label: "Setup and configuration",
      pages: [
        page("deploy/choose-a-deployment", "Deployment options", "deploy/choose-a-deployment.md"),
        page("deploy/configure", "Configuration", "deploy/configure.md"),
        page("reference/deployment", "Deployment reference", "reference/deployment.md"),
      ],
    },
    {
      label: "Security and protocols",
      pages: [
        page("deploy/access-control", "Access control", "deploy/access-control.md"),
        page("server/index", "Server and protocols", "server/README.md"),
      ],
    },
    {
      label: "Data protection",
      pages: [
        page("deploy/backup-and-restore", "Backup and restore", "deploy/backup-and-restore.md"),
        page("deploy/replication", "Replication", "deploy/replication.md"),
      ],
    },
    {
      label: "Operations",
      pages: [
        page("deploy/monitoring", "Monitoring", "deploy/monitoring.md"),
        page("deploy/sizing", "Sizing and scale", "deploy/sizing.md"),
        page("deploy/upgrading", "Upgrading", "deploy/upgrading.md"),
        page("operations/index", "Server operations", "operations/README.md"),
      ],
    },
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
  overview: page("reference/index", "Reference", "reference/README.md"),
  pages: [
    page("reference/cli", "CLI reference", "reference/cli.md"),
    page("reference/http-api", "HTTP API", "reference/http-api.md"),
    page("environment", "Environment variables", "ENVIRONMENT.md"),
    page("features", "Feature index", "FEATURES.md"),
  ],
  groups: [
    {
      label: "Libraries",
      overview: page("integrations/index", "Libraries and integrations", "integrations/README.md"),
      pages: [
        page("reference/bindings", "Language bindings and clients", "reference/bindings.md"),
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
      label: "Full specifications",
      collapsed: true,
      pages: [
        page("usage", "Complete CLI and usage manual", "USAGE.md"),
        page("api", "Complete HTTP API specification", "API.md"),
      ],
    },
  ],
};

const BENCHMARKS: TopSection = {
  label: "Benchmarks",
  icon: "ph:chart-bar",
  summary: "See the charts, then the workloads behind them.",
  overview: page("benchmarks/index", "Benchmark results", "BENCHMARKS.md", { title: "Benchmarks" }),
  pages: [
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
        workload("engine", "Engine overheads"),
      ],
    },
    {
      label: "Client libraries and Ask",
      collapsed: true,
      pages: [
        workload("bindings", "Language bindings"),
        workload("natural-language", "Natural language"),
        workload("web-ui-scale", "Web UI at scale"),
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
  overview: page("comparison", "Engine comparison", "COMPARISON.md"),
  pages: [],
  groups: [
    {
      label: "Migration",
      overview: page("compare/migration", "Migration overview", "compare/migration.md"),
      pages: [
        page("compare/fuseki-and-jena", "Fuseki and Jena", "compare/fuseki-and-jena.md"),
        page("compare/qlever-and-oxigraph", "QLever and Oxigraph", "compare/qlever-and-oxigraph.md"),
        page("compare/blazegraph-and-graphdb", "Blazegraph and GraphDB", "compare/blazegraph-and-graphdb.md"),
        page("compare/stardog", "Stardog", "compare/stardog.md"),
        page("compare/property-graphs", "Property graphs and Neo4j", "compare/property-graphs.md"),
      ],
    },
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
  { label: "Get started", sections: [GET_STARTED] },
  { label: "Learn", sections: [LEARN] },
  { label: "Guides", sections: [GUIDES] },
  { label: "Deploy", sections: [DEPLOY] },
  { label: "Reference", sections: [REFERENCE] },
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
  return [
    ...(section.overview ? [section.overview] : []),
    ...section.pages,
    ...(section.groups ?? []).flatMap(flatten),
    ...(section.afterGroups ?? []),
  ];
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
