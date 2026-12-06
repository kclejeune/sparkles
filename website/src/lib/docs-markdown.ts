/**
 * Sätteri HTML plugin for pages read from the repository's `docs/` folder.
 *
 * - Relative links written for GitHub become site routes for public pages
 *   and GitHub URLs for every other file (see src/lib/docs-source.ts).
 * - The leading `# Heading`, which names the page on GitHub, is removed,
 *   since the docs layout renders the entry's title as the page's H1.
 *
 * Pages outside `docs/` pass through unchanged.
 */
import { fileURLToPath } from "node:url";
import type { HastPluginDefinition } from "@cloudflare/nimbus-docs/markdown";
import { isDocsFile, resolveDocHref } from "./docs-source";

const TITLE_REMOVED = "sparkles:docs-title-removed";

export function docsPages(): HastPluginDefinition {
  return {
    name: "sparkles:docs-pages",
    element: {
      filter: ["a", "h1"],
      visit(node, ctx) {
        if (!ctx.fileURL) return;
        const file = fileURLToPath(ctx.fileURL);
        if (!isDocsFile(file)) return;
        if (node.tagName === "h1") {
          if (ctx.data[TITLE_REMOVED]) return;
          ctx.data[TITLE_REMOVED] = true;
          ctx.removeNode(node);
          return;
        }
        const href = node.properties?.href;
        if (typeof href !== "string") return;
        const resolved = resolveDocHref(href, file);
        if (resolved === href) return;
        return { ...node, properties: { ...node.properties, href: resolved } };
      },
    },
  };
}
