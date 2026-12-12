/**
 * Tests of the benchmark table collapsing HAST plugin in
 * src/lib/docs-markdown.ts, run through Sätteri with tableScroll().
 */
import assert from "node:assert/strict";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { describe, test } from "node:test";
import { tableScroll } from "@cloudflare/nimbus-docs/markdown";
import { markdownToHtml } from "satteri";
import { benchmarkTables, isBenchmarkResultFile } from "../src/lib/docs-markdown.ts";
import { DOCS_DIR, docsSite } from "../src/lib/docs-source.ts";

function renderWithFile(markdown: string, relDocPath: string, minRows?: number): string {
  const fileURL = pathToFileURL(path.join(DOCS_DIR, relDocPath));
  const result: unknown = markdownToHtml(markdown, {
    fileURL,
    hastPlugins: [tableScroll(), benchmarkTables(minRows ? { minRows } : {})],
  } as never);
  return typeof result === "string" ? result : (result as { html: string }).html;
}

const fiveRowTable = [
  "| Query | Sparkles (ms) | QLever (ms) |",
  "|---|---:|---:|",
  "| q1 | 3.5 | 9.9 |",
  "| q2 | 7.1 | 13.5 |",
  "| q3 | 4.6 | 12.1 |",
  "| q4 | 8.2 | 25.9 |",
  "| q5 | 5.0 | 18.4 |",
  "",
].join("\n");

const threeRowTable = [
  "| Engine | Time |",
  "|---|---:|",
  "| Sparkles | 3.67 s |",
  "| QLever | 9.35 s |",
  "| Fluree | 10.20 s |",
  "",
].join("\n");

describe("benchmarkTables HAST plugin", () => {
  test("matches benchmark overview and workload pages but skips index, reference and non-benchmark docs", () => {
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "BENCHMARKS.md")), true);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "benchmarks/synthetic/README.md")), true);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "benchmarks/watdiv/README.md")), true);

    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "BENCHMARKING.md")), false);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "benchmarks/README.md")), false);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "benchmarks/reference/README.md")), false);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "FEATURES.md")), false);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "CAPABILITIES.md")), false);
    assert.equal(isBenchmarkResultFile(path.join(DOCS_DIR, "COMPARISON.md")), false);
  });

  test("keeps microseconds distinct from seconds in collapsed tables", () => {
    for (const unit of ["µs", "μs", "us"]) {
      const table = fiveRowTable.replaceAll("(ms)", "(95% CI, " + unit + ")");
      const html = renderWithFile("## Timing\n\n" + table, "benchmarks/watdiv/README.md", 5);
      assert.ok(html.includes("Timing (%, " + unit + ") — 5 rows"));
    }
  });

  test("names disclosures by heading and units while keeping nb-table-scroll", () => {
    const html = renderWithFile("## Latency by query\n\n" + fiveRowTable, "benchmarks/synthetic/README.md", 5);
    assert.match(html, /<details class="sp-table-disclosure" data-sp-table-rows="5">/);
    assert.match(html, /<summary class="sp-table-disclosure-summary">/);
    assert.match(html, /Latency by query \(ms\) — 5 rows/);
    assert.match(html, /3 columns/);
    assert.match(html, /<div class="nb-table-scroll" tabindex="0" role="region"/);
    assert.match(html, /<table>/);
  });

  test("distinguishes adjacent tables and resets numbering at a new heading", () => {
    const source = ["## Latency", fiveRowTable, fiveRowTable, "### Memory", fiveRowTable].join("\n\n");
    const html = renderWithFile(source, "benchmarks/watdiv/README.md", 5);
    assert.match(html, /Latency \(ms\) · table 2/);
    assert.match(html, /Memory \(ms\) — 5 rows/);
  });

  test("keeps compact decision tables expanded on benchmark pages", () => {
    assert.doesNotMatch(renderWithFile(fiveRowTable, "benchmarks/watdiv/README.md"), /sp-table-disclosure/);
    const html = renderWithFile(threeRowTable, "benchmarks/synthetic/README.md");
    assert.doesNotMatch(html, /sp-table-disclosure/);
    assert.match(html, /<div class="nb-table-scroll"/);
  });

  test("leaves large tables untouched on non-benchmark pages and benchmark index/reference pages", () => {
    for (const doc of ["FEATURES.md", "CAPABILITIES.md", "COMPARISON.md", "BENCHMARKING.md", "benchmarks/README.md", "benchmarks/reference/README.md"]) {
      const html = renderWithFile(fiveRowTable, doc, 4);
      assert.doesNotMatch(html, /sp-table-disclosure/, `${doc} should not collapse tables`);
      assert.match(html, /<div class="nb-table-scroll"/);
    }
  });

  test("keeps Markdown exports completely free of disclosure HTML", () => {
    const synthPage = docsSite.pages.find((p) => p.id === "benchmarks/synthetic")!;
    const prepared = docsSite.preparePage(synthPage);
    assert.doesNotMatch(prepared.export, /sp-table-disclosure/);
    assert.doesNotMatch(prepared.export, /<details/);
  });
});
