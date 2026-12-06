import { defineConfig } from "astro/config";
import tailwindcss from "@tailwindcss/vite";
import nimbus, {
  defineConfig as defineNimbusConfig,
} from "@cloudflare/nimbus-docs";
import { tableScroll } from "@cloudflare/nimbus-docs/markdown";
import { docsPages } from "./src/lib/docs-markdown";

const nimbusConfig = defineNimbusConfig({
  // The canonical origin. It drives canonical URLs, absolute social-card URLs,
  // robots.txt, the sitemap and every link in /llms.txt.
  site: "https://sparkles.kclj.io",
  title: "Sparkles",
  description:
    "Sparkles is a Rust RDF 1.2 and SPARQL 1.2 database with QLever-style compressed indexes, Apache Jena and Fuseki compatibility, and embedded Rust, Python, JVM and Node.js bindings.",
  locale: "en",
  github: "https://github.com/kclejeune/sparkles",
  socialImageAlt: "Sparkles: a Rust RDF database with QLever-style indexes and Fuseki compatibility",
  // Pages are read from the repository's docs/ folder, so `{path}` is
  // `../docs/<file>.md`; src/pages/[...slug].astro resolves the `..` to give
  // an edit link to the file in docs/.
  editPattern: "https://github.com/kclejeune/sparkles/edit/main/website/{path}",
  // The sidebar groups the docs/ pages, named by entry id: `getting-started`
  // is docs/GETTING-STARTED.md and `querying/index` is docs/querying/README.md
  // (src/lib/docs-source.ts maps files to ids). A folder's README.md is its
  // group's first leaf ("Overview"). The header's primary links are these
  // groups too (src/components/Header.astro).
  sidebar: {
    indexDisplay: "overview-leaf",
    items: [
      {
        label: "Getting Started",
        icon: "ph:rocket-launch",
        items: ["getting-started", "concepts", "features", "comparison"],
      },
      {
        label: "Guides",
        icon: "ph:book-open-text",
        items: [
          "querying/index",
          "storage/index",
          "search/index",
          "reasoning/index",
          "server/index",
          "ai/index",
          "visualization/index",
          "integrations/index",
          "operations/index",
        ],
      },
      {
        label: "Reference",
        icon: "ph:code",
        items: ["usage", "api", "environment", "editors"],
      },
      {
        label: "Benchmarks",
        icon: "ph:chart-bar",
        autogenerate: { directory: "benchmarks" },
      },
      {
        label: "Architecture",
        icon: "ph:cpu",
        items: ["architecture", "internals/optimizations"],
      },
    ],
  },
});

// `/` is src/pages/index.astro, the product landing page. The docs collection
// publishes no root page (docs/README.md is GitHub's index of the folder), so
// the catch-all docs route never claims `/`.
export default defineConfig({
  // nimbus:adapter
  // Static output: Cloudflare Workers serves dist/ as static assets
  // (wrangler.jsonc), with Markdown versions, llms.txt and the Pagefind index
  // written next to the HTML at build time.
  output: "static",
  // Tailwind v4 via its Vite plugin (the integration Astro recommends for
  // Tailwind v4, which builds under Astro 7's Vite 8 bundler).
  vite: {
    plugins: [tailwindcss()],
  },
  // Hover-prefetch link targets so full-page navigations feel instant without
  // a client-side router.
  prefetch: {
    prefetchAll: true,
    defaultStrategy: "hover",
  },
  integrations: [
    nimbus(nimbusConfig, {
      // Authoring rules for `nimbus-docs lint` and the build. Every rule is on:
      // structural problems (frontmatter, links, headings, code languages)
      // are errors, and style consistency rules are warnings.
      rules: {
        "nimbus/frontmatter-shape": "error",
        "nimbus/internal-link": "error",
        "nimbus/redirected-link": "error",
        "nimbus/image-ref": "error",
        "nimbus/single-h1": "error",
        "nimbus/heading-hierarchy": "error",
        "nimbus/description-required": "error",
        "nimbus/code-block-lang": "error",
        "nimbus/code-block-prompt-prefix": "warn",
        "nimbus/duplicate-heading-text": "warn",
        "nimbus/heading-punctuation": "warn",
        "nimbus/bare-url": "warn",
        "nimbus/no-self-host-url": "warn",
        "nimbus/list-marker-style": "warn",
        "nimbus/emphasis-style": "warn",
      },
      markdown: {
        // Wrap wide tables so they scroll instead of overflowing the page
        // (styled by `.nb-table-scroll` in src/styles/prose.css).
        // Rewrite the GitHub-relative links of docs/ pages to site routes and
        // drop their leading `# Title`, which the layout renders instead.
        hastPlugins: [docsPages(), tableScroll()],
        // `## Install {#install}` gives a heading a fixed id.
        features: { headingAttributes: true },
      },
    }),
  ],
});
