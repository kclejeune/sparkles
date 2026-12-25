import { defineCollection } from "astro:content";
// `z` re-exported from `astro:content` is deprecated; import it from
// `astro/zod` (the pattern nimbus-docs' own schema helpers document).
import { z } from "astro/zod";
import { docsCollection, partialsCollection, withNimbusMarkdown } from "@cloudflare/nimbus-docs/content";
import { chartMarkdown, getBenchmarkCharts, inlineChartMarkdown } from "./lib/benchmark-charts.ts";
import { docsLoader } from "./lib/docs-loader.ts";

// The docs collection is the repository's docs/ folder, the single source of
// the documentation on GitHub and on this site. src/lib/docs-manifest.ts lists
// the public pages, and nothing outside that list is read (contributor documents,
// design specs, working notes and raw benchmark records stay off the site).
const { schema } = docsCollection({
  schemaFields: {
    // Nimbus docs are agent-friendly by default. Set `audience: human`
    // to flag a page that's written primarily for human readers.
    audience: z.literal("human").optional(),
    // `description` is metadata for search and link previews. A page shows a line
    // under its title only when it sets `subtitle`.
    subtitle: z.string().trim().min(1).optional(),
  },
});

export const collections = {
  docs: defineCollection({
    loader: withNimbusMarkdown(docsLoader(
      undefined,
      (id) => {
        const charts = getBenchmarkCharts(id);
        return charts ? chartMarkdown(charts) : "";
      },
      (chartId, pageId) =>
        inlineChartMarkdown(chartId, undefined, {
          includeLinks: !(chartId === "owl-reasoning-impact" && pageId === "internals/reasoning"),
        }),
    )),
    schema,
  }),
  // Site-only MDX snippets for src/pages, such as the landing page's status
  // note. Documentation prose belongs in docs/, never here.
  partials: defineCollection(partialsCollection()),
};
