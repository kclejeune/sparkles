/**
 * Tests of benchmark chart data extraction in src/lib/benchmark-charts.ts.
 * Ensures every benchmark overview and workload page extracts real, finite,
 * published measurements directly from docs/ with valid internal links.
 */
import assert from "node:assert/strict";
import { describe, test } from "node:test";
import {
  BENCHMARK_CHART_PAGE_IDS,
  barWidthPercent,
  getBenchmarkCharts,
  parseLeadingNumber,
  parseRangeMidpoint,
  parseSizeMiB,
  parseTimeMs,
  speedupRatio,
} from "../src/lib/benchmark-charts.ts";
import { DOC_PAGES, routeOf } from "../src/lib/docs-manifest.ts";

describe("benchmark-charts extraction", () => {
  test("covers /benchmarks/ and all 19 benchmark workload pages in docs-manifest", () => {
    const workloadPages = DOC_PAGES.filter(
      (p) => p.id === "benchmarks/index" || (p.id.startsWith("benchmarks/") && p.sources.length === 2),
    ).map((p) => p.id);

    assert.deepEqual([...BENCHMARK_CHART_PAGE_IDS].sort(), [...workloadPages].sort());
    assert.equal(BENCHMARK_CHART_PAGE_IDS.length, 20);
  });

  test("extracts valid non-empty charts with finite values and valid links on every page", () => {
    const manifestRoutes = new Set(DOC_PAGES.map((p) => routeOf(p.id)));
    let totalCharts = 0;

    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId);
      assert.ok(section, `expected chart section for ${pageId}`);
      assert.ok(section.eyebrow.length > 0);
      assert.ok(section.heading.length > 0);
      assert.ok(section.summary.length > 0);

      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      assert.ok(charts.length > 0, `${pageId} must produce at least one chart`);

      const seenIds = new Set<string>();
      for (const chart of charts) {
        totalCharts += 1;
        assert.ok(!seenIds.has(chart.id), `duplicate chart id ${chart.id} on ${pageId}`);
        seenIds.add(chart.id);
        assert.ok(chart.title.length > 0);
        assert.ok(chart.headline.length > 0);
        assert.ok(chart.bars.length >= 2, `chart ${chart.id} should compare at least 2 bars`);

        for (const bar of chart.bars) {
          assert.ok(bar.label.length > 0);
          assert.ok(bar.display.length > 0);
          assert.ok(Number.isFinite(bar.value) && bar.value >= 0, `invalid bar value on ${chart.id}`);
        }

        if (chart.href) {
          assert.ok(manifestRoutes.has(chart.href), `chart ${chart.id} links to unknown route ${chart.href}`);
        }
      }
    }

    assert.ok(totalCharts >= 100, `expected broad benchmark chart coverage, got ${totalCharts}`);
  });

  test("preserves exact published figures from docs/ reports", () => {
    const overview = getBenchmarkCharts("benchmarks/index")!;
    const allOverview = overview.tabs!.flatMap((t) => t.charts);

    const load10m = allOverview.find((c) => c.id === "overview-load-10m")!;
    assert.equal(load10m.bars.find((b) => b.label === "Sparkles")!.value, 3.67);
    assert.equal(load10m.bars.find((b) => b.label === "QLever")!.value, 9.35);

    const watdiv = allOverview.find((c) => c.id === "overview-watdiv")!;
    assert.equal(watdiv.bars.find((b) => b.label === "Sparkles")!.value, 4.63);
    assert.equal(watdiv.bars.find((b) => b.label === "Fluree")!.value, 6.97);

    const dbpediaLoad = allOverview.find((c) => c.id === "overview-load-dbpedia")!;
    assert.equal(dbpediaLoad.bars.find((b) => b.label === "Sparkles")!.value, 480);
    assert.equal(dbpediaLoad.bars.find((b) => b.label === "QLever")!.value, 1674);

    const nemo = allOverview.find((c) => c.id === "overview-nemo-lubm100")!;
    assert.equal(nemo.bars.find((b) => b.label === "Sparkles (20T)")!.value, 21.1);
    assert.equal(nemo.bars.find((b) => b.label === "Nemo 0.10.1")!.value, 304.3);

    const goElk = allOverview.find((c) => c.id === "overview-elk-go")!;
    assert.equal(goElk.bars.find((b) => b.label === "Sparkles")!.value, 77);
    assert.equal(goElk.bars.find((b) => b.label === "ELK 0.6.0")!.value, 579);

    const spatial = getBenchmarkCharts("benchmarks/spatial")!;
    const knn = spatial.charts!.find((c) => c.id === "geo-knn")!;
    assert.equal(knn.bars.find((b) => b.highlight)!.value, 7.2);
    assert.equal(knn.bars.find((b) => !b.highlight)!.value, 492.5);

    const webui = getBenchmarkCharts("benchmarks/web-ui-scale")!;
    const chebiOpen = webui.charts!.find((c) => c.id === "ui-open-chebi")!;
    assert.equal(chebiOpen.bars.find((b) => b.highlight)!.value, 902);
    assert.equal(chebiOpen.bars.find((b) => !b.highlight)!.value, 9892);
  });

  test("returns undefined for non-benchmark pages", () => {
    assert.equal(getBenchmarkCharts("features"), undefined);
    assert.equal(getBenchmarkCharts("benchmarks/methodology"), undefined);
    assert.equal(getBenchmarkCharts("benchmarks/workloads"), undefined);
    assert.equal(getBenchmarkCharts("benchmarks/reference"), undefined);
  });
});

describe("benchmark-charts parsing and scaling helpers", () => {
  test("parses numbers, time units, sizes and ranges", () => {
    assert.equal(parseLeadingNumber("3.5 ± 0.1 ‡"), 3.5);
    assert.equal(parseLeadingNumber("1,674 s"), 1674);
    assert.equal(parseTimeMs("25.1 ms"), 25.1);
    assert.equal(parseTimeMs("5.63 s"), 5630);
    assert.equal(parseTimeMs("500 µs"), 0.5);
    assert.equal(parseSizeMiB("287 MiB"), 287);
    assert.equal(parseSizeMiB("1.5 GiB"), 1536);
    assert.equal(parseRangeMidpoint("63 to 66 MiB"), 64.5);
  });

  test("computes speedup ratios and linear/log bar widths safely", () => {
    assert.ok(Math.abs(speedupRatio(3.67, 9.35, "lower") - 9.35 / 3.67) < 1e-9);
    assert.ok(Math.abs(speedupRatio(239, 90, "higher") - 239 / 90) < 1e-9);

    assert.equal(barWidthPercent(100, [10, 100], "linear"), 100);
    assert.equal(barWidthPercent(10, [10, 100], "linear"), 10);
    assert.equal(barWidthPercent(0, [0, 100], "linear"), 2);

    const logMin = barWidthPercent(3.5, [3.5, 31619], "log");
    const logMax = barWidthPercent(31619, [3.5, 31619], "log");
    assert.equal(logMax, 100);
    assert.ok(logMin >= 8 && logMin <= 30, `log bar for smallest value should stay legible: ${logMin}`);
  });
});
