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

export const DOC_SECTIONS: readonly DocSection[] = [
  {
    label: "Getting Started",
    icon: "ph:rocket-launch",
    pages: [
      page("getting-started", "Quickstart", "GETTING-STARTED.md"),
      page("features", "Features", "FEATURES.md"),
      page("capabilities", "Capability Matrix", "CAPABILITIES.md"),
      page("comparison", "Comparison", "COMPARISON.md"),
    ],
  },
  {
    label: "Guides",
    icon: "ph:book-open-text",
    pages: [
      page("search/index", "Search and Graph Analysis", "search/README.md"),
      page("server/index", "Server and Security", "server/README.md"),
      page("integrations/index", "Libraries and Integrations", "integrations/README.md"),
      page("operations/index", "Deployment and Operations", "operations/README.md"),
    ],
    groups: [
      {
        label: "Querying",
        pages: [
          page("querying/index", "SPARQL and Execution", "querying/README.md"),
          page("querying/incremental-views", "Incremental Views", "querying/incremental-views.md"),
          page("querying/formats-and-tooling", "Formats and Tooling", "querying/formats-and-tooling.md"),
        ],
      },
      {
        label: "Storage and History",
        pages: [
          page("storage/index", "Storage and Durability", "storage/README.md"),
          page("storage/versioning", "Versioning and Branches", "storage/versioning.md"),
        ],
      },
      {
        label: "Reasoning and Validation",
        pages: [
          page("reasoning/index", "Reasoning and Rules", "reasoning/README.md"),
          page("reasoning/owl-classification", "OWL 2 Classification", "reasoning/owl-classification.md"),
          page("reasoning/validation", "SHACL and ShEx", "reasoning/validation.md"),
        ],
      },
      {
        label: "AI and Agents",
        pages: [
          page("ai/index", "MCP, Ask and Memory", "ai/README.md"),
          page("ai/graphrag-and-ingestion", "GraphRAG and Ingestion", "ai/graphrag-and-ingestion.md"),
        ],
      },
      {
        label: "Visualization and Workbench",
        pages: [
          page("visualization/index", "Web UI Overview", "visualization/README.md"),
          page("visualization/ontology-workbench", "Ontology Workbench", "visualization/ontology-workbench.md"),
          page("visualization/explore-and-query", "Explore, Query and Maps", "visualization/explore-and-query.md"),
        ],
      },
    ],
  },
  {
    label: "Reference",
    icon: "ph:code",
    pages: [
      page("usage", "Usage", "USAGE.md"),
      page("api", "HTTP API", "API.md"),
      page("environment", "Environment Variables", "ENVIRONMENT.md"),
      page("editors", "Editor Integration", "editors.md"),
    ],
  },
  {
    label: "Benchmarks",
    icon: "ph:chart-bar",
    pages: [
      page("benchmarks/index", "Overview", "BENCHMARKS.md", { title: "Benchmarks" }),
      page("benchmarks/methodology", "Methodology", "BENCHMARKING.md", {
        description:
          "How to measure Sparkles: host selection, pinned comparison engines, release build settings, benchmark harnesses, and record verification.",
      }),
      page("benchmarks/workloads", "Workloads Index", "benchmarks/README.md", "Benchmark workloads"),
      // The shared setup has no measurements of its own. Its RESULTS.md only
      // points back at the workload index, so the page is the README alone.
      page("benchmarks/reference", "Reference Setup", "benchmarks/reference/README.md"),
    ],
    groups: [
      {
        label: "Workloads",
        collapsed: true,
        pages: [
          workload("synthetic", "Synthetic"),
          workload("watdiv", "WatDiv"),
          workload("sp2bench", "SP²Bench"),
          workload("dbpedia", "DBpedia"),
          workload("bsbm", "BSBM"),
          workload("reasoning", "LUBM and Reasoning"),
          workload("el-classification", "OWL 2 EL & DL Classification"),
          workload("full-text", "Full-Text Search"),
          workload("entity-search", "Entity Search"),
          workload("vector", "Vector Search"),
          workload("spatial", "GeoSPARQL"),
          workload("graph", "Graph Algorithms"),
          workload("engine", "Engine Overheads"),
          workload("loading", "Loading and Index Builds"),
          workload("writes", "Writes and Updates"),
          workload("bindings", "Language Bindings"),
          workload("natural-language", "Natural Language"),
          workload("memory", "Memory and Disk"),
          workload("web-ui-scale", "Web UI at Scale"),
        ],
      },
    ],
  },
  {
    label: "Architecture",
    icon: "ph:cpu",
    pages: [
      page("concepts", "Core Concepts", "CONCEPTS.md"),
      page("architecture", "System Design", "ARCHITECTURE.md"),
      page("internals/optimizations", "Query Optimizations", "internals/OPTIMIZATIONS.md"),
      page("internals/reasoning", "Reasoning Optimizations", "reasoning/optimizations.md"),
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
  return [...section.pages, ...(section.groups ?? []).flatMap(flatten)];
}

/** Every published page, in sidebar order. */
export const DOC_PAGES: readonly DocPage[] = DOC_SECTIONS.flatMap(flatten);

/** The site route of an entry id: `querying/index` is `/querying/`. */
export function routeOf(id: string): string {
  const slug = id.replace(/(^|\/)index$/, "");
  return slug === "" ? "/" : `/${slug}/`;
}

type SidebarConfigItem = string | { label: string; items: SidebarConfigItem[]; icon?: string; collapsed?: boolean };

function sidebarGroup(section: DocSection): SidebarConfigItem {
  return {
    label: section.label,
    ...(section.icon ? { icon: section.icon } : {}),
    ...(section.collapsed ? { collapsed: true } : {}),
    items: [...section.pages.map((p) => p.id), ...(section.groups ?? []).map(sidebarGroup)],
  };
}

/** `sidebar.items` for the Nimbus config. Labels come from each entry's `sidebar.label`. */
export function sidebarItems(): SidebarConfigItem[] {
  return DOC_SECTIONS.map(sidebarGroup);
}

function checkManifest(): void {
  const ids = new Set<string>();
  const sources = new Set<string>();
  for (const p of DOC_PAGES) {
    if (ids.has(p.id)) throw new Error(`docs-manifest: page id "${p.id}" is listed twice`);
    ids.add(p.id);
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
