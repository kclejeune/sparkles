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

export const DOC_SECTIONS: readonly DocSection[] = [
  {
    label: "Overview",
    icon: "ph:compass",
    pages: [
      page("features", "Feature guide", "FEATURES.md"),
      page("visualization/ui-tour", "UI tour & gallery", "visualization/ui-tour.md"),
    ],
  },
  {
    label: "Get started",
    icon: "ph:rocket-launch",
    pages: [
      page("getting-started", "Start with Sparkles", "GETTING-STARTED.md"),
      page("editors", "Set up an editor", "editors.md"),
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
    ],
    groups: [
      {
        label: "Learn the Semantic Web",
        pages: [
          page("learn/index", "Learning path", "learn/README.md"),
          page("learn/rdf-graphs", "RDF graphs", "learn/rdf-graphs.md"),
          page("learn/sparql", "SPARQL", "learn/sparql.md"),
          page("learn/ontologies-and-reasoning", "Ontologies and reasoning", "learn/ontologies-and-reasoning.md"),
        ],
      },
    ],
  },
  {
    label: "Guides",
    icon: "ph:book-open-text",
    pages: [],
    groups: [
      {
        label: "Querying",
        pages: [
          page("querying/index", "SPARQL and execution", "querying/README.md"),
          page("querying/incremental-views", "Incremental views", "querying/incremental-views.md"),
          page("querying/formats-and-tooling", "Formats and tooling", "querying/formats-and-tooling.md"),
        ],
      },
      {
        label: "Reasoning and validation",
        pages: [
          page("reasoning/index", "Reasoning and rules", "reasoning/README.md"),
          page("reasoning/owl-classification", "OWL 2 classification", "reasoning/owl-classification.md"),
          page("reasoning/validation", "SHACL and ShEx", "reasoning/validation.md"),
        ],
      },
      {
        label: "Search and AI",
        pages: [
          page("search/index", "Search and graph analysis", "search/README.md"),
          page("ai/index", "MCP, Ask and memory", "ai/README.md"),
          page("ai/graphrag-and-ingestion", "GraphRAG and ingestion", "ai/graphrag-and-ingestion.md"),
        ],
      },
      {
        label: "Libraries, server and operations",
        pages: [
          page("integrations/index", "Libraries and clients", "integrations/README.md"),
          page("server/index", "Server and security", "server/README.md"),
          page("operations/index", "Deploy and operate", "operations/README.md"),
        ],
      },
      {
        label: "Web workbench",
        pages: [
          page("visualization/ontology-workbench", "Ontology workbench", "visualization/ontology-workbench.md"),
          page("visualization/explore-and-query", "Explore, query and map", "visualization/explore-and-query.md"),
        ],
      },
    ],
    afterGroups: [
      page("guides-limitations", "Known limitations", "guides-limitations.md"),
    ],
  },
  {
    label: "Architecture",
    icon: "ph:cpu",
    pages: [
      page("concepts", "Core concepts", "CONCEPTS.md"),
      page("storage/index", "Storage and durability", "storage/README.md"),
      page("storage/versioning", "Versions and branches", "storage/versioning.md"),
      page("architecture", "System design", "ARCHITECTURE.md"),
      page("internals/reasoning", "Reasoning optimizations", "reasoning/optimizations.md"),
      page("internals/optimizations", "Query optimizations", "internals/OPTIMIZATIONS.md"),
      page("architecture-limitations", "Known limitations", "architecture-limitations.md"),
    ],
  },
  {
    label: "Reference",
    icon: "ph:code",
    pages: [
      page("reference/cli", "CLI reference", "reference/cli.md"),
      page("reference/http-api", "HTTP API", "reference/http-api.md"),
      page("reference/bindings", "Language bindings & clients", "reference/bindings.md"),
      page("reference/deployment", "Server & deployment", "reference/deployment.md"),
      page("environment", "Environment variables", "ENVIRONMENT.md"),
      page("capabilities", "Standards & compatibility", "CAPABILITIES.md"),
    ],
    groups: [
      {
        label: "Full specifications",
        collapsed: true,
        pages: [
          page("usage", "Complete CLI & usage manual", "USAGE.md"),
          page("api", "Complete HTTP API specification", "API.md"),
        ],
      },
    ],
  },
  {
    label: "Benchmarks",
    icon: "ph:chart-bar",
    pages: [
      page("benchmarks/index", "Benchmark results", "BENCHMARKS.md", { title: "Benchmarks" }),
      page("comparison", "Compare engines", "COMPARISON.md"),
      page("benchmarks/reference", "How comparisons work", "benchmarks/reference/README.md"),
      page("benchmarks/workloads", "Choose a workload", "benchmarks/README.md", "Benchmark workloads"),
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
      page("benchmarks/methodology", "Run the benchmarks", "BENCHMARKING.md", {
        description: "Choose a host, build comparison engines, run the benchmark harnesses and verify records.",
      }),
    ],
  },
];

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

/** Use exact routes even when siblings share a URL prefix. */
export function primaryNavigation(pathname: string) {
  const current = pathname.replace(/\/?$/, "/");
  return DOC_SECTIONS.map((section) => {
    const routes = flatten(section).map(({ id }) => routeOf(id));
    return { label: section.label, href: routes[0]!, active: routes.includes(current), current: routes[0] === current };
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
