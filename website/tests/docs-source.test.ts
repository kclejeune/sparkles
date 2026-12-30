/**
 * Tests of the publication boundary and Markdown preparation in
 * src/lib/docs-source.ts and src/lib/docs-loader.ts, over fixture `docs/`
 * folders. Run with `node --test tests/`.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { after, describe, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { DOC_PAGES, routeOf, type DocPage } from "../src/lib/docs-manifest.ts";
import { docsLoader } from "../src/lib/docs-loader.ts";
import { docsPages } from "../src/lib/docs-markdown.ts";
import { createDocsSite, DOCS_DIR, docsSite, escapeCurrencyDollars, isRawMarkdownFilenameLabel, PublicationBoundaryError, SITE, workloadLinks } from "../src/lib/docs-source.ts";

const CANARY = "PRIVATE-CANARY-7f3a";
const roots: string[] = [];
after(() => {
  for (const root of roots) fs.rmSync(root, { recursive: true, force: true });
});

/** A fixture repository: `files` maps paths under the repository root to contents. */
function fixture(files: Record<string, string>): { repoRoot: string; docsDir: string } {
  const repoRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-docs-"));
  roots.push(repoRoot);
  for (const [rel, contents] of Object.entries(files)) {
    const file = path.join(repoRoot, rel);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  }
  return { repoRoot, docsDir: path.join(repoRoot, "docs") };
}

const doc = (title: string, body = "Text.") => `---\ndescription: ${title} page.\n---\n\n# ${title}\n\n${body}\n`;

/** Every manifest source as a stub page, plus files the site must never publish. */
function manifestFixture(): Record<string, string> {
  const files: Record<string, string> = {};
  for (const page of DOC_PAGES) for (const source of page.sources) files[`docs/${source}`] = doc(page.label);
  files["docs/INTERNAL.md"] = doc("Internal", CANARY);
  files["docs/plans/secret.md"] = doc("Secret plan", CANARY);
  files["docs/maintenance/README.md"] = doc("Maintenance", CANARY);
  files["docs/benchmarks/synthetic/runs/2026/run.md"] = doc("Raw run", CANARY);
  return files;
}

const PAGES: DocPage[] = [
  { id: "concepts", label: "Core Concepts", sources: ["CONCEPTS.md"] },
  { id: "guide/index", label: "Guide", sources: ["guide/README.md"] },
  { id: "benchmarks/w", label: "W", sources: ["benchmarks/w/README.md", "benchmarks/w/RESULTS.md"] },
];

function smallSite(files: Record<string, string>) {
  const { repoRoot, docsDir } = fixture({
    "docs/CONCEPTS.md": doc("Core concepts"),
    "docs/guide/README.md": doc("Guide"),
    "docs/benchmarks/w/README.md": doc("W"),
    "docs/benchmarks/w/RESULTS.md": doc("W results"),
    ...files,
  });
  return createDocsSite({ repoRoot, docsDir, pages: PAGES, assetDirs: ["images"] });
}

const guide = (site: ReturnType<typeof smallSite>) => site.preparePage(PAGES[1] as DocPage);

