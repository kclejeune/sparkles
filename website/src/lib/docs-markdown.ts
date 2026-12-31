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
import { DOC_ASSETS_PREFIX, docsSite, type DocsSite } from "./docs-source.ts";

const TABLE_NUMBER = "sparkles:table-number";
const TABLE_HEADING = "sparkles:table-heading";
const TITLE_REMOVED = "sparkles:docs-title-removed";
const INTRO_CHECKED = "sparkles:docs-intro-checked";
const NON_RESULT_BENCHMARK_PAGES = new Set([
  "benchmarks/comparison",
  "benchmarks/methodology",
  "benchmarks/workloads",
  "benchmarks/reference",
]);

type HastNode = {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
};

function classNames(node: HastNode): string[] {
  const out: string[] = [];
  for (const value of [node.properties?.className, node.properties?.class]) {
    if (Array.isArray(value)) out.push(...value.map(String));
    else if (typeof value === "string") out.push(...value.split(/\s+/).filter(Boolean));
  }
  return out;
}

function findDirectChild(node: HastNode, tagName: string): HastNode | undefined {
  return (node.children ?? []).find((c) => c.type === "element" && c.tagName === tagName);
}

function textContent(node: HastNode): string {
  if (node.type === "text") return node.value ?? "";
  return (node.children ?? []).map(textContent).join("");
}

function normalizeWhitespace(value: string): string {
  return value.trim().replace(/\s+/g, " ");
}

function hasInteractiveOrMediaChild(node: HastNode): boolean {
  for (const child of node.children ?? []) {
    if (child.type === "element") {
      if (child.tagName === "a" || child.tagName === "img") return true;
      if (hasInteractiveOrMediaChild(child)) return true;
    }
  }
  return false;
}

function pageSubtitle(ctx: { data: Record<string, unknown> }): string | undefined {
  const subtitle = (ctx.data.astro as { frontmatter?: { subtitle?: unknown } } | undefined)?.frontmatter?.subtitle;
  return typeof subtitle === "string" && subtitle.trim() ? subtitle : undefined;
}

function tableSubject(table: HastNode, heading: string): string {
  const head = findDirectChild(table, "thead") ?? table;
  const labels = (findDirectChild(head, "tr")?.children ?? [])
    .filter((cell) => cell.tagName === "th" || cell.tagName === "td")
    .map((cell) => textContent(cell).trim());
  const units = new Set(labels.flatMap((label) =>
    label.match(/(?<![\p{L}\p{N}_])(?:ns|[µμu]s|ms|s|min|[KMGT]i?B|[a-z]+\/s)(?![\p{L}\p{N}_])|%/gu) ?? []
  ));
  const subject = heading || labels.slice(0, 2).join(" and ") || "Results";
  return units.size ? `${subject} (${[...units].join(", ")})` : subject;
}

function countTableDimensions(table: HastNode): { rows: number; cols: number } {
  const tbody = findDirectChild(table, "tbody");
  const thead = findDirectChild(table, "thead");
  const bodyRows = tbody
    ? (tbody.children ?? []).filter((c) => c.type === "element" && c.tagName === "tr")
    : (table.children ?? []).filter((c) => c.type === "element" && c.tagName === "tr").slice(1);
  const headerRow = thead
    ? findDirectChild(thead, "tr")
    : findDirectChild(table, "tr");
  const cols = headerRow
    ? (headerRow.children ?? []).filter((c) => c.type === "element" && (c.tagName === "th" || c.tagName === "td")).length
    : 0;
  return { rows: bodyRows.length, cols };
}

/** Whether `filePath` is a benchmark overview or workload results page. */
export function isBenchmarkResultFile(filePath: string): boolean {
  const entry = docsSite.sourceOf(filePath);
  if (!entry) return false;
  const id = entry.page.id;
  return id.startsWith("benchmarks/") && !NON_RESULT_BENCHMARK_PAGES.has(id);
}

export interface BenchmarkTablesOptions {
  /** Minimum data rows required to collapse a table. Default 10. */
  minRows?: number;
  /** Override file matcher (defaults to benchmark result pages in docs-manifest). */
  matchFile?: (filePath: string) => boolean;
}

