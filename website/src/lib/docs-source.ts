/**
 * The site's documentation is the repository's `docs/` folder. Nothing in
 * `website/` repeats its prose: this module names which files are public,
 * gives each one its route, and rewrites the relative links written for
 * GitHub into site routes (published pages) or GitHub URLs (everything else).
 *
 * It is shared by the content loader (src/lib/docs-loader.ts), the Markdown
 * plugin that renders the HTML (src/lib/docs-markdown.ts) and the Markdown
 * versions of each page, so every output agrees on the same routes.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

/** The repository on GitHub, for edit links and links to files the site does not publish. */
export const GITHUB_REPO = "https://github.com/kclejeune/sparkles";
export const GITHUB_BRANCH = "main";

/** The repository root and its `docs/` folder on disk. */
export const REPO_ROOT = fileURLToPath(new URL("../../../", import.meta.url));
export const DOCS_DIR = path.join(REPO_ROOT, "docs");

/**
 * The `docs/` folder relative to the website root (the Astro project), for the
 * glob loader's `base`.
 */
export const DOCS_BASE = "../docs";

/** Public pages, as globs relative to `docs/`. */
const INCLUDE = [
  "*.md",
  "*/README.md",
  "internals/*.md",
  "benchmarks/*/README.md",
  "benchmarks/*/RESULTS.md",
];

/**
 * Files the include globs match that stay off the site. These are the
 * contributor and maintainer documents, the working notes and the design
 * specs, and raw benchmark records. They remain on GitHub, where links to them
 * resolve.
 */
const EXCLUDE = [
  // The GitHub index of docs/. The site's sidebar and landing page replace it.
  "README.md",
  // Contributor and maintainer documents.
  "AUDIT.md",
  "BENCHMARKING.md",
  "DEVELOPMENT.md",
  "PERFORMANCE-EXPERIMENTS.md",
  "REMOTE-EXECUTORS.md",
  "ROADMAP.md",
  // Private working notes and design specs.
  "plans/**",
  "specs/**",
  // Raw benchmark run records and generated record catalogs.
  "benchmarks/**/runs/**",
  "benchmarks/**/records/**",
  "benchmarks/**/RECORDS.md",
];

/** The glob loader's pattern: the includes, then each exclusion negated. */
export const DOCS_PATTERN: string[] = [...INCLUDE, ...EXCLUDE.map((glob) => `!${glob}`)];

/** Whether `rel` (a path relative to `docs/`, with `/` separators) is a public page. */
export function isPublished(rel: string): boolean {
  return (
    rel.endsWith(".md") &&
    INCLUDE.some((glob) => path.posix.matchesGlob(rel, glob)) &&
    !EXCLUDE.some((glob) => path.posix.matchesGlob(rel, glob))
  );
}

/**
 * Entry ids whose default would collide or read badly. `BENCHMARKS.md` is the
 * benchmark summary and lands at `/benchmarks/`, so the workload index in
 * `benchmarks/README.md` moves to `/benchmarks/workloads/`.
 */
const ID_OVERRIDES: Record<string, string> = {
  "BENCHMARKS.md": "benchmarks/index",
  "benchmarks/README.md": "benchmarks/workloads",
};

/**
 * The content entry id of a page, from its path relative to `docs/`.
 * `querying/README.md` is the folder's index (`querying/index`, served at
 * `/querying/`), and file names are lowercased (`GETTING-STARTED.md` is
 * `getting-started`).
 */
export function docEntryId(rel: string): string {
  const override = ID_OVERRIDES[rel];
  if (override) return override;
  const withoutExt = rel.replace(/\.md$/i, "");
  const id = withoutExt.replace(/(^|\/)README$/i, "$1index");
  return id.toLowerCase();
}

/** The site route of a page, from its path relative to `docs/`. */
export function docRoute(rel: string): string {
  const id = docEntryId(rel).replace(/(^|\/)index$/, "");
  return id === "" ? "/" : `/${id}/`;
}

