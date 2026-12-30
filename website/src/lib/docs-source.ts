/**
 * The site's documentation is the repository's `docs/` folder. Nothing in
 * `website/` repeats its prose. src/lib/docs-manifest.ts names the public
 * pages, and this module reads them and prepares their Markdown.
 *
 * - Only manifest sources are read. A source must be a regular file inside
 *   `docs/`, and a symbolic link may only resolve to another approved source.
 * - Link and image destinations are found by parsing the Markdown, so code
 *   spans and code blocks are never changed. A link to a public page becomes
 *   its site route (with raw `.md` filename labels replaced by the target
 *   page's title). Public repository references link to GitHub without
 *   importing their contents. Other local Markdown links become plain text.
 * - Local images must live in an approved asset directory. Any other local
 *   image, such as a screenshot under `docs/plans/` or a raw benchmark run,
 *   fails the build before Astro imports it.
 * - A workload keeps its README title and metadata. Its results appear
 *   before the workload method in both the HTML and the Markdown exports.
 *
 * Each page has two forms. The render form keeps relative image paths for
 * Astro and the leading `# Title`, which the HTML plugin removes before heading
 * ids are assigned, so ids match GitHub's. The export form feeds the Markdown
 * versions and `llms-full.txt`. It drops the title, which Nimbus writes from
 * the entry's data, makes same-page `#anchor` links absolute so they still
 * point at their own page inside `llms-full.txt`, and gives images URLs that
 * serve their bytes from the site.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import GithubSlugger from "github-slugger";
import type { Heading, Nodes, Root } from "mdast";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { toString } from "mdast-util-to-string";
import { parse, postprocess, preprocess } from "micromark";
import { gfm } from "micromark-extension-gfm";
import { visit } from "unist-util-visit";
import { DOC_PAGES, PUBLIC_ASSET_DIRS, routeOf, type DocPage } from "./docs-manifest.ts";

/**
 * Static data-plot SVGs in `docs/` that the website replaces with live,
 * theme-aware Nimbus components (`DotPlotChart.astro` and `BenchmarkChart.astro`).
 * GitHub keeps the static SVGs intact while the rendered site omits them.
 */
export type InlineChartId =
  | "synthetic-10.5m-warm"
  | "synthetic-1.05m-warm";

export const REPLACED_PLOT_SVGS: Readonly<Record<string, InlineChartId>> = {
  "benchmarks/synthetic/figures/10.5m-warm.svg": "synthetic-10.5m-warm",
  "benchmarks/synthetic/figures/1.05m-warm.svg": "synthetic-1.05m-warm",
};

const INLINE_CHART_MARKER_RE = /<div data-sp-inline-chart="([a-z0-9.-]+)"><\/div>/g;

/** HTML block marker emitted in place of a replaced static plot SVG. */
export function inlineChartMarker(id: InlineChartId): string {
  return `<div data-sp-inline-chart="${id}"></div>`;
}

/** Expand inline chart markers in Markdown exports (`index.md`, `llms-full.txt`). */
export function expandInlineCharts(
  markdown: string,
  resolve: (id: InlineChartId) => string | undefined,
): string {
  return markdown.replace(INLINE_CHART_MARKER_RE, (whole, id: string) => {
    const replacement = resolve(id as InlineChartId);
    return replacement !== undefined ? replacement.trim() : whole;
  });
}

/** Split a rendered HTML string into raw HTML fragments and inline chart ids. */
export function splitInlineChartHtml(
  html: string,
): Array<{ kind: "html"; html: string } | { kind: "chart"; id: InlineChartId }> {
  const parts: Array<{ kind: "html"; html: string } | { kind: "chart"; id: InlineChartId }> = [];
  let lastIndex = 0;
  for (const match of html.matchAll(INLINE_CHART_MARKER_RE)) {
    const start = match.index ?? 0;
    if (start > lastIndex) {
      parts.push({ kind: "html", html: html.slice(lastIndex, start) });
    }
    parts.push({ kind: "chart", id: match[1] as InlineChartId });
    lastIndex = start + match[0].length;
  }
  if (lastIndex < html.length) {
    parts.push({ kind: "html", html: html.slice(lastIndex) });
  }
  return parts;
}

/** The canonical origin, matching `site` in astro.config.ts. */
export const SITE = "https://sparkles.kclj.io";
/** The repository on GitHub, for links to files the site does not publish. */
export const GITHUB_REPO = "https://github.com/kclejeune/sparkles";
export const GITHUB_BRANCH = "main";
/**
 * Where the build copies the images that published pages embed, so the
 * Markdown versions can link image bytes rather than GitHub's HTML viewer.
 * `docs/images/graph.png` is served at `/docs-assets/images/graph.png`.
 */
export const DOC_ASSETS_PREFIX = "/docs-assets/";

/** The repository root and its `docs/` folder on disk. */
export const REPO_ROOT = fileURLToPath(new URL("../../../", import.meta.url));
export const DOCS_DIR = path.join(REPO_ROOT, "docs");

/** The heading that introduces a workload's results on its joined page. */
export const RESULTS_HEADING = "Results";
const METHOD_HEADING = "Workload method";

/** Jump links above the charts, also included in the Markdown versions. */
export function workloadLinks(pageId: string, resultsId: string, methodId: string) {
  const route = routeOf(pageId);
  return [
    { label: RESULTS_HEADING, href: `${route}#${resultsId}` },
    { label: METHOD_HEADING, href: `${route}#${methodId}` },
    { label: "How comparisons work", href: routeOf("benchmarks/reference") },
    { label: "Run the benchmarks", href: routeOf("benchmarks/methodology") },
  ];
}

function toPosix(p: string): string {
  return p.split(path.sep).join("/");
}

function inside(dir: string, file: string): boolean {
  const relative = path.relative(dir, file);
  return relative !== "" && !relative.startsWith("..") && !path.isAbsolute(relative);
}

