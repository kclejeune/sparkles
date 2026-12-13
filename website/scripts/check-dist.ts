/**
 * Post-build check of website/dist. Run after `pnpm run build`:
 *
 *   node scripts/check-dist.ts [dist]
 *
 * It fails when
 * - an internal link, image or anchor in a built HTML page does not resolve,
 * - a link or image in a page's Markdown version, `llms.txt` or `llms-full.txt`
 *   is relative, points at a missing page or anchor, or is an image URL that
 *   serves GitHub's HTML viewer instead of image bytes, including a
 *   reference-style image whose definition does,
 * - a fragment-only link survives in `llms-full.txt`, where it would jump to
 *   another page's heading,
 * - the built documentation pages differ from the manifest in
 *   src/lib/docs-manifest.ts, a page has no Markdown version, or
 *   `llms-full.txt` lacks a page,
 * - a page's HTML does not render each ```mermaid fence of its Markdown
 *   version as a `<pre class="mermaid">` diagram, or keeps one as a code block,
 * - any built file mentions `docs/plans/`, or a copied image comes from
 *   outside the public asset directories.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { Nodes, Root } from "mdast";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { gfm } from "micromark-extension-gfm";
import { visit } from "unist-util-visit";
import { DOC_PAGES, MUSEUM_ID, MUSEUM_TASKS, PUBLIC_ASSET_DIRS, routeOf } from "../src/lib/docs-manifest.ts";
import { DOC_ASSETS_PREFIX, GITHUB_BRANCH, GITHUB_REPO, SITE } from "../src/lib/docs-source.ts";

const websiteDir = fileURLToPath(new URL("../", import.meta.url));
const dist = path.resolve(process.argv[2] ?? path.join(websiteDir, "dist"));
if (!fs.existsSync(dist)) {
  console.error(`check-dist: ${dist} does not exist. Run \`pnpm run build\` first.`);
  process.exit(2);
}

const errors: string[] = [];
const fail = (where: string, message: string) => errors.push(`${where}: ${message}`);

function walk(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((d) => {
    const full = path.join(dir, d.name);
    return d.isDirectory() ? walk(full) : [full];
  });
}
const files = walk(dist);
const urlPathOf = (file: string) => `/${path.relative(dist, file).split(path.sep).join("/")}`;
const fileSet = new Set(files.map(urlPathOf));

/** The built file a site path serves, as Workers static assets resolve it. */
function servedFile(pathname: string): string | undefined {
  let decoded = pathname;
  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return undefined;
  }
  const candidates = decoded.endsWith("/")
    ? [`${decoded}index.html`, `${decoded.slice(0, -1)}.html`]
    : [decoded, `${decoded}.html`, `${decoded}/index.html`];
  return candidates.find((c) => fileSet.has(c));
}

