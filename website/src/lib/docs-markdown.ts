/**
 * Build hooks for pages read from the repository's `docs/` folder.
 *
 * `docsPages()` is a Sätteri HTML plugin that removes each page's leading
 * `# Heading`, which names the page on GitHub, since the docs layout renders
 * the entry's title as the page's H1. Links are already rewritten to site
 * routes and GitHub URLs in the Markdown that src/lib/docs-loader.ts renders,
 * and local images are already checked against the publication boundary.
 *
 * `docsAssets()` is an Astro integration that copies the images published
 * pages embed to `/docs-assets/` after the build, so the Markdown versions and
 * `llms-full.txt` can link image bytes on the site.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { AstroIntegration } from "astro";
import type { HastPluginDefinition } from "@cloudflare/nimbus-docs/markdown";
import { DOC_ASSETS_PREFIX, docsSite } from "./docs-source.ts";

const TITLE_REMOVED = "sparkles:docs-title-removed";

export function docsPages(): HastPluginDefinition {
  return {
    name: "sparkles:docs-pages",
    element: {
      filter: ["h1"],
      visit(node, ctx) {
        if (!ctx.fileURL) return;
        if (!docsSite.isPageFile(fileURLToPath(ctx.fileURL))) return;
        if (ctx.data[TITLE_REMOVED]) return;
        ctx.data[TITLE_REMOVED] = true;
        ctx.removeNode(node);
      },
    },
  };
}

export function docsAssets(): AstroIntegration {
  return {
    name: "sparkles:docs-assets",
    hooks: {
      "astro:build:done": ({ dir, logger }) => {
        const out = path.join(fileURLToPath(dir), DOC_ASSETS_PREFIX);
        const images = new Set(docsSite.pages.flatMap((page) => docsSite.preparePage(page).images));
        for (const image of images) {
          // Throws unless the image is in a public asset directory and its
          // copy lands under /docs-assets/.
          const target = docsSite.assetTarget(out, image);
          fs.mkdirSync(path.dirname(target), { recursive: true });
          fs.copyFileSync(image, target);
        }
        logger.info(`Copied ${images.size} embedded images to ${DOC_ASSETS_PREFIX}`);
      },
    },
  };
}