const SCHEME = /^[a-z][a-z0-9+.-]*:/i;
const FRONTMATTER = /^---\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/;
// Outbound references only. This list never adds pages or assets to the site.
const REPOSITORY_REFERENCES = new Set([
  "README.md",
  "docs/AUDIT.md",
  "docs/DEVELOPMENT.md",
  "docs/PERFORMANCE-EXPERIMENTS.md",
  "docs/REMOTE-EXECUTORS.md",
  "docs/ROADMAP.md",
  "docs/ROADMAP-DETAILS.md",
  "docs/benchmarks/el-classification/README.md",
  "docs/benchmarks/el-classification/RESULTS.md",
  "docs/benchmarks/reasoning/README.md",
  "docs/benchmarks/reasoning/RESULTS.md",
  "docs/benchmarks/synthetic/RECORDS.md",
  "docs/examples/resource-catalog/README.md",
  "crates/sparkles/resources/entity-representation/v1/README.md",
  "crates/sparkles/resources/evidence/v1/README.md",
  "crates/sparkles/resources/valid-time/v1/README.md",
  "deploy/helm/sparkles/README.md",
  "js/client/README.md",
  "js/engine/README.md",
  "testsuite/entity-representation/v1/README.md",
  "testsuite/memory/acceptance/README.md",
  "testsuite/memory/agent-memory/README.md",
  "ui/README.md",
  "vendor/spargebra/PATCHED.md",
]);

function repositoryReference(repoPath: string): boolean {
  return REPOSITORY_REFERENCES.has(repoPath)
    || repoPath.startsWith("docs/specs/")
    || /^docs\/benchmarks\/[^/]+\/(runs|records)\//.test(repoPath);
}

const RAW_MD_LABEL = /^(?:(?:\.\.?\/)*[A-Za-z0-9._-]+\/)*[A-Za-z0-9._-]+\.md$/i;

/**
 * Whether a link's visible text is just a raw `.md` filename or relative `.md`
 * path (optionally wrapped in a single pair of backticks), rather than
 * descriptive prose.
 */
export function isRawMarkdownFilenameLabel(label: string): boolean {
  const trimmed = label.trim();
  const inner =
    trimmed.startsWith("`") && trimmed.endsWith("`") && trimmed.length > 2
      ? trimmed.slice(1, -1).trim()
      : trimmed;
  return RAW_MD_LABEL.test(inner);
}

/** Clean human-readable label for a published page when replacing a raw `.md` filename. */
function pageLinkLabel(page: DocPage): string {
  return page.title ?? page.label;
}

const NUMERIC_AMOUNT_RE = /^[-+]?\d+(?:,\d{3})*(?:\.\d+)?/;

function isBalancedDelimiters(text: string): boolean {
  const stack: { open: "(" | "{" | null; bars: number }[] = [{ open: null, bars: 0 }];
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "(" || ch === "{") {
      stack.push({ open: ch, bars: 0 });
    } else if (ch === ")" || ch === "}") {
      const top = stack.pop();
      const expected = ch === ")" ? "(" : "{";
      if (!top || top.open !== expected || top.bars % 2 !== 0) return false;
    } else if (ch === "|") {
      const prev = text[i - 1] ?? "";
      const next = text[i + 1] ?? "";
      if (/\s/.test(prev) && /\s/.test(next)) return false;
      stack[stack.length - 1]!.bars += 1;
    }
  }
  return stack.length === 1 && stack[0]!.bars % 2 === 0;
}

const MATH_FUNCTION_WORDS = new Set([
  "sin", "cos", "tan", "cot", "sec", "csc",
  "log", "ln", "exp", "min", "max", "mod",
  "sup", "inf", "lim", "det", "dim", "ker",
  "deg", "gcd", "lcm", "arg",
]);

function isNumericInlineMathContent(content: string): boolean {
  if (!isBalancedDelimiters(content)) return false;
  if (content.includes("**") || content.includes("`")) return false;
  const stripped = content
    .replace(/\\(?:text|textrm|textbf|textit|mathsf|mathtt|mathrm|operatorname)\{[^{}]*\}/g, " + ")
    .replace(/\\[A-Za-z]+/g, " + ");
  const withoutMathFunctions = stripped.replace(/[A-Za-z]+/g, (word) =>
    MATH_FUNCTION_WORDS.has(word) ? "" : word,
  );
  const withMathFunctionMarkers = stripped.replace(/[A-Za-z]+/g, (word) =>
    MATH_FUNCTION_WORDS.has(word) ? " + " : word,
  );
  if (/[A-Za-z]{2,}\s+[A-Za-z]{2,}/.test(withoutMathFunctions)) return false;
  if (/\d\s+[A-Za-z]{3,}/.test(withMathFunctionMarkers)) return false;
  if (/[*+/=<>-]\s*$/.test(content)) return false;
  return true;
}

/** Find the next unescaped single `$` (not part of `$$`) at or after `from`. */
function findClosingSingleDollar(text: string, from: number): number {
  for (let i = from; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "$") {
      if (text[i + 1] === "$") {
        i++;
        continue;
      }
      return i;
    }
  }
  return -1;
}

/** Find the next unescaped `$$` at or after `from`. */
function findClosingDoubleDollar(text: string, from: number): number {
  for (let i = from; i < text.length - 1; i++) {
    const ch = text[i]!;
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "$" && text[i + 1] === "$") return i;
  }
  return -1;
}

/** Find a closing backtick run of exact length `tickLen` at or after `from`. */
function findClosingBackticks(text: string, from: number, tickLen: number): number {
  let i = from;
  while (i < text.length) {
    const idx = text.indexOf("`", i);
    if (idx === -1) return -1;
    let end = idx;
    while (end < text.length && text[end] === "`") end++;
    if (end - idx === tickLen) return idx;
    i = end;
  }
  return -1;
}

