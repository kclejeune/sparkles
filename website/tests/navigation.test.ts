import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import {
  DOC_PAGES, DOC_SECTIONS, primaryNavigation, routeOf, sidebarItems, type DocSection,
} from "../src/lib/docs-manifest.ts";
import { docsSite } from "../src/lib/docs-source.ts";
import { chartMarkdown, featuredMeasurement, getBenchmarkCharts } from "../src/lib/benchmark-charts.ts";

test("primary destinations match the sidebar and identify nested pages without prefix matches", () => {
  const links = primaryNavigation("/");
  assert.deepEqual(links.map((link) => [link.label, link.href]), [
    ["Get started", "/get-started/"],
    ["Learn", "/learn/"],
    ["Guides", "/guides/"],
    ["Deploy", "/deploy/"],
    ["Reference", "/reference/"],
    ["Benchmarks", "/benchmarks/"],
    ["Compare", "/comparison/"],
  ]);
  assert.ok(!links.some((link) => link.active));
  const flattenRoutes = (items: ReturnType<typeof sidebarItems>): string[] =>
    items.flatMap((item) =>
      typeof item === "string"
        ? [routeOf(item)]
        : [...(item.landing ? [item.landing] : []), ...flattenRoutes(item.items)],
    );
  assert.deepEqual(flattenRoutes(sidebarItems()), DOC_PAGES.map((doc) => routeOf(doc.id)));
  for (const { id } of DOC_PAGES) {
    const route = routeOf(id);
    const active = primaryNavigation(route).filter((link) => link.active);
    assert.equal(active.length, 1, route);
    assert.equal(active[0]!.current, route === active[0]!.href);
    assert.deepEqual(primaryNavigation(route.slice(0, -1)), primaryNavigation(route));
  }
  assert.equal(primaryNavigation("/getting-started/").find((link) => link.active)?.label, "Get started");
  assert.equal(primaryNavigation("/use-cases/agent-memory/").find((link) => link.active)?.label, "Learn");
  assert.equal(primaryNavigation("/querying/incremental-views/").find((link) => link.active)?.label, "Guides");
  assert.equal(primaryNavigation("/deploy/configure/").find((link) => link.active)?.label, "Deploy");
  assert.equal(primaryNavigation("/reference/cli/").find((link) => link.active)?.label, "Reference");
  assert.equal(primaryNavigation("/benchmarks/watdiv/").find((link) => link.active)?.label, "Benchmarks");
  assert.equal(primaryNavigation("/compare/migration/").find((link) => link.active)?.label, "Compare");
  assert.ok(!primaryNavigation("/benchmarks/unknown/").some((link) => link.active));
});

test("the sidebar includes all seven top-level sections including Benchmarks and Compare", () => {
  const allSections = ["Get started", "Learn", "Guides", "Deploy", "Reference", "Benchmarks", "Compare"];
  assert.deepEqual(DOC_SECTIONS.map(({ label }) => label), allSections);
  assert.deepEqual(
    sidebarItems().map((item) => (typeof item === "string" ? item : item.label)),
    allSections,
  );
});

test("each docs section opens with a landing page that links to its focused pages", () => {
  for (const section of DOC_SECTIONS.slice(0, 5)) {
    const landing = section.overview;
    assert.ok(landing.sources[0].endsWith("/README.md"), section.label);
    const text = docsSite.preparePage(landing).render;
    const groups = (section.groups ?? [])
      .filter((group) => !group.collapsed)
      .map((group) => group.overview ?? group.pages[0]!);
    for (const { id } of [...section.pages, ...groups]) {
      assert.ok(text.includes(`](${routeOf(id)}`), `${section.label} should link to ${routeOf(id)}`);
    }
  }
});

