import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import {
  DOC_PAGES, DOC_SECTIONS, primaryNavigation, routeOf, sidebarItems, type DocSection,
} from "../src/lib/docs-manifest.ts";
import { docsSite } from "../src/lib/docs-source.ts";
import { chartMarkdown, featuredMeasurement, getBenchmarkCharts } from "../src/lib/benchmark-charts.ts";
import { LANDING_CONFORMANCE } from "../src/lib/landing-conformance.ts";

test("primary destinations match the sidebar and identify nested pages without prefix matches", () => {
  const links = primaryNavigation("/");
  assert.deepEqual(links.map((link) => [link.label, link.href]), [
    ["Get started", "/get-started/"],
    ["Learn", "/learn/"],
    ["Features", "/features/"],
    ["Deploy", "/deploy/"],
    ["Reference", "/reference/"],
    ["Benchmarks", "/benchmarks/"],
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
  assert.equal(primaryNavigation("/get-started/quick-start/").find((link) => link.active)?.label, "Get started");
  assert.equal(primaryNavigation("/get-started/migration/").find((link) => link.active)?.label, "Get started");
  assert.equal(primaryNavigation("/features/incremental-views/").find((link) => link.active)?.label, "Features");
  assert.equal(primaryNavigation("/deploy/configure/").find((link) => link.active)?.label, "Deploy");
  assert.equal(primaryNavigation("/reference/cli/").find((link) => link.active)?.label, "Reference");
  assert.equal(primaryNavigation("/benchmarks/watdiv/").find((link) => link.active)?.label, "Benchmarks");
  assert.equal(primaryNavigation("/benchmarks/comparison/").find((link) => link.active)?.label, "Benchmarks");
  assert.equal(primaryNavigation("/learn/use-cases/agent-memory/").find((link) => link.active)?.label, "Learn");
  assert.ok(!primaryNavigation("/benchmarks/unknown/").some((link) => link.active));
});

test("the sidebar includes all six top-level sections", () => {
  const allSections = ["Get Started", "Learn", "Features", "Deployment & Configuration", "Reference", "Benchmarks"];
  assert.deepEqual(DOC_SECTIONS.map(({ label }) => label), allSections);
  assert.deepEqual(
    sidebarItems().map((item) => (typeof item === "string" ? item : item.label)),
    allSections,
  );
});

test("each docs section opens with a landing page that links to its focused pages", () => {
  for (const section of DOC_SECTIONS.filter((s) => s.label !== "Benchmarks")) {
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

test("the Learn reading guide links to every guide and use cases in sidebar order", () => {
  const learn = DOC_SECTIONS.find((section) => section.label === "Learn")!;
  assert.deepEqual(learn.pages.map((p) => p.id), [
    "learn/rdf-graphs",
    "learn/statements-and-provenance",
    "learn/sparql",
    "learn/vocabularies-and-ontologies",
    "learn/logic-foundations",
    "learn/reasoning-and-proofs",
    "learn/validation-and-shapes",
    "learn/ontology-alignment",
  ]);
  const groups = learn.groups ?? [];
  assert.deepEqual(groups.map((group) => group.overview?.id), ["learn/use-cases/index"]);
  const readingOrder = docsSite.preparePage(learn.overview).render.split("## Reading order")[1]!.split("## Stack overview")[0]!;
  const table = readingOrder.split("| Guide | Topics |")[1]!;
  let previous = -1;
  for (const doc of [...learn.pages, groups[0]!.overview!]) {
    const link = `](${routeOf(doc.id)})`;
    const position = table.indexOf(link);
    assert.ok(position > previous, `Missing or misplaced Learn guide link ${link}`);
    previous = position;
  }
});

test("the quick start and workbench sit in the new 6-section docs", () => {
  assert.equal(DOC_PAGES.find(({ id }) => id === "learn"), undefined);
  assert.equal(DOC_PAGES.find(({ id }) => id.startsWith("examples/museum")), undefined);
  const start = docsSite.preparePage(DOC_PAGES.find(({ id }) => id === "get-started/quick-start")!);
  assert.ok(start.render.includes("](/learn/sparql/)") || start.render.includes("](/learn/)"));
  assert.equal(primaryNavigation("/features/ui-ontology-workbench/").find((link) => link.active)?.label, "Features");
  assert.equal(primaryNavigation("/features/ui-query-and-explore/").find((link) => link.active)?.label, "Features");
});

test("homepage and benchmark overview select one published WatDiv measurement", () => {
  const featured = featuredMeasurement();
  const overview = getBenchmarkCharts("benchmarks/index")!.tabs!.flatMap((tab) => tab.charts);
  const selected = overview.find((chart) => chart.id === "overview-watdiv")!;
  assert.equal(featured.href, selected.href);
  assert.equal(featured.value, selected.headline);
  assert.equal(featured.value, "4.46 ms");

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

  // Product first, then why and proof, then the choice of path.
  const headingIds = [...indexSource.matchAll(/<h2 id="([^"]+)"/g)].map((match) => match[1]);
  assert.deepEqual(headingIds, [
    "workbench-heading",
    "principles-heading",
    "conformance-heading",
    "paths-heading",
    "results-heading",
    "deploy-heading",
  ]);
  assert.doesNotMatch(indexSource, /<h2[^>]*sr-only/, "every homepage section needs a visible heading");

  const llmsSource = fs.readFileSync(path.join(pagesDir, "llms.txt.ts"), "utf8");
  assert.match(llmsSource, /WebMCP searches this documentation/);
  assert.match(llmsSource, /Sparkles MCP.*\/features\/mcp-and-ask\/#mcp-server/);

  const overview = getBenchmarkCharts("benchmarks/index")!.tabs!.flatMap((tab) => tab.charts);
  for (const chart of overview) {
    assert.ok(chart.href, `${chart.id} should link to results`);
    assert.ok(chart.methodHref, `${chart.id} should link to methods`);
    assert.notEqual(chart.href, chart.methodHref, `${chart.id} methods and results links should be distinct`);
  }
});

test("homepage standards table matches the published conformance matrix", () => {
  const root = path.dirname(new URL(import.meta.url).pathname);
  const indexSource = fs.readFileSync(path.join(root, "../src/pages/index.astro"), "utf8");
  assert.match(indexSource, /from "\.\.\/lib\/landing-conformance"/);
  assert.match(indexSource, /LANDING_CONFORMANCE\.map/);

  const matrix = fs.readFileSync(path.join(root, "../../docs/CAPABILITIES.md"), "utf8");
  const section = matrix.split("## Standards conformance")[1]?.split("\n## ")[0];
  assert.ok(section, "CAPABILITIES.md should have a Standards conformance section");

  const publishedRows = new Map<string, { status: string; scope: string }>();
  for (const line of section.split("\n")) {
    if (!line.startsWith("|")) continue;
    const cells = line.split("|").slice(1, -1).map((cell) => cell.trim());
    if (cells.length !== 3 || cells[0] === "Standard" || /^-+$/.test(cells[0]!)) continue;
    assert.ok(!publishedRows.has(cells[0]!), `duplicate CAPABILITIES.md row for ${cells[0]}`);
    publishedRows.set(cells[0]!, { status: cells[1]!, scope: cells[2]! });
  }

  assert.equal(LANDING_CONFORMANCE.length, 6);
  const standards = new Set(LANDING_CONFORMANCE.map((row) => row.standard));
  const publishedNames = new Set(LANDING_CONFORMANCE.map((row) => row.publishedStandard));
  assert.equal(standards.size, 6, "all six landing-page standards must be distinct");
  assert.equal(publishedNames.size, 6, "all six CAPABILITIES.md mappings must be distinct");

  const numericTokens = (text: string): string[] =>
    (text.match(/\b\d{2,}(?:\.\d+)?%?/g) ?? []).sort();

  for (const row of LANDING_CONFORMANCE) {
    const published = publishedRows.get(row.publishedStandard);
    if (!published) {
      assert.fail(`CAPABILITIES.md should list "${row.publishedStandard}" for "${row.standard}"`);
    }
    assert.equal(
      row.status,
      published.status,
      `${row.standard} status should match CAPABILITIES.md (${published.status})`,
    );

    // Every quantitative claim in `result` must be backed by a named metric check.
    assert.deepEqual(
      numericTokens(row.result),
      numericTokens(row.metrics.map((metric) => metric.value).join(" ")),
      `${row.standard}: result numbers and metric definitions must match`,
    );

    for (const metric of row.metrics) {
      const resultMatch: RegExpMatchArray | null = row.result.match(metric.resultPattern ?? metric.pattern);
      if (!resultMatch) {
        assert.fail(`${row.standard}: missing "${metric.label}" in landing result "${row.result}"`);
      }
      assert.equal(
        resultMatch[1],
        metric.value,
        `${row.standard}: landing result "${metric.label}" should be ${metric.value}`,
      );

      const publishedMatch: RegExpMatchArray | null = published.scope.match(metric.pattern);
      if (!publishedMatch) {
        assert.fail(`${row.standard}: missing "${metric.label}" in CAPABILITIES.md scope "${published.scope}"`);
      }
      assert.equal(
        publishedMatch[1],
        metric.value,
        `${row.standard}: CAPABILITIES.md "${metric.label}" should be ${metric.value}`,
      );
    }
  }

  const sparql10 = LANDING_CONFORMANCE
    .flatMap((row) => row.metrics)
    .find((metric) => metric.label === "SPARQL 1.0")!;
  const groupedMatch = "Passes 1,482 SPARQL 1.0 W3C tests".match(sparql10.pattern);
  assert.equal(groupedMatch?.[1], "1,482");
  assert.notEqual(groupedMatch?.[1], sparql10.value);
});

test("sidebar pages use noun phrases, not questions or instructions", () => {
  const lead = /^(?:what|why|how|when|where|which|choose|find|learn|migrate|run|set up|compare|install)\b/i;
  const allowed = new Set(["Why Sparkles"]);
  const labels = DOC_PAGES.map((page) => page.label).filter((label) => !allowed.has(label) && lead.test(label));
  assert.deepEqual(labels, []);
});

test("sidebar hierarchy stays balanced with uniform overviews and no single-item subgroups", () => {
  const directPageCount = (section: DocSection): number =>
    (section.overview ? 1 : 0) + section.pages.length + (section.afterGroups?.length ?? 0);

  const totalItemCount = (section: DocSection): number =>
    directPageCount(section) + (section.groups?.length ?? 0);

  const checkSection = (section: DocSection, depth: number, trail: string): void => {
    const ungrouped = directPageCount(section);
    const maxDirect = section.label === "Learn" ? 9 : 8;
    assert.ok(
      ungrouped <= maxDirect,
      `${trail} has ${ungrouped} ungrouped direct items (max ${maxDirect}); split into subgroups`,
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