/**
 * Sätteri HTML plugin that wraps dense Markdown result tables on benchmark
 * pages inside an accessible native `<details>` disclosure. Must run after
 * `tableScroll()` so the inner `.nb-table-scroll` region stays intact when
 * expanded. Markdown exports (`index.md`, `llms-full.txt`) are untouched.
 */
export function benchmarkTables(options: BenchmarkTablesOptions = {}): HastPluginDefinition {
  const minRows = options.minRows ?? 10;
  const matchFile = options.matchFile ?? isBenchmarkResultFile;

  return {
    name: "sparkles:benchmark-tables",
    element: {
      filter: ["h2", "h3", "h4", "h5", "h6", "div"],
      visit(node, ctx) {
        if (!ctx.fileURL) return;
        const filePath = fileURLToPath(ctx.fileURL);
        if (!matchFile(filePath)) return;

        const el = node as HastNode;
        if (el.tagName !== "div") {
          ctx.data[TABLE_HEADING] = textContent(el).trim();
          ctx.data[TABLE_NUMBER] = 0;
          return;
        }
        if (!classNames(el).includes("nb-table-scroll")) return;
        const table = findDirectChild(el, "table");
        if (!table) return;

        const { rows, cols } = countTableDimensions(table);
        if (rows < minRows) return;

        const number = Number(ctx.data[TABLE_NUMBER] ?? 0) + 1;
        ctx.data[TABLE_NUMBER] = number;
        const label = tableSubject(table, String(ctx.data[TABLE_HEADING] ?? ""));
        const subject = number === 1 ? label : `${label} · table ${number}`;
        const rowLabel = rows === 1 ? "1 row" : `${rows} rows`;
        const colLabel = cols === 1 ? "1 column" : `${cols} columns`;

        return {
          type: "element",
          tagName: "details",
          properties: {
            className: ["sp-table-disclosure"],
            dataSpTableRows: String(rows),
          },
          children: [
            {
              type: "element",
              tagName: "summary",
              properties: { className: ["sp-table-disclosure-summary"] },
              children: [
                {
                  type: "element",
                  tagName: "span",
                  properties: { className: ["sp-table-disclosure-label"] },
                  children: [
                    {
                      type: "element",
                      tagName: "span",
                      properties: { className: ["sp-table-disclosure-action-closed"] },
                      children: [{ type: "text", value: "Show" }],
                    },
                    {
                      type: "element",
                      tagName: "span",
                      properties: { className: ["sp-table-disclosure-action-open"] },
                      children: [{ type: "text", value: "Hide" }],
                    },
                    { type: "text", value: ` ${subject} — ${rowLabel}` },
                  ],
                },
                ...(cols > 0
                  ? [
                      {
                        type: "element",
                        tagName: "span",
                        properties: { className: ["sp-table-disclosure-meta"] },
                        children: [{ type: "text", value: colLabel }],
                      },
                    ]
                  : []),
              ],
            },
            {
              type: "element",
              tagName: "div",
              properties: { className: ["sp-table-disclosure-body"] },
              children: [el],
            },
          ],
        } as never;
      },
    },
  };
}

export interface ThemedScreenshotsOptions {
  /** Override the docs site boundary (defaults to the repository's `docsSite`). */
  site?: DocsSite;
}

/**
 * Sätteri HTML plugin that pairs any Markdown `<img>` whose light-mode sibling
 * exists under `<dir>/light/<file>` inside a `<span class="sp-themed-shot">`
 * containing `.sp-shot-light` and `.sp-shot-dark` `<img>` elements.
 *
 * The wrapper carries `role="img"` and `aria-label` (when `alt` is non-empty)
 * while both child `<img>` elements stay decorative (`alt=""`, `aria-hidden="true"`),
 * exposing one accessible image description in both light and dark modes
 * without duplication. Registers the exact decoded light path in Astro's
 * `localImagePaths` so Astro optimizes both assets. Markdown exports
 * (`index.md`, `llms-full.txt`) bypass HAST plugins and stay pure Markdown.
 */