function toPosix(p: string): string {
  return p.split(path.sep).join("/");
}

function inside(dir: string, file: string): boolean {
  const relative = path.relative(dir, file);
  return relative !== "" && !relative.startsWith("..") && !path.isAbsolute(relative);
}

const SCHEME = /^[a-z][a-z0-9+.-]*:/i;

/**
 * Rewrite one link written in `fromFile` (an absolute path inside `docs/`).
 * A relative link to a public page becomes its site route, a relative link to
 * any other file in the repository becomes its GitHub URL, and every other
 * link is returned unchanged.
 */
export function resolveDocHref(href: string, fromFile: string): string {
  if (!href || SCHEME.test(href) || href.startsWith("/") || href.startsWith("#") || href.startsWith("<")) {
    return href;
  }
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
  if (!inside(REPO_ROOT, target)) return href;

  let isDir = false;
  try {
    isDir = fs.statSync(target).isDirectory();
  } catch {
    // A missing target still points at GitHub, where it reports the gap.
  }
  if (isDir && fs.existsSync(path.join(target, "README.md")) && inside(DOCS_DIR, target)) {
    const readme = path.join(target, "README.md");
    if (isPublished(toPosix(path.relative(DOCS_DIR, readme)))) target = readme;
  }

  if (inside(DOCS_DIR, target)) {
    const rel = toPosix(path.relative(DOCS_DIR, target));
    if (isPublished(rel)) {
      const fragment = suffix.startsWith("?") ? suffix.replace(/^\?[^#]*/, "") : suffix;
      return `${docRoute(rel)}${fragment}`;
    }
  }

  const repoPath = toPosix(path.relative(REPO_ROOT, target));
  const kind = isDir ? "tree" : "blob";
  return `${GITHUB_REPO}/${kind}/${GITHUB_BRANCH}/${repoPath.split("/").map(encodeURIComponent).join("/")}${suffix}`;
}

/** Whether `file` (an absolute path) is a page this site reads from `docs/`. */
export function isDocsFile(file: string): boolean {
  return inside(DOCS_DIR, file) && isPublished(toPosix(path.relative(DOCS_DIR, file)));
}

/**
 * Prepare a page's Markdown source for the site's Markdown versions
 * (`/<page>/index.md` and `llms-full.txt`). Links are rewritten as in the
 * HTML, and the leading `# Title` is dropped because Nimbus writes the title
 * from the entry's data. Fenced code is left alone.
 */
export function prepareDocSource(source: string, fromFile: string): string {
  const rewrite = (target: string) => resolveDocHref(target, fromFile);
  let fence: string | null = null;
  let droppedTitle = false;
  const out: string[] = [];
  for (const line of source.split("\n")) {
    const fenceMatch = /^\s*(`{3,}|~{3,})/.exec(line);
    if (fenceMatch) {
      const marker = fenceMatch[1] ?? "";
      if (fence === null) fence = marker;
      else if (marker.startsWith(fence[0] ?? "") && marker.length >= fence.length) fence = null;
      out.push(line);
      continue;
    }
    if (fence !== null) {
      out.push(line);
      continue;
    }
    if (!droppedTitle && /^#\s/.test(line)) {
      droppedTitle = true;
      continue;
    }
    if (!droppedTitle && line.trim() !== "") droppedTitle = true;
    out.push(
      line
        .replace(/(\]\()(\s*)([^)\s]+)((?:\s+"[^"]*")?\s*\))/g, (_m, open, space, target, close) => `${open}${space}${rewrite(target)}${close}`)
        .replace(/^(\s*\[[^\]]+\]:\s*)(\S+)/, (_m, head, target) => `${head}${rewrite(target)}`)
        .replace(/(\bhref=")([^"]+)(")/g, (_m, open, target, close) => `${open}${rewrite(target)}${close}`),
    );
  }
  return out.join("\n");
}
