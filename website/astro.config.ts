import { defineConfig } from "astro/config";
import tailwindcss from "@tailwindcss/vite";
import nimbus, {
  defineConfig as defineNimbusConfig,
} from "@cloudflare/nimbus-docs";
import { math, tableScroll } from "@cloudflare/nimbus-docs/markdown";
import { benchmarkTables, docsAssets, docsPages, mathScroll, themedScreenshots } from "./src/lib/docs-markdown.ts";
import { mermaidFence } from "./src/lib/mermaid-fence.ts";
import { sidebarItems } from "./src/lib/docs-manifest.ts";

const nimbusConfig = defineNimbusConfig({
  // The canonical origin. It drives canonical URLs, absolute social-card URLs,
  // robots.txt, the sitemap and every link in /llms.txt.
  site: "https://sparkles.kclj.io",
  title: "Sparkles",
  description:
    "Edit an RDF graph, test a SPARQL query and trace the answer to its source.",
  locale: "en",
  github: "https://github.com/kclejeune/sparkles",
  socialImageAlt: "Sparkles · Edit an RDF graph, test a SPARQL query and trace the answer to its source.",
  // Pages are read from the repository's docs/ folder, so `{path}` is
  // `../docs/<file>.md`; src/pages/[...slug].astro resolves the `..` to give
  // an edit link to the file in docs/.
  editPattern: "https://github.com/kclejeune/sparkles/edit/main/website/{path}",
  // The sidebar is built from the page manifest in src/lib/docs-manifest.ts,
  // which also decides which docs/ files the site publishes. Each page's label
  // is its entry's `sidebar.label`, set by the loader from the manifest. The
  // header's primary links are these groups too (src/components/Header.astro).
  sidebar: {
    indexDisplay: "overview-leaf",
    items: sidebarItems(),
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
    // Mermaid's core and parser chunks are about 660 kB each. Pages load them
    // through a dynamic import only when they contain a diagram, so they are
    // allowed past Vite's 500 kB warning.
    build: { chunkSizeWarningLimit: 700 },
  },
  // Hover-prefetch link targets so full-page navigations feel instant without
  // a client-side router.
  // Leave ```mermaid fences unhighlighted, so the mermaidFence() plugin below
  // receives them as plain code blocks. Astro's highlighter replaces each block
  // it highlights before user plugins see it.
  // Alias TriG to Shiki's Turtle grammar; Astro deep-merges `langAlias` with
  // Nimbus's built-in defaults (`curl`, `console`, `shellsession`).
  markdown: {
    syntaxHighlight: { type: "shiki", excludeLangs: ["mermaid"] },
    shikiConfig: {
      langAlias: {
        trig: "turtle",
      },
    },
  },
  prefetch: {
    prefetchAll: true,
    defaultStrategy: "hover",
  },
  integrations: [
    // Copies the images that docs/ pages embed to /docs-assets/ for the
    // Markdown versions and llms-full.txt.
    docsAssets(),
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
        // Drop the leading `# Title` of docs/ pages, which the layout renders
        // instead. Their links are rewritten by the loader.
        // Turn ```mermaid fences into `<pre class="mermaid">` elements, which
        // src/scripts/mermaid.ts renders as diagrams in the browser. The
        // Markdown versions keep the fences as written.
        hastPlugins: [docsPages(), mermaidFence(), themedScreenshots(), math(), mathScroll(), tableScroll(), benchmarkTables()],
        // `## Install {#install}` gives a heading a fixed id; `math: true` enables `$...$` and `$$...$$` formulas.
        features: { headingAttributes: true, math: true },
      },
    }),
  ],
});