test("the Learn map and chapter overviews link to every section in sidebar order", () => {
  const learn = DOC_SECTIONS.find((section) => section.label === "Learn")!;
  const groups = learn.groups ?? [];
  assert.deepEqual(groups.map((group) => group.overview?.id), [
    "learn/rdf-graphs", "learn/sparql", "learn/ontologies-and-reasoning",
    "learn/validation/index", "learn/analytics/index", "learn/internals/index", "use-cases/index",
  ]);
  const map = docsSite.preparePage(learn.overview).render.split("## Chapter map")[1]!;
  let previous = -1;
  for (const chapter of groups.slice(0, -1)) {
    const overview = chapter.overview!;
    const intro = docsSite.preparePage(overview).render;
    assert.ok(chapter.pages.length >= 3, chapter.label);
    for (const doc of [overview, ...chapter.pages]) {
      const link = `](${routeOf(doc.id)})`;
      const position = map.indexOf(link);
      assert.ok(position > previous, `Missing or misplaced chapter map link ${link}`);
      previous = position;
      if (doc !== overview) assert.ok(intro.includes(link), `${chapter.label} should link to ${doc.id}`);
    }
  }
});

test("the quick start links to learn and use cases and the workbench sits in the docs", () => {
  assert.equal(DOC_PAGES.find(({ id }) => id === "learn"), undefined);
  assert.equal(DOC_PAGES.find(({ id }) => id.startsWith("examples/museum")), undefined);
  const start = docsSite.preparePage(DOC_PAGES.find(({ id }) => id === "getting-started")!);
  assert.ok(start.render.includes("](/learn/)"));
  assert.ok(start.render.includes("](/use-cases/)"));
  assert.equal(primaryNavigation("/visualization/ontology-workbench/").find((link) => link.active)?.label, "Guides");
  assert.equal(primaryNavigation("/visualization/explore-and-query/").find((link) => link.active)?.label, "Guides");
});

test("homepage and benchmark overview select one published WatDiv measurement", () => {
  const featured = featuredMeasurement();
  const overview = getBenchmarkCharts("benchmarks/index")!.tabs!.flatMap((tab) => tab.charts);
  const selected = overview.find((chart) => chart.id === "overview-watdiv")!;
  assert.equal(featured.href, selected.href);
  assert.equal(featured.value, selected.headline);
  assert.equal(featured.value, "4.63 ms");

  const indexSource = fs.readFileSync(
    path.resolve(path.dirname(new URL(import.meta.url).pathname), "../src/pages/index.astro"),
    "utf8",
  );
  const homepageIds = [
    "overview-elk-go",
    "overview-load-dbpedia",
    "overview-watdiv",
  ];
  for (const id of homepageIds) {
    assert.ok(indexSource.includes(`"${id}"`), `homepage should select ${id}`);
    assert.ok(overview.some((chart) => chart.id === id), `overview should provide ${id}`);
  }
});

test("the chart export includes every panel, its scope, measurements and notes", () => {
  for (const page of DOC_PAGES) {
    const section = getBenchmarkCharts(page.id);
    if (!section) continue;
    const text = chartMarkdown(section).replace(/\\(.)/g, "$1");
    assert.ok(text.includes(section.summary));
    if (section.footnote) assert.ok(text.includes(section.footnote));
    for (const chart of section.tabs?.flatMap((tab) => tab.charts) ?? section.charts ?? []) {
      assert.ok(text.includes(chart.title) && text.includes(chart.subtitle), chart.id);
      assert.ok(text.includes(chart.headline), chart.id);
      if (chart.badge) assert.ok(text.includes(chart.badge), chart.id);
      for (const bar of chart.bars) assert.ok(text.includes(bar.display), chart.id);
      if (chart.caption) assert.ok(text.includes(chart.caption), chart.id);
      if (chart.methodHref) assert.ok(text.includes(`](${chart.methodHref})`), `${chart.id} methodHref`);
      if (chart.href) assert.ok(text.includes(`](${chart.href})`), `${chart.id} href`);
    }
  }
});

