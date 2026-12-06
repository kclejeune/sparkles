/**
 * The site's documentation is the repository's `docs/` folder. Nothing in
 * `website/` repeats its prose. src/lib/docs-manifest.ts names the public
 * pages, and this module reads them and prepares their Markdown.
 *
 * - Only manifest sources are read. A source must be a regular file inside
 *   `docs/`, and a symbolic link may only resolve to another approved source.
 * - Link and image destinations are found by parsing the Markdown, so code
 *   spans and code blocks are never changed. A link to a public page becomes
 *   its site route, and a link to any other file in the repository becomes
 *   its GitHub URL.
 * - Local images must live in an approved asset directory. Any other local
 *   image, such as a screenshot under `docs/plans/` or a raw benchmark run,
 *   fails the build before Astro imports it.
 * - A benchmark workload joins its methodology (`README.md`) and its results
 *   (`RESULTS.md`) into one page, with the results under a `## Results`
 *   heading. Links to `RESULTS.md` and to its headings point into that page.
 *
 * Each page has two forms. The render form keeps relative image paths for
 * Astro and the leading `# Title`, which the HTML plugin removes after heading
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

function toPosix(p: string): string {
  return p.split(path.sep).join("/");
}

function inside(dir: string, file: string): boolean {
  const relative = path.relative(dir, file);
  return relative !== "" && !relative.startsWith("..") && !path.isAbsolute(relative);
}

const SCHEME = /^[a-z][a-z0-9+.-]*:/i;
const FRONTMATTER = /^---\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/;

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
interface DestinationSpan extends Span {
  kind: "link" | "image";
}
/**
 * The reference part of a reference-style link or image: `[label]` or `[]`
 * after the text, or an empty span after it for a shortcut reference.
 */