function escapeCurrencyInParagraph(text: string): string {
  if (!text.includes("$")) return text;
  let out = "";
  let pos = 0;
  while (pos < text.length) {
    const ch = text[pos]!;
    if (ch === "\\" && pos + 1 < text.length) {
      out += text.slice(pos, pos + 2);
      pos += 2;
      continue;
    }
    if (ch === "`") {
      let runEnd = pos;
      while (runEnd < text.length && text[runEnd] === "`") runEnd++;
      const tickLen = runEnd - pos;
      const close = findClosingBackticks(text, runEnd, tickLen);
      if (close === -1) {
        out += text.slice(pos, runEnd);
        pos = runEnd;
      } else {
        out += text.slice(pos, close + tickLen);
        pos = close + tickLen;
      }
      continue;
    }
    if (ch === "$") {
      if (text[pos + 1] === "$") {
        const close = findClosingDoubleDollar(text, pos + 2);
        if (close === -1) {
          out += "$$";
          pos += 2;
        } else {
          out += text.slice(pos, close + 2);
          pos = close + 2;
        }
        continue;
      }
      const after = text.slice(pos + 1);
      const amountMatch = NUMERIC_AMOUNT_RE.exec(after);
      const close = findClosingSingleDollar(text, pos + 1);
      const validBoundary =
        close !== -1 &&
        close > pos + 1 &&
        !/\s/.test(text[pos + 1]!) &&
        !/\s/.test(text[close - 1]!) &&
        !/^\d|^[+-]\d/.test(text.slice(close + 1, close + 3));
      if (amountMatch) {
        if (validBoundary && isNumericInlineMathContent(text.slice(pos + 1, close))) {
          out += text.slice(pos, close + 1);
          pos = close + 1;
        } else {
          out += "\\$";
          pos += 1;
        }
        continue;
      }
      if (validBoundary) {
        out += text.slice(pos, close + 1);
        pos = close + 1;
        continue;
      }
      out += "$";
      pos += 1;
      continue;
    }
    out += ch;
    pos += 1;
  }
  return out;
}

/**
 * Escape literal USD currency amounts outside fenced code blocks (including
 * blockquoted fences), standalone display-math blocks, and inline code spans
 * (including multiline spans) so single-dollar TeX math parsing
 * (`features: { math: true }`) never turns paired prices like `($0.0032)` and
 * `($0.0029)` or `$12 and $15` into a formula. Only used for `mode === "render"`;
 * Markdown exports keep the original text.
 */
export function escapeCurrencyDollars(markdown: string): string {
  if (!markdown.includes("$")) return markdown;
  const lines = markdown.split("\n");
  const out: string[] = [];
  let fence: { char: string; len: number; bqDepth: number } | null = null;
  let displayMathBqDepth: number | null = null;
  let paragraph: string[] = [];
  let paragraphBqDepth: number | null = null;

  const flushParagraph = () => {
    if (paragraph.length === 0) return;
    out.push(escapeCurrencyInParagraph(paragraph.join("\n")));
    paragraph = [];
    paragraphBqDepth = null;
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const bqPrefix = /^((?:[ \t]{0,3}>[ \t]?)*)/.exec(line)![1]!;
    const bqDepth = (bqPrefix.match(/>/g) ?? []).length;
    const rest = line.slice(bqPrefix.length);

    if (fence) {
      if (bqDepth < fence.bqDepth) {
        fence = null;
      } else {
        out.push(line);
        const closeMatch = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*$/.exec(rest);
        if (
          bqDepth === fence.bqDepth &&
          closeMatch &&
          closeMatch[1]![0] === fence.char &&
          closeMatch[1]!.length >= fence.len
        ) {
          fence = null;
        }
        continue;
      }
    }

    if (displayMathBqDepth !== null) {
      if (bqDepth < displayMathBqDepth) {
        displayMathBqDepth = null;
      } else {
        out.push(line);
        if (bqDepth === displayMathBqDepth && /^[ \t]{0,3}\$\$[ \t]*$/.test(rest)) {
          displayMathBqDepth = null;
        }
        continue;
      }
    }

    const fenceMatch = /^[ \t]{0,3}(`{3,}|~{3,})(.*)$/.exec(rest);
    if (fenceMatch && !(fenceMatch[1]![0] === "`" && fenceMatch[2]!.includes("`"))) {
      flushParagraph();
      fence = { char: fenceMatch[1]![0]!, len: fenceMatch[1]!.length, bqDepth };
      out.push(line);
      continue;
    }

    if (/^[ \t]{0,3}\$\$[ \t]*$/.test(rest)) {
      flushParagraph();
      displayMathBqDepth = bqDepth;
      out.push(line);
      continue;
    }

    if (rest.trim() === "") {
      flushParagraph();
      out.push(line);
      continue;
    }

    if (paragraphBqDepth !== null && paragraphBqDepth !== bqDepth) {
      flushParagraph();
    }
    paragraphBqDepth = bqDepth;
    paragraph.push(line);
  }
  flushParagraph();
  return out.join("\n");
}

/** Split a file into its YAML frontmatter block (with delimiters) and its Markdown. */
export function splitFrontmatter(source: string): { frontmatter: string; markdown: string } {
  const match = FRONTMATTER.exec(source);
  return match ? { frontmatter: match[0], markdown: source.slice(match[0].length) } : { frontmatter: "", markdown: source };
}

/** Remove Markdown backslash escapes from a destination as written. */
function unescapeDestination(raw: string): string {
  return raw.replace(/\\([!-/:-@[-`{-~])/g, "$1");
}

/** A reference label as CommonMark matches it, equal to mdast's `identifier`. */
function normalizeLabel(label: string): string {
  return label
    .replace(/[\t\n\r ]+/g, " ")
    .replace(/^ | $/g, "")
    .toLowerCase()
    .toUpperCase()
    .toLowerCase();
}

/** A destination written so that any URL or path parses back unchanged. */
function formatDestination(url: string): string {
  return url === "" || /[\s<>()\\]/.test(url) ? `<${url.replace(/[<>\\]/g, "\\$&")}>` : url;
}

function formatTitle(title: string | null | undefined): string {
  return title ? ` "${title.replace(/["\\]/g, "\\$&")}"` : "";
}

/** A destination or raw HTML span found in a Markdown source. */
interface Span {
  start: number;
  end: number;
}
/**
 * One inline or reference-style link or image found in Markdown, with the
 * spans needed to rewrite its destination, humanize its label, or unwrap it.
 */
type LinkItem =
  | {
      kind: "link" | "image";
      span: Span;
      labelTextSpan?: Span;
      labelEnd: number;
      resource: true;
      destinationSpan?: Span;
    }
  | {
      kind: "link" | "image";
      span: Span;
      labelTextSpan?: Span;
      labelEnd: number;
      resource: false;
      referenceEnd: number;
      referenceLabel: string;
    };