test("homepage keeps the hero, lists the fast-path entries and includes the workbench preview and benchmarks", () => {
  const pagesDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), "../src/pages");
  const indexSource = fs.readFileSync(path.join(pagesDir, "index.astro"), "utf8");
  assert.ok(indexSource.includes("Semantic Web,"));
  assert.ok(indexSource.includes("made fabulous"));
  assert.ok(indexSource.includes("designPrinciples.map"));
  assert.ok(indexSource.includes("personaPaths.map"));
  assert.ok(indexSource.includes("benchmarkTabs.map"));
  assert.ok(indexSource.includes("image: ontologyPreviewImg"));

  const llmsSource = fs.readFileSync(path.join(pagesDir, "llms.txt.ts"), "utf8");
  assert.match(llmsSource, /WebMCP searches this documentation/);
  assert.match(llmsSource, /Sparkles MCP.*\/ai\/#mcp-server/);

  const overview = getBenchmarkCharts("benchmarks/index")!.tabs!.flatMap((tab) => tab.charts);
  for (const chart of overview) {
    assert.ok(chart.href, `${chart.id} should link to results`);
    assert.ok(chart.methodHref, `${chart.id} should link to methods`);
    assert.notEqual(chart.href, chart.methodHref, `${chart.id} methods and results links should be distinct`);
  }
});

test("sidebar pages use noun phrases, not questions or instructions", () => {
  const lead = /^(?:what|why|how|when|where|which|choose|find|learn|migrate|run|set up|compare|install)\b/i;
  const labels = DOC_PAGES.map((page) => page.label).filter((label) => lead.test(label));
  assert.deepEqual(labels, []);
});

test("sidebar hierarchy stays balanced with uniform overviews and no single-item subgroups", () => {
  const directPageCount = (section: DocSection): number =>
    (section.overview ? 1 : 0) + section.pages.length + (section.afterGroups?.length ?? 0);

  const totalItemCount = (section: DocSection): number =>
    directPageCount(section) + (section.groups?.length ?? 0);

  const checkSection = (section: DocSection, depth: number, trail: string): void => {
    const ungrouped = directPageCount(section);
    assert.ok(
      ungrouped <= 8,
      `${trail} has ${ungrouped} ungrouped direct items (max 8); split into subgroups`,
    );

    if (depth === 0) {
      assert.ok(section.overview, `top-level section "${section.label}" must declare an overview landing page`);
    } else {
      const items = totalItemCount(section);
      assert.ok(
        items >= 2,
        `subgroup ${trail} has only ${items} item(s) (min 2); promote directly under its parent or merge with siblings`,
      );
    }

    const parentLower = section.label.trim().toLowerCase();
    for (const child of [...section.pages, ...(section.afterGroups ?? [])]) {
      assert.notEqual(
        child.label.trim().toLowerCase(),
        parentLower,
        `${trail} repeats its own label as child "${child.label}" (use overview instead)`,
      );
    }

    for (const group of section.groups ?? []) {
      checkSection(group, depth + 1, `${trail} → ${group.label}`);
    }
  };

  const collectSectionPages = (section: DocSection): string[] => [
    ...(section.overview ? [section.overview.label] : []),
    ...section.pages.map((p) => p.label),
    ...(section.groups ?? []).flatMap(collectSectionPages),
    ...(section.afterGroups ?? []).map((p) => p.label),
  ];

  for (const section of DOC_SECTIONS) {
    checkSection(section, 0, section.label);
    const labels = collectSectionPages(section).map((l) => l.trim().toLowerCase());
    assert.equal(
      new Set(labels).size,
      labels.length,
      `section "${section.label}" has duplicate page labels`,
    );
  }

  // Every top-level sidebar config group exposes its landing route for uniform "Overview" rendering.
  for (const item of sidebarItems()) {
    assert.ok(typeof item !== "string" && item.landing, `top-level sidebar item should define landing`);
  }
});