const idCache = new Map<string, Set<string>>();
function idsOf(served: string): Set<string> {
  let ids = idCache.get(served);
  if (!ids) {
    const html = fs.readFileSync(path.join(dist, served), "utf8");
    ids = new Set([...html.matchAll(/\s(?:id|name)="([^"]*)"/g)].map((m) => decodeEntities(m[1] ?? "")));
    idCache.set(served, ids);
  }
  return ids;
}

function decodeEntities(value: string): string {
  return value
    .replace(/&#x([0-9a-f]+);/gi, (_m, hex: string) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_m, dec: string) => String.fromCodePoint(Number(dec)))
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
}

const SITE_ORIGIN = new URL(SITE).origin;

/**
 * Check one internal URL. `base` is the URL of the page it appears on.
 * Returns false when the URL is external and was not checked.
 */
function checkUrl(where: string, raw: string, base: string, options: { anchors: boolean }): boolean {
  let url: URL;
  try {
    url = new URL(raw, base);
  } catch {
    fail(where, `unparseable URL ${raw}`);
    return true;
  }
  if (url.origin !== SITE_ORIGIN) return false;
  const served = servedFile(url.pathname);
  if (!served) {
    fail(where, `${raw} does not resolve to a built file`);
    return true;
  }
  const fragment = url.hash.slice(1);
  if (options.anchors && fragment && served.endsWith(".html")) {
    let id = fragment;
    try {
      id = decodeURIComponent(fragment);
    } catch {
      // Compare as written.
    }
    if (!idsOf(served).has(id)) fail(where, `${raw} names #${id}, which ${served} does not define`);
  }
  return true;
}

// ---- Built HTML pages ---------------------------------------------------------
for (const file of files.filter((f) => f.endsWith(".html"))) {
  const where = urlPathOf(file);
  const pageUrl = `${SITE}${where.replace(/index\.html$/, "")}`;
  const html = fs.readFileSync(file, "utf8");
  // Astro can trim a line break between prose and an inline link.
  if (where === "/index.html" || where === "/404.html") {
    for (const m of html.matchAll(/[a-zA-Z0-9.]<a\s|<\/a>[a-zA-Z0-9]/g)) {
      fail(where, `missing space beside a link near ${html.slice(m.index - 24, m.index + 32)}`);
    }
  }
  for (const m of html.matchAll(/<(a|img|link|script|source)\b[^>]*?\s(href|src)="([^"]*)"/g)) {
    const [, tag, , value] = m;
    const raw = decodeEntities(value ?? "");
    if (raw === "" || raw === "#" || /^(mailto|tel|javascript|data):/i.test(raw)) continue;
    checkUrl(where, raw, pageUrl, { anchors: tag === "a" });
  }
}

// ---- Markdown versions and llms files -----------------------------------------
const GITHUB_VIEWER_IMAGE = /^https:\/\/github\.com\/[^/]+\/[^/]+\/blob\/.*\.(png|jpe?g|gif|svg|webp|avif)([?#].*)?$/i;

function checkMarkdown(file: string, options: { fragmentsMustBeAbsolute: boolean }): void {
  const where = urlPathOf(file);
  const source = fs.readFileSync(file, "utf8");
  const tree: Root = fromMarkdown(source, { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] });
  const base = `${SITE}${where.replace(/[^/]*$/, "")}`;
  // The first definition of a label wins, as in CommonMark.
  const definitions = new Map<string, string>();
  visit(tree, "definition", (node) => {
    if (!definitions.has(node.identifier)) definitions.set(node.identifier, node.url);
  });
  visit(tree, (node: Nodes) => {
    if (node.type === "imageReference") {
      // A reference-style image takes its URL from its definition, which the
      // generic definition check below treats as a link.
      const url = definitions.get(node.identifier);
      if (url !== undefined && GITHUB_VIEWER_IMAGE.test(url)) {
        fail(`${where}:${node.position?.start.line ?? 0}`, `image ${url} serves GitHub's HTML viewer, not the image`);
      }
      return;
    }
    if (node.type !== "link" && node.type !== "image" && node.type !== "definition") return;
    const url = node.url;
    const line = node.position?.start.line ?? 0;
    const at = `${where}:${line}`;
    if (url.startsWith("#")) {
      if (options.fragmentsMustBeAbsolute) fail(at, `fragment-only link ${url} would point at another page's heading`);
      return;
    }
    if (!/^[a-z][a-z0-9+.-]*:/i.test(url) && !url.startsWith("/")) {
      fail(at, `relative ${node.type} ${url} does not resolve outside the site`);
      return;
    }
    if (node.type === "image" && GITHUB_VIEWER_IMAGE.test(url)) {
      fail(at, `image ${url} serves GitHub's HTML viewer, not the image`);
      return;
    }
    if (/^(mailto|tel):/i.test(url)) return;
    checkUrl(at, url, base, { anchors: true });
  });
}

const exports = files.filter((f) => f.endsWith(".md") || /llms(-full)?\.txt$/.test(f));
for (const file of exports) {
  checkMarkdown(file, { fragmentsMustBeAbsolute: path.basename(file) === "llms-full.txt" });
}

// ---- Publication boundary -----------------------------------------------------
const SITE_PAGES = new Set(["/", "/404"]);
const builtPages = new Set(
  files
    .filter((f) => f.endsWith("index.html") || f.endsWith("404.html"))
    .map((f) => urlPathOf(f).replace(/index\.html$/, "").replace(/\.html$/, ""))
    .filter((route) => !SITE_PAGES.has(route)),
);
const manifestRoutes = new Set(DOC_PAGES.map((p) => routeOf(p.id)));
for (const route of builtPages) {
  if (!manifestRoutes.has(route)) fail(route, "built page is not in src/lib/docs-manifest.ts");
}
const llmsFull = fs.existsSync(path.join(dist, "llms-full.txt")) ? fs.readFileSync(path.join(dist, "llms-full.txt"), "utf8") : "";
if (!llmsFull) fail("/llms-full.txt", "missing");
for (const p of DOC_PAGES) {
  const route = routeOf(p.id);
  if (!builtPages.has(route)) fail(route, `manifest page ${p.id} was not built`);
  const md = path.join(dist, route, "index.md");
  if (!fs.existsSync(md)) {
    fail(route, "has no Markdown version");
    continue;
  }
  const markdown = fs.readFileSync(md, "utf8");
  const title = /^title:\s*"?(.*?)"?\s*$/m.exec(markdown)?.[1];
  if (!title) fail(`${route}index.md`, "has no title");
  else if (!llmsFull.includes(`# ${title}\n`)) fail("/llms-full.txt", `lacks the page ${route} (${title})`);
  const htmlFile = path.join(dist, route, "index.html");
  if (!fs.existsSync(htmlFile)) continue;
  const html = fs.readFileSync(htmlFile, "utf8");
  if (!html.includes(`type="text/markdown" href="${SITE}${route}index.md"`)) {
    fail(route, "missing alternate Markdown link");
  }
  if (p.sources.length === 2) {
    for (const source of p.sources) {
      const edit = `${GITHUB_REPO}/edit/${GITHUB_BRANCH}/docs/${source}`;
      if (!html.includes(`href="${edit}"`)) fail(route, `missing edit link for ${source}`);
    }
  }
  if (p.id === MUSEUM_ID) {
    if (!html.includes(`property="og:image:alt" content="Sparkles · ${title}"`)) {
      fail(route, "missing museum-specific social card description");
    }
    for (const { anchor } of MUSEUM_TASKS) {
      const url = `${SITE}${route}#${anchor}`;
      if (!markdown.includes(url) || !llmsFull.includes(url)) fail(route, `missing exported task ${url}`);
    }
    for (const file of ["collection.ttl", "register.json", "vale.rq", "identity.ru", "shapes.ttl", "correction.json"]) {
      const link = `${GITHUB_REPO}/blob/${GITHUB_BRANCH}/docs/examples/museum/${file}`;
      if (![html, markdown, llmsFull].every((body) => body.includes(link))) fail(route, `missing fixture ${link}`);
    }
  }
  checkDiagrams(route, markdown);
}

/** The Markdown version keeps each ```mermaid fence, and the page renders it. */
function checkDiagrams(route: string, markdown: string): void {
  const htmlFile = path.join(dist, route, "index.html");
  if (!fs.existsSync(htmlFile)) return;
  let fences = 0;
  visit(fromMarkdown(markdown), "code", (node) => {
    if (node.lang === "mermaid") fences += 1;
  });
  const html = fs.readFileSync(htmlFile, "utf8");
  const diagrams = html.match(/<pre class="mermaid"/g)?.length ?? 0;
  if (/language-mermaid|data-language="mermaid"/.test(html)) {
    fail(route, "renders a ```mermaid fence as a code block instead of a diagram");
  }
  const captions = html.match(/<figcaption class="mermaid-caption"/g)?.length ?? 0;
  if (captions !== diagrams) fail(route, `expected an accessible caption for each of ${diagrams} diagrams`);
  if (diagrams !== fences) {
    fail(route, `has ${diagrams} Mermaid diagram(s) in HTML but ${fences} \`\`\`mermaid fence(s) in index.md`);
  }
}

for (const file of files) {
  if (!/\.(html|md|mdx|txt|json|xml|js|css)$/.test(file)) continue;
  if (fs.readFileSync(file, "utf8").includes("docs/plans/")) {
    fail(urlPathOf(file), "mentions docs/plans/, which holds private working notes");
  }
}

const assetRoot = path.join(dist, DOC_ASSETS_PREFIX);
if (fs.existsSync(assetRoot)) {
  for (const file of walk(assetRoot)) {
    const rel = path.relative(assetRoot, file).split(path.sep).join("/");
    if (!PUBLIC_ASSET_DIRS.some((dir) => rel.startsWith(`${dir}/`))) {
      fail(urlPathOf(file), "is outside the public asset directories");
    }
  }
}

if (errors.length > 0) {
  for (const e of errors) console.error(`  ${e}`);
  console.error(`check-dist: ${errors.length} problem(s) in ${dist}`);
  process.exit(1);
}
console.log(
  `check-dist: ${files.filter((f) => f.endsWith(".html")).length} HTML pages, ${exports.length} Markdown exports, ` +
    `${DOC_PAGES.length} manifest pages: links, anchors, exports and publication boundary OK`,
);
