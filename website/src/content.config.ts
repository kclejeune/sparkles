import { defineCollection } from "astro:content";
// `z` re-exported from `astro:content` is deprecated; import it from
// `astro/zod` (the pattern nimbus-docs' own schema helpers document).
import { z } from "astro/zod";
import { docsCollection, partialsCollection, withNimbusMarkdown } from "@cloudflare/nimbus-docs/content";
import { docsLoader } from "./lib/docs-loader";

// The docs collection is the repository's docs/ folder, the single source of
// the documentation on GitHub and on this site. src/lib/docs-source.ts lists
// the public pages (contributor documents, design specs, working notes and raw
// benchmark records stay off the site) and maps each file to its route.
const { schema } = docsCollection({
  schemaFields: {
    // Nimbus docs are agent-friendly by default. Set `audience: human`
    // to flag a page that's written primarily for human readers.
    audience: z.literal("human").optional(),
  },
});

export const collections = {
  docs: defineCollection({
    loader: withNimbusMarkdown(docsLoader()),
    schema,
  }),
  // Site-only MDX snippets for src/pages, such as the landing page's status
  // note. Documentation prose belongs in docs/, never here.
  partials: defineCollection(partialsCollection()),
};
