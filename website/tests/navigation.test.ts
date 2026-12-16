import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { DOC_PAGES, MUSEUM_ID, MUSEUM_TASKS, primaryNavigation, routeOf, sidebarItems } from "../src/lib/docs-manifest.ts";
import { docsSite, DOCS_DIR, GITHUB_REPO, GITHUB_BRANCH } from "../src/lib/docs-source.ts";
import { chartMarkdown, featuredMeasurement, getBenchmarkCharts } from "../src/lib/benchmark-charts.ts";

test("primary destinations match the sidebar and identify nested pages without prefix matches", () => {
  const links = primaryNavigation("/");
  assert.deepEqual(links.map((link) => [link.label, link.href]), [
    ["Overview", "/features/"], ["Get started", "/getting-started/"], ["Guides", "/querying/"],
    ["Architecture", "/concepts/"], ["Reference", "/reference/cli/"], ["Benchmarks", "/benchmarks/"],
  ]);
  assert.ok(!links.some((link) => link.active));
  const flatten = (items: ReturnType<typeof sidebarItems>): string[] =>
    items.flatMap((item) => typeof item === "string" ? [item] : flatten(item.items));
  assert.deepEqual(flatten(sidebarItems()), DOC_PAGES.map((doc) => doc.id));
  for (const { id } of DOC_PAGES) {
    const route = routeOf(id);
    const active = primaryNavigation(route).filter((link) => link.active);
    assert.equal(active.length, 1, route);
    assert.equal(active[0]!.current, route === active[0]!.href);
    assert.deepEqual(primaryNavigation(route.slice(0, -1)), primaryNavigation(route));
  }
  assert.equal(primaryNavigation("/querying/incremental-views/").find((link) => link.active)?.label, "Guides");
  assert.equal(primaryNavigation("/benchmarks/watdiv/").find((link) => link.active)?.label, "Benchmarks");
  assert.ok(!primaryNavigation("/benchmarks/unknown/").some((link) => link.active));
});

test("Get started links to the museum tutorial and Web workbench sits under Guides", () => {
  assert.equal(DOC_PAGES.find(({ id }) => id === "learn"), undefined);
  const start = docsSite.preparePage(DOC_PAGES.find(({ id }) => id === "getting-started")!);
  assert.ok(start.render.includes("](/examples/museum/)"));
  assert.ok(primaryNavigation(routeOf(MUSEUM_ID)).some((link) => link.label === "Get started" && link.active && !link.current));
  assert.equal(primaryNavigation("/visualization/ontology-workbench/").find((link) => link.active)?.label, "Guides");
  assert.equal(primaryNavigation("/visualization/explore-and-query/").find((link) => link.active)?.label, "Guides");
});

test("only the museum guides are published and both versions link the tasks and six repository fixtures", () => {
  const museum = DOC_PAGES.find(({ id }) => id === MUSEUM_ID)!;
  assert.deepEqual(DOC_PAGES.flatMap((page) => page.sources).filter((s) => s.startsWith("examples/")), [
    "examples/museum/README.md",
    "examples/museum/ontology-and-validation.md",
    "examples/museum/memory-and-evidence.md",
  ]);
  const prepared = docsSite.preparePage(museum);
  assert.deepEqual(prepared.images, []);
  for (const { anchor } of MUSEUM_TASKS) {
    assert.ok(prepared.render.includes(`](#${anchor})`));
    assert.ok(prepared.export.includes(`](${routeOf(museum.id)}#${anchor})`));
  }
  for (const fixture of ["collection.ttl", "register.json", "identity.ru", "vale.rq", "shapes.ttl", "correction.json"]) {
    const name = `examples/museum/${fixture}`;
    assert.ok(fs.lstatSync(path.join(DOCS_DIR, name)).isFile());
    const link = `${GITHUB_REPO}/blob/${GITHUB_BRANCH}/docs/${name}`;
    assert.ok(prepared.render.includes(link) && prepared.export.includes(link), link);
  }
  assert.match(prepared.export, /West Pier,1934,Mira Vale/);
  assert.match(prepared.export, /Breakwater,1941,M\. Vale/);
  assert.match(prepared.export, /Engraved by Theo Reed after a sketch by Mira Vale/);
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
    "overview-watdiv",
    "overview-tput-10m",
    "overview-load-dbpedia",
    "overview-nemo-lubm100",
    "overview-elk-go",
    "overview-dl-horn-konclude",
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

test("homepage preserves the hero and design principles while leading with museum tasks and separate chart links", () => {
  const pagesDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), "../src/pages");
  const indexSource = fs.readFileSync(path.join(pagesDir, "index.astro"), "utf8");
  assert.ok(indexSource.includes("Semantic Web,"));
  assert.ok(indexSource.includes("made fabulous"));
  assert.ok(indexSource.includes("MUSEUM_TASKS"));
  for (const { anchor } of MUSEUM_TASKS) {
    assert.ok(indexSource.includes(`"${anchor}"`), `homepage should describe museum task ${anchor}`);
  }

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