describe("publication boundary", () => {
  test("the loader stores only manifest pages and never reads unlisted files", async () => {
    const { repoRoot, docsDir } = fixture(manifestFixture());
    const site = createDocsSite({ repoRoot, docsDir });
    const entries = new Map<string, { id: string; body?: string; data: Record<string, unknown> }>();
    const read: string[] = [];
    const loader = docsLoader(site);
    await loader.load({
      collection: "docs",
      config: { root: new URL(`file://${repoRoot}/website/`) },
      logger: { info() {}, warn() {}, error() {} },
      parseData: async ({ data }: { data: Record<string, unknown> }) => data,
      generateDigest: (value: unknown) => String(JSON.stringify(value).length),
      store: {
        keys: () => [...entries.keys()],
        get: (id: string) => entries.get(id),
        set: (entry: { id: string; body?: string; data: Record<string, unknown> }) => entries.set(entry.id, entry),
        delete: (id: string) => entries.delete(id),
        addAssetImports() {},
      },
      entryTypes: new Map([
        [
          ".md",
          {
            getEntryInfo: ({ contents, fileUrl }: { contents: string; fileUrl: URL }) => {
              read.push(fileURLToPath(fileUrl));
              assert.ok(!contents.includes(CANARY), `${fileUrl.pathname} carried private text`);
              return { body: contents.replace(/^---[\s\S]*?---\n/, ""), data: {} };
            },
            getRenderFunction: async () => async ({ body }: { body: string }) => ({ html: body, metadata: {} }),
          },
        ],
      ]),
    } as never);

    assert.deepEqual([...entries.keys()].sort(), DOC_PAGES.map((p) => p.id).sort());
    for (const entry of entries.values()) {
      assert.ok(!entry.body?.includes(CANARY), `${entry.id} exported private text`);
    }
    // Compare whole paths. A public lesson on proof maintenance has the same
    // word in its filename as the private maintenance directory.
    assert.deepEqual(
      read.map((file) => path.relative(docsDir, file).split(path.sep).join("/")).sort(),
      DOC_PAGES.map((page) => page.sources[0]).sort(),
    );
    const workloads = DOC_PAGES.find((p) => p.id === "benchmarks/workloads");
    assert.equal(entries.get("benchmarks/workloads")?.data.title, workloads?.title);
    assert.deepEqual(entries.get("benchmarks/bsbm")?.data.sidebar, { label: "BSBM" });
  });

  test("a missing manifest source fails the build", () => {
    const { repoRoot, docsDir } = fixture({ "docs/CONCEPTS.md": doc("Core concepts") });
    const site = createDocsSite({ repoRoot, docsDir, pages: PAGES });
    assert.throws(() => site.preparePage(PAGES[1] as DocPage), PublicationBoundaryError);
  });

  test("a source that links outside the approved sources is rejected", () => {
    const outside = smallSite({ "outside.md": doc("Outside", CANARY) });
    fs.rmSync(path.join(outside.docsDir, "CONCEPTS.md"));
    fs.symlinkSync(path.join(outside.repoRoot, "outside.md"), path.join(outside.docsDir, "CONCEPTS.md"));
    assert.throws(() => outside.preparePage(PAGES[0] as DocPage), PublicationBoundaryError);

    const unlisted = smallSite({ "docs/INTERNAL.md": doc("Internal", CANARY) });
    fs.rmSync(path.join(unlisted.docsDir, "CONCEPTS.md"));
    fs.symlinkSync("INTERNAL.md", path.join(unlisted.docsDir, "CONCEPTS.md"));
    assert.throws(() => unlisted.preparePage(PAGES[0] as DocPage), PublicationBoundaryError);

    const approved = smallSite({});
    fs.rmSync(path.join(approved.docsDir, "CONCEPTS.md"));
    fs.symlinkSync("guide/README.md", path.join(approved.docsDir, "CONCEPTS.md"));
    assert.match(approved.preparePage(PAGES[0] as DocPage).render, /# Guide/);
  });

  test("images outside the public asset directories fail the build", () => {
    for (const src of ["../plans/shot.png", "../benchmarks/w/runs/chart.png", "../outside.png"]) {
      const site = smallSite({
        "docs/guide/README.md": doc("Guide", `![Shot](${src})`),
        "docs/plans/shot.png": "png",
        "docs/benchmarks/w/runs/chart.png": "png",
        "docs/outside.png": "png",
      });
      assert.throws(() => guide(site), PublicationBoundaryError, src);
    }
    const html = smallSite({ "docs/guide/README.md": doc("Guide", '<img src="../plans/shot.png" alt="">'), "docs/plans/shot.png": "png" });
    assert.throws(() => guide(html), PublicationBoundaryError);
    const linked = smallSite({ "docs/guide/README.md": doc("Guide", "![Shot](../images/escape.png)"), "docs/plans/shot.png": "png" });
    fs.mkdirSync(path.join(linked.docsDir, "images"));
    fs.symlinkSync("../plans/shot.png", path.join(linked.docsDir, "images/escape.png"));
    assert.throws(() => guide(linked), PublicationBoundaryError);
  });

  test("a symbolic link on an asset directory cannot widen the boundary", () => {
    // docs/images pointing above docs/, and docs/images pointing at docs/plans/.
    for (const target of ["../outside", "plans"]) {
      const site = smallSite({
        "docs/guide/README.md": doc("Guide", "![Shot](../images/shot.png)"),
        "outside/shot.png": "png",
        "docs/plans/shot.png": "png",
      });
      fs.symlinkSync(target, path.join(site.docsDir, "images"));
      assert.throws(() => guide(site), PublicationBoundaryError, target);
    }
    // A parent of the asset directory that is a symbolic link.
    const nested = fixture({
      "docs/guide/README.md": doc("Guide", "![Shot](../media/figures/shot.png)"),
      "outside/figures/shot.png": "png",
    });
    fs.symlinkSync("../outside", path.join(nested.docsDir, "media"));
    const nestedSite = createDocsSite({ ...nested, pages: [PAGES[1] as DocPage], assetDirs: ["media/figures"] });
    assert.throws(() => nestedSite.preparePage(PAGES[1] as DocPage), PublicationBoundaryError);
  });

  test("copied images stay under the built asset directory", () => {
    const site = smallSite({ "docs/images/graph.png": "png", "docs/plans/shot.png": "png" });
    const out = path.join(site.repoRoot, "dist", "docs-assets");
    const real = fs.realpathSync(path.join(site.docsDir, "images/graph.png"));
    assert.equal(site.assetTarget(out, real), path.join(out, "images", "graph.png"));
    for (const file of [path.join(site.docsDir, "plans/shot.png"), path.join(site.repoRoot, "outside.png")]) {
      assert.throws(() => site.assetTarget(out, file), PublicationBoundaryError, file);
    }
  });

  test("approved images keep relative paths for Astro and serve bytes from the site in exports", () => {
    const site = smallSite({
      "docs/guide/README.md": doc("Guide", "![Graph](../images/graph.png)\n\n![Ref][g]\n\n![Short]\n\n[g]: ../images/graph.png \"Graph\"\n[short]: <../images/a b.png>"),
      "docs/images/graph.png": "png",
      "docs/images/a b.png": "png",
    });
    const page = guide(site);
    assert.match(page.render, /!\[Graph\]\(\.\.\/images\/graph\.png\)/);
    assert.match(page.render, /!\[Ref\]\(\.\.\/images\/graph\.png "Graph"\)/);
    assert.match(page.render, /!\[Short\]\(<\.\.\/images\/a b\.png>\)/);
    assert.match(page.export, new RegExp(`!\\[Graph\\]\\(${SITE}/docs-assets/images/graph\\.png\\)`));
    assert.match(page.export, new RegExp(`!\\[Ref\\]\\(${SITE}/docs-assets/images/graph\\.png "Graph"\\)`));
    assert.match(page.export, new RegExp(`!\\[Short\\]\\(${SITE}/docs-assets/images/a%20b\\.png\\)`));
    assert.doesNotMatch(page.render + page.export, /^\[(g|short)\]:/m, "definitions are inlined and removed");
    assert.equal(page.images.length, 2);
  });

  test("reference-style images render as images Astro imports", async () => {
    const site = smallSite({
      "docs/guide/README.md": doc("Guide", "![Ref][g]\n\n[g]: ../images/graph.png"),
      "docs/images/graph.png": "png",
    });
    const page = guide(site);
    const astro = fs.realpathSync(fileURLToPath(new URL("../node_modules/astro", import.meta.url)));
    const { createSatteriMarkdownProcessor } = await import(path.join(astro, "../@astrojs/markdown-satteri/dist/index.js"));
    const renderer = await createSatteriMarkdownProcessor({});
    const { code, metadata } = await renderer.render(page.render, { fileURL: new URL(`file://${page.filePath}`), frontmatter: {} });
    const imgs = [...(code as string).matchAll(/<img\b[^>]*>/g)].map((m) => m[0]);
    assert.equal(imgs.length, 1);
    assert.match(imgs[0] as string, /__ASTRO_IMAGE_=.*&quot;src&quot;:&quot;\.\.\/images\/graph\.png&quot;/);
    assert.deepEqual([...metadata.localImagePaths], ["../images/graph.png"]);
  });
});

describe("link rewriting", () => {
  const body = [
    "[Angle](<../CONCEPTS.md>) and [plain](../CONCEPTS.md#terms \"Title\") and [ref][c].",
    "",
    "Inline `[code](../CONCEPTS.md)` stays.",
    "",
    "    [indented](../CONCEPTS.md)",
    "",
    "> ```md",
    "> [fenced](../CONCEPTS.md)",
    "> ```",
    "",
    "~~~",
    "[tilde](../CONCEPTS.md)",
    "~~~",
    "",
    '<a href="../CONCEPTS.md">html</a> and [unlisted](../INTERNAL.md) and [dir](../guide/) and [ext](https://example.com/x.md).',
    "",
    "[Same page](#section) and [escaped](../CONCEPTS\\_x.md) and [source](../../crates/sparkles\\_core/src/lib.rs).",
    "",
    "## Section",
    "",
    "[c]: ../CONCEPTS.md",
  ].join("\n");

  test("destinations are rewritten and code is left alone", () => {
    const site = smallSite({ "docs/guide/README.md": doc("Guide", body), "docs/INTERNAL.md": doc("Internal") });
    const { render } = guide(site);
    assert.match(render, /\[Angle\]\(<\/concepts\/>\)/);
    assert.match(render, /\[plain\]\(\/concepts\/#terms "Title"\)/);
    assert.match(render, /\[ref\]\(\/concepts\/\)/);
    assert.doesNotMatch(render, /^\[c\]:/m);
    assert.match(render, /`\[code\]\(\.\.\/CONCEPTS\.md\)`/);
    assert.match(render, /    \[indented\]\(\.\.\/CONCEPTS\.md\)/);
    assert.match(render, /> \[fenced\]\(\.\.\/CONCEPTS\.md\)/);
    assert.match(render, /\[tilde\]\(\.\.\/CONCEPTS\.md\)/);
    assert.match(render, /<a href="\/concepts\/">html<\/a>/);
    assert.match(render, / and unlisted and \[dir\]\(\/guide\/\)/);
    assert.match(render, /\[ext\]\(https:\/\/example\.com\/x\.md\)/);
    assert.match(render, /and escaped and \[source\]\(https:\/\/github\.com\/kclejeune\/sparkles\/blob\/main\/crates\/sparkles_core\/src\/lib\.rs\)/);
    assert.doesNotMatch(render, /github\.com\/kclejeune\/sparkles\/blob\/main\/[^)\s"]+\.md/);
    assert.match(render, /^# Guide$/m, "the render form keeps the title for heading ids");
  });

  test("exports drop the title and make same-page anchors absolute", () => {
    const site = smallSite({ "docs/guide/README.md": doc("Guide", body) });
    const page = guide(site);
    assert.match(page.render, /\[Same page\]\(#section\)/);
    assert.match(page.export, /\[Same page\]\(\/guide\/#section\)/);
    assert.doesNotMatch(page.export, /^# Guide$/m);
    assert.match(page.export, /`\[code\]\(\.\.\/CONCEPTS\.md\)`/);
  });

  test("approved references link to GitHub without publishing private or unlisted files", () => {
    const md = [
      "[Build](../DEVELOPMENT.md#installation) and [spec][spec].",
      "",
      "[**Private** *notes*](../plans/notes.md) and [other](../INTERNAL.md).",
      "",
      "[Draft](../plans/draft.json) and [directory](../plans/).",
      "",
      "Nested image: [![Graph](../images/graph.png)](../INTERNAL.md).",
      "",
      'Inline HTML <a href="../INTERNAL.md">internal</a> and anchor <a id="keep"></a>.',
      "",
      "<div><a href=\"../INTERNAL.md\">block</a></div>",
      "",
      "[spec]: ../specs/X14/SPEC.md#stage-1",
    ].join("\n");
    const site = smallSite({
      "docs/guide/README.md": doc("Guide", md),
      "docs/DEVELOPMENT.md": doc("Development"),
      "docs/specs/X14/SPEC.md": doc("Spec"),
      "docs/images/graph.png": "png",
    });

    const page = guide(site);
    for (const out of [page.render, page.export]) {
      assert.ok(out.includes("[Build](https://github.com/kclejeune/sparkles/blob/main/docs/DEVELOPMENT.md#installation)"));
      assert.ok(out.includes("[spec](https://github.com/kclejeune/sparkles/blob/main/docs/specs/X14/SPEC.md#stage-1)"));
      assert.ok(out.includes("**Private** *notes* and other."));
      assert.ok(out.includes("Draft and directory."));
      assert.ok(out.includes('Inline HTML internal and anchor <a id="keep"></a>.'));
      assert.ok(out.includes("<div>block</div>"));
      assert.doesNotMatch(out, /plans\/|INTERNAL\.md|^\[spec\]:/m);
    }
    assert.match(page.render, /Nested image: !\[Graph\]\(\.\.\/images\/graph\.png\)\./);
    assert.match(page.export, new RegExp(`Nested image: !\\[Graph\\]\\(${SITE}/docs-assets/images/graph\\.png\\)\\.`));
  });

  test("raw .md filename labels on published links are humanized without altering descriptive prose", () => {
    const pages: DocPage[] = [
      { id: "concepts", label: "Core Concepts", sources: ["CONCEPTS.md"] },
      { id: "usage", label: "Usage", sources: ["USAGE.md"] },
      { id: "benchmarks/index", label: "Overview", title: "Benchmarks", sources: ["BENCHMARKS.md"] },
      { id: "benchmarks/methodology", label: "Methodology", sources: ["BENCHMARKING.md"] },
      { id: "benchmarks/w", label: "W", sources: ["benchmarks/w/README.md", "benchmarks/w/RESULTS.md"] },
      { id: "guide/index", label: "Guide", sources: ["guide/README.md"] },
    ];
    const md = [
      "See [USAGE.md](../USAGE.md), [../CONCEPTS.md](../CONCEPTS.md#terms), and [`USAGE.md`](../USAGE.md#cli).",
      "",
      "Benchmarks: [BENCHMARKS.md](../BENCHMARKS.md), [BENCHMARKING.md](../BENCHMARKING.md#hosts), and [docs/benchmarks/w/RESULTS.md](../benchmarks/w/RESULTS.md).",
      "",
      "Reference: [CONCEPTS.md][c] and [USAGE.md].",
      "",
      "Descriptive prose stays: [the usage guide](../USAGE.md) and [see USAGE.md for flags](../USAGE.md).",
      "",
      "Code stays: `[USAGE.md](../USAGE.md)` and `USAGE.md`.",
      "",
      '<a href="../CONCEPTS.md">CONCEPTS.md</a> and <a href="../USAGE.md">the usage doc</a>.',
      "",
      "[c]: ../CONCEPTS.md",
      "[USAGE.md]: ../USAGE.md",
    ].join("\n");

    const { repoRoot, docsDir } = fixture({
      "docs/CONCEPTS.md": doc("Core concepts"),
      "docs/USAGE.md": doc("Usage"),
      "docs/BENCHMARKS.md": doc("Benchmarks"),
      "docs/BENCHMARKING.md": doc("Running benchmarks"),
      "docs/benchmarks/w/README.md": doc("W"),
      "docs/benchmarks/w/RESULTS.md": doc("W results"),
      "docs/guide/README.md": doc("Guide", md),
    });
    const site = createDocsSite({ repoRoot, docsDir, pages, assetDirs: ["images"] });
    const { render, export: exported } = site.preparePage(pages[5] as DocPage);

    for (const out of [render, exported]) {
      assert.match(out, /See \[Usage\]\(\/usage\/\), \[Core Concepts\]\(\/concepts\/#terms\), and \[Usage\]\(\/usage\/#cli\)\./);
      assert.match(
        out,
        /Benchmarks: \[Benchmarks\]\(\/benchmarks\/\), \[Methodology\]\(\/benchmarks\/methodology\/#hosts\), and \[W\]\(\/benchmarks\/w\/#results\)\./,
      );
      assert.match(out, /Reference: \[Core Concepts\]\(\/concepts\/\) and \[Usage\]\(\/usage\/\)\./);
      assert.match(out, /Descriptive prose stays: \[the usage guide\]\(\/usage\/\) and \[see USAGE\.md for flags\]\(\/usage\/\)\./);
      assert.match(out, /Code stays: `\[USAGE\.md\]\(\.\.\/USAGE\.md\)` and `USAGE\.md`\./);
      assert.match(out, /<a href="\/concepts\/">Core Concepts<\/a> and <a href="\/usage\/">the usage doc<\/a>\./);
    }

    assert.equal(isRawMarkdownFilenameLabel("USAGE.md"), true);
    assert.equal(isRawMarkdownFilenameLabel("../USAGE.md"), true);
    assert.equal(isRawMarkdownFilenameLabel("`API.md`"), true);
    assert.equal(isRawMarkdownFilenameLabel("docs/benchmarks/writes/RESULTS.md"), true);
    assert.equal(isRawMarkdownFilenameLabel("the usage guide"), false);
    assert.equal(isRawMarkdownFilenameLabel("see API.md for details"), false);
  });

  test("BENCHMARKING.md is published at /benchmarks/methodology/ and linked internally", () => {
    const methodology = DOC_PAGES.find((p) => p.id === "benchmarks/methodology");
    assert.ok(methodology, "benchmarks/methodology must be listed in docs-manifest.ts");
    assert.equal(methodology.label, "Running benchmarks");
    assert.deepEqual(methodology.sources, ["BENCHMARKING.md"]);
    assert.equal(routeOf(methodology.id), "/benchmarks/methodology/");
    assert.ok(methodology.description && methodology.description.length > 0);

    assert.equal(
      docsSite.resolveLink("BENCHMARKING.md", path.join(DOCS_DIR, "BENCHMARKS.md")),
      "/benchmarks/methodology/",
    );
    assert.equal(
      docsSite.resolveLink("../../BENCHMARKING.md#choosing-a-host", path.join(DOCS_DIR, "benchmarks/writes/README.md")),
      "/benchmarks/methodology/#choosing-a-host",
    );
    assert.equal(docsSite.resolveLink("ROADMAP.md", path.join(DOCS_DIR, "BENCHMARKS.md")), "https://github.com/kclejeune/sparkles/blob/main/docs/ROADMAP.md");
    assert.equal(
      docsSite.resolveLink("../../README.md#getting-started", path.join(DOCS_DIR, "features/mcp-and-ask.md")),
      "https://github.com/kclejeune/sparkles/blob/main/README.md#getting-started",
    );
    assert.equal(
      docsSite.resolveLink("../../README.md#http-query", path.join(DOCS_DIR, "deploy/access-control.md")),
      "https://github.com/kclejeune/sparkles/blob/main/README.md#http-query",
    );
    assert.equal(
      docsSite.resolveLink("../plans/notes.md", path.join(DOCS_DIR, "features/mcp-and-ask.md")),
      null,
    );
    assert.equal(
      docsSite.resolveLink("benchmarks/engine/RESULTS.md#results", path.join(DOCS_DIR, "BENCHMARKING.md")),
      "/benchmarks/engine/#results",
    );
    assert.equal(
      docsSite.resolveLink("benchmarks/el-classification/RESULTS.md#results", path.join(DOCS_DIR, "BENCHMARKING.md")),
      "https://github.com/kclejeune/sparkles/blob/main/docs/benchmarks/el-classification/RESULTS.md#results",
    );

    const overview = docsSite.preparePage(DOC_PAGES.find((p) => p.id === "benchmarks/index") as DocPage);
    assert.match(overview.render, /\[Running benchmarks\]\(\/benchmarks\/methodology\/\)/);
    assert.ok(overview.render.includes("](/benchmarks/comparison/)"));
  });
});

describe("joined workload pages", () => {
  const files = {
    "docs/benchmarks/w/README.md": doc("W", "## Method\n\nSee [results](RESULTS.md) and [a table](RESULTS.md#method).\n\n```md\n# not a heading\n```"),
    "docs/benchmarks/w/RESULTS.md": doc("W results", "## Method\n\n[Back](#method) and [top](#w-results).\n\n### Detail"),
    "docs/CONCEPTS.md": doc("Core concepts", "[W](benchmarks/w/RESULTS.md#detail) and [W results](benchmarks/w/RESULTS.md)."),
  };

  test("the report precedes the workload method and keeps the README title and metadata", () => {
    const site = smallSite(files);
    const page = site.preparePage(PAGES[2] as DocPage);
    assert.match(page.render, /^# W$/m);
    assert.match(page.frontmatter, /description: W page\./);
    assert.equal(page.filePath, path.join(site.docsDir, "benchmarks/w/README.md"));
    for (const text of [page.render, page.export]) {
      assert.deepEqual(text.match(/^#{2,6} .+$/gm)?.map((h) => h.split(" {#")[0]), [
        "## Results", "### Method", "#### Detail", "## Workload method", "### Method",
      ]);
    }
    assert.doesNotMatch(page.export, /\{#/);
    assert.match(page.export, /\[Workload method\]\(\/benchmarks\/w\/#workload-method\)/);
    assert.doesNotMatch(page.render, /W results/);
    assert.match(page.render, /# not a heading/, "fenced code keeps its text");
    assert.doesNotMatch(page.export, /^# W$/m);
    assert.equal((page.export.match(/^## Results$/gm) ?? []).length, 1);
  });

  test("each source keeps its own reference definitions when joined", () => {
    const site = smallSite({
      "docs/benchmarks/w/README.md": doc("W", "See the [report] and [the other][r].\n\n[report]: ../../CONCEPTS.md\n[r]: https://example.com/a"),
      "docs/benchmarks/w/RESULTS.md": doc("W results", "See the [report] and [the other][r].\n\n[report]: ../../guide/README.md\n[R]: https://example.com/b"),
    });
    for (const text of [site.preparePage(PAGES[2] as DocPage).render, site.preparePage(PAGES[2] as DocPage).export]) {
      const [results, methodology] = text.split(/^## Workload method\b/m);
      assert.match(methodology as string, /\[report\]\(\/concepts\/\) and \[the other\]\(https:\/\/example\.com\/a\)/);
      assert.match(results as string, /\[report\]\(\/guide\/\) and \[the other\]\(https:\/\/example\.com\/b\)/);
      assert.doesNotMatch(text, /^\[(report|r)\]:/im);
    }
  });

  test("Astro and the table of contents keep published ids when both sources repeat headings", async () => {
    const site = smallSite({
      "docs/benchmarks/w/README.md": doc("W", "## Results\n\n## Résumé\n\n## Workload method"),
      "docs/benchmarks/w/RESULTS.md": doc("W results", "[Methodology](README.md)\n\n## Résumé\n\n## Résumé"),
      "docs/guide/README.md": doc("Guide", "[Methodology](../benchmarks/w/README.md)"),
    });
    const page = site.preparePage(PAGES[2]!);
    const astro = fs.realpathSync(fileURLToPath(new URL("../node_modules/astro", import.meta.url)));
    const { createSatteriMarkdownProcessor } = await import(path.join(astro, "../@astrojs/markdown-satteri/dist/index.js"));
    const renderer = await createSatteriMarkdownProcessor({
      features: { headingAttributes: true },
      hastPlugins: [docsPages()],
      syntaxHighlight: false,
    });
    // Use a real manifest path so docsPages removes the README H1 as in production.
    const fileURL = pathToFileURL(path.join(DOCS_DIR, "benchmarks/watdiv/README.md"));
    const { code, metadata } = await renderer.render(page.render, { fileURL, frontmatter: {} });
    for (const source of [page, guide(site)]) {
      for (const text of [source.render, source.export]) {
        assert.ok(text.includes("[Methodology](/benchmarks/w/#workload-method-1)"));
      }
    }
    const ids = ["results-1", "résumé-1", "résumé-2", "workload-method-1", "results", "résumé", "workload-method"];
    assert.deepEqual(metadata.headings.map((h: { slug: string }) => h.slug), ids);
    assert.deepEqual([...(code as string).matchAll(/<h[2-6] id="([^"]+)">/g)].map((m) => m[1]), ids);
    const [report, method] = metadata.headings.filter((h: { depth: number }) => h.depth === 2);
    assert.deepEqual(workloadLinks(page.page.id, report.slug, method.slug).map((link) => link.href), [
      "/benchmarks/w/#results-1", "/benchmarks/w/#workload-method-1", "/benchmarks/reference/", "/benchmarks/methodology/",
    ]);
    assert.ok(page.export.includes("[Results](/benchmarks/w/#results-1)"));
    assert.ok(page.export.includes("[Workload method](/benchmarks/w/#workload-method-1)"));
  });

  test("an encoded fragment into RESULTS.md finds the results' duplicate heading", () => {
    const site = smallSite({
      "docs/benchmarks/w/README.md": doc("W", "## Résumé\n\n[Results résumé](RESULTS.md#r%C3%A9sum%C3%A9)"),
      "docs/benchmarks/w/RESULTS.md": doc("W results", "## Résumé\n\n[Here](#r%C3%A9sum%C3%A9)"),
      "docs/CONCEPTS.md": doc("Core concepts", "[W](benchmarks/w/RESULTS.md#r%C3%A9sum%C3%A9)"),
    });
    const page = site.preparePage(PAGES[2] as DocPage);
    assert.match(page.render, /\[Results résumé\]\(\/benchmarks\/w\/#r%C3%A9sum%C3%A9-1\)/);
    assert.match(page.render, /\[Here\]\(#r%C3%A9sum%C3%A9-1\)/);
    assert.match(site.preparePage(PAGES[0] as DocPage).render, /\[W\]\(\/benchmarks\/w\/#r%C3%A9sum%C3%A9-1\)/);
  });

  test("invalidating anchors maps links again after a source changes", () => {
    const site = smallSite(files);
    assert.match(site.preparePage(PAGES[0] as DocPage).render, /\[W\]\(\/benchmarks\/w\/#detail\)/);
    fs.writeFileSync(path.join(site.docsDir, "benchmarks/w/README.md"), doc("W", "## Detail\n\n## Method"));
    site.invalidateAnchors();
    assert.match(site.preparePage(PAGES[0] as DocPage).render, /\[W\]\(\/benchmarks\/w\/#detail-1\)/);
  });

  test("links into RESULTS.md point at the joined page's ids", () => {
    const site = smallSite(files);
    const page = site.preparePage(PAGES[2] as DocPage);
    assert.match(page.render, /\[results\]\(#results\)|\[results\]\(\/benchmarks\/w\/#results\)/);
    // `Method` appears in both files, so the results' copy takes `method-1`.
    assert.match(page.render, /\[a table\]\(\/benchmarks\/w\/#method-1\)/);
    assert.match(page.render, /\[Back\]\(#method-1\)/);
    assert.match(page.render, /\[top\]\(#results\)/);
    assert.match(page.export, /\[Back\]\(\/benchmarks\/w\/#method-1\)/);
    const concepts = site.preparePage(PAGES[0] as DocPage);
    assert.match(concepts.render, /\[W\]\(\/benchmarks\/w\/#detail\)/);
    assert.match(concepts.render, /\[W results\]\(\/benchmarks\/w\/#results\)/);
  });
});

describe("docsPages presentation deduplication", () => {
  test("drops a duplicate leading body paragraph matching frontmatter subtitle while keeping prose and links intact", async () => {
    const astro = fs.realpathSync(fileURLToPath(new URL("../node_modules/astro", import.meta.url)));
    const { createSatteriMarkdownProcessor } = await import(
      path.join(astro, "../@astrojs/markdown-satteri/dist/index.js")
    );
    const renderer = await createSatteriMarkdownProcessor({
      hastPlugins: [docsPages()],
      syntaxHighlight: false,
    });

    const fileURL = pathToFileURL(path.join(DOCS_DIR, "BENCHMARKS.md"));
    const matching = await renderer.render("# Benchmarks\n\nExact description.\n\nBody paragraph.\n", {
      fileURL,
      frontmatter: { subtitle: "Exact description." },
    });
    assert.doesNotMatch(matching.code as string, /<h1\b/, "should drop duplicate H1");
    assert.ok(
      !(matching.code as string).includes("<p>Exact description.</p>"),
      "should drop duplicate leading description paragraph",
    );
    assert.ok((matching.code as string).includes("<p>Body paragraph.</p>"));

    // Preserves non-matching first paragraphs, paragraphs containing links, and later repeats.
    const nonMatching = await renderer.render("# Title\n\nDifferent intro.\n\nExact description.\n", {
      fileURL,
      frontmatter: { subtitle: "Exact description." },
    });
    assert.ok((nonMatching.code as string).includes("<p>Different intro.</p>"));
    assert.ok((nonMatching.code as string).includes("<p>Exact description.</p>"));

    const linkedIntro = await renderer.render("# Title\n\n[Exact description.](/benchmarks/)\n", {
      fileURL,
      frontmatter: { subtitle: "Exact description." },
    });
    assert.ok((linkedIntro.code as string).includes("<a href=\"/benchmarks/\">Exact description.</a>"));
  });
});

describe("check-dist", () => {
  test("a reference-style image defined with a GitHub viewer URL fails", () => {
    const { repoRoot } = fixture({
      "dist/guide/index.md": "---\ntitle: Guide\n---\n\n![Graph][g]\n\n[g]: https://github.com/o/r/blob/main/docs/images/graph.png\n",
      "dist/llms-full.txt": "# Guide\n",
    });
    const script = fileURLToPath(new URL("../scripts/check-dist.ts", import.meta.url));
    const run = spawnSync(process.execPath, [script, path.join(repoRoot, "dist")], { encoding: "utf8" });
    assert.equal(run.status, 1);
    assert.match(run.stderr, /\/guide\/index\.md:5: image https:\/\/github\.com\/o\/r\/blob\/main\/docs\/images\/graph\.png serves GitHub's HTML viewer/);
  });
});

describe("escapeCurrencyDollars", () => {
  test("escapes USD currency amounts while preserving inline and display TeX math and code", () => {
    const fixtures: Array<[string, string, string]> = [
      [
        "currency caps and bold table cell",
        "Cost was $0.0032/correct and $51.72 under a $45 cap (table cell: **$0.31**).",
        "Cost was \\$0.0032/correct and \\$51.72 under a \\$45 cap (table cell: **\\$0.31**).",
      ],
      [
        "paired prices, range, single, negative delta, and rate",
        "Paired prices: $12 and $15, range $12-$15, single $0.05, delta $-0.05, rate $1,200/month.",
        "Paired prices: \\$12 and \\$15, range \\$12-\\$15, single \\$0.05, delta \\$-0.05, rate \\$1,200/month.",
      ],
      [
        "paired signed deltas",
        "Paired signed delta: ($-0.05) and ($+0.05).",
        "Paired signed delta: (\\$-0.05) and (\\$+0.05).",
      ],
      [
        "inline math with numeric prefixes, vertical bars, braces, and multi-letter identifiers",
        "Inline math: $\\mathcal{I} = (\\Delta^{\\mathcal{I}}, \\cdot^{\\mathcal{I}})$, $0.05 + 2$, $1 + 2$, $0 \\le x$, $2^k$, $2^{|V|}$, $2^{|V| + |E|}$, and $2xy$ branches.",
        "Inline math: $\\mathcal{I} = (\\Delta^{\\mathcal{I}}, \\cdot^{\\mathcal{I}})$, $0.05 + 2$, $1 + 2$, $0 \\le x$, $2^k$, $2^{|V|}$, $2^{|V| + |E|}$, and $2xy$ branches.",
      ],
      [
        "standalone numeric-leading math regressions",
        "$2^{|V|}$ and $2xy$ and $0.05 + 2$ and $1 + 2$",
        "$2^{|V|}$ and $2xy$ and $0.05 + 2$ and $1 + 2$",
      ],
      [
        "mixed inline math and currency",
        "Mixed math and currency: $0.05 + 2$ costs $0.10, and $12 precedes $x + 1$.",
        "Mixed math and currency: $0.05 + 2$ costs \\$0.10, and \\$12 precedes $x + 1$.",
      ],
      [
        "unbalanced delimiter and multi-word prose",
        "Bad spans: $12 | x$ and $12 per month$ and $2^{|V}$.",
        "Bad spans: \\$12 | x$ and \\$12 per month$ and \\$2^{|V}$.",
      ],
      [
        "single-line inline code span",
        "Code span: `echo $51.72` stays untouched.",
        "Code span: `echo $51.72` stays untouched.",
      ],
      [
        "multiline inline code span",
        "Multiline code: `echo\n$12 and $15` stays untouched.",
        "Multiline code: `echo\n$12 and $15` stays untouched.",
      ],
      [
        "nested backtick inline code span",
        "Nested code: ``echo `$0.05`\nand $-0.05`` stays untouched.",
        "Nested code: ``echo `$0.05`\nand $-0.05`` stays untouched.",
      ],
      [
        "fenced code block",
        "```sh\necho $51.72\n```",
        "```sh\necho $51.72\n```",
      ],
      [
        "blockquoted fenced code block followed by quoted currency",
        "> ```sh\n> echo $12 and $15\n> ```\n> Quoted price: $0.05 and $12.",
        "> ```sh\n> echo $12 and $15\n> ```\n> Quoted price: \\$0.05 and \\$12.",
      ],
      [
        "unclosed backtick still escapes currency",
        "Unclosed ` backtick still escapes $12 and $15.",
        "Unclosed ` backtick still escapes \\$12 and \\$15.",
      ],
      [
        "display math block",
        "$$\n\\mathcal{K} \\models \\alpha\n$$",
        "$$\n\\mathcal{K} \\models \\alpha\n$$",
      ],
      [
        "currency followed by inline math with vertical bars",
        "Budget is $12 and $-0.05 delta, whereas subsets number $2^{|V|}$ and monomials read $2xy$.",
        "Budget is \\$12 and \\$-0.05 delta, whereas subsets number $2^{|V|}$ and monomials read $2xy$.",
      ],
      [
        "spaced two-letter variable product",
        "$2 xy + 1$",
        "$2 xy + 1$",
      ],
      [
        "currency followed by emphasized inline math",
        "Pay $12 for *$n$ items*.",
        "Pay \\$12 for *$n$ items*.",
      ],
    ];
    for (const [name, input, expected] of fixtures) {
      assert.equal(escapeCurrencyDollars(input), expected, name);
    }
  });
});