export function themedScreenshots(options: ThemedScreenshotsOptions = {}): HastPluginDefinition {
  const site = options.site ?? docsSite;
  return {
    name: "sparkles:themed-screenshots",
    element: {
      filter: ["img"],
      visit(node, ctx) {
        if (!ctx.fileURL) return;
        const el = node as HastNode;
        const props = el.properties ?? {};
        const rawSrc = typeof props.src === "string" ? props.src : undefined;
        if (!rawSrc) return;

        const existingClasses = classNames(el);
        if (existingClasses.includes("sp-shot-light") || existingClasses.includes("sp-shot-dark")) {
          return;
        }

        const filePath = fileURLToPath(ctx.fileURL);
        const pair = site.pairedLightImage(rawSrc, filePath);
        if (!pair) return;

        const astro = ctx.data.astro as { localImagePaths?: Set<string> } | undefined;
        const decodePath = (value: string): string => {
          try {
            return decodeURI(value);
          } catch {
            return value;
          }
        };
        if (astro?.localImagePaths) {
          if (/[?#]/.test(rawSrc)) {
            astro.localImagePaths.delete(decodePath(rawSrc));
          }
          astro.localImagePaths.add(decodePath(pair.darkSrc));
          astro.localImagePaths.add(decodePath(pair.lightSrc));
        }

        const { src: _src, alt, className: _className, class: _rawClass, ...rest } = props;
        const classAttr = (extra: string) => [...new Set([...existingClasses, extra])].join(" ");
        const primaryAlt = typeof alt === "string" ? alt.trim() : "";
        const wrapperProps: Record<string, unknown> = {
          className: ["sp-themed-shot"],
          ...(primaryAlt ? { role: "img", "aria-label": primaryAlt } : {}),
        };

        return {
          type: "element",
          tagName: "span",
          properties: wrapperProps,
          children: [
            {
              type: "element",
              tagName: "img",
              properties: {
                ...rest,
                src: pair.lightSrc,
                alt: "",
                "aria-hidden": "true",
                class: classAttr("sp-shot-light"),
              },
              children: [],
            },
            {
              type: "element",
              tagName: "img",
              properties: {
                ...rest,
                src: pair.darkSrc,
                alt: "",
                "aria-hidden": "true",
                class: classAttr("sp-shot-dark"),
              },
              children: [],
            },
          ],
        } as never;
      },
    },
  };
}

const MATH_SCROLL_LABEL = "Scrollable math formula";

const MATH_SPACE_UNITS_TO_EM: Record<string, number> = {
  em: 1,
  rem: 1,
  ch: 0.6,
  ex: 0.5,
  px: 1 / 16,
  mu: 1 / 18,
  pt: 1 / 12,
  pc: 1,
  in: 6,
  cm: 96 / 2.54 / 16,
  mm: 96 / 25.4 / 16,
};

function visibleMathText(node: HastNode): string {
  if (node.type === "text") return node.value ?? "";
  if (node.type === "element" && (node.tagName === "annotation" || node.tagName === "annotation-xml")) {
    return "";
  }
  return (node.children ?? []).map(visibleMathText).join("");
}

function parseMathLengthEm(raw: unknown): number {
  if (typeof raw !== "string") return 0;
  const match = /^\s*([+-]?(?:\d+\.?\d*|\.\d+))\s*([a-z%]+)?\s*$/i.exec(raw);
  if (!match) return 0;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value <= 0) return 0;
  const unit = (match[2] ?? "").toLowerCase();
  const scale = MATH_SPACE_UNITS_TO_EM[unit];
  return scale ? value * scale : 0;
}

function mathSpaceEm(node: HastNode): number {
  if (node.type !== "element") return 0;
  if (node.tagName === "annotation" || node.tagName === "annotation-xml") return 0;
  let total = node.tagName === "mspace" ? parseMathLengthEm(node.properties?.width) : 0;
  for (const child of node.children ?? []) {
    total += mathSpaceEm(child);
  }
  return total;
}

function hasMathTag(node: HastNode, tagName: string): boolean {
  for (const child of node.children ?? []) {
    if (child.type !== "element") continue;
    if (child.tagName === tagName) return true;
    if (hasMathTag(child, tagName)) return true;
  }
  return false;
}

export interface MathScrollOptions {
  /** Minimum effective character width (visible code points plus `<mspace>` width) before wrapping an inline `<math>`. Default 20. */
  minChars?: number;
}

