/**
 * Tests of benchmark chart data extraction in src/lib/benchmark-charts.ts.
 * Ensures every benchmark overview and workload page extracts real, finite,
 * published measurements directly from docs/ with valid internal links.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  BENCHMARK_CHART_PAGE_IDS,
  barWidthPercent,
  getBenchmarkCharts,
  invalidateBenchmarkCharts,
  parseLeadingNumber,
  parseRangeMidpoint,
  parseSizeMiB,
  parseTimeMs,
  peerBadge,
  shortPeerName,
  speedupRatio,
} from "../src/lib/benchmark-charts.ts";
import { DOC_PAGES, routeOf } from "../src/lib/docs-manifest.ts";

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
      "benchmarks/methodology",
      "benchmarks/workloads",
      "benchmarks/reference",
    ]);
    const chartPages = DOC_PAGES.filter(
      (p) => p.id.startsWith("benchmarks/") && !nonResultPages.has(p.id),
    ).map((p) => p.id);

    assert.deepEqual([...BENCHMARK_CHART_PAGE_IDS].sort(), [...chartPages].sort());
    assert.equal(BENCHMARK_CHART_PAGE_IDS.length, 19);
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
    assert.equal(load10m.bars.find((b) => b.label === "Sparkles")!.value, 3.67);
    assert.equal(load10m.bars.find((b) => b.label === "QLever")!.value, 9.35);

    const watdiv = allOverview.find((c) => c.id === "overview-watdiv")!;
    assert.equal(watdiv.bars.find((b) => b.label === "Sparkles")!.value, 4.63);
    assert.equal(watdiv.bars.find((b) => b.label === "Fluree")!.value, 6.97);

    const dbpediaLoad = allOverview.find((c) => c.id === "overview-load-dbpedia")!;
    assert.equal(dbpediaLoad.bars.find((b) => b.label === "Sparkles")!.value, 480);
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
    assert.equal(dlOverviewIncr.bars.find((b) => b.label === "Kept edit (1T)")!.value, 57.43);
    assert.equal(dlOverviewIncr.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2241.88);

    const spatial = getBenchmarkCharts("benchmarks/spatial")!;
    const knn = spatial.charts!.find((c) => c.id === "geo-knn")!;
    assert.equal(knn.bars.find((b) => b.highlight)!.value, 7.2);
    assert.equal(knn.bars.find((b) => !b.highlight)!.value, 492.5);

    for (const retired of ["web-ui-scale", "engine"]) {
      assert.equal(getBenchmarkCharts("benchmarks/" + retired), undefined);
    }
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
    assert.equal(elOre298.bars.find((b) => b.label === "Sparkles (4T)")!.value, 73.84);
    assert.equal(elOre298.bars.find((b) => b.label === "Sparkles (1T)")!.value, 87.11);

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
    assert.equal(incrTbox.bars.find((b) => b.label === "Kept edit (1T)")!.value, 57.43);
    assert.equal(incrTbox.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2241.88);
    assert.equal(incrTbox.bars.find((b) => b.label === "Kept edit (4T)")!.value, 69.72);
    assert.equal(incrTbox.bars.find((b) => b.label === "Fresh rebuild (4T)")!.value, 881.98);

    const incrAbox = allDlCharts.find((c) => c.id === "dl-incr-horn-abox")!;
    assert.equal(incrAbox.bars.find((b) => b.label === "Kept edit (1T)")!.value, 57.53);
    assert.equal(incrAbox.bars.find((b) => b.label === "Fresh rebuild (1T)")!.value, 2179.25);

    const incrCounting = allDlCharts.find((c) => c.id === "dl-incr-counting")!;
    assert.equal(incrCounting.bars.find((b) => b.label === "ALCHIQ kept")!.value, 2.09);
    assert.equal(incrCounting.bars.find((b) => b.label === "ALCHIQ fresh")!.value, 10.36);
    assert.equal(incrCounting.bars.find((b) => b.label === "Tier D kept")!.value, 3.05);
    assert.equal(incrCounting.bars.find((b) => b.label === "Tier D fresh")!.value, 9.91);

    const keptRestart = allDlCharts.find((c) => c.id === "dl-kept-restart")!;
    assert.equal(keptRestart.direction, "lower");
    assert.ok(keptRestart.bars.find((b) => b.label === "GO reload (52k)")!.value < keptRestart.bars.find((b) => b.label === "GO cold classify")!.value);
    assert.ok(keptRestart.bars.find((b) => b.label === "ChEBI reload (238k)")!.value < keptRestart.bars.find((b) => b.label === "ChEBI cold classify")!.value);
    assert.ok(keptRestart.bars.find((b) => b.label === "SNOMED reload (370k)")!.value < keptRestart.bars.find((b) => b.label === "SNOMED cold classify")!.value);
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
    assert.equal(ftRare.bars.find((b) => b.label === "Sparkles")!.value, 5.8);
    assert.equal(ftRare.bars.find((b) => b.label === "QLever")!.value, 7.8);
    assert.equal(ftRare.bars.find((b) => b.label === "Fuseki (Lucene)")!.value, 15);
    const ftCommon = ftCharts.find((c) => c.id === "ft-10m-common-count")!;
    assert.equal(ftCommon.badge, "Tie with QLever");

    const bindCharts = getBenchmarkCharts("benchmarks/bindings")!.tabs!.flatMap((t) => t.charts);
    const jvmStar = bindCharts.find((c) => c.id === "bind-jvm-star")!;
    assert.equal(jvmStar.badgeTone, "caution");
    assert.equal(jvmStar.bars.find((b) => b.label === "Jena TIM")!.value, 0.426);
    assert.equal(jvmStar.bars.find((b) => b.label === "Sparkles (disk)")!.value, 0.739);
    assert.match(jvmStar.badge!, /above Jena TIM/);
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
    const qlTab = reasoningTabs.find((t) => t.label === "OWL 2 QL vs Ontop")!;
    assert.ok(qlTab, "expected OWL 2 QL vs Ontop tab on benchmarks/owl-rl-ql");
    const qlNpd = qlTab.charts.find((c) => c.id === "reas-ql-npd")!;
    assert.equal(qlNpd.bars.find((b) => b.label === "Sparkles QL")!.value, 1.67);
    assert.equal(qlNpd.bars.find((b) => b.label === "Ontop 5.5.0")!.value, 119.43);
    assert.match(qlNpd.caption!, /71\.35× geomean/);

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
    assert.equal(rlIncr.bars.find((b) => b.label === "Change (1k)")!.value, 40.5);
    assert.equal(rlIncr.bars.find((b) => b.label === "Full materialization")!.value, 20800);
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
    assert.match(source, /barWidthPercent\(bar\.value,\s*values,\s*scale\)/);
    assert.match(source, /scale === "linear"/, "linear quarter gridlines must be omitted on log charts");
    assert.match(source, /var\(--nb-brand\)/);
    assert.match(source, /\[data-mode="dark"\]/);
  });

  test("spatial, graph, memory and natural-language headlines and highlights match named plotted cases", () => {
    const spatial = getBenchmarkCharts("benchmarks/spatial")!.charts!;
    assert.equal(spatial.find((c) => c.id === "geo-knn")!.badge, "68.0× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-within")!.badge, "36.3× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-star")!.badge, "34.6× speedup");
    assert.equal(spatial.find((c) => c.id === "geo-dist")!.badge, "26.2× speedup");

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
    for (const id of ["nl-unseen-acc", "nl-unseen-cost", "nl-qald-acc", "nl-global-win"]) {
      const chart = nlCharts.find((c) => c.id === id)!;
      const highlighted = chart.bars.filter((b) => b.highlight);
      assert.equal(highlighted.length, 1, `${id} should highlight only its named headline series`);
    }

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
    assert.equal(dbpLoad.badge, "3.5× vs QLever");

    const loadCompressed = loadCharts.find((c) => c.id === "load-compressed")!;
    assert.equal(loadCompressed.badge, "zstd-3 · +0.23 s vs raw");

    const writesCharts = getBenchmarkCharts("benchmarks/writes")!.tabs!.flatMap((t) => t.charts);
    const mixedReads10m = writesCharts.find((c) => c.id === "writes-mixed-reads-10m")!;
    const oxZero = mixedReads10m.bars.find((b) => b.label === "Oxigraph")!;
    assert.equal(oxZero.value, 0);
    assert.notEqual(oxZero.missing, true, "measured zero reads/s must remain a zero mark, not missing");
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
    assert.equal(barWidthPercent(0, [0, 100], "linear"), 0);
    assert.equal(barWidthPercent(1.7, [1.7, 239]), (1.7 / 239) * 100);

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
