/**
 * The docs collection's loader. It reads exactly the pages that
 * src/lib/docs-manifest.ts lists from the repository's `docs/` folder and
 * nothing else, so an unlisted or untracked file never reaches the HTML, the
 * search index or the Markdown versions.
 *
 * Each page is rendered by Astro's Markdown entry type, as the `glob()` loader
 * would, from the render form that src/lib/docs-source.ts prepares. The body
 * stored for Nimbus, which writes each page's Markdown version and
 * `llms-full.txt` from it, is the export form. The entry's title is the
 * manifest's, or the first heading of the first source, and its sidebar label
 * is the manifest's.
 */
import fs from "node:fs";
import path from "node:path";
import { diagramCaptionDigest } from "./mermaid-fence.ts";
import {
  CHART_DATA_SOURCES,
  CHART_DEPENDENT_PAGE_IDS,
  invalidateBenchmarkCharts,
} from "./benchmark-charts.ts";
import { fileURLToPath, pathToFileURL } from "node:url";
import type { Loader, LoaderContext } from "astro/loaders";
import { titleFromFile } from "@cloudflare/nimbus-docs/content";
import type { DocPage } from "./docs-manifest.ts";
import { docsSite, expandInlineCharts, type DocsSite, type InlineChartId } from "./docs-source.ts";

type EntryData = Record<string, unknown>;

/**
 * The parts of Astro's loader context that its own `glob()` loader uses to
 * parse and render Markdown, which the public `LoaderContext` type leaves out.
 */
interface MarkdownEntryType {
  getEntryInfo(input: { contents: string; fileUrl: URL }): Promise<{ body: string; data: EntryData }> | { body: string; data: EntryData };
  getRenderFunction?(config: LoaderContext["config"]): Promise<
    (input: { id: string; data: EntryData; body: string; filePath: string; digest: string }) => Promise<
      { html: string; metadata?: { imagePaths?: string[] } } | undefined
    >
  >;
}
type InternalContext = LoaderContext & { entryTypes: Map<string, MarkdownEntryType> };
type InternalStore = LoaderContext["store"] & { addAssetImports(assets: string[], filePath: string): void };