interface ReferenceSpan extends Span {
  kind: "link" | "image";
  label: string;
}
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
  destinations: DestinationSpan[];
  references: ReferenceSpan[];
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
  const destinations: DestinationSpan[] = [];
  const references: ReferenceSpan[] = [];
  const definitionSpans: Span[] = [];
  const html: Span[] = [];
  interface Frame {
    kind: "link" | "image";
    text?: string;
    labelEnd?: number;
    resource: boolean;
    reference?: Span;
    referenceLabel?: string;
  }
  const stack: Frame[] = [];
  for (const [kind, token] of events) {
    const type = token.type as string;
    const span = { start: token.start.offset, end: token.end.offset };
    if (type === "link" || type === "image") {
      if (kind === "enter") {
        stack.push({ kind: type, resource: false });
        continue;
      }
      const frame = stack.pop();
      if (frame && !frame.resource && frame.labelEnd !== undefined) {
        references.push({
          kind: frame.kind,
          start: frame.labelEnd,
          end: frame.reference?.end ?? frame.labelEnd,
          label: normalizeLabel(frame.referenceLabel ?? frame.text ?? ""),
        });
      }
      continue;
    }
    if (kind !== "enter") continue;
    const frame = stack.at(-1);
    if (type === "resourceDestinationString") {
      destinations.push({ ...span, kind: frame?.kind ?? "link" });
    } else if (frame && type === "labelText") {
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
  return { destinations, references, definitions, definitionSpans, html, headings, firstNodeIsH1 };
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

  const anchorMaps = new Map<string, { resultsId: string; map: Map<string, string> }>();

  /**
   * For a joined page, the ids that the results' headings take on the page.
   * The slugger runs over the methodology's headings, then `Results`, then
   * the results' own headings, matching the rendered order, so a results
   * heading that repeats a methodology heading gets its `-1` suffix here too.
   * The page's title heading is removed before the renderer assigns ids
   * (src/lib/docs-markdown.ts), so it takes no id.
   */
  function anchors(page: DocPage): { resultsId: string; map: Map<string, string> } {
    const cached = anchorMaps.get(page.id);
    if (cached) return cached;
    const [first, second] = page.sources;
    const slugger = new GithubSlugger();
    const methodology = scanMarkdown(splitFrontmatter(fs.readFileSync(approvedSource(first), "utf8")).markdown).headings;
    const title = methodology.find((h) => h.depth === 1);
    for (const h of methodology) if (h !== title) slugger.slug(h.text);
    const resultsId = slugger.slug(RESULTS_HEADING);
    const map = new Map<string, string>();
    if (second !== undefined) {
      const standalone = new GithubSlugger();
      const results = scanMarkdown(splitFrontmatter(fs.readFileSync(approvedSource(second), "utf8")).markdown).headings;
      const resultsTitle = results.find((h) => h.depth === 1);
      for (const h of results) {
        const own = standalone.slug(h.text);
        map.set(own, h === resultsTitle ? resultsId : slugger.slug(h.text));
      }
    }
    const result = { resultsId, map };
    anchorMaps.set(page.id, result);
    return result;
  }

  /**
   * The fragment a link into `part` of `page` should carry on the site. The
   * map is keyed by heading ids as GitHub writes them, so a percent-encoded
   * fragment such as `r%C3%A9sum%C3%A9` is decoded before the lookup.
   */
  function siteFragment(page: DocPage, part: number, fragment: string): string {
    if (part === 0) return fragment;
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

  /**
   * Rewrite one link written in `fromFile` (an absolute path inside `docs/`).
   * A relative link to a public page becomes its site route, a relative link
   * to any other file in the repository becomes its GitHub URL, and every
   * other link is returned unchanged. In export mode a same-page `#anchor`
   * becomes `/route/#anchor`, which Nimbus makes absolute.
   */
  function resolveLink(href: string, fromFile: string, mode: Mode = "render"): string {
    const from = sourceOf(fromFile);
    if (href.startsWith("#")) {
      if (!from) return href;
      const fragment = siteFragment(from.page, from.part, href.slice(1));
      return mode === "export" ? `${routeOf(from.page.id)}#${fragment}` : `#${fragment}`;
    }
    if (!href || SCHEME.test(href) || href.startsWith("/")) return href;
    const match = /^([^?#]*)([?#].*)?$/.exec(href);
    const pathname = match?.[1] ?? href;
    const suffix = match?.[2] ?? "";
    if (pathname === "") return href;
    let decoded = pathname;
    try {
      decoded = decodeURI(pathname);
    } catch {
      // Keep the link as written.
    }
    let target = path.resolve(path.dirname(fromFile), decoded);
    if (!inside(repoRoot, target)) return href;

    let isDir = false;
    try {
      isDir = fs.statSync(target).isDirectory();
    } catch {
      // A missing target still points at GitHub, where it reports the gap.
    }
    if (isDir && sourceOf(path.join(target, "README.md"))) {
      target = path.join(target, "README.md");
      isDir = false;
    }

    const to = sourceOf(target);
    if (to) {
      const hash = suffix.indexOf("#");
      const fragment = siteFragment(to.page, to.part, hash === -1 ? "" : suffix.slice(hash + 1));
      return `${routeOf(to.page.id)}${fragment ? `#${fragment}` : ""}`;
    }

    const repoPath = toPosix(path.relative(repoRoot, target));
    const kind = isDir ? "tree" : "blob";
    return `${GITHUB_REPO}/${kind}/${GITHUB_BRANCH}/${repoPath.split("/").map(encodeURIComponent).join("/")}${suffix}`;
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

  /** The URL an export uses for a checked local image: a copy the build serves. */
  function exportImageUrl(real: string): string {
    return `${SITE}${DOC_ASSETS_PREFIX}${assetPath(real).split("/").map(encodeURIComponent).join("/")}`;
  }

  interface Edit extends Span {
    text: string;
  }

  /**
   * Prepare one source of a page. `part` 1 is a workload's results: its
   * title becomes `## Results` and its other headings move down one level.
   *
   * Reference-style links and images become inline ones with their
   * definition's destination and title, and the definitions are removed.
   * Each source's references therefore keep their own targets when a
   * workload's two sources are joined and when `llms-full.txt` concatenates
   * pages, and Astro sees every local image as an inline image it imports.
   */
  function preparePart(markdown: string, file: string, part: number, mode: Mode, images: Set<string>): string {
    const scan = scanMarkdown(markdown);
    const edits: Edit[] = [];
    const removed: Span[] = [];

    const image = (src: string): string => {
      const real = localImage(src, file);
      if (real === undefined) return src;
      images.add(real);
      return mode === "export" ? exportImageUrl(real) : src;
    };

    if (part === 0 && mode === "export" && scan.firstNodeIsH1) {
      let end = scan.firstNodeIsH1.end;
      while (markdown[end] === "\n" || markdown[end] === "\r") end++;
      removed.push({ start: scan.firstNodeIsH1.start, end });
      edits.push({ start: scan.firstNodeIsH1.start, end, text: "" });
    }
    if (part === 1) {
      const title = scan.headings.find((h) => h.depth === 1);
      for (const h of scan.headings) {
        if (h.setext) {
          throw new Error(`${file}: setext headings cannot be joined into a workload page; use # headings`);
        }
        if (h === title) {
          removed.push(h);
          edits.push({ start: h.start, end: h.end, text: `## ${RESULTS_HEADING}` });
        } else if (h.depth < 6) {
          const hash = markdown.indexOf("#", h.start);
          edits.push({ start: hash, end: hash, text: "#" });
        }
      }
      if (!title) edits.push({ start: 0, end: 0, text: `## ${RESULTS_HEADING}\n\n` });
    }

    for (const d of scan.destinations) {
      const raw = markdown.slice(d.start, d.end);
      const dest = unescapeDestination(raw);
      const next = d.kind === "image" ? image(dest) : resolveLink(dest, file, mode);
      if (next !== dest) edits.push({ start: d.start, end: d.end, text: next });
    }
    for (const r of scan.references) {
      const definition = scan.definitions.get(r.label);
      if (!definition) continue;
      const next = r.kind === "image" ? image(definition.url) : resolveLink(definition.url, file, mode);
      edits.push({ start: r.start, end: r.end, text: `(${formatDestination(next)}${formatTitle(definition.title)})` });
    }
    for (const span of scan.definitionSpans) {
      removed.push(span);
      edits.push({ ...span, text: "" });
    }
    for (const span of scan.html) {
      const original = markdown.slice(span.start, span.end);
      const rewritten = original.replace(
        /(<(?:img|source)\b[^>]*?\bsrc=|<a\b[^>]*?\bhref=)(["'])([^"']*)\2/gi,
        (whole, head: string, quote: string, value: string) => {
          const isImage = !/^<a\b/i.test(head);
          const next = isImage ? image(value) : resolveLink(value, file, mode);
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
    return out;
  }

  /** Read and prepare one manifest page. */
  function preparePage(page: DocPage): PreparedPage {
    const files = page.sources.map(approvedSource);
    const images = new Set<string>();
    const parts = files.map((file) => splitFrontmatter(fs.readFileSync(file, "utf8")));
    const join = (mode: Mode) =>
      parts
        .map((part, i) => preparePart(part.markdown, files[i] as string, i, mode, images).replace(/\s+$/, ""))
        .join("\n\n") + "\n";
    const filePath = files[0] as string;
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
