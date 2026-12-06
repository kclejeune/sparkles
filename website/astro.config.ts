import { defineConfig } from "astro/config";
import tailwindcss from "@tailwindcss/vite";
import nimbus, {
  defineConfig as defineNimbusConfig,
} from "@cloudflare/nimbus-docs";
import { tableScroll } from "@cloudflare/nimbus-docs/markdown";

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
  editPattern: "https://github.com/kclejeune/sparkles/edit/main/website/{path}",
  // The sidebar follows the content tree. Each folder's index.mdx names its
  // group, icon and place (sidebar.group, sidebar.order), and becomes the
  // group's first leaf ("Overview", or its own sidebar.label).
  sidebar: {
    indexDisplay: "overview-leaf",
    items: [{ autogenerate: { collection: "docs" } }],
  },
});

// `/` is src/pages/index.astro, the product landing page. The docs collection
// has no root index.mdx, so the catch-all docs route never claims `/`.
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
        hastPlugins: [tableScroll()],
        // `## Install {#install}` gives a heading a fixed id.
        features: { headingAttributes: true },
      },
    }),
  ],
});