interface Definition {
  url: string;
  title: string | null | undefined;
}
interface HeadingInfo extends Span {
  depth: number;
  setext: boolean;
  text: string;
}
interface Scan {
  items: LinkItem[];
  /** Definitions by label. The first definition of a label wins, as in CommonMark. */
  definitions: Map<string, Definition>;
  /** The spans of the definitions themselves. */
  definitionSpans: Span[];
  html: Span[];
  headings: HeadingInfo[];
  firstNodeIsH1: HeadingInfo | undefined;
}

function scanMarkdown(markdown: string): Scan {
  const events = postprocess(parse({ extensions: [gfm()] }).document().write(preprocess()(markdown, undefined, true)));
  const items: LinkItem[] = [];
  const definitionSpans: Span[] = [];
  const html: Span[] = [];
  interface Frame {
    kind: "link" | "image";
    start: number;
    text?: string;
    labelTextSpan?: Span;
    labelEnd?: number;
    resource: boolean;
    destinationSpan?: Span;
    reference?: Span;
    referenceLabel?: string;
  }
  const stack: Frame[] = [];
  for (const [kind, token] of events) {
    const type = token.type as string;
    const span = { start: token.start.offset, end: token.end.offset };
    if (type === "link" || type === "image") {
      if (kind === "enter") {
        stack.push({ kind: type, start: span.start, resource: false });
        continue;
      }
      const frame = stack.pop();
      if (frame && frame.labelEnd !== undefined) {
        const linkSpan: Span = { start: frame.start, end: span.end };
        if (frame.resource) {
          items.push({
            kind: frame.kind,
            span: linkSpan,
            labelTextSpan: frame.labelTextSpan,
            labelEnd: frame.labelEnd,
            resource: true,
            destinationSpan: frame.destinationSpan,
          });
        } else {
          items.push({
            kind: frame.kind,
            span: linkSpan,
            labelTextSpan: frame.labelTextSpan,
            labelEnd: frame.labelEnd,
            resource: false,
            referenceEnd: frame.reference?.end ?? frame.labelEnd,
            referenceLabel: normalizeLabel(frame.referenceLabel ?? frame.text ?? ""),
          });
        }
      }
      continue;
    }
    if (kind !== "enter") continue;
    const frame = stack.at(-1);
    if (frame && type === "resourceDestinationString") {
      frame.destinationSpan = span;
    } else if (frame && type === "labelText" && frame.labelTextSpan === undefined) {
      frame.labelTextSpan = span;
      frame.text = markdown.slice(span.start, span.end);
    } else if (frame && type === "label") {
      frame.labelEnd = span.end;
    } else if (frame && type === "resource") {
      frame.resource = true;
    } else if (frame && type === "reference") {
      frame.reference = span;
    } else if (frame && type === "referenceString") {
      frame.referenceLabel = markdown.slice(span.start, span.end);
    } else if (type === "definition") {
      definitionSpans.push(span);
    } else if (type === "htmlFlow" || type === "htmlText") {
      html.push(span);
    }
  }

  const tree: Root = fromMarkdown(markdown, { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] });
  const headings: HeadingInfo[] = [];
  const definitions = new Map<string, Definition>();
  visit(tree, (node: Nodes) => {
    if (node.type === "heading") {
      const h = node as Heading;
      const start = h.position?.start.offset ?? 0;
      const end = h.position?.end.offset ?? start;
      const text = markdown.slice(start, end);
      headings.push({ start, end, depth: h.depth, setext: !/^[ \t]*#/.test(text), text: toString(h) });
    } else if (node.type === "definition") {
      const label = normalizeLabel(node.label ?? node.identifier);
      if (!definitions.has(label)) definitions.set(label, { url: node.url, title: node.title });
    }
  });
  const first = tree.children[0];
  const firstNodeIsH1 =
    first?.type === "heading" && first.depth === 1 ? headings.find((h) => h.start === first.position?.start.offset) : undefined;
  return { items, definitions, definitionSpans, html, headings, firstNodeIsH1 };
}

/** How a page's Markdown is being prepared. */
export type Mode = "render" | "export";

/** Thrown when a page would publish a file outside the publication boundary. */
export class PublicationBoundaryError extends Error {
  override name = "PublicationBoundaryError";
}

/** A page's prepared Markdown. */
export interface PreparedPage {
  page: DocPage;
  /** Absolute path of the first source, which locates relative images. */
  filePath: string;
  /** Frontmatter of the first source, delimiters included. */
  frontmatter: string;
  /** Markdown for the HTML render: the title heading stays, images stay relative. */
  render: string;
  /** Markdown for the Markdown versions and `llms-full.txt`. */
  export: string;
  /** Absolute paths of the local images the page embeds. */
  images: string[];
}

export interface DocsSiteOptions {
  repoRoot?: string;
  docsDir?: string;
  pages?: readonly DocPage[];
  assetDirs?: readonly string[];
}

/**
 * The publication boundary and link resolution for one `docs/` folder. The
 * default instance reads the repository's own folder, and tests build one
 * over a fixture folder.
 */
export function createDocsSite(options: DocsSiteOptions = {}) {
  const repoRoot = path.resolve(options.repoRoot ?? REPO_ROOT);
  const docsDir = path.resolve(options.docsDir ?? DOCS_DIR);
  const pages = options.pages ?? DOC_PAGES;
  const assetDirs = options.assetDirs ?? PUBLIC_ASSET_DIRS;

  /** Manifest sources by their path relative to `docs/`. */
  const bySource = new Map<string, { page: DocPage; part: number }>();
  for (const page of pages) page.sources.forEach((source, part) => bySource.set(source, { page, part }));

  let realDocsDir: string | undefined;
  const docsReal = () => (realDocsDir ??= fs.realpathSync(docsDir));

  /**
   * The absolute path of an approved source after checking it. It must be a
   * regular file inside `docs/`, and a symbolic link may only resolve to
   * another approved source.
   */
  function approvedSource(source: string): string {
    const file = path.join(docsDir, source);
    let real: string;
    try {
      real = fs.realpathSync(file);
    } catch {
      throw new PublicationBoundaryError(`docs-manifest lists ${source}, which does not exist in ${docsDir}`);
    }
    if (!fs.statSync(real).isFile()) throw new PublicationBoundaryError(`docs-manifest lists ${source}, which is not a file`);
    if (real !== path.join(docsReal(), source)) {
      const target = inside(docsReal(), real) ? toPosix(path.relative(docsReal(), real)) : undefined;
      if (target === undefined || !bySource.has(target)) {
        throw new PublicationBoundaryError(
          `docs/${source} is a symbolic link to ${real}, which is not an approved source in src/lib/docs-manifest.ts`,
        );
      }
    }
    return file;
  }

  function sourceOf(file: string): { page: DocPage; part: number } | undefined {
    if (!inside(docsDir, file)) return undefined;
    return bySource.get(toPosix(path.relative(docsDir, file)));
  }

  /**
   * The real paths of the asset directories that exist. Each must resolve to
   * its declared place inside `docs/`, so a symbolic link on the directory or
   * one of its parents cannot widen the boundary.
   */
  function assetRoots(): string[] {
    const roots: string[] = [];
    for (const dir of assetDirs) {
      const declared = path.join(docsReal(), dir);
      let real: string;
      try {
        real = fs.realpathSync(path.join(docsDir, dir));
      } catch {
        continue;
      }
      if (real !== declared || !inside(docsReal(), real)) {
        throw new PublicationBoundaryError(
          `docs/${dir} resolves to ${real}, not to docs/${dir}. A public asset directory may not be or sit under a symbolic link.`,
        );
      }
      roots.push(real);
    }
    return roots;
  }

  /** The path of a checked image under `docs/` and under `/docs-assets/`. */
  function assetPath(real: string): string {
    if (!assetRoots().some((root) => inside(root, real))) {
      throw new PublicationBoundaryError(`${real} is outside the public asset directories`);
    }
    return toPosix(path.relative(docsReal(), real));
  }

  /**
   * Where the build copies a checked image inside `out`, the built
   * `/docs-assets/` directory. The destination must stay strictly under `out`.
   */
  function assetTarget(out: string, real: string): string {
    const root = path.resolve(out);
    const target = path.resolve(root, assetPath(real));
    if (!inside(root, target)) {
      throw new PublicationBoundaryError(`copying ${real} would write ${target}, outside ${root}`);
    }
    return target;
  }

  interface WorkloadAnchors {
    resultsId: string;
    methodId: string;
    map: Map<string, string>;
    resultHeadings: Map<number, string>;
  }
  const anchorMaps = new Map<string, WorkloadAnchors>();

  /**
   * Preserve published fragments by assigning ids in the original order.
   * The README headings keep their unsuffixed ids, even when the report now
   * comes first. Astro skips explicitly named headings in its slugger, so we
   * pin the report ids and the new method heading only in the render form.
   */
  function anchors(page: DocPage): WorkloadAnchors {
    const cached = anchorMaps.get(page.id);
    if (cached) return cached;
    const [first, second] = page.sources;
    const slugger = new GithubSlugger();
    const methodology = scanMarkdown(splitFrontmatter(fs.readFileSync(approvedSource(first), "utf8")).markdown).headings;
    const title = methodology.find((h) => h.depth === 1);
    for (const h of methodology) if (h !== title) slugger.slug(h.text);
    const resultsId = slugger.slug(RESULTS_HEADING);
    const map = new Map<string, string>();
    const resultHeadings = new Map<number, string>();
    if (second !== undefined) {
      const standalone = new GithubSlugger();
      const results = scanMarkdown(splitFrontmatter(fs.readFileSync(approvedSource(second), "utf8")).markdown).headings;
      const resultsTitle = results.find((h) => h.depth === 1);
      for (const h of results) {
        const own = standalone.slug(h.text);
        const id = h === resultsTitle ? resultsId : slugger.slug(h.text);
        map.set(own, id);
        resultHeadings.set(h.start, id);
      }
    }
    const result = { resultsId, methodId: slugger.slug(METHOD_HEADING), map, resultHeadings };
    anchorMaps.set(page.id, result);
    return result;
  }

  /**
   * The fragment a link into `part` of `page` should carry on the site. The
   * map is keyed by heading ids as GitHub writes them, so a percent-encoded
   * fragment such as `r%C3%A9sum%C3%A9` is decoded before the lookup.
   */
  function siteFragment(page: DocPage, part: number, fragment: string): string {
    if (part === 0) return !fragment && page.sources.length > 1 ? anchors(page).methodId : fragment;
    const { resultsId, map } = anchors(page);
    if (fragment === "") return resultsId;
    let id = fragment;
    try {
      id = decodeURIComponent(fragment);
    } catch {
      // Look the fragment up as written.
    }
    const mapped = map.get(id);
    return mapped === undefined ? fragment : encodeURIComponent(mapped);
  }

  type LinkResolution =
    | { kind: "keep"; url: string }
    | { kind: "internal"; url: string; page: DocPage; part: number }
    | { kind: "github"; url: string }
    | { kind: "unwrap" };

  /**
   * Classify one link written in `fromFile` (an absolute path inside `docs/`).
   * A relative link to a public page becomes its site route, a relative link
   * to an approved repository reference or a non-Markdown file goes to GitHub,
   * unpublished Markdown and private working notes lose their links,
   * and every other link is returned unchanged. In export mode a same-page
   * `#anchor` becomes `/route/#anchor`, which Nimbus makes absolute.
   */
  function classifyLink(href: string, fromFile: string, mode: Mode = "render"): LinkResolution {
    const from = sourceOf(fromFile);
    if (href.startsWith("#")) {
      if (!from) return { kind: "keep", url: href };
      const fragment = siteFragment(from.page, from.part, href.slice(1));
      return {
        kind: "keep",
        url: mode === "export" ? `${routeOf(from.page.id)}#${fragment}` : `#${fragment}`,
      };
    }
    if (!href || SCHEME.test(href) || href.startsWith("/")) return { kind: "keep", url: href };
    const match = /^([^?#]*)([?#].*)?$/.exec(href);
    const pathname = match?.[1] ?? href;
    const suffix = match?.[2] ?? "";
    if (pathname === "") return { kind: "keep", url: href };
    let decoded = pathname;
    try {
      decoded = decodeURI(pathname);
    } catch {
      // Keep the link as written.
    }
    let target = path.resolve(path.dirname(fromFile), decoded);
    if (!inside(repoRoot, target)) return { kind: "keep", url: href };

    let isDir = false;
    try {
      isDir = fs.statSync(target).isDirectory();
    } catch {
      // Missing local targets are still classified by path below.
    }
    if (isDir && sourceOf(path.join(target, "README.md"))) {
      target = path.join(target, "README.md");
      isDir = false;
    }

    const to = sourceOf(target);
    if (to) {
      const hash = suffix.indexOf("#");
      const fragment = siteFragment(to.page, to.part, hash === -1 ? "" : suffix.slice(hash + 1));
      return {
        kind: "internal",
        url: `${routeOf(to.page.id)}${fragment ? `#${fragment}` : ""}`,
        page: to.page,
        part: to.part,
      };
    }

    const repoPath = toPosix(path.relative(repoRoot, target));
    if (repoPath === "docs/plans" || repoPath.startsWith("docs/plans/")) {
      return { kind: "unwrap" };
    }
    if (!isDir && /\.md$/i.test(target) && !repositoryReference(repoPath)) {
      return { kind: "unwrap" };
    }

    const kind = isDir ? "tree" : "blob";
    return {
      kind: "github",
      url: `${GITHUB_REPO}/${kind}/${GITHUB_BRANCH}/${repoPath.split("/").map(encodeURIComponent).join("/")}${suffix}`,
    };
  }

  /**
   * Rewrite one link written in `fromFile` (an absolute path inside `docs/`).
   * Returns `null` for a link that should unwrap to plain text.
   */
  function resolveLink(href: string, fromFile: string, mode: Mode = "render"): string | null {
    const res = classifyLink(href, fromFile, mode);
    return res.kind === "unwrap" ? null : res.url;
  }

  /**
   * Check a local image against the publication boundary and return its
   * absolute path, or `undefined` for a remote image.
   */
  function localImage(src: string, fromFile: string): string | undefined {
    if (SCHEME.test(src) || src.startsWith("//")) return undefined;
    const where = `docs/${toPosix(path.relative(docsDir, fromFile))}`;
    if (src.startsWith("/")) {
      throw new PublicationBoundaryError(`${where} embeds ${src}. Use a path relative to the page.`);
    }
    let decoded = src.replace(/[?#].*$/, "");
    try {
      decoded = decodeURI(decoded);
    } catch {
      // Keep the path as written.
    }
    const target = path.resolve(path.dirname(fromFile), decoded);
    let real: string;
    try {
      real = fs.realpathSync(target);
    } catch {
      throw new PublicationBoundaryError(`${where} embeds ${src}, which does not exist`);
    }
    if (!assetRoots().some((root) => inside(root, real))) {
      throw new PublicationBoundaryError(
        `${where} embeds ${src}, outside the public asset directories (${assetDirs.map((d) => `docs/${d}/`).join(", ")}). ` +
          "Move the image there or remove it, since every embedded image is published.",
      );
    }
    return real;
  }

  /**
   * The expected light-mode sibling path for a primary `.png` asset inside a
   * public asset directory, or `undefined` for non-PNG files or files already
   * inside a `light/` directory.
   */
  function lightCandidatePath(primaryReal: string): string | undefined {
    if (path.extname(primaryReal).toLowerCase() !== ".png") return undefined;
    if (path.basename(path.dirname(primaryReal)) === "light") return undefined;
    return path.join(path.dirname(primaryReal), "light", path.basename(primaryReal));
  }

  /**
   * Resolve the paired light-mode screenshot for a checked primary `.png`
   * asset, if `<dir>/light/<file>` exists. Throws `PublicationBoundaryError`
   * when a file or symlink exists at the sibling path but escapes the public
   * asset directories.
   */
  function lightCounterpart(primaryReal: string): string | undefined {
    const candidate = lightCandidatePath(primaryReal);
    if (!candidate) return undefined;
    try {
      fs.lstatSync(candidate);
    } catch {
      return undefined;
    }
    let real: string;
    try {
      real = fs.realpathSync(candidate);
    } catch {
      throw new PublicationBoundaryError(
        `${candidate} is a broken symbolic link in a public asset directory`,
      );
    }
    if (!fs.statSync(real).isFile() || !assetRoots().some((root) => inside(root, real))) {
      throw new PublicationBoundaryError(
        `${candidate} resolves to ${real}, outside the public asset directories (${assetDirs.map((d) => `docs/${d}/`).join(", ")})`,
      );
    }
    if (path.extname(real).toLowerCase() !== ".png") {
      throw new PublicationBoundaryError(
        `${candidate} resolves to ${real}, which is not a .png screenshot`,
      );
    }
    return real;
  }

  /**
   * Resolve a Markdown `<img>` `src` written in `fromFile` to its canonical
   * dark primary and paired light-mode sibling (`<dir>/light/<file>`) when
   * both live inside the public asset directories and the light sibling exists
   * on disk. Both emitted URLs are derived from the validated canonical paths
   * (with no query/fragment suffix) so aliased, symlinked, or suffixed
   * primaries resolve cleanly through Astro's asset import pipeline.
   */
  function pairedLightImage(
    src: string,
    fromFile: string,
  ): { darkSrc: string; lightSrc: string; lightReal: string } | undefined {
    if (!src || SCHEME.test(src) || src.startsWith("//") || src.startsWith("/")) return undefined;
    const match = /^([^?#]*)([?#].*)?$/.exec(src);
    const pathname = match?.[1] ?? src;
    if (!pathname) return undefined;
    let decoded = pathname;
    try {
      decoded = decodeURI(pathname);
    } catch {
      // Keep the path as written.
    }
    if (path.posix.basename(path.posix.dirname(decoded)) === "light") return undefined;
    const primaryTarget = path.resolve(path.dirname(fromFile), decoded);
    let primaryReal: string;
    try {
      primaryReal = fs.realpathSync(primaryTarget);
    } catch {
      return undefined;
    }
    if (!fs.statSync(primaryReal).isFile() || !assetRoots().some((root) => inside(root, primaryReal))) {
      return undefined;
    }
    const lightReal = lightCounterpart(primaryReal);
    if (!lightReal) return undefined;
    let fromDir: string;
    try {
      fromDir = fs.realpathSync(path.dirname(fromFile));
    } catch {
      fromDir = path.dirname(fromFile);
    }
    const relativeEncoded = (target: string) =>
      toPosix(path.relative(fromDir, target)).split("/").map(encodeURIComponent).join("/");
    return {
      darkSrc: relativeEncoded(primaryReal),
      lightSrc: relativeEncoded(lightReal),
      lightReal,
    };
  }

  /** The URL an export uses for a checked local image: a copy the build serves. */
  function exportImageUrl(real: string): string {
    return `${SITE}${DOC_ASSETS_PREFIX}${assetPath(real).split("/").map(encodeURIComponent).join("/")}`;
  }

  interface Edit extends Span {
    text: string;
  }

  /**
   * Prepare one source of a page. A joined section nests its headings
   * one level deeper and replaces its title with a section introduction.
   *
   * Reference-style links and images become inline ones with their
   * definition's destination and title, and the definitions are removed.
   * Each source's references therefore keep their own targets when a
   * workload's two sources are joined and when `llms-full.txt` concatenates
   * pages, and Astro sees every local image as an inline image it imports.
   */
  function preparePart(
    markdown: string, file: string, mode: Mode, images: Set<string>,
    section?: { intro: string; kind: "method" } | { intro: string; kind: "report"; resultHeadings: Map<number, string> },
  ): string {
    const scan = scanMarkdown(markdown);
    const edits: Edit[] = [];
    const removed: Span[] = [];

    const replacedPlotChart = (src: string): InlineChartId | undefined => {
      const real = localImage(src, file);
      if (real === undefined) return undefined;
      return REPLACED_PLOT_SVGS[assetPath(real)];
    };

    const image = (src: string): string => {
      const real = localImage(src, file);
      if (real === undefined) return src;
      images.add(real);
      return mode === "export" ? exportImageUrl(real) : src;
    };

    const title = scan.firstNodeIsH1;
    if (section) {
      for (const h of scan.headings) {
        if (h.setext) {
          throw new Error(`${file}: setext headings cannot be joined into a workload page; use # headings`);
        }
        if (h === title) continue;
        if (h.depth < 6) edits.push({ start: h.start, end: h.start, text: "#" });
        const id = section.kind === "report" && section.resultHeadings.get(h.start);
        if (mode === "render" && id) {
          edits.push({ start: h.end, end: h.end, text: ` {#${id}}` });
        }
      }
      if (!title) {
        edits.push({ start: 0, end: 0, text: `${section.intro}\n\n` });
      } else if (mode === "render" && section.kind === "method") {
        // Keep the README title for the layout and insert the report below it.
        edits.push({ start: title.end, end: title.end, text: `\n\n${section.intro}` });
      } else {
        removed.push(title);
        edits.push({ start: title.start, end: title.end, text: section.intro });
      }
    } else if (mode === "export" && title) {
      let end = title.end;
      while (markdown[end] === "\n" || markdown[end] === "\r") end++;
      removed.push({ start: title.start, end });
      edits.push({ start: title.start, end, text: "" });
    }

    for (const item of scan.items) {
      if (item.kind === "image") {
        if (item.resource) {
          if (!item.destinationSpan) continue;
          const dest = unescapeDestination(markdown.slice(item.destinationSpan.start, item.destinationSpan.end));
          const inlineId = replacedPlotChart(dest);
          if (inlineId) {
            removed.push(item.span);
            edits.push({ start: item.span.start, end: item.span.end, text: inlineChartMarker(inlineId) });
            continue;
          }
          const next = image(dest);
          if (next !== dest) edits.push({ start: item.destinationSpan.start, end: item.destinationSpan.end, text: next });
        } else {
          const definition = scan.definitions.get(item.referenceLabel);
          if (!definition) continue;
          const inlineId = replacedPlotChart(definition.url);
          if (inlineId) {
            removed.push(item.span);
            edits.push({ start: item.span.start, end: item.span.end, text: inlineChartMarker(inlineId) });
            continue;
          }
          const next = image(definition.url);
          edits.push({
            start: item.labelEnd,
            end: item.referenceEnd,
            text: `(${formatDestination(next)}${formatTitle(definition.title)})`,
          });
        }
        continue;
      }

      let url: string;
      let title: string | null | undefined;
      if (item.resource) {
        url = item.destinationSpan
          ? unescapeDestination(markdown.slice(item.destinationSpan.start, item.destinationSpan.end))
          : "";
      } else {
        const definition = scan.definitions.get(item.referenceLabel);
        if (!definition) continue;
        url = definition.url;
        title = definition.title;
      }

      const res = classifyLink(url, file, mode);
      if (res.kind === "unwrap") {
        if (item.labelTextSpan) {
          if (item.span.start < item.labelTextSpan.start) {
            edits.push({ start: item.span.start, end: item.labelTextSpan.start, text: "" });
          }
          if (item.labelTextSpan.end < item.span.end) {
            edits.push({ start: item.labelTextSpan.end, end: item.span.end, text: "" });
          }
        } else {
          edits.push({ start: item.span.start, end: item.span.end, text: "" });
        }
        continue;
      }

      if (item.resource) {
        if (item.destinationSpan && res.url !== url) {
          edits.push({ start: item.destinationSpan.start, end: item.destinationSpan.end, text: res.url });
        }
      } else {
        edits.push({
          start: item.labelEnd,
          end: item.referenceEnd,
          text: `(${formatDestination(res.url)}${formatTitle(title)})`,
        });
      }

      if (res.kind === "internal" && item.labelTextSpan) {
        const labelText = markdown.slice(item.labelTextSpan.start, item.labelTextSpan.end);
        if (isRawMarkdownFilenameLabel(labelText)) {
          edits.push({
            start: item.labelTextSpan.start,
            end: item.labelTextSpan.end,
            text: pageLinkLabel(res.page),
          });
        }
      }
    }
    for (const span of scan.definitionSpans) {
      removed.push(span);
      edits.push({ ...span, text: "" });
    }
    interface OpenHtmlLink {
      unwrap: boolean;
      internalPage?: DocPage;
      openEnd: number;
    }
    const openHtmlLinks: OpenHtmlLink[] = [];
    for (const span of scan.html) {
      const original = markdown.slice(span.start, span.end);
      let rewritten = original.replace(
        /<a\b([^>]*?)\bhref=(["'])([^"']*)\2([^>]*)>([\s\S]*?)<\/a\s*>/gi,
        (whole, before: string, quote: string, value: string, after: string, inner: string) => {
          const res = classifyLink(value, file, mode);
          if (res.kind === "unwrap") return inner;
          const nextHref = res.url;
          const nextInner =
            res.kind === "internal" && isRawMarkdownFilenameLabel(inner) ? pageLinkLabel(res.page) : inner;
          if (nextHref === value && nextInner === inner) return whole;
          return `<a${before}href=${quote}${nextHref}${quote}${after}>${nextInner}</a>`;
        },
      );

      const trimmed = rewritten.trim();
      const isStandaloneClose = /^<\/a\s*>$/i.test(trimmed);
      const standaloneOpen = /^<a\b([^>]*)>$/i.exec(trimmed);
      if (isStandaloneClose) {
        const top = openHtmlLinks.pop();
        if (top?.unwrap) {
          edits.push({ start: span.start, end: span.end, text: "" });
          continue;
        }
        if (top?.internalPage) {
          const inner = markdown.slice(top.openEnd, span.start);
          if (isRawMarkdownFilenameLabel(inner)) {
            edits.push({ start: top.openEnd, end: span.start, text: pageLinkLabel(top.internalPage) });
          }
        }
      } else if (standaloneOpen) {
        const attrs = standaloneOpen[1] ?? "";
        const hrefMatch = /\bhref=(["'])([^"']*)\1/i.exec(attrs);
        if (hrefMatch) {
          const value = hrefMatch[2] ?? "";
          const res = classifyLink(value, file, mode);
          if (res.kind === "unwrap") {
            openHtmlLinks.push({ unwrap: true, openEnd: span.end });
            edits.push({ start: span.start, end: span.end, text: "" });
            continue;
          }
          openHtmlLinks.push({
            unwrap: false,
            internalPage: res.kind === "internal" ? res.page : undefined,
            openEnd: span.end,
          });
          if (res.url !== value) {
            rewritten = rewritten.replace(
              /(<a\b[^>]*?\bhref=)(["'])([^"']*)\2/i,
              (_whole, head: string, quote: string) => `${head}${quote}${res.url}${quote}`,
            );
          }
        } else {
          openHtmlLinks.push({ unwrap: false, openEnd: span.end });
        }
      }

      rewritten = rewritten.replace(
        /<img\b[^>]*?\bsrc=(["'])([^"']*)\1[^>]*\/?>/gi,
        (whole, _quote: string, value: string) => {
          const inlineId = replacedPlotChart(value);
          return inlineId ? inlineChartMarker(inlineId) : whole;
        },
      );
      rewritten = rewritten.replace(
        /(<(?:img|source)\b[^>]*?\bsrc=)(["'])([^"']*)\2/gi,
        (whole, head: string, quote: string, value: string) => {
          const next = image(value);
          return next === value ? whole : `${head}${quote}${next}${quote}`;
        },
      );
      if (rewritten !== original) edits.push({ start: span.start, end: span.end, text: rewritten });
    }

    const kept = edits.filter(
      (e) => !removed.some((r) => e.start >= r.start && e.end <= r.end && !(e.start === r.start && e.end === r.end)),
    );
    kept.sort((a, b) => b.start - a.start || b.end - a.end);
    let out = markdown;
    for (const e of kept) out = out.slice(0, e.start) + e.text + out.slice(e.end);
    return mode === "render" ? escapeCurrencyDollars(out) : out;
  }

  /** Read and prepare one manifest page. */
  function preparePage(page: DocPage): PreparedPage {
    const files = page.sources.map(approvedSource);
    const images = new Set<string>();
    const parts = files.map((file) => splitFrontmatter(fs.readFileSync(file, "utf8")));
    const filePath = files[0]!;
    const join = (mode: Mode) => {
      const method = parts[0]!.markdown;
      if (!parts[1]) return preparePart(method, filePath, mode, images).trimEnd() + "\n";

      const { resultsId, methodId, resultHeadings } = anchors(page);
      const heading = (label: string, id: string) => `## ${label}${mode === "render" ? ` {#${id}}` : ""}`;
      const report = preparePart(parts[1].markdown, files[1]!, mode, images, {
        kind: "report",
        intro: heading(RESULTS_HEADING, resultsId),
        resultHeadings,
      });
      const links = mode === "export"
        ? workloadLinks(page.id, resultsId, methodId).map(({ label, href }) => `[${label}](${href})`).join(" · ") + "\n\n"
        : "";
      const intro = `${links}${report.trim()}\n\n${heading(METHOD_HEADING, methodId)}`;
      return preparePart(method, filePath, mode, images, { kind: "method", intro }).trimEnd() + "\n";
    };
    return {
      page,
      filePath,
      frontmatter: parts[0]?.frontmatter ?? "",
      render: join("render"),
      export: join("export"),
      images: [...images],
    };
  }

  return {
    repoRoot,
    docsDir,
    pages,
    approvedSource,
    sourceOf,
    resolveLink,
    preparePage,
    assetTarget,
    lightCandidatePath,
    lightCounterpart,
    pairedLightImage,
    /**
     * Forget the joined pages' heading ids, which `astro dev` calls when a
     * benchmark source changes so links into its results are mapped again.
     */
    invalidateAnchors(): void {
      anchorMaps.clear();
    },
    /** Whether `file` (an absolute path) is the first source of a published page. */
    isPageFile(file: string): boolean {
      return sourceOf(file)?.part === 0;
    },
  };
}

export type DocsSite = ReturnType<typeof createDocsSite>;

/** The repository's own documentation. */
export const docsSite: DocsSite = createDocsSite();
