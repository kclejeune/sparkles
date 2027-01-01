/**
 * Tests of benchmark chart data extraction in src/lib/benchmark-charts.ts.
 * Ensures every benchmark overview and workload page extracts real, finite,
 * published measurements directly from docs/ with valid internal links.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  BENCHMARK_CHART_PAGE_IDS,
  CHART_DATA_SOURCES,
  barWidthPercent,
  buildSyntheticDotPlotChart,
  chartMarkdown,
  getBenchmarkCharts,
  getInlineChart,
  inlineChartMarkdown,
  invalidateBenchmarkCharts,
  isTrailingBadge,
  logDotPositionPercent,
  parseLeadingNumber,
  parsePositivePlainDecimal,
  parseRangeMidpoint,
  parseSizeMiB,
  parseTimeMs,
  parseTimeUs,
  peerBadge,
  shortPeerName,
  speedupRatio,
} from "../src/lib/benchmark-charts.ts";
import { docsLoader } from "../src/lib/docs-loader.ts";
import { DOC_PAGES, routeOf, type DocPage } from "../src/lib/docs-manifest.ts";
import {
  DOCS_DIR,
  createDocsSite,
  docsSite,
  expandInlineCharts,
  inlineChartMarker,
  splitInlineChartHtml,
} from "../src/lib/docs-source.ts";

describe("benchmark-charts extraction", () => {
  test("reloads the overview and workload charts together", () => {
    const pages = ["benchmarks/index", "benchmarks/watdiv"];
    const original = pages.map((page) => getBenchmarkCharts(page));
    invalidateBenchmarkCharts();
    pages.forEach((page, i) => {
      const refreshed = getBenchmarkCharts(page);
      assert.notEqual(refreshed, original[i]);
      assert.deepEqual(refreshed, original[i]);
    });
  });

  test("covers /benchmarks/ and all published workload pages in docs-manifest", () => {
    const nonResultPages = new Set([
      "benchmarks/comparison",
      "benchmarks/methodology",
      "benchmarks/workloads",
      "benchmarks/reference",
    ]);
    const chartPages = DOC_PAGES.filter(
      (p) => p.id.startsWith("benchmarks/") && !nonResultPages.has(p.id),
    ).map((p) => p.id);

    assert.deepEqual([...BENCHMARK_CHART_PAGE_IDS].sort(), [...chartPages].sort());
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
          assert.ok(manifestRoutes.has(chart.href.split("#")[0]!), `chart ${chart.id} links to unknown route ${chart.href}`);
        }
      }
    }

    assert.ok(totalCharts >= 80, `expected broad benchmark chart coverage, got ${totalCharts}`);
  });

  test("preserves exact published figures from docs/ reports", () => {
    const overview = getBenchmarkCharts("benchmarks/index")!;
    const allOverview = overview.tabs!.flatMap((t) => t.charts);

    const load10m = allOverview.find((c) => c.id === "overview-load-10m")!;
    assert.equal(load10m.bars.find((b) => b.label === "Sparkles")!.value, 3);
    assert.equal(load10m.bars.find((b) => b.label === "QLever")!.value, 9.35);

    const watdiv = allOverview.find((c) => c.id === "overview-watdiv")!;
    assert.equal(watdiv.bars.find((b) => b.label === "Sparkles")!.value, 4.46);
    assert.equal(watdiv.bars.find((b) => b.label === "Fluree")!.value, 6.97);

    const dbpediaLoad = allOverview.find((c) => c.id === "overview-load-dbpedia")!;
    assert.equal(dbpediaLoad.bars.find((b) => b.label === "Sparkles")!.value, 439);
    assert.equal(dbpediaLoad.bars.find((b) => b.label === "QLever")!.value, 1674);

    const nemo = allOverview.find((c) => c.id === "overview-nemo-lubm100")!;
    assert.equal(nemo.bars.find((b) => b.label === "Sparkles (20T)")!.value, 21.08);
    assert.equal(nemo.bars.find((b) => b.label === "Nemo 0.10.1")!.value, 305.34);

    const ore591 = allOverview.find((c) => c.id === "overview-dl-ore591")!;
    assert.equal(ore591.bars.find((b) => b.label === "Sparkles (4T)")!.value, 184.26);
    assert.equal(ore591.bars.find((b) => b.label === "Konclude (4T)")!.value, 904.27);

    const goElk = allOverview.find((c) => c.id === "overview-elk-go")!;
    assert.equal(goElk.scale, "log");
    assert.equal(goElk.bars.length, 5);
    assert.equal(goElk.bars.find((b) => b.label === "Sparkles")!.value, 77);
    assert.equal(goElk.bars.find((b) => b.label === "ELK 0.6.0")!.value, 579);
    assert.equal(goElk.bars.find((b) => b.label === "Konclude")!.value, 1320);
    assert.equal(goElk.bars.find((b) => b.label === "Whelk")!.value, 3370);
    assert.equal(goElk.bars.find((b) => b.label === "Whelk")!.note, "1T");
    assert.equal(goElk.bars.find((b) => b.label === "HermiT")!.value, 28970);
    assert.equal(goElk.bars.find((b) => b.label === "HermiT")!.note, "1T");
    assert.match(goElk.badge!, /ELK · .*Konclude/);

    const chebiElk = allOverview.find((c) => c.id === "overview-elk-chebi")!;
    assert.equal(chebiElk.scale, "log");
    assert.equal(chebiElk.bars.length, 5);
    assert.equal(chebiElk.bars.find((b) => b.label === "Sparkles")!.value, 393);
    assert.equal(chebiElk.bars.find((b) => b.label === "ELK 0.6.0")!.value, 2591);
    assert.equal(chebiElk.bars.find((b) => b.label === "Konclude")!.value, 4160);
    assert.equal(chebiElk.bars.find((b) => b.label === "Whelk")!.value, 16470);
    assert.equal(chebiElk.bars.find((b) => b.label === "Whelk")!.note, "1T");
    assert.equal(chebiElk.bars.find((b) => b.label === "HermiT")!.value, 111550);
    assert.equal(chebiElk.bars.find((b) => b.label === "HermiT")!.note, "1T");
    assert.match(chebiElk.badge!, /ELK · .*Konclude/);

    const dlOverviewHorn = allOverview.find((c) => c.id === "overview-dl-horn-konclude")!;
    assert.equal(dlOverviewHorn.direction, "lower");
    assert.ok(Math.abs(dlOverviewHorn.bars.find((b) => b.label === "Sparkles (4T)")!.value - 9.48) < 0.05);
    assert.ok(Math.abs(dlOverviewHorn.bars.find((b) => b.label === "Sparkles (1T)")!.value - 9.61) < 0.05);
    assert.ok(Math.abs(dlOverviewHorn.bars.find((b) => b.label === "Konclude (4T)")!.value - 116.57) < 0.1);
    assert.ok(Math.abs(dlOverviewHorn.bars.find((b) => b.label === "HermiT 1.4.5 (1T)")!.value - 390.63) < 0.1);

    const dlOverviewIncr = allOverview.find((c) => c.id === "overview-dl-incremental")!;
    assert.equal(dlOverviewIncr.bars.find((b) => b.label === "Kept incremental (default, 1T)")!.value, 57.43);
    assert.equal(dlOverviewIncr.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2241.88);

    const spatial = getBenchmarkCharts("benchmarks/spatial")!;
    const allSpatial = spatial.tabs!.flatMap((t) => t.charts);
    const knn = allSpatial.find((c) => c.id === "geo-knn")!;
    assert.equal(knn.bars.find((b) => b.label === "With spatial index")!.value, 7.9);
    assert.equal(knn.bars.find((b) => b.label === "Rewrites off")!.value, 248.6);
    assert.equal(knn.bars.find((b) => b.label === "Without index")!.value, 982.5);

    assert.ok(getBenchmarkCharts("benchmarks/engine"));
    assert.equal(getBenchmarkCharts("benchmarks/web-ui-scale"), undefined);
  });

  test("extracts verified OWL 2 EL, OWL 2 DL and OWL 2 RL/QL benchmark charts across the three profile routes", () => {
    const elPage = DOC_PAGES.find((p) => p.id === "benchmarks/owl-el")!;
    assert.equal(elPage.label, "OWL 2 EL classification");
    assert.equal(routeOf(elPage.id), "/benchmarks/owl-el/");

    const dlPage = DOC_PAGES.find((p) => p.id === "benchmarks/owl-dl")!;
    assert.equal(dlPage.label, "OWL 2 DL classification");
    assert.equal(routeOf(dlPage.id), "/benchmarks/owl-dl/");

    const rlQlPage = DOC_PAGES.find((p) => p.id === "benchmarks/owl-rl-ql")!;
    assert.equal(rlQlPage.label, "OWL 2 RL and QL");
    assert.equal(routeOf(rlQlPage.id), "/benchmarks/owl-rl-ql/");

    const elSection = getBenchmarkCharts("benchmarks/owl-el")!;
    const allElCharts = elSection.tabs!.flatMap((t) => t.charts);

    const elOre298 = allElCharts.find((c) => c.id === "el-ore298-total")!;
    assert.equal(elOre298.bars.find((b) => b.label === "Sparkles (4T)")!.value, 70);
    assert.equal(elOre298.bars.find((b) => b.label === "Sparkles (1T)")!.value, 92.8);
    assert.match(elOre298.subtitle, /build 27b2cd3/);
    assert.doesNotMatch(elOre298.subtitle, /c02d0ffd8/);

    const elOre298Med = allElCharts.find((c) => c.id === "el-ore298-median")!;
    assert.equal(elOre298Med.headline, "36.12 ms");
    assert.equal(elOre298Med.badge, "36.12 ms (1T) · 45.53 ms (4T)");
    assert.equal(elOre298Med.bars.find((b) => b.label === "Sparkles (1T)")!.value, 36.12);
    assert.equal(elOre298Med.bars.find((b) => b.label === "Sparkles (4T)")!.value, 45.53);

    const elGo = allElCharts.find((c) => c.id === "el-elk-go")!;
    assert.equal(elGo.scale, "log");
    assert.equal(elGo.bars.length, 5);
    assert.equal(elGo.bars.find((b) => b.label === "Sparkles")!.value, 77);
    assert.equal(elGo.bars.find((b) => b.label === "ELK 0.6.0")!.value, 579);
    assert.equal(elGo.bars.find((b) => b.label === "Konclude")!.value, 1320);
    assert.equal(elGo.bars.find((b) => b.label === "Whelk")!.value, 3370);
    assert.equal(elGo.bars.find((b) => b.label === "Whelk")!.note, "1T");
    assert.equal(elGo.bars.find((b) => b.label === "HermiT")!.value, 28970);
    assert.equal(elGo.bars.find((b) => b.label === "HermiT")!.note, "1T");
    assert.match(elGo.caption!, /7 extra direct edges/);

    const elChebi = allElCharts.find((c) => c.id === "el-elk-chebi")!;
    assert.equal(elChebi.scale, "log");
    assert.equal(elChebi.bars.length, 5);
    assert.equal(elChebi.bars.find((b) => b.label === "Sparkles")!.value, 393);
    assert.equal(elChebi.bars.find((b) => b.label === "ELK 0.6.0")!.value, 2591);
    assert.equal(elChebi.bars.find((b) => b.label === "Konclude")!.value, 4160);
    assert.equal(elChebi.bars.find((b) => b.label === "Whelk")!.value, 16470);
    assert.equal(elChebi.bars.find((b) => b.label === "Whelk")!.note, "1T");
    assert.equal(elChebi.bars.find((b) => b.label === "HermiT")!.value, 111550);
    assert.equal(elChebi.bars.find((b) => b.label === "HermiT")!.note, "1T");

    const elOre868 = allElCharts.find((c) => c.id === "el-elk-ore868")!;
    assert.equal(elOre868.scale, "log");
    assert.equal(elOre868.bars.length, 5);
    assert.equal(elOre868.bars.find((b) => b.label === "Sparkles")!.value, 599);
    assert.equal(elOre868.bars.find((b) => b.label === "ELK 0.6.0")!.value, 5532);
    assert.equal(elOre868.bars.find((b) => b.label === "Konclude")!.value, 12230);
    assert.equal(elOre868.bars.find((b) => b.label === "Whelk")!.value, 28460);
    assert.equal(elOre868.bars.find((b) => b.label === "Whelk")!.note, "1T");
    assert.equal(elOre868.bars.find((b) => b.label === "HermiT")!.value, 39310);
    assert.equal(elOre868.bars.find((b) => b.label === "HermiT")!.note, "1T");
    assert.match(elOre868.badge!, /ELK · .*Konclude/);

    const dlSection = getBenchmarkCharts("benchmarks/owl-dl")!;
    const allDlCharts = dlSection.tabs!.flatMap((t) => t.charts);

    const oreKon4 = allDlCharts.find((c) => c.id === "dl-ore591-konclude-4t")!;
    assert.equal(oreKon4.bars.find((b) => b.label === "Sparkles (4T)")!.value, 184.26);
    assert.equal(oreKon4.bars.find((b) => b.label === "Konclude (4T)")!.value, 904.27);

    const oreHer1 = allDlCharts.find((c) => c.id === "dl-ore591-hermit-1t")!;
    assert.equal(oreHer1.bars.find((b) => b.label === "Sparkles (1T)")!.value, 84.92);
    assert.equal(oreHer1.bars.find((b) => b.label === "HermiT (1T)")!.value, 1909.39);

    const geomean = allDlCharts.find((c) => c.id === "dl-horn-geomean")!;
    assert.equal(geomean.direction, "lower");
    assert.equal(geomean.headline, "9.48 ms");
    assert.match(geomean.caption!, /11\.5× at 1T and 12\.0× at 4T/);
    assert.equal(geomean.bars.find((b) => b.label === "Sparkles (1T)")!.display, "9.61 ms");
    assert.equal(geomean.bars.find((b) => b.label === "Konclude (4T)")!.display, "116.6 ms");
    assert.equal(geomean.bars.find((b) => b.label === "HermiT 1.4.5 (1T)")!.display, "390.6 ms");

    const ore16744 = allDlCharts.find((c) => c.id === "dl-horn-ore16744")!;
    assert.equal(ore16744.bars.find((b) => b.label === "Sparkles (4T)")!.value, 1790);
    assert.equal(ore16744.bars.find((b) => b.label === "Konclude (4T)")!.value, 10920);
    assert.equal(ore16744.bars.find((b) => b.label === "Sparkles (1T)")!.value, 4352);
    assert.equal(ore16744.bars.find((b) => b.label === "Konclude (1T)")!.value, 10811);

    const ore8737 = allDlCharts.find((c) => c.id === "dl-horn-ore8737")!;
    assert.match(ore8737.caption!, /HermiT exited with an error/);
    assert.equal(ore8737.bars.find((b) => b.label === "Sparkles (4T)")!.value, 1529);
    assert.equal(ore8737.bars.find((b) => b.label === "Konclude (4T)")!.value, 9400);

    const ore3914 = allDlCharts.find((c) => c.id === "dl-horn-ore3914")!;
    assert.equal(ore3914.bars.find((b) => b.label === "Sparkles (4T)")!.value, 501);
    assert.equal(ore3914.bars.find((b) => b.label === "Konclude (4T)")!.value, 3642);
    assert.ok(Math.abs(ore3914.bars.find((b) => b.label === "HermiT (1T)")!.value - 50889.6) < 0.5);

    const ore10073 = allDlCharts.find((c) => c.id === "dl-horn-ore10073")!;
    assert.equal(ore10073.bars.find((b) => b.label === "Sparkles (4T)")!.value, 106);
    assert.equal(ore10073.bars.find((b) => b.label === "Konclude (4T)")!.value, 1857);
    assert.ok(Math.abs(ore10073.bars.find((b) => b.label === "HermiT (1T)")!.value - 3499.7) < 0.5);

    const incrTbox = allDlCharts.find((c) => c.id === "dl-incr-horn-tbox")!;
    assert.equal(incrTbox.bars.find((b) => b.label === "Kept incremental (default, 1T)")!.value, 57.43);
    assert.equal(incrTbox.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2241.88);
    assert.equal(incrTbox.bars.find((b) => b.label === "Kept incremental (default, 4T)")!.value, 69.72);
    assert.equal(incrTbox.bars.find((b) => b.label === "Fresh rebuild (4T)")!.value, 881.98);

    const incrAbox = allDlCharts.find((c) => c.id === "dl-incr-horn-abox")!;
    assert.equal(incrAbox.bars.find((b) => b.label === "Kept incremental (default, 1T)")!.value, 57.53);
    assert.equal(incrAbox.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2179.25);

    const incrCounting = allDlCharts.find((c) => c.id === "dl-incr-counting")!;
    assert.equal(incrCounting.bars.find((b) => b.label === "ALCHIQ kept (default)")!.value, 2.09);
    assert.equal(incrCounting.bars.find((b) => b.label === "ALCHIQ fresh rebuild")!.value, 10.36);
    assert.equal(incrCounting.bars.find((b) => b.label === "Tier D kept (default)")!.value, 3.05);
    assert.equal(incrCounting.bars.find((b) => b.label === "Tier D fresh rebuild")!.value, 9.91);

    const keptRestart = allDlCharts.find((c) => c.id === "dl-kept-restart")!;
    assert.equal(keptRestart.direction, "lower");
    assert.ok(
      keptRestart.bars.find((b) => b.label === "GO · direct SPKCLSF v1 read")!.value <
        keptRestart.bars.find((b) => b.label === "GO · cold classify()")!.value,
    );
    assert.ok(
      keptRestart.bars.find((b) => b.label === "ChEBI lite · direct SPKCLSF v1 read")!.value <
        keptRestart.bars.find((b) => b.label === "ChEBI lite · cold classify()")!.value,
    );
    assert.ok(
      keptRestart.bars.find((b) => b.label === "Synthetic SNOMED-scale EL · direct SPKCLSF v1 read")!.value <
        keptRestart.bars.find((b) => b.label === "Synthetic SNOMED-scale EL · cold classify()")!.value,
    );
  });

  test("every multi-engine comparison chart cites its actual next-best performing peer in its badge", () => {
    const NAMED_PEER_ENGINE_RE =
      /\b(QLever|Fluree|Fuseki|TDB2|TIM|Oxigraph|pyoxigraph|rdflib|N3\.js|Comunica|GraphDB|Virtuoso|Blazegraph|Nemo|Ontop|ELK|Konclude|Whelk|HermiT|ROBOT)\b/i;

    let checkedMultiEngineCharts = 0;

    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId)!;
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);

      for (const chart of charts) {
        const highlighted = chart.bars.filter((b) => b.highlight && b.value > 0);
        const namedPeers = chart.bars.filter(
          (b) => !b.highlight && b.value > 0 && NAMED_PEER_ENGINE_RE.test(b.label),
        );
        if (highlighted.length === 0 || namedPeers.length === 0) continue;

        checkedMultiEngineCharts += 1;
        assert.ok(chart.badge && chart.badge.length > 0, `${pageId}/${chart.id} must have a badge`);

        // Sort named peers best-first and deduplicate by canonical peer engine name.
        const sortedPeers = [...namedPeers].sort((a, b) =>
          chart.direction === "lower" ? a.value - b.value : b.value - a.value,
        );
        const distinctPeerNames: string[] = [];
        const seen = new Set<string>();
        for (const peer of sortedPeers) {
          const name = shortPeerName(peer.label);
          const key = name.toLowerCase();
          if (seen.has(key)) continue;
          seen.add(key);
          distinctPeerNames.push(name);
        }

        const nextBestPeer = distinctPeerNames[0]!;
        const segments = chart.badge.split("·").map((s) => s.trim());
        assert.ok(
          segments[0]!.toLowerCase().includes(nextBestPeer.toLowerCase()),
          `${pageId}/${chart.id} badge "${chart.badge}" must lead with actual next-best peer "${nextBestPeer}" (ordered peers: ${distinctPeerNames.join(", ")})`,
        );

        if (segments.length >= 2 && distinctPeerNames.length >= 2) {
          const secondBestPeer = distinctPeerNames[1]!;
          assert.ok(
            segments[1]!.toLowerCase().includes(secondBestPeer.toLowerCase()),
            `${pageId}/${chart.id} badge "${chart.badge}" second segment must cite second-best distinct peer "${secondBestPeer}"`,
          );
        }
      }
    }

    assert.ok(
      checkedMultiEngineCharts >= 60,
      `expected broad multi-engine badge coverage, checked ${checkedMultiEngineCharts}`,
    );
  });

  test("retires category overview stubs while preserving unique full-text and JVM charts on workload pages", () => {
    for (const retired of [
      "benchmarks/queries",
      "benchmarks/ontologies",
      "benchmarks/search",
      "benchmarks/storage",
      "benchmarks/applications",
    ]) {
      assert.equal(getBenchmarkCharts(retired), undefined);
    }

    const ftCharts = getBenchmarkCharts("benchmarks/full-text")!.tabs!.flatMap((t) => t.charts);
    const ftRare = ftCharts.find((c) => c.id === "ft-10m-rare-top10")!;
    assert.equal(ftRare.bars.find((b) => b.label === "Sparkles")!.value, 5.2);
    assert.equal(ftRare.bars.find((b) => b.label === "QLever")!.value, 7.8);
    assert.equal(ftRare.bars.find((b) => b.label === "Fuseki (Lucene)")!.value, 15);
    const ftCommon = ftCharts.find((c) => c.id === "ft-10m-common-count")!;
    assert.equal(ftCommon.badge, "2.0× vs QLever");

    const bindCharts = getBenchmarkCharts("benchmarks/bindings")!.tabs!.flatMap((t) => t.charts);
    const jvmStar = bindCharts.find((c) => c.id === "bind-jvm-star")!;
    assert.equal(jvmStar.badgeTone, "caution");
    assert.equal(jvmStar.bars.find((b) => b.label === "Jena TIM")!.value, 0.452);
    assert.equal(jvmStar.bars.find((b) => b.label === "Sparkles (disk)")!.value, 0.832);
    assert.match(jvmStar.badge!, /above Jena TIM/);

    const jvmPerCall = bindCharts.find((c) => c.id === "bind-jvm-percall")!;
    assert.match(jvmPerCall.subtitle, /Atlas \(105k triples, 1T\)/);
    assert.equal(jvmPerCall.badge, "Atlas · 105k triples · 1T");
    assert.match(jvmPerCall.caption!, /Atlas \(105k triples\).*Forge \(1\.05M triples, 4T\)/);

    const pyStar = bindCharts.find((c) => c.id === "bind-py-star")!;
    const rdflibMem = pyStar.bars.find((b) => b.label === "rdflib Memory")!;
    assert.equal(rdflibMem.missing, true);
    assert.equal(rdflibMem.display, "—");
    const pyKnows = bindCharts.find((c) => c.id === "bind-py-knows")!;
    const rdflibMemKnows = pyKnows.bars.find((b) => b.label === "rdflib Memory")!;
    assert.equal(rdflibMemKnows.missing, true);
    assert.equal(rdflibMemKnows.display, "—");
  });

  test("restores graph weighted pair searches and reasoning incremental panels", () => {
    const graphTabs = getBenchmarkCharts("benchmarks/graph")!.tabs!;
    const pathCharts = graphTabs[0]!.charts;
    const weighted = pathCharts.find((c) => c.id === "graph-weighted-pairs")!;
    assert.equal(weighted.scale, "log");
    assert.equal(weighted.bars.length, 6);
    assert.equal(weighted.bars[0]!.value, 1.4);
    assert.equal(weighted.bars.at(-1)!.value, 656);

    const reasoningTabs = getBenchmarkCharts("benchmarks/owl-rl-ql")!.tabs!;
    for (const profile of ["OWL 2 RL", "RDFS"]) {
      const tab = reasoningTabs.find((t) => t.label === `${profile} Materialization`)!;
      assert.deepEqual(
        tab.charts.map((c) => c.title).sort(),
        ["LUBM(10)", "LUBM(100)", "OWL2Bench(1)", "OWL2Bench(5)"].map((input) => `${input} · ${profile}`),
      );
    }
    // The Nemo run of OWL2Bench(5) used another host, so its time is missing and no badge compares it.
    const o2b5 = reasoningTabs.flatMap((t) => t.charts).find((c) => c.id === "reas-nemo-o2b5-rl")!;
    assert.equal(o2b5.headline, "30.3 s");
    assert.equal(o2b5.badge, undefined);
    assert.deepEqual(
      o2b5.bars.map((b) => [b.label, b.value, b.missing ?? false]),
      [
        ["Sparkles (1T)", 29.89, false],
        ["Sparkles (20T)", 30.33, false],
        ["Nemo 0.10.1", 0, true],
      ],
    );

    const qlTab = reasoningTabs.find((t) => t.label === "OWL 2 QL vs Ontop")!;
    assert.ok(qlTab, "expected OWL 2 QL vs Ontop tab on benchmarks/owl-rl-ql");
    const qlNpd = qlTab.charts.find((c) => c.id === "reas-ql-npd")!;
    assert.equal(qlNpd.bars.find((b) => b.label === "Sparkles QL")!.value, 1.72);
    assert.equal(qlNpd.bars.find((b) => b.label === "Ontop 5.5.0")!.value, 119.43);
    assert.match(qlNpd.caption!, /69\.91× geomean/);

    const incrTab = reasoningTabs.find((t) => t.label === "Incremental Updates")!;
    assert.ok(incrTab, "expected Incremental Updates tab on benchmarks/owl-rl-ql");
    assert.equal(
      reasoningTabs.find((t) => t.label === "Incremental & Demand"),
      undefined,
    );
    assert.deepEqual(
      incrTab.charts.map((c) => c.id),
      ["reas-incr-rl", "reas-incr-rdfs"],
    );
    const rlIncr = incrTab.charts.find((c) => c.id === "reas-incr-rl")!;
    assert.equal(rlIncr.scale, "log");
    assert.equal(rlIncr.bars.find((b) => b.label === "Change (1k, incremental default)")!.value, 40.5);
    assert.equal(rlIncr.bars.find((b) => b.label === "Full materialization (rebuild)")!.value, 20800);
    assert.equal(
      reasoningTabs.flatMap((t) => t.charts).find((c) => c.id === "reas-demand-owl2bench"),
      undefined,
    );
  });

  test("every chart subtitle states metric direction and accurately flags log scale", () => {
    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId)!;
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      for (const chart of charts) {
        assert.match(
          chart.subtitle,
          /lower is better|higher is better/i,
          `${pageId}/${chart.id} subtitle must state direction: "${chart.subtitle}"`,
        );
        const scale = chart.scale ?? "linear";
        if (scale === "log") {
          assert.match(
            chart.subtitle,
            /log scale/i,
            `${pageId}/${chart.id} uses log scale without stating it in subtitle: "${chart.subtitle}"`,
          );
        } else {
          assert.doesNotMatch(
            chart.subtitle,
            /log scale/i,
            `${pageId}/${chart.id} is linear but subtitle mentions log scale: "${chart.subtitle}"`,
          );
        }
      }
    }
  });

  test("BenchmarkChart keeps proportional SVG bars and caveats visible on narrow screens with Nimbus tokens", () => {
    const componentPath = path.resolve(
      path.dirname(fileURLToPath(import.meta.url)),
      "../src/components/BenchmarkChart.astro",
    );
    const source = fs.readFileSync(componentPath, "utf8");
    assert.doesNotMatch(source, /@container[^{]*\{[^}]*display:\s*none/s, "narrow container query must not hide bars");
    assert.doesNotMatch(source, /hidden sm:inline-block/, "bar.note caveats must stay visible on mobile");
    assert.match(source, /sp-bar-fill/);
    assert.match(source, /sp-bar-zero/);
    assert.match(source, /sp-bar-missing/);
    assert.match(source, /data-bar-state/);
    assert.match(source, /barWidthPercent\(bar\.value,\s*values,\s*scale,\s*chart\.maxValue\)/);
    assert.match(source, /scale === "linear"/, "linear quarter gridlines must be omitted on log charts");
    assert.match(source, /var\(--nb-brand\)/);
    assert.match(source, /var\(--nb-danger\)/);
    assert.match(source, /isTrailingBadge/);
    assert.match(source, /data-chart-trailing/);
    assert.match(source, /data-bar-leader/);
    assert.match(source, /data-bar-trailing/);
    assert.match(source, /sp-badge-trailing/);
    assert.match(source, /sp-bar-trailing/);
    assert.match(source, /sp-bar-leader/);
    assert.match(source, /\[data-mode="dark"\]/);
  });

  test("every trailing benchmark chart uses caution tone and writes-churn-10m reflects durability difference", () => {
    assert.equal(isTrailingBadge("2.0× above QLever"), true);
    assert.equal(isTrailingBadge("1.7× below Oxigraph"), true);
    assert.equal(isTrailingBadge("1.4× vs QLever"), false);
    assert.equal(isTrailingBadge("Tie with QLever"), false);
    assert.equal(isTrailingBadge(undefined), false);

    let trailingCount = 0;
    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId)!;
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      for (const chart of charts) {
        if (!isTrailingBadge(chart.badge)) continue;
        trailingCount += 1;
        assert.equal(
          chart.badgeTone,
          "caution",
          `${pageId}/${chart.id} (${chart.badge}) must set badgeTone: "caution"`,
        );
      }
    }
    assert.ok(trailingCount >= 20, `expected all trailing charts covered, got ${trailingCount}`);

    for (const [pageId, id] of [
      ["benchmarks/bsbm", "bsbm-bi-q3"],
      ["benchmarks/owl-rl-ql", "reas-lubm-q9"],
      ["benchmarks/full-text", "ft-10m-highlight"],
      ["benchmarks/writes", "writes-churn-1m"],
      ["benchmarks/writes", "writes-churn-10m"],
    ] as const) {
      const section = getBenchmarkCharts(pageId)!;
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      const chart = charts.find((c) => c.id === id)!;
      assert.equal(chart.badgeTone, "caution", `${id} must have badgeTone "caution"`);
    }

    // Post-perf eeff6c3 wins: BSBM BI q4/q6 and 10.5M full-text common-count now lead peers.
    for (const [pageId, id] of [
      ["benchmarks/bsbm", "bsbm-bi-q4"],
      ["benchmarks/bsbm", "bsbm-bi-q6"],
      ["benchmarks/full-text", "ft-10m-common-count"],
    ] as const) {
      const section = getBenchmarkCharts(pageId)!;
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      const chart = charts.find((c) => c.id === id)!;
      assert.equal(isTrailingBadge(chart.badge), false, `${id} should now beat peers`);
      assert.notEqual(chart.badgeTone, "caution", `${id} must not use caution tone after winning`);
    }

    const writesCharts = getBenchmarkCharts("benchmarks/writes")!.tabs!.flatMap((t) => t.charts);
    const churn10m = writesCharts.find((c) => c.id === "writes-churn-10m")!;
    assert.equal(churn10m.subtitle, "Higher is better · commits/s (durability differs)");
    assert.doesNotMatch(churn10m.subtitle, /tie with/i);
  });

  test("spatial, graph, memory and natural-language headlines and highlights match named plotted cases", () => {
    const spatial = getBenchmarkCharts("benchmarks/spatial")!.tabs!.flatMap((t) => t.charts);
    assert.equal(spatial.find((c) => c.id === "geo-knn")!.badge, "124.1× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-within")!.badge, "39.2× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-star")!.badge, "35.0× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-dist")!.badge, "89.3× speedup");

    const graphCharts = getBenchmarkCharts("benchmarks/graph")!.tabs!.flatMap((t) => t.charts);
    const unweighted = graphCharts.find((c) => c.id === "graph-unweighted")!;
    assert.deepEqual(
      unweighted.bars.filter((b) => b.highlight).map((b) => b.label),
      ["ps-pair"],
    );
    assert.match(unweighted.badge!, /^ps-pair\b/);

    const weighted = graphCharts.find((c) => c.id === "graph-weighted-pairs")!;
    assert.deepEqual(
      weighted.bars.filter((b) => b.highlight).map((b) => b.label),
      [weighted.bars[0]!.label],
    );
    assert.equal(weighted.badge, weighted.bars[0]!.label);

    const algo4 = graphCharts.find((c) => c.id === "graph-algo-4t")!;
    assert.deepEqual(
      algo4.bars.filter((b) => b.highlight).map((b) => b.label),
      ["Breadth-first search"],
    );
    assert.match(algo4.badge!, /^Breadth-first search\b/);

    const algoScale = graphCharts.find((c) => c.id === "graph-algo-scale")!;
    assert.deepEqual(
      algoScale.bars.filter((b) => b.highlight).map((b) => b.label),
      ["Label Prop (4T)"],
    );

    const memCharts = getBenchmarkCharts("benchmarks/memory")!.tabs!.flatMap((t) => t.charts);
    assert.equal(memCharts.find((c) => c.id === "mem-idx-10m")!.badge, "Tie with QLever");
    assert.deepEqual(
      memCharts.find((c) => c.id === "mem-backup")!.bars.filter((b) => b.highlight).map((b) => b.label),
      ["zstd-3 (81.5 MB)"],
    );

    const nlCharts = getBenchmarkCharts("benchmarks/natural-language")!.tabs!.flatMap((t) => t.charts);
    for (const id of ["nl-unseen-acc", "nl-unseen-cost", "nl-qald-acc"]) {
      const chart = nlCharts.find((c) => c.id === id)!;
      const highlighted = chart.bars.filter((b) => b.highlight);
      assert.equal(highlighted.length, 1, `${id} should highlight only its named headline series`);
    }
    assert.equal(nlCharts.find((c) => c.id === "nl-global-win"), undefined);

    // Real unavailable measurements reach charts as missing: true bars sorted last,
    // distinct from measured zero values.
    const loadCharts = getBenchmarkCharts("benchmarks/loading")!.tabs!.flatMap((t) => t.charts);
    const dbpLoad = loadCharts.find((c) => c.id === "load-dbpedia")!;
    assert.deepEqual(
      dbpLoad.bars.filter((b) => b.missing).map((b) => [b.label, b.display]),
      [
        ["Oxigraph", "—"],
        ["TDB2", "—"],
      ],
    );
    assert.equal(dbpLoad.bars.at(-1)!.missing, true);
    assert.equal(dbpLoad.badge, "3.8× vs QLever");

    const loadCompressed = loadCharts.find((c) => c.id === "load-compressed")!;
    assert.equal(loadCompressed.badge, "zstd-3 · +0.16 s vs raw");

    const writesCharts = getBenchmarkCharts("benchmarks/writes")!.tabs!.flatMap((t) => t.charts);
    const mixedReads10m = writesCharts.find((c) => c.id === "writes-mixed-reads-10m")!;
    const oxZero = mixedReads10m.bars.find((b) => b.label === "Oxigraph")!;
    assert.equal(oxZero.value, 0);
    assert.notEqual(oxZero.missing, true, "measured zero reads/s must remain a zero mark, not missing");
  });

  test("extracts Natural Language Ask 8-pack, GraphRAG multi-model, and DBpedia baseline charts verbatim", () => {
    const nl = getBenchmarkCharts("benchmarks/natural-language")!;
    assert.deepEqual(
      nl.tabs!.map((t) => t.label),
      [
        "Ask 8-Pack",
        "Ask Cost & Per-Pack",
        "GraphRAG Multi-Model",
        "DBpedia Baselines",
      ],
    );
    const allNl = nl.tabs!.flatMap((t) => t.charts);

    // Tab 1 (default): 8-pack strict accuracy
    const strict8 = nl.tabs![0]!.charts.find((c) => c.id === "nl-packs-8-strict")!;
    assert.equal(strict8.headline, "213/245 (86.9%)");
    assert.equal(strict8.bars.find((b) => b.label === "Claude Opus 5.6")!.value, 86.9);
    assert.equal(strict8.bars.find((b) => b.label === "Claude Sonnet 5.6")!.value, 81.6);
    assert.equal(strict8.bars.find((b) => b.label === "GPT-6.2 Sol")!.value, 81.6);
    assert.equal(strict8.bars.find((b) => b.label === "GPT-6.1 Terra")!.value, 81.2);
    assert.equal(strict8.bars.find((b) => b.label === "GPT-6 Luna")!.value, 63.7);
    const helium8 = strict8.bars.find((b) => b.label === "Gemini 4 Helium")!;
    assert.equal(helium8.display, "151/186 (81.2%)");
    assert.match(helium8.note!, /7 packs.*4k\/16k mix/);
    const neon8 = strict8.bars.find((b) => b.label === "Gemini 4 Neon")!;
    assert.equal(neon8.missing, true);
    assert.match(neon8.note!, /6 packs only/);

    const strict6 = allNl.find((c) => c.id === "nl-packs-6-strict")!;
    assert.equal(strict6.bars.find((b) => b.label === "Claude Opus 5.6")!.display, "141/159 (88.7%)");
    assert.equal(strict6.bars.find((b) => b.label === "Gemini 4 Neon")!.display, "136/159 (85.5%)");
    assert.equal(strict6.bars.find((b) => b.label === "Gemini 4 Helium")!.display, "133/159 (83.6%)");

    const e2e8 = allNl.find((c) => c.id === "nl-packs-8-e2e")!;
    assert.equal(e2e8.bars.find((b) => b.label === "Claude Opus 5.6")!.value, 83.3);
    assert.equal(e2e8.bars.find((b) => b.label === "GPT-6.2 Sol")!.value, 79.3);

    const capAudit = allNl.find((c) => c.id === "nl-packs-gemini-cap")!;
    assert.equal(capAudit.bars.find((b) => b.label === "Gemini 4 Neon (16,384 cap)")!.display, "26/36 (72.2%)");
    assert.equal(capAudit.bars.find((b) => b.label === "Gemini 4 Neon (4,096 cap)")!.display, "21/36 (58.3%)");
    assert.match(capAudit.caption!, /21\/36 to 26\/36/);
    assert.doesNotMatch(capAudit.caption!, /eliminated reasoning exhaustion/i);

    // Tab 2: Cost per correct & per-pack breakdowns
    const costPerCorrect = allNl.find((c) => c.id === "nl-packs-cost-per-correct")!;
    assert.equal(costPerCorrect.bars.find((b) => b.label === "GPT-6 Luna")!.value, 0.0018);
    assert.equal(costPerCorrect.bars.find((b) => b.label === "GPT-6.1 Terra")!.value, 0.0069);
    assert.equal(costPerCorrect.bars.find((b) => b.label === "GPT-6.2 Sol")!.value, 0.0108);
    assert.equal(costPerCorrect.bars.find((b) => b.label === "Claude Opus 5.6")!.value, 0.0329);
    assert.equal(costPerCorrect.bars.find((b) => b.label === "Gemini 4 Neon")!.value, 0.0959);

    const opusByPack = allNl.find((c) => c.id === "nl-packs-opus56-by-pack")!;
    assert.equal(opusByPack.bars.length, 8);
    assert.equal(opusByPack.bars.find((b) => b.label === "ecommerce")!.display, "24/24 (100.0%)");
    assert.equal(opusByPack.bars.find((b) => b.label === "agent-memory")!.display, "24/27 (88.9%)");

    // Tab 3: GraphRAG Multi-Model sweep
    // Judge-dependent metrics keep criterion means, order agreement and judge notes,
    // without winner highlighting or badges across different judges.
    for (const id of [
      "nl-graphrag-vs-bm25",
      "nl-graphrag-vs-local",
      "nl-graphrag-vs-coarse",
      "nl-graphrag-order",
    ]) {
      const chart = allNl.find((c) => c.id === id)!;
      assert.equal(chart.badge, undefined, `${id} must not award a cross-judge winner badge`);
      assert.equal(
        chart.bars.filter((b) => b.highlight).length,
        0,
        `${id} must not highlight a cross-judge winner`,
      );
      for (const bar of chart.bars) {
        assert.match(bar.note!, /^judge:/);
      }
    }
    const overviewGr = getBenchmarkCharts("benchmarks/index")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "overview-graphrag-bm25")!;
    assert.equal(overviewGr.badge, undefined);
    assert.equal(overviewGr.bars.filter((b) => b.highlight).length, 0);

    const grBm25 = allNl.find((c) => c.id === "nl-graphrag-vs-bm25")!;
    assert.ok(Math.abs(grBm25.bars.find((b) => b.label === "Gemini 4 Helium")!.value - 92.25) < 0.01);
    assert.ok(Math.abs(grBm25.bars.find((b) => b.label === "Claude Sonnet 5.6")!.value - 91.5) < 0.01);
    assert.ok(Math.abs(grBm25.bars.find((b) => b.label === "GPT-6.2 Sol")!.value - 87.25) < 0.01);

    // Median fine latency IS comparable across rows and keeps winner highlighting & badge.
    const grLat = allNl.find((c) => c.id === "nl-graphrag-latency")!;
    assert.equal(grLat.badge, "GPT-6.2 Sol");
    assert.deepEqual(
      grLat.bars.filter((b) => b.highlight).map((b) => b.label),
      ["GPT-6.2 Sol"],
    );
    assert.equal(grLat.bars.find((b) => b.label === "GPT-6.2 Sol")!.value, 17.3);
    assert.equal(grLat.bars.find((b) => b.label === "Claude Sonnet 5.6")!.value, 20.9);
    assert.equal(grLat.bars.find((b) => b.label === "Gemini 4 Helium")!.value, 22.0);

    const grSpend = allNl.find((c) => c.id === "nl-graphrag-spend")!;
    assert.equal(grSpend.bars.find((b) => b.label === "GPT-6.2 Sol")!.note, "all phases complete");
    assert.match(grSpend.bars.find((b) => b.label === "Claude Sonnet 5.6")!.note!, /partial/);
    assert.match(grSpend.bars.find((b) => b.label === "Gemini 4 Helium")!.note!, /partial/);

    const grGrounding = allNl.find((c) => c.id === "nl-graphrag-grounding")!;
    assert.equal(grGrounding.bars.find((b) => b.label === "Cited facts verified")!.display, "4,780/4,780 (100%)");
    assert.equal(grGrounding.bars.find((b) => b.label === "Global scope routing recall")!.value, 96.7);

    // Tab 4: DBpedia baselines preserved (includes Claude Haiku 5.5)
    const unseen = allNl.find((c) => c.id === "nl-unseen-acc")!;
    assert.equal(unseen.bars.find((b) => b.label === "Haiku 5.5")!.value, 63);
    assert.ok(CHART_DATA_SOURCES.includes("benchmarks/natural-language/RESULTS.md"));
  });

  test("extracts Engine Overheads deck and omits dead-history self-vs-self benchmark charts", () => {
    const engine = getBenchmarkCharts("benchmarks/engine")!;
    assert.equal(engine.tabs!.length, 4);
    const allEngine = engine.tabs!.flatMap((t) => t.charts);
    assert.equal(allEngine.length, 13);
    assert.equal(allEngine.find((c) => c.id === "eng-fsst-savings"), undefined);

    const ablations = allEngine.find((c) => c.id === "eng-ablations")!;
    assert.equal(ablations.bars.length, 14);
    assert.equal(ablations.bars.find((b) => b.label === "decorrelate_exists")!.value, 196);

    const w3c = allEngine.find((c) => c.id === "eng-w3c-streaming")!;
    assert.equal(w3c.headline, "1,274 passed");
    assert.equal(w3c.bars.find((b) => /SPARQL 1\.0 and 1\.1/.test(b.label))!.value, 508);

    const bgp = allEngine.find((c) => c.id === "eng-large-bgp")!;
    assert.equal(bgp.bars.length, 12);

    const dbp = getBenchmarkCharts("benchmarks/dbpedia")!;
    const allDbp = dbp.tabs!.flatMap((t) => t.charts);
    assert.equal(allDbp.find((c) => c.id === "dbp-numcol-warm"), undefined);
    assert.equal(allDbp.find((c) => c.id === "dbp-numcol-cold"), undefined);

    assert.equal(getBenchmarkCharts("benchmarks/web-ui-scale"), undefined);
    assert.equal(DOC_PAGES.find((p) => p.id === "benchmarks/web-ui-scale"), undefined);
    assert.equal(
      CHART_DATA_SOURCES.some((src) => src.startsWith("benchmarks/web-ui-scale/")),
      false,
    );
  });

  test("user-toggleable runtime tradeoff charts clearly name flags, runtime modes, and defaults", () => {
    const memDbp = getBenchmarkCharts("benchmarks/memory")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "mem-rss-dbp")!;
    assert.ok(memDbp.bars.some((b) => b.label === "Sparkles (mmap, default)"));
    assert.ok(memDbp.bars.some((b) => b.label === "QLever (pread)"));
    assert.match(memDbp.subtitle, /default/i);

    const prewarm = getBenchmarkCharts("benchmarks/synthetic")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "synth-cold-prewarm")!;
    assert.match(prewarm.title, /--prewarm/i);
    assert.match(prewarm.title, /default \(off\)/i);
    assert.match(prewarm.subtitle, /off by default/i);
    assert.ok(prewarm.bars.every((b) => /off \(default\)/.test(b.detail ?? "")));

    for (const [pageId, chartId] of [
      ["benchmarks/owl-el", "el-kept-restart"],
      ["benchmarks/owl-dl", "dl-kept-restart"],
    ] as const) {
      const restart = getBenchmarkCharts(pageId)!
        .tabs!.flatMap((t) => t.charts)
        .find((c) => c.id === chartId)!;
      assert.match(restart.title, /direct cached SPKCLSF v1 read/i);
      assert.match(restart.subtitle, /distinct from reopened classify\(\)/i);
      assert.match(restart.caption ?? "", /SPKCLSF v1/);
      assert.ok(restart.bars.some((b) => b.label === "GO · direct SPKCLSF v1 read"));
      assert.ok(restart.bars.some((b) => b.label === "GO · cold classify()"));
      assert.ok(restart.bars.some((b) => b.label === "Synthetic SNOMED-scale EL · direct SPKCLSF v1 read"));
      assert.ok(restart.bars.some((b) => b.label === "Synthetic SNOMED-scale EL · cold classify()"));
    }

    const compact = getBenchmarkCharts("benchmarks/loading")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "load-partial-compact")!;
    assert.match(compact.title, /--partial always/);
    assert.match(compact.title, /--partial off/);
    assert.match(compact.subtitle, /--partial auto is the default policy/i);
    assert.ok(compact.bars.some((b) => b.label === "Partial (--partial always)"));
    assert.ok(compact.bars.some((b) => b.label === "Full rebuild (--partial off)"));

    const compactAll = getBenchmarkCharts("benchmarks/loading")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "load-compact-all")!;
    assert.match(compactAll.title, /--partial always/);
    assert.match(compactAll.subtitle, /--partial auto is the default policy/i);

    const bulkLoad = getBenchmarkCharts("benchmarks/loading")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "load-bulk-sparql")!;
    assert.doesNotMatch(bulkLoad.subtitle, /concurrent writes/i);
    assert.match(bulkLoad.subtitle, /stages up to 65,536 quads or 16 MiB.*writer lock/i);

    const memCharts = getBenchmarkCharts("benchmarks/memory")!.tabs!.flatMap((t) => t.charts);
    for (const cacheId of ["mem-cache-lat", "mem-cache-rss", "mem-cache-tput"]) {
      const chart = memCharts.find((c) => c.id === cacheId)!;
      assert.match(chart.subtitle, /automatic profile ceilings/i);
      assert.match(chart.subtitle, /scaled to available memory/i);
    }
    const streamRss = memCharts.find((c) => c.id === "mem-stream-rss")!;
    assert.match(streamRss.title, /send=10/);
    assert.doesNotMatch(streamRss.title, /LIMIT 10/i);
    assert.match(streamRss.subtitle, /send=10/);

    const esMaint = getBenchmarkCharts("benchmarks/entity-search")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "es-maintenance")!;
    assert.match(esMaint.title, /vs full rebuild/i);
    assert.match(esMaint.subtitle, /default/i);
    assert.ok(esMaint.bars.every((b) => /\(default,/.test(b.label)));
  });

  test("covers full table rows across expanded workload decks (spatial, graph, full-text, sp2bench, bsbm, watdiv, owl-dl, owl-rl-ql, bindings)", () => {
    const spatial = getBenchmarkCharts("benchmarks/spatial")!;
    assert.equal(spatial.tabs![0]!.charts.length, 9);
    const geoComp = spatial.tabs![1]!.charts.find((c) => c.id === "geo-compliance-total")!;
    assert.equal(geoComp.bars.find((b) => b.label === "Sparkles")!.display, "187/206 (90.8%)");
    assert.equal(geoComp.bars.find((b) => b.label === "GeoSPARQL Fuseki 3.17")!.display, "177/206 (85.9%)");
    assert.equal(geoComp.badge, "+10 vs GeoSPARQL Fuseki");

    const overviewSpatial = getBenchmarkCharts("benchmarks/index")!
      .tabs!.flatMap((t) => t.charts)
      .find((c) => c.id === "overview-spatial-knn")!;
    assert.equal(overviewSpatial.badge, "124.1× speedup");

    const graph = getBenchmarkCharts("benchmarks/graph")!;
    const pathCharts = graph.tabs![0]!.charts;
    assert.equal(pathCharts.find((c) => c.id === "graph-paths-10m-all")!.bars.length, 11);
    assert.equal(pathCharts.find((c) => c.id === "graph-paths-1m-all")!.bars.length, 11);
    assert.equal(pathCharts.find((c) => c.id === "graph-weighted-pairs")!.bars.length, 6);
    assert.equal(graph.tabs![1]!.charts.find((c) => c.id === "graph-algo-4t")!.bars.length, 8);

    const ft = getBenchmarkCharts("benchmarks/full-text")!;
    assert.equal(ft.tabs![0]!.charts.length, 7);
    assert.equal(ft.tabs![1]!.charts.length, 7);
    assert.ok(ft.tabs![0]!.charts.some((c) => c.id === "ft-10m-common-top10"));

    const sp2b = getBenchmarkCharts("benchmarks/sp2bench")!;
    assert.equal(sp2b.tabs![0]!.charts.length, 8);
    assert.equal(sp2b.tabs![1]!.charts.length, 9);
    assert.equal(sp2b.tabs![2]!.charts.length, 4);
    assert.match(sp2b.tabs![1]!.charts.find((c) => c.id === "sp2b-q12a")!.title, /article & proceedings author names/i);
    assert.match(sp2b.tabs![1]!.charts.find((c) => c.id === "sp2b-q12b")!.title, /Erdős coauthor graph/i);

    const bsbm = getBenchmarkCharts("benchmarks/bsbm")!;
    assert.equal(bsbm.tabs![0]!.charts.length, 8);
    assert.equal(bsbm.tabs![1]!.charts.length, 10);
    assert.equal(bsbm.tabs![2]!.charts.length, 6);
    assert.match(bsbm.tabs![0]!.charts.find((c) => c.id === "bsbm-bi-q5")!.title, /review counts by country/i);
    assert.match(bsbm.tabs![0]!.charts.find((c) => c.id === "bsbm-bi-q7")!.title, /offer counts with country exclusions/i);

    const watdiv = getBenchmarkCharts("benchmarks/watdiv")!;
    assert.equal(watdiv.tabs![0]!.charts.length, 5);
    assert.ok(watdiv.tabs![0]!.charts.some((c) => c.id === "watdiv-linear"));

    const owlDl = getBenchmarkCharts("benchmarks/owl-dl")!;
    assert.equal(owlDl.tabs![1]!.charts.length, 15);
    const dlCoverage = owlDl.tabs![0]!.charts.find((c) => c.id === "dl-ore591-coverage")!;
    assert.equal(dlCoverage.badge, "+8 Konclude · +132 HermiT");

    const owlRlQl = getBenchmarkCharts("benchmarks/owl-rl-ql")!;
    assert.equal(owlRlQl.tabs!.find((t) => t.label === "LUBM(100) Queries (14)")!.charts.length, 14);
    const witnesses = owlRlQl.tabs!.flatMap((t) => t.charts).find((c) => c.id === "reas-witnesses")!;
    assert.equal(witnesses.direction, "lower");
    assert.match(witnesses.subtitle, /^Lower is better/i);
    assert.equal(witnesses.bars[0]!.label, "Full run");
    assert.equal(witnesses.bars[0]!.highlight, true);
    assert.ok(witnesses.bars[0]!.value < witnesses.bars.at(-1)!.value);

    const bindings = getBenchmarkCharts("benchmarks/bindings")!;
    assert.equal(bindings.tabs![0]!.charts.length, 14);
    assert.equal(bindings.tabs![1]!.charts.length, 14);
    assert.equal(bindings.tabs![2]!.charts.length, 14);
  });

  test("no chart text, bar annotation, or dot plot contains calendar/progress dates", () => {
    const CALENDAR_DATE_RE =
      /\b(?:(?:Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|Jun(?:e)?|Jul(?:y)?|Aug(?:ust)?|Sep(?:t(?:ember)?)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)(?:\.(?!\w)|\b(?!\.\w))\s+\d{1,4}\b|\d{1,2}\s+(?:Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|Jun(?:e)?|Jul(?:y)?|Aug(?:ust)?|Sep(?:t(?:ember)?)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)(?:\.(?!\w)|\b(?!\.\w))|(?:19|20)\d{2}-\d{2}-\d{2}\b)/i;

    // Regex fixture assertions: positive date forms must match, non-date words must not.
    for (const positive of [
      "Dec 24",
      "Dec. 24",
      "24 Dec",
      "24 Dec.",
      "December 24",
      "24 December",
      "Sept. 3",
      "2026-10-17",
      "2030-01-01",
      "Snapshot (Oct 2026)",
    ]) {
      assert.match(positive, CALENDAR_DATE_RE, `CALENDAR_DATE_RE should match "${positive}"`);
    }
    for (const negative of [
      "separate 24",
      "24 separate",
      "margin 12",
      "decimal 10",
      "octal 8",
      "24 dec.rs",
      "10.5M triples",
      "commit d51f1c0d",
    ]) {
      assert.doesNotMatch(negative, CALENDAR_DATE_RE, `CALENDAR_DATE_RE must not match "${negative}"`);
    }

    const assertNoDate = (text: string | undefined, location: string) => {
      if (text) {
        assert.doesNotMatch(
          text,
          CALENDAR_DATE_RE,
          `${location} must not contain a calendar/progress date: "${text}"`,
        );
      }
    };

    const assertDotPlotNoDate = (dot: ReturnType<typeof getInlineChart>["chart"], prefix: string) => {
      for (const [field, value] of [
        ["title", dot.title],
        ["subtitle", dot.subtitle],
        ["caption", dot.caption],
        ["badge", dot.badge],
        ["headline", dot.headline],
        ["hrefLabel", dot.hrefLabel],
        ["methodLabel", dot.methodLabel],
      ] as const) {
        assertNoDate(value, `${prefix} ${field}`);
      }
      for (const series of dot.series) {
        assertNoDate(series.label, `${prefix} series "${series.id}" label`);
      }
      for (const row of dot.rows) {
        assertNoDate(row.query, `${prefix} row query`);
        for (const pt of row.points) {
          assertNoDate(pt.label, `${prefix} row "${row.query}" point label`);
          assertNoDate(pt.display, `${prefix} row "${row.query}" point display`);
          assertNoDate(pt.status, `${prefix} row "${row.query}" point status`);
        }
      }
    };

    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId)!;
      assertNoDate(section.eyebrow, `${pageId} eyebrow`);
      assertNoDate(section.heading, `${pageId} heading`);
      assertNoDate(section.summary, `${pageId} summary`);
      assertNoDate(section.footnote, `${pageId} footnote`);
      for (const tab of section.tabs ?? []) {
        assertNoDate(tab.label, `${pageId} tab label`);
      }
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      for (const chart of charts) {
        assertNoDate(chart.title, `${pageId}/${chart.id} title`);
        assertNoDate(chart.subtitle, `${pageId}/${chart.id} subtitle`);
        assertNoDate(chart.caption, `${pageId}/${chart.id} caption`);
        assertNoDate(chart.badge, `${pageId}/${chart.id} badge`);
        assertNoDate(chart.headline, `${pageId}/${chart.id} headline`);
        assertNoDate(chart.hrefLabel, `${pageId}/${chart.id} hrefLabel`);
        assertNoDate(chart.methodLabel, `${pageId}/${chart.id} methodLabel`);
        for (const bar of chart.bars) {
          assertNoDate(bar.label, `${pageId}/${chart.id} bar label`);
          assertNoDate(bar.detail, `${pageId}/${chart.id} bar "${bar.label}" detail`);
          assertNoDate(bar.note, `${pageId}/${chart.id} bar "${bar.label}" note`);
          assertNoDate(bar.display, `${pageId}/${chart.id} bar "${bar.label}" display`);
        }
      }
      const dotPlots = section.tabs ? section.tabs.flatMap((t) => t.dotPlots ?? []) : (section.dotPlots ?? []);
      for (const dot of dotPlots) {
        assertDotPlotNoDate(dot, `${pageId}/${dot.id}`);
      }
    }

    for (const inlineId of ["synthetic-10.5m-warm", "synthetic-1.05m-warm"] as const) {
      assertDotPlotNoDate(getInlineChart(inlineId).chart, `inline/${inlineId}`);
    }
  });

  test("no chart label, title, subtitle, caption, or footnote references dead-history comparisons ('after3' or 'earlier Sparkles')", () => {
    const DEAD_HISTORY_RE = /\bafter3\b|earlier sparkles/i;

    for (const pageId of BENCHMARK_CHART_PAGE_IDS) {
      const section = getBenchmarkCharts(pageId)!;
      for (const field of [section.eyebrow, section.heading, section.summary, section.footnote]) {
        if (field) {
          assert.doesNotMatch(field, DEAD_HISTORY_RE, `${pageId} section text must not reference dead history: "${field}"`);
        }
      }
      for (const tab of section.tabs ?? []) {
        assert.doesNotMatch(tab.label, DEAD_HISTORY_RE, `${pageId} tab label must not reference dead history: "${tab.label}"`);
      }
      const charts = section.tabs ? section.tabs.flatMap((t) => t.charts) : (section.charts ?? []);
      for (const chart of charts) {
        for (const text of [chart.title, chart.subtitle, chart.caption, chart.badge, chart.headline]) {
          if (text) {
            assert.doesNotMatch(
              text,
              DEAD_HISTORY_RE,
              `${pageId}/${chart.id} must not reference dead history: "${text}"`,
            );
          }
        }
        for (const bar of chart.bars) {
          for (const text of [bar.label, bar.detail, bar.note, bar.display]) {
            if (text) {
              assert.doesNotMatch(
                text,
                DEAD_HISTORY_RE,
                `${pageId}/${chart.id} bar "${bar.label}" must not reference dead history: "${text}"`,
              );
            }
          }
        }
      }
      const dotPlots = section.tabs ? section.tabs.flatMap((t) => t.dotPlots ?? []) : (section.dotPlots ?? []);
      for (const dot of dotPlots) {
        for (const text of [dot.title, dot.subtitle, dot.caption, dot.badge, dot.headline]) {
          if (text) {
            assert.doesNotMatch(text, DEAD_HISTORY_RE, `${pageId}/${dot.id} must not reference dead history: "${text}"`);
          }
        }
      }
    }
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
    assert.equal(parseTimeUs("500 ns"), 0.5);
    assert.equal(parseSizeMiB("287 MiB"), 287);
    assert.equal(parseSizeMiB("1.5 GiB"), 1536);
    assert.equal(parseRangeMidpoint("63 to 66 MiB"), 64.5);
  });

  test("strictly validates positive plain-decimal latencies across parsers, GraphRAG, SP2Bench, spatial, and OWL tables", () => {
    assert.equal(parsePositivePlainDecimal("17.5 s"), 17.5);
    assert.equal(parsePositivePlainDecimal("0.006 ms"), 0.006);
    assert.equal(parsePositivePlainDecimal("6,117"), 6117);

    for (const badZeroNeg of ["0", "0 s", "0.000 ms", "0 ± 11.2", "-1.2 ms", "-5 ms", "−3.4 s"]) {
      assert.throws(() => parsePositivePlainDecimal(badZeroNeg), /non-positive/i);
      assert.throws(() => parseTimeMs(badZeroNeg), /non-positive/i);
      assert.throws(() => parseTimeUs(badZeroNeg), /non-positive/i);
    }
    for (const badNonFinite of ["NaN", "NaN s", "Infinity", "Infinity ms", "-Infinity", "-Infinity s"]) {
      assert.throws(() => parsePositivePlainDecimal(badNonFinite), /non-finite/i);
      assert.throws(() => parseTimeMs(badNonFinite), /non-finite/i);
    }
    for (const badSci of ["1e-3 s", "1.e-3 s", "1e-3 ± 11.2", "2.5E+2 ms", "1e3", "1.5e-03"]) {
      assert.throws(() => parsePositivePlainDecimal(badSci), /scientific notation/i);
      assert.throws(() => parseTimeMs(badSci), /scientific notation/i);
    }
    for (const badMalformed of ["6.4.5", "1.2.3 ms", "abc 12 ms", "12 ms extra"]) {
      assert.throws(() => parsePositivePlainDecimal(badMalformed), /invalid plain-decimal/i);
      assert.throws(() => parseTimeMs(badMalformed), /invalid plain-decimal/i);
    }
    // Post-conversion overflow/underflow must be rejected cleanly.
    assert.throws(() => parseTimeMs(`${"9".repeat(308)} s`), /out of finite positive range/i);
    assert.throws(() => parseTimeUs(`${"9".repeat(305)} s`), /out of finite positive range/i);
    assert.throws(() => parseTimeMs(`0.${"0".repeat(322)}1 ns`), /out of finite positive range/i);

    // End-to-end rejection on GraphRAG, SP2Bench, spatial, and OWL tables
    // (verifying negative numbers & -Infinity are NOT swallowed by missing-cell matching).
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-latency-val-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      const copyDoc = (rel: string) => {
        const dest = path.join(tmpDocs, rel);
        fs.mkdirSync(path.dirname(dest), { recursive: true });
        fs.copyFileSync(path.join(DOCS_DIR, rel), dest);
      };
      const nlRel = "benchmarks/natural-language/RESULTS.md";
      const sp2bRel = "benchmarks/sp2bench/RESULTS.md";
      const spatialRel = "benchmarks/spatial/RESULTS.md";
      const owlElRel = "benchmarks/el-classification/RESULTS.md";
      const owlForgeDlRel = "benchmarks/el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json";
      const owlForgeElRel = "benchmarks/el-classification/runs/2026-12-28-ore-el-dl-forge-27b2cd3/summary.json";
      const owlHornKonRel = "benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json";
      const owlHornHerRel = "benchmarks/el-classification/runs/2026-12-07-horn-hermit-atlas/record.json";
      const loadingRel = "benchmarks/loading/RESULTS.md";
      for (const rel of [
        nlRel,
        sp2bRel,
        spatialRel,
        owlElRel,
        owlForgeDlRel,
        owlForgeElRel,
        owlHornKonRel,
        owlHornHerRel,
        loadingRel,
      ]) {
        copyDoc(rel);
      }

      const nlPath = path.join(tmpDocs, nlRel);
      const origNl = fs.readFileSync(nlPath, "utf8");
      for (const [bad, pattern] of [
        ["0 s", /non-positive/i],
        ["1e-3 s", /scientific notation/i],
        ["1.e-3 s", /scientific notation/i],
        ["NaN s", /non-finite/i],
        ["-Infinity", /non-finite/i],
      ] as const) {
        fs.writeFileSync(nlPath, origNl.replace("| **17.3 s** |", `| ${bad} |`));
        invalidateBenchmarkCharts();
        assert.throws(() => getBenchmarkCharts("benchmarks/natural-language", tmpDocs), pattern);
      }
      fs.writeFileSync(nlPath, origNl);

      const sp2bPath = path.join(tmpDocs, sp2bRel);
      const origSp2b = fs.readFileSync(sp2bPath, "utf8");
      for (const [bad, pattern] of [
        ["1e-3 ± 11.2", /scientific notation/i],
        ["0 ± 11.2", /non-positive/i],
        ["-5 ms", /non-positive/i],
        ["-Infinity", /non-finite/i],
        ["6.4.5", /invalid plain-decimal/i],
      ] as const) {
        fs.writeFileSync(sp2bPath, origSp2b.replace("**329.9 ± 30.3**", bad));
        invalidateBenchmarkCharts();
        assert.throws(() => getBenchmarkCharts("benchmarks/sp2bench", tmpDocs), pattern);
      }
      fs.writeFileSync(sp2bPath, origSp2b);

      const spatialPath = path.join(tmpDocs, spatialRel);
      const origSpatial = fs.readFileSync(spatialPath, "utf8");
      for (const [bad, pattern] of [
        ["-5 ms", /non-positive/i],
        ["-Infinity", /non-finite/i],
        ["1.e-3", /scientific notation/i],
        ["6.4.5", /invalid plain-decimal/i],
      ] as const) {
        fs.writeFileSync(spatialPath, origSpatial.replace("248.6 ± 22.7", bad));
        invalidateBenchmarkCharts();
        assert.throws(() => getBenchmarkCharts("benchmarks/spatial", tmpDocs), pattern);
      }
      fs.writeFileSync(spatialPath, origSpatial);

      const owlElPath = path.join(tmpDocs, owlElRel);
      const origOwlEl = fs.readFileSync(owlElPath, "utf8");
      fs.writeFileSync(owlElPath, origOwlEl.replace("| | | 8 | **77** |", "| | | 8 | 1e-3 |"));
      invalidateBenchmarkCharts();
      assert.throws(() => getBenchmarkCharts("benchmarks/owl-el", tmpDocs), /scientific notation/i);

      fs.writeFileSync(owlElPath, origOwlEl.replace("2241.88 / 57.43 / 57.22", "0 / 57.43 / 57.22"));
      invalidateBenchmarkCharts();
      assert.throws(() => getBenchmarkCharts("benchmarks/owl-dl", tmpDocs), /non-positive/i);

      fs.writeFileSync(owlElPath, origOwlEl.replace("| `ore_ont_16744` | **4,352** |", "| `ore_ont_16744` | 1e-3 |"));
      invalidateBenchmarkCharts();
      assert.throws(() => getBenchmarkCharts("benchmarks/owl-dl", tmpDocs), /scientific notation/i);
      fs.writeFileSync(owlElPath, origOwlEl);

      // Full-text build peer parser preserves thousands separators (e.g. Fuseki 1,234.53, QLever 1.88).
      const loadingPath = path.join(tmpDocs, loadingRel);
      const origLoading = fs.readFileSync(loadingPath, "utf8");
      fs.writeFileSync(loadingPath, origLoading.replace("Fuseki 4.53, QLever 1.88", "Fuseki 1,234.53, QLever 1.88"));
      invalidateBenchmarkCharts();
      const loadingSection = getBenchmarkCharts("benchmarks/loading", tmpDocs)!;
      const ftBuild1m = loadingSection.tabs!.flatMap((t) => t.charts).find((c) => c.id === "load-ft-1m")!;
      assert.equal(ftBuild1m.bars.find((b) => b.label === "Fuseki")!.value, 1234.53);
      assert.equal(ftBuild1m.bars.find((b) => b.label === "QLever")!.value, 1.88);
      fs.writeFileSync(loadingPath, origLoading);
    } finally {
      invalidateBenchmarkCharts();
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("computes speedup ratios and linear/log bar widths safely", () => {
    assert.ok(Math.abs(speedupRatio(3.67, 9.35, "lower") - 9.35 / 3.67) < 1e-9);
    assert.ok(Math.abs(speedupRatio(239, 90, "higher") - 239 / 90) < 1e-9);

    assert.equal(barWidthPercent(100, [10, 100], "linear"), 100);
    assert.equal(barWidthPercent(10, [10, 100], "linear"), 10);
    assert.equal(barWidthPercent(0, [0, 100], "linear"), 0);
    assert.equal(barWidthPercent(1.7, [1.7, 239]), (1.7 / 239) * 100);
    assert.equal(barWidthPercent(92.9, [46.4, 92.9], "linear", 100), 92.9);
    assert.equal(barWidthPercent(46.4, [46.4, 92.9], "linear", 100), 46.4);

    assert.equal(logDotPositionPercent(1, 0, 4), 0);
    assert.equal(logDotPositionPercent(10, 0, 4), 25);
    assert.equal(logDotPositionPercent(100, 0, 4), 50);
    assert.equal(logDotPositionPercent(1000, 0, 4), 75);
    assert.equal(logDotPositionPercent(10000, 0, 4), 100);
    assert.equal(logDotPositionPercent(1000, 0, 6), 50);
    assert.equal(logDotPositionPercent(0, 0, 4), 0);

    const logMin = barWidthPercent(3.5, [3.5, 31619], "log");
    const logMax = barWidthPercent(31619, [3.5, 31619], "log");
    assert.equal(logMax, 100);
    assert.ok(logMin >= 8 && logMin <= 30, `log bar for smallest value should stay legible: ${logMin}`);
  });

  test("shortPeerName and peerBadge pick the true next-best and second-best distinct peers", () => {
    assert.equal(shortPeerName("ELK 0.6.0"), "ELK");
    assert.equal(shortPeerName("Konclude (4T)"), "Konclude");
    assert.equal(shortPeerName("Konclude 4T"), "Konclude");
    assert.equal(shortPeerName("HermiT 1.4.5 (1T)"), "HermiT");
    assert.equal(shortPeerName("Nemo 0.10.1"), "Nemo");
    assert.equal(shortPeerName("Fuseki (Lucene)"), "Fuseki");
    assert.equal(shortPeerName("QLever (pread)"), "QLever");
    assert.equal(shortPeerName("robot reason"), "ROBOT");

    const watdivBars = [
      { label: "Sparkles", value: 4.63, display: "4.63 ms", highlight: true },
      { label: "QLever", value: 17.9, display: "17.9 ms" },
      { label: "Fluree", value: 6.97, display: "6.97 ms" },
      { label: "Fuseki", value: 13.6, display: "13.6 ms" },
    ];
    assert.equal(peerBadge(watdivBars, "lower"), "1.5× vs Fluree");
    assert.equal(peerBadge(watdivBars, "lower", { includeSecond: true }), "1.5× Fluree · 2.9× Fuseki");

    // Deduplicates multi-thread peer variants and uses the faster peer bar (Konclude 1T < 4T).
    const hornBars = [
      { label: "Sparkles (4T)", value: 72.3, display: "72.3 ms", highlight: true },
      { label: "Sparkles (1T)", value: 101, display: "101 ms", highlight: true },
      { label: "Konclude (4T)", value: 2125, display: "2,125 ms" },
      { label: "Konclude (1T)", value: 1319, display: "1,319 ms" },
      { label: "HermiT (1T)", value: 3576.5, display: "3,577 ms" },
    ];
    assert.equal(peerBadge(hornBars, "lower"), "18.2× vs Konclude");
    assert.equal(peerBadge(hornBars, "lower", { includeSecond: true }), "18.2× Konclude · 49.5× HermiT");

    // Higher-is-better and tradeoff cases where a peer beats Sparkles.
    const tradeoffLower = [
      { label: "QLever", value: 939, display: "939 MiB" },
      { label: "Sparkles", value: 1339, display: "1,339 MiB", highlight: true },
      { label: "Oxigraph", value: 2074, display: "2,074 MiB" },
    ];
    assert.equal(peerBadge(tradeoffLower, "lower"), "1.4× above QLever");

    const tradeoffHigher = [
      { label: "Oxigraph", value: 1276.9, display: "1,277 w/s" },
      { label: "Sparkles", value: 252, display: "252 w/s", highlight: true },
      { label: "Fluree", value: 249.2, display: "249.2 w/s" },
    ];
    assert.equal(peerBadge(tradeoffHigher, "higher"), "5.1× below Oxigraph");

    // The tie band is symmetric for latency and throughput.
    const smallMargin = [
      { label: "Sparkles", value: 780, display: "780 MiB", highlight: true },
      { label: "QLever", value: 795, display: "795 MiB" },
      { label: "Oxigraph", value: 2074, display: "2,074 MiB" },
    ];
    assert.equal(peerBadge(smallMargin.slice(0, 2), "higher"), "Tie with QLever");
    assert.equal(peerBadge(smallMargin, "lower", { featuredValue: 900 }), "1.1× above QLever");
    assert.equal(peerBadge(smallMargin, "lower"), "Tie with QLever");
    assert.equal(peerBadge(smallMargin, "lower", { includeSecond: true }), "Tie with QLever");

    // Missing bars are excluded from peer ranking even when value is 0.
    const withMissing = [
      { label: "Sparkles", value: 10, display: "10 ms", highlight: true },
      { label: "Fluree", value: 0, display: "OOM", missing: true },
      { label: "QLever", value: 25, display: "25 ms" },
    ];
    assert.equal(peerBadge(withMissing, "lower"), "2.5× vs QLever");
  });
});

describe("live Nimbus dot-plot charts", () => {
  const computeMedian = (samples: readonly number[]): number => {
    const sorted = [...samples].sort((a, b) => a - b);
    const mid = Math.floor(sorted.length / 2);
    return sorted.length % 2 === 1 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2;
  };

  for (const scale of ["1.05m", "10.5m"] as const) {
    test(`synthetic ${scale} DotPlotChart matches every qualified point in the Forge JSON record and static SVG`, () => {
      const chart = buildSyntheticDotPlotChart(scale);
      assert.equal(chart.id, `synthetic-${scale}-warm`);
      assert.equal(chart.direction, "lower");
      assert.equal(chart.unit, "ms");
      assert.equal(chart.minPower, 0);
      assert.equal(chart.maxPower, scale === "1.05m" ? 4 : 6);
      assert.equal(chart.headline, scale === "1.05m" ? "27 / 28 lowest" : "28 / 28 lowest");
      assert.match(chart.badge!, /Median \d+\.\d× vs QLever/);
      assert.equal(chart.rows.length, 28);

      // 5 distinct colorblind-safe shapes, with only Sparkles highlighted.
      assert.deepEqual(
        chart.series.map((s) => [s.id, s.shape, Boolean(s.highlight)]),
        [
          ["sparkles", "circle", true],
          ["qlever", "square", false],
          ["fluree", "diamond", false],
          ["jena", "triangle", false],
          ["oxigraph", "ring", false],
        ],
      );

      // Cross-check every single cell against the authoritative Forge JSON record.
      const jsonPath = path.join(DOCS_DIR, `benchmarks/2026-10-23-synthetic-${scale}-forge.json`);
      const record = JSON.parse(fs.readFileSync(jsonPath, "utf8")) as {
        results: Array<{
          engine: string;
          query: string;
          mode: string;
          clients: number;
          status: string;
          samples_ms?: number[];
          answer?: { agrees?: boolean; hash?: string; rows?: number };
        }>;
      };
      const byKey = new Map<string, (typeof record.results)[number]>();
      for (const r of record.results) {
        if (r.mode === "warm" && r.clients === 1) {
          byKey.set(`${r.query}::${r.engine}`, r);
        }
      }

      // Also parse every plotted <title> from the static SVG for exact 3-decimal parity.
      const svgPath = path.join(DOCS_DIR, `benchmarks/synthetic/figures/${scale}-warm.svg`);
      const svgSource = fs.readFileSync(svgPath, "utf8");
      const svgPoints = new Map<string, number>();
      for (const m of svgSource.matchAll(/<title>([^/]+) \/ ([^:]+): (\d+(?:\.\d+)?) ms<\/title>/g)) {
        svgPoints.set(`${m[1]!.trim()}::${m[2]!.trim()}`, Number(m[3]!));
      }

      let plottedCount = 0;
      let omittedCount = 0;
      for (const row of chart.rows) {
        assert.equal(row.points.length, 5);
        for (const point of row.points) {
          const key = `${row.query}::${point.seriesId}`;
          const rec = byKey.get(key);
          assert.ok(rec, `expected JSON record entry for ${key}`);
          const qualified =
            rec.status === "ok" &&
            rec.answer?.agrees === true &&
            Boolean(rec.answer.hash) &&
            rec.answer.rows !== undefined;
          if (qualified) {
            plottedCount += 1;
            assert.notEqual(point.value, null, `${key} should be plotted`);
            assert.notEqual(point.omitted, true, `${key} should not be omitted`);
            const expectedMedian = computeMedian(rec.samples_ms!);
            assert.ok(
              Math.abs(point.value! - expectedMedian) <= 0.00051,
              `${key}: ${point.value} vs recomputed median ${expectedMedian}`,
            );
            assert.equal(point.value, svgPoints.get(key), `${key} must match static SVG point exactly`);
          } else {
            omittedCount += 1;
            assert.equal(point.value, null, `${key} should not have a numeric value`);
            assert.equal(point.omitted, true, `${key} should be omitted`);
            assert.equal(svgPoints.has(key), false, `${key} must not appear in static SVG`);
            const expectedStatus = rec.status !== "ok" ? rec.status : "answer unqualified";
            assert.equal(point.status, expectedStatus, `${key} omission status`);
          }
        }
      }

      assert.equal(plottedCount, svgPoints.size);
      assert.equal(omittedCount, scale === "1.05m" ? 1 : 17);
      assert.equal(plottedCount + omittedCount, 28 * 5);
    });
  }

  test("benchmarks/synthetic section embeds both 10.5M and 1.05M dot-plot charts and exports them in chartMarkdown()", () => {
    const synthetic = getBenchmarkCharts("benchmarks/synthetic")!;
    assert.equal(synthetic.tabs!.length, 4);
    const tab10m = synthetic.tabs![0]!;
    const tab1m = synthetic.tabs![1]!;
    assert.equal(tab10m.label, "10.5M triples");
    assert.equal(tab1m.label, "1.05M triples");
    assert.equal(tab10m.dotPlots?.length, 1);
    assert.equal(tab1m.dotPlots?.length, 1);
    assert.equal(tab10m.dotPlots![0]!.id, "synthetic-10.5m-warm");
    assert.equal(tab1m.dotPlots![0]!.id, "synthetic-1.05m-warm");

    const exported = chartMarkdown(synthetic).replace(/\\(.)/g, "$1");
    for (const dotPlot of [tab10m.dotPlots![0]!, tab1m.dotPlots![0]!]) {
      assert.ok(exported.includes(dotPlot.title), dotPlot.id);
      assert.ok(exported.includes(dotPlot.headline), dotPlot.id);
      assert.ok(exported.includes(dotPlot.badge!), dotPlot.id);
      for (const row of dotPlot.rows) {
        assert.ok(exported.includes(`| ${row.query} |`), `${dotPlot.id} missing query ${row.query}`);
        for (const p of row.points) {
          assert.ok(exported.includes(p.display), `${dotPlot.id} missing ${row.query}/${p.seriesId}: ${p.display}`);
        }
      }
    }
  });

  test("DotPlotChart.astro uses Nimbus tokens, dark mode, keyboard accessibility, tooltips, and distinct markers", () => {
    const componentPath = path.resolve(
      path.dirname(fileURLToPath(import.meta.url)),
      "../src/components/DotPlotChart.astro",
    );
    const source = fs.readFileSync(componentPath, "utf8");
    assert.match(source, /var\(--nb-card\)/);
    assert.match(source, /var\(--nb-border\)/);
    assert.match(source, /var\(--nb-brand\)/);
    assert.match(source, /var\(--nb-foreground\)/);
    assert.match(source, /:global\(\[data-mode="dark"\]\)/);
    assert.match(source, /Number\.isFinite\(chart\.minPower\)/);
    assert.match(source, /sp-dot-tooltip/);
    assert.match(source, /sr-only/);
    // One keyboard focus stop per query row (not per marker), with pointer-events disabled on points.
    assert.equal(source.match(/tabindex="0"/g)?.length, 1);
    assert.match(source, /<li[\s\S]*?class="sp-dotplot-row"[\s\S]*?tabindex="0"/);
    assert.match(source, /\.sp-dot-point\s*\{[^}]*pointer-events:\s*none;/s);
    for (const shape of ["circle", "square", "diamond", "triangle", "ring"]) {
      assert.ok(source.includes(`"${shape}"`), `DotPlotChart.astro should render ${shape} marker`);
    }
  });

  test("rejects zero, negative, scientific-notation, and non-finite latencies while supporting positive sub-millisecond medians", () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-dotplot-domain-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      const recDir = path.join(tmpDocs, "benchmarks/synthetic");
      fs.mkdirSync(recDir, { recursive: true });
      const realRecords = fs.readFileSync(path.join(DOCS_DIR, "benchmarks/synthetic/RECORDS.md"), "utf8");

      // Zero latency must throw instead of producing minPower = -Infinity.
      fs.writeFileSync(path.join(recDir, "RECORDS.md"), realRecords.replace("| contains | 4.133 |", "| contains | 0.000 |"));
      assert.throws(() => buildSyntheticDotPlotChart("1.05m", tmpDocs), /non-positive/i);

      // Negative latency must also throw.
      fs.writeFileSync(path.join(recDir, "RECORDS.md"), realRecords.replace("| contains | 4.133 |", "| contains | -1.250 |"));
      assert.throws(() => buildSyntheticDotPlotChart("1.05m", tmpDocs), /non-positive/i);

      // Scientific/exponent notation must be rejected rather than silently truncating to 0 ms.
      for (const badSci of ["1e-3", "2.5E+2"]) {
        fs.writeFileSync(
          path.join(recDir, "RECORDS.md"),
          realRecords.replace("| contains | 4.133 |", `| contains | ${badSci} |`),
        );
        assert.throws(() => buildSyntheticDotPlotChart("1.05m", tmpDocs), /scientific notation/i);
      }

      // Non-finite numeric tokens (NaN / Infinity) must be rejected explicitly.
      for (const badNonFinite of ["NaN", "Infinity", "-Infinity"]) {
        fs.writeFileSync(
          path.join(recDir, "RECORDS.md"),
          realRecords.replace("| contains | 4.133 |", `| contains | ${badNonFinite} |`),
        );
        assert.throws(() => buildSyntheticDotPlotChart("1.05m", tmpDocs), /non-finite/i);
      }

      // Positive sub-millisecond latency produces a finite negative decade minPower.
      fs.writeFileSync(path.join(recDir, "RECORDS.md"), realRecords.replace("| contains | 4.133 |", "| contains | 0.250 |"));
      const subMs = buildSyntheticDotPlotChart("1.05m", tmpDocs);
      assert.equal(subMs.minPower, -1);
      assert.equal(subMs.maxPower, 4);
      const containsSp = subMs.rows.find((r) => r.query === "contains")!.points.find((p) => p.seriesId === "sparkles")!;
      assert.equal(containsSp.value, 0.25);
      assert.equal(containsSp.display, "0.250 ms");
      const pos = logDotPositionPercent(containsSp.value!, subMs.minPower, subMs.maxPower);
      assert.ok(Number.isFinite(pos) && pos > 0 && pos < 20, `expected sub-ms dot in first decade, got ${pos}`);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("getInlineChart and getBenchmarkCharts detect updated source files automatically without manual cache invalidation", () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-mtime-cache-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      const copyDoc = (rel: string) => {
        const dest = path.join(tmpDocs, rel);
        fs.mkdirSync(path.dirname(dest), { recursive: true });
        fs.copyFileSync(path.join(DOCS_DIR, rel), dest);
      };
      for (const rel of [
        "benchmarks/synthetic/RESULTS.md",
        "benchmarks/synthetic/RECORDS.md",
      ]) {
        copyDoc(rel);
      }

      // Prime both caches, then modify RECORDS.md on disk WITHOUT calling invalidateBenchmarkCharts().
      const initialInline = getInlineChart("synthetic-1.05m-warm", tmpDocs);
      assert.equal(initialInline.kind, "dotplot");
      assert.equal(
        initialInline.chart.rows.find((r) => r.query === "contains")!.points.find((p) => p.seriesId === "sparkles")!.display,
        "4.133 ms",
      );
      const initialDeck = getBenchmarkCharts("benchmarks/synthetic", tmpDocs)!;
      assert.equal(
        initialDeck.tabs![1]!.dotPlots![0]!.rows.find((r) => r.query === "contains")!.points.find((p) => p.seriesId === "sparkles")!.display,
        "4.133 ms",
      );

      const recordsFile = path.join(tmpDocs, "benchmarks/synthetic/RECORDS.md");
      fs.writeFileSync(
        recordsFile,
        fs.readFileSync(recordsFile, "utf8").replace("| contains | 4.133 |", "| contains | 4.8888 |"),
      );
      // Advance mtime explicitly in case filesystem timestamp granularity matches the initial write.
      const future = new Date(Date.now() + 2000);
      fs.utimesSync(recordsFile, future, future);

      const refreshedInline = getInlineChart("synthetic-1.05m-warm", tmpDocs);
      assert.equal(refreshedInline.kind, "dotplot");
      assert.equal(
        refreshedInline.chart.rows.find((r) => r.query === "contains")!.points.find((p) => p.seriesId === "sparkles")!.display,
        "4.8888 ms",
      );
      const refreshedDeck = getBenchmarkCharts("benchmarks/synthetic", tmpDocs)!;
      assert.equal(
        refreshedDeck.tabs![1]!.dotPlots![0]!.rows.find((r) => r.query === "contains")!.points.find((p) => p.seriesId === "sparkles")!.display,
        "4.8888 ms",
      );
    } finally {
      invalidateBenchmarkCharts();
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("derives synthetic dot-plot captions dynamically from parsed rows and omissions", () => {
    const chart10m = buildSyntheticDotPlotChart("10.5m");
    assert.match(chart10m.caption!, /12 GiB cap/);
    assert.match(chart10m.caption!, /Fuseki knows-reach \(error\)/);
    assert.match(chart10m.caption!, /Fluree count-all and optional-chain \(error\)/);
    assert.match(chart10m.caption!, /14 unqualified Fluree queries/);

    const chart1m = buildSyntheticDotPlotChart("1.05m");
    assert.match(chart1m.caption!, /Fuseki knows-reach \(error\)/);
    assert.match(chart1m.caption!, /Sparkles and Fluree tie within 10% on distinct-obj \(3\.654 vs 3\.587 ms\)/);

    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-dotplot-caption-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      const recDir = path.join(tmpDocs, "benchmarks/synthetic");
      fs.mkdirSync(recDir, { recursive: true });
      const realRecords = fs.readFileSync(path.join(DOCS_DIR, "benchmarks/synthetic/RECORDS.md"), "utf8");
      // Remove the sole 1.05M error and flip distinct-obj so Sparkles leads all 28 with zero omissions.
      const modified = realRecords
        .replace("| knows-reach | 15.997 | error |", "| knows-reach | 15.997 | 364.100 |")
        .replace("| distinct-obj | 3.654 | 91.774 | 16.288 | 3.587 |", "| distinct-obj | 3.654 | 91.774 | 16.288 | 3.900 |");
      fs.writeFileSync(path.join(recDir, "RECORDS.md"), modified);
      const derived = buildSyntheticDotPlotChart("1.05m", tmpDocs);
      assert.equal(derived.headline, "28 / 28 lowest");
      assert.doesNotMatch(derived.caption!, /omits/i);
      assert.doesNotMatch(derived.caption!, /distinct-obj/);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("mixed-image pages expand inline charts alongside Astro-resolved ordinary images", () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-mixed-images-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      fs.mkdirSync(path.join(tmpDocs, "images"), { recursive: true });
      fs.mkdirSync(path.join(tmpDocs, "benchmarks/synthetic/figures"), { recursive: true });
      fs.writeFileSync(path.join(tmpDocs, "images/diagram.svg"), '<svg xmlns="http://www.w3.org/2000/svg"></svg>');
      fs.writeFileSync(
        path.join(tmpDocs, "benchmarks/synthetic/figures/10.5m-warm.svg"),
        '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
      );
      fs.writeFileSync(
        path.join(tmpDocs, "mixed.md"),
        [
          "---",
          "description: Mixed image and live chart page.",
          "---",
          "",
          "# Mixed page",
          "",
          "![Architecture diagram](images/diagram.svg)",
          "",
          "![Synthetic 10.5M warm](benchmarks/synthetic/figures/10.5m-warm.svg)",
          "",
        ].join("\n"),
      );
      const pages: DocPage[] = [{ id: "mixed", label: "Mixed", sources: ["mixed.md"] }];
      const site = createDocsSite({
        repoRoot: tmpRoot,
        docsDir: tmpDocs,
        pages,
        assetDirs: ["images", "benchmarks/synthetic/figures"],
      });
      const prep = site.preparePage(pages[0]!);

      // Ordinary image stays embedded and tracked; replaced plot SVG is stripped and marked.
      assert.equal(prep.images.length, 1);
      assert.ok(prep.images[0]!.endsWith("/images/diagram.svg"));
      assert.ok(prep.render.includes("![Architecture diagram](images/diagram.svg)"));
      assert.ok(prep.render.includes(inlineChartMarker("synthetic-10.5m-warm")));
      assert.doesNotMatch(prep.render, /10\.5m-warm\.svg/);

      // After Astro's <Content /> resolves the ordinary image into an <img> tag,
      // splitInlineChartHtml still extracts the inline chart while preserving the image.
      const astroResolvedHtml =
        `<p><img src="/_astro/diagram.hash.svg" width="640" height="320" alt="Architecture diagram"></p>` +
        inlineChartMarker("synthetic-10.5m-warm") +
        `<p>After</p>`;
      const parts = splitInlineChartHtml(astroResolvedHtml);
      assert.deepEqual(parts, [
        { kind: "html", html: `<p><img src="/_astro/diagram.hash.svg" width="640" height="320" alt="Architecture diagram"></p>` },
        { kind: "chart", id: "synthetic-10.5m-warm" },
        { kind: "html", html: `<p>After</p>` },
      ]);

      // Verify [...slug].astro does not bail out on __ASTRO_IMAGE_ and uses InlineChartContent.
      const slugPath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src/pages/[...slug].astro");
      const slugSource = fs.readFileSync(slugPath, "utf8");
      assert.doesNotMatch(slugSource, /__ASTRO_IMAGE_/);
      assert.match(slugSource, /<InlineChartContent\b/);
      const wrapperPath = path.resolve(
        path.dirname(fileURLToPath(import.meta.url)),
        "../src/components/InlineChartContent.astro",
      );
      const wrapperSource = fs.readFileSync(wrapperPath, "utf8");
      assert.match(wrapperSource, /Astro\.slots\.render\("default"\)/);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("docsLoader watches chart data dependencies and invalidates cached inline/deck charts on change", async () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-loader-watch-"));
    try {
      const tmpDocs = path.join(tmpRoot, "docs");
      const copyDoc = (rel: string) => {
        const dest = path.join(tmpDocs, rel);
        fs.mkdirSync(path.dirname(dest), { recursive: true });
        fs.copyFileSync(path.join(DOCS_DIR, rel), dest);
      };
      for (const rel of [
        "benchmarks/synthetic/README.md",
        "benchmarks/synthetic/RESULTS.md",
        "benchmarks/synthetic/RECORDS.md",
        "benchmarks/reasoning/RESULTS.md",
        "benchmarks/el-classification/RESULTS.md",
        "benchmarks/synthetic/figures/10.5m-warm.svg",
        "benchmarks/synthetic/figures/1.05m-warm.svg",
      ]) {
        copyDoc(rel);
      }

      const pages: DocPage[] = [
        { id: "benchmarks/synthetic", label: "Synthetic", sources: ["benchmarks/synthetic/README.md", "benchmarks/synthetic/RESULTS.md"] },
      ];
      const site = createDocsSite({ repoRoot: tmpRoot, docsDir: tmpDocs, pages });
      const entries = new Map<string, { id: string; body?: string; digest?: string; filePath?: string; data: Record<string, unknown> }>();
      const watched = new Set<string>();
      const listeners: Array<(changed: string) => Promise<void>> = [];

      const loader = docsLoader(
        site,
        (id) => (id === "benchmarks/synthetic" ? chartMarkdown(getBenchmarkCharts(id, tmpDocs)!) : ""),
        (chartId) => inlineChartMarkdown(chartId, tmpDocs),
      );

      await loader.load({
        collection: "docs",
        config: { root: new URL(`file://${tmpRoot}/website/`) },
        logger: { info() {}, warn() {}, error(msg: string) { throw new Error(msg); } },
        parseData: async ({ data }: { data: Record<string, unknown> }) => data,
        generateDigest: (value: unknown) => String(JSON.stringify(value)),
        store: {
          keys: () => [...entries.keys()],
          get: (id: string) => entries.get(id),
          set: (entry: { id: string; body?: string; digest?: string; filePath?: string; data: Record<string, unknown> }) =>
            entries.set(entry.id, entry),
          delete: (id: string) => entries.delete(id),
          addAssetImports() {},
        },
        watcher: {
          add(file: string) { watched.add(path.resolve(file)); },
          on(event: string, fn: (changed: string) => Promise<void>) {
            if (event === "change") listeners.push(fn);
          },
        },
        entryTypes: new Map([
          [
            ".md",
            {
              getEntryInfo: ({ contents }: { contents: string }) => ({
                body: contents.replace(/^---[\s\S]*?---\n/, ""),
                data: {},
              }),
              getRenderFunction: async () => async ({ body }: { body: string }) => ({ html: body, metadata: {} }),
            },
          ],
        ]),
      } as never);

      // Non-manifest chart data sources must be registered with the dev watcher.
      for (const rel of [
        "benchmarks/synthetic/RECORDS.md",
        "benchmarks/reasoning/RESULTS.md",
        "benchmarks/el-classification/RESULTS.md",
      ]) {
        assert.ok(CHART_DATA_SOURCES.includes(rel), `CHART_DATA_SOURCES should list ${rel}`);
        assert.ok(watched.has(path.resolve(tmpDocs, rel)), `watcher should watch ${rel}`);
      }

      // Updating synthetic RECORDS.md refreshes cached dot-plot export on benchmarks/synthetic.
      const recordsFile = path.join(tmpDocs, "benchmarks/synthetic/RECORDS.md");
      assert.ok(entries.get("benchmarks/synthetic")!.body!.includes("4.133 ms"));
      fs.writeFileSync(
        recordsFile,
        fs.readFileSync(recordsFile, "utf8").replace("| contains | 4.133 |", "| contains | 4.777 |"),
      );
      for (const fn of listeners) await fn(recordsFile);
      assert.ok(entries.get("benchmarks/synthetic")!.body!.includes("4.777 ms"));
    } finally {
      invalidateBenchmarkCharts();
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test("static plot SVGs are replaced by inline Nimbus charts on the website without breaking GitHub docs", () => {
    const benchmarksPage = DOC_PAGES.find((p) => p.id === "benchmarks/index")!;
    const reasoningPage = DOC_PAGES.find((p) => p.id === "reference/architecture/reasoning-engine")!;

    const benchPrep = docsSite.preparePage(benchmarksPage);
    assert.ok(benchPrep.render.includes(inlineChartMarker("synthetic-10.5m-warm")));
    assert.doesNotMatch(benchPrep.render, /10\.5m-warm\.svg/);
    assert.doesNotMatch(benchPrep.render, /owl-reasoning-impact/);
    assert.equal(benchPrep.images.some((img) => /(10\.5m-warm|1\.05m-warm|owl-reasoning-impact)\.svg$/.test(img)), false);

    const benchExport = expandInlineCharts(benchPrep.export, (id) => inlineChartMarkdown(id));
    assert.doesNotMatch(benchExport, /data-sp-inline-chart/);
    assert.ok(benchExport.includes("Synthetic 10.5M warm query medians"));
    assert.ok(benchExport.includes("122,804.524 ms"));
    assert.doesNotMatch(benchExport, /earlier Sparkles/i);

    const reasPrep = docsSite.preparePage(reasoningPage);
    assert.doesNotMatch(reasPrep.render, /owl-reasoning-impact/);
    assert.doesNotMatch(reasPrep.render, /data-sp-inline-chart/);

    const split = splitInlineChartHtml(
      `<p>Before</p>${inlineChartMarker("synthetic-10.5m-warm")}<p>Mid</p>${inlineChartMarker("synthetic-1.05m-warm")}<p>After</p>`,
    );
    assert.deepEqual(split, [
      { kind: "html", html: "<p>Before</p>" },
      { kind: "chart", id: "synthetic-10.5m-warm" },
      { kind: "html", html: "<p>Mid</p>" },
      { kind: "chart", id: "synthetic-1.05m-warm" },
      { kind: "html", html: "<p>After</p>" },
    ]);

    assert.equal(getInlineChart("synthetic-10.5m-warm").kind, "dotplot");
    assert.equal(getInlineChart("synthetic-1.05m-warm").kind, "dotplot");
  });
});