/**
 * Sätteri HTML plugin that wraps wide inline `<math>` formulas in a
 * keyboard-accessible `<span class="sp-math-scroll">` scroll container and
 * adds matching keyboard-scroll accessibility attributes to `.nb-math` display
 * math containers. Must run after `math()`.
 *
 * MathML `<math>` elements do not create CSS horizontal scroll containers in
 * WebKit or Firefox, so an HTML wrapper is required for cross-browser mobile
 * containment. Short inline formulas stay untouched native inline MathML,
 * display formulas keep their `.nb-math` wrapper, and table cells keep their
 * `.nb-table-scroll` container. Markdown exports (`index.md`, `llms-full.txt`)
 * bypass HAST plugins and stay pure Markdown.
 */
export function mathScroll(options: MathScrollOptions = {}): HastPluginDefinition {
  const minChars = options.minChars ?? 20;
  return {
    name: "sparkles:math-scroll",
    element: {
      filter: ["div", "math"],
      visit(node, ctx) {
        const el = node as HastNode;
        const classes = classNames(el);

        if (el.tagName === "div") {
          if (!classes.includes("nb-math")) return;
          const props = el.properties ?? {};
          const hasTabIndex = props.tabIndex !== undefined || props.tabindex !== undefined;
          const hasRole = props.role !== undefined;
          const hasLabel = props.ariaLabel !== undefined || props["aria-label"] !== undefined;
          if (hasTabIndex && hasRole && hasLabel) return;
          return {
            ...el,
            properties: {
              ...props,
              ...(hasTabIndex ? {} : { tabIndex: 0 }),
              ...(hasRole ? {} : { role: "group" }),
              ...(hasLabel ? {} : { ariaLabel: MATH_SCROLL_LABEL }),
            },
          } as never;
        }

        if (el.properties?.display === "block" || classes.includes("tml-display")) return;

        let ancestor = ctx.parent(node) as HastNode | undefined;
        while (ancestor) {
          if (ancestor.type === "element") {
            if (ancestor.tagName === "math" || ancestor.tagName === "td" || ancestor.tagName === "th") {
              return;
            }
            const ancestorClasses = classNames(ancestor);
            if (ancestorClasses.includes("sp-math-scroll") || ancestorClasses.includes("nb-math")) {
              return;
            }
          }
          ancestor = ctx.parent(ancestor as never) as HastNode | undefined;
        }

        const visible = visibleMathText(el).replace(/\s+/g, "").trim();
        // Treat 12em (~192px) of explicit <mspace> as 20 character-widths so
        // wide spaced formulas like `$A\hspace{30em}B$` are wrapped too.
        const effectiveChars = [...visible].length + (mathSpaceEm(el) * 20) / 12;
        if (effectiveChars < minChars && !hasMathTag(el, "mtable")) return;

        return {
          type: "element",
          tagName: "span",
          properties: {
            className: ["sp-math-scroll"],
            tabIndex: 0,
            role: "group",
            ariaLabel: MATH_SCROLL_LABEL,
          },
          children: [el],
        } as never;
      },
    },
  };
}

export function docsPages(): HastPluginDefinition {
  return {
    name: "sparkles:docs-pages",
    element: {
      filter: ["h1", "h2", "h3", "h4", "h5", "h6", "p", "ul", "ol", "pre", "blockquote", "table", "div", "hr"],
      visit(node, ctx) {
        if (!ctx.fileURL) return;
        const filePath = fileURLToPath(ctx.fileURL);
        if (!docsSite.isPageFile(filePath)) return;
        const el = node as HastNode;
        if (el.tagName === "h1" && !ctx.data[TITLE_REMOVED]) {
          ctx.data[TITLE_REMOVED] = true;
          ctx.removeNode(node);
          return;
        }
        if (ctx.data[INTRO_CHECKED]) return;
        ctx.data[INTRO_CHECKED] = true;
        if (el.tagName !== "p" || hasInteractiveOrMediaChild(el)) return;
        const subtitle = pageSubtitle(ctx);
        if (!subtitle) return;
        if (normalizeWhitespace(textContent(el)) === normalizeWhitespace(subtitle)) {
          ctx.removeNode(node);
        }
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