export function docsLoader(
  site: DocsSite = docsSite,
  exportIntro?: (id: string) => string,
  exportInlineChart?: (chartId: InlineChartId, pageId: string) => string | undefined,
): Loader {
  return {
    name: "sparkles-docs",
    async load(context: LoaderContext) {
      const { config, parseData, generateDigest, entryTypes, watcher, logger } = context as InternalContext;
      const store = context.store as InternalStore;
      const root = fileURLToPath(config.root);
      const entryType = entryTypes.get(".md");
      if (!entryType?.getRenderFunction) throw new Error("sparkles-docs: Astro has no Markdown entry type");
      const render = await entryType.getRenderFunction(config);

      const imageOwners = new Map<string, Set<DocPage>>();
      const pageLightPaths = new Map<string, string[]>();
      const watchedLightDirs = new Set<string>();

      function trackLightDependencies(page: DocPage, images: readonly string[]): void {
        for (const prev of pageLightPaths.get(page.id) ?? []) {
          const set = imageOwners.get(prev);
          set?.delete(page);
          if (set?.size === 0) imageOwners.delete(prev);
        }
        const candidates: string[] = [];
        for (const img of images) {
          const candidate = site.lightCandidatePath(img);
          if (!candidate) continue;
          const resolved = path.resolve(candidate);
          candidates.push(resolved);
          let set = imageOwners.get(resolved);
          if (!set) {
            set = new Set<DocPage>();
            imageOwners.set(resolved, set);
          }
          set.add(page);
          if (watcher) {
            const lightDir = path.dirname(resolved);
            if (!watchedLightDirs.has(lightDir)) {
              watchedLightDirs.add(lightDir);
              watcher.add(lightDir);
              watcher.add(path.dirname(lightDir));
            }
          }
        }
        pageLightPaths.set(page.id, candidates);
      }

      async function sync(page: DocPage, force = false): Promise<void> {
        const prepared = site.preparePage(page);
        trackLightDependencies(page, prepared.images);
        const fileUrl = pathToFileURL(prepared.filePath);
        const contents = prepared.frontmatter + prepared.render;
        const exported = exportInlineChart
          ? expandInlineCharts(prepared.export, (chartId) => exportInlineChart(chartId, page.id))
          : prepared.export;
        const markdown = (exportIntro?.(page.id) ?? "") + exported;
        const captions = contents.includes("```mermaid") ? diagramCaptionDigest : undefined;
        const pairedLights = prepared.images
          .map((img) => site.lightCounterpart(img))
          .filter((img): img is string => img !== undefined)
          .sort();
        // Bump when HAST plugin markup changes so Astro's content store
        // re-renders cached entries even when Markdown and assets are unchanged.
        const renderFormat = "themed-shots-v2";
        const digest = generateDigest(
          JSON.stringify([renderFormat, page, contents, markdown, captions, pairedLights]),
        );
        const filePath = path.relative(root, prepared.filePath).split(path.sep).join("/");
        const existing = store.get(page.id);
        if (!force && existing && existing.digest === digest && existing.filePath) {
          if (existing.assetImports?.length) store.addAssetImports(existing.assetImports, existing.filePath);
          return;
        }
        const { body, data: authored } = await entryType!.getEntryInfo({ contents, fileUrl });
        const sidebar = typeof authored.sidebar === "object" && authored.sidebar !== null ? authored.sidebar : {};
        const description = authored.description ?? page.description;
        const withTitle: EntryData = {
          ...authored,
          title: page.title ?? authored.title ?? titleFromFile(prepared.filePath, page.id),
          ...(description !== undefined ? { description } : {}),
          sidebar: { ...sidebar, label: page.label },
        };
        const parsed = await parseData({ id: page.id, data: withTitle, filePath: prepared.filePath });
        const rendered = await render({ id: page.id, data: withTitle, body, filePath: prepared.filePath, digest });
        store.set({
          id: page.id,
          data: parsed,
          body: markdown,
          filePath,
          digest,
          rendered,
          assetImports: rendered?.metadata?.imagePaths,
        });
      }

      const listed = new Set(site.pages.map((page) => page.id));
      for (const id of store.keys()) if (!listed.has(id)) store.delete(id);
      for (const page of site.pages) await sync(page);

      if (!watcher) return;
      // In `astro dev`, re-render a page when one of its Markdown sources,
      // paired light screenshots, or underlying benchmark/inline-chart data
      // dependencies is added, changed, or removed.
      const owners = new Map<string, DocPage>();
      const chartDataFiles = new Set<string>();
      const chartDependentIds = new Set<string>(CHART_DEPENDENT_PAGE_IDS);

      for (const page of site.pages) {
        const joined = page.sources.length > 1;
        for (const source of page.sources) {
          const file = path.resolve(site.docsDir, source);
          owners.set(file, page);
          if (joined) chartDataFiles.add(file);
          watcher.add(file);
        }
      }
      for (const rel of CHART_DATA_SOURCES) {
        const file = path.resolve(site.docsDir, rel);
        chartDataFiles.add(file);
        if (fs.existsSync(file)) watcher.add(file);
      }

      const reloadLightImage = async (changedPath: string): Promise<boolean> => {
        const resolved = path.resolve(changedPath);
        const pages = imageOwners.get(resolved);
        if (!pages || pages.size === 0) return false;
        for (const target of [...pages]) {
          try {
            await sync(target, true);
          } catch (error) {
            logger.error(`Failed to reload ${target.id}: ${(error as Error).message}`);
          }
        }
        logger.info(`Reloaded ${pages.size} page(s) after light image update ${path.basename(resolved)}`);
        return true;
      };

      watcher.on("add", async (added) => {
        await reloadLightImage(added);
      });
      watcher.on("unlink", async (removed) => {
        await reloadLightImage(removed);
      });
      watcher.on("change", async (changed) => {
        const resolved = path.resolve(changed);
        const page = owners.get(resolved);
        const isChartData = chartDataFiles.has(resolved);
        if (!page && !isChartData) {
          await reloadLightImage(resolved);
          return;
        }
        // A joined workload page's heading ids decide where links into its
        // results point, from this page and from any other, so a change to
        // either of its sources maps them again and refreshes every page.
        const joined = Boolean(page && page.sources.length > 1);
        if (joined) site.invalidateAnchors();
        if (joined || isChartData) invalidateBenchmarkCharts();

        const targets: DocPage[] = joined
          ? [...site.pages]
          : isChartData
            ? site.pages.filter((p) => chartDependentIds.has(p.id) || p === page)
            : [page!];
        for (const target of targets) {
          try {
            await sync(target);
          } catch (error) {
            logger.error(`Failed to reload ${target.id}: ${(error as Error).message}`);
          }
        }
        const label = page ? page.id : path.relative(site.docsDir, resolved);
        logger.info(`Reloaded ${joined ? "every page" : `${targets.length} page(s)`} after a change to ${label}`);
      });
    },
  };
}
