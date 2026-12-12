/**
 * Extracts structured SVG chart data directly from the published benchmark
 * reports in `docs/BENCHMARKS.md` and `docs/benchmarks/<workload>/RESULTS.md`.
 *
 * Every plotted figure is parsed from the authoritative Markdown tables on
 * disk rather than duplicated as magic literals, keeping the visual summaries
 * locked to the published numbers and catching any table drift in unit tests.
 */
import fs from "node:fs";
import path from "node:path";
import type { Heading, Nodes, Root, Table } from "mdast";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { toString } from "mdast-util-to-string";
import { gfm } from "micromark-extension-gfm";
import { DOCS_DIR, splitFrontmatter } from "./docs-source.ts";

export type MetricDirection = "lower" | "higher";
export type ChartScale = "linear" | "log";
export type BadgeTone = "brand" | "neutral" | "caution";

export interface BenchmarkBar {
  /** Engine, configuration, or workload label. */
  readonly label: string;
  /** Numeric value in the chart's common unit (always >= 0). */
  readonly value: number;
  /** Formatted display value with unit (e.g. "3.67 s", "4.63 ms", "239 q/s"). */
  readonly display: string;
  /** True for Sparkles or the featured/improved arm. */
  readonly highlight?: boolean;
  /** Optional short annotation beside the bar label (e.g. "unsynced", "1T"). */
  readonly note?: string;
}

export interface BenchmarkChart {
  /** Stable id within the page. */
  readonly id: string;
  /** Short chart title. */
  readonly title: string;
  /** Concise subtitle noting scale, direction, or metric. */
  readonly subtitle: string;
  /** Whether lower or higher values are better. */
  readonly direction: MetricDirection;
  /** Prominent headline readout for the featured arm. */
  readonly headline: string;
  /** Optional speedup or comparison badge (e.g. "2.5× vs QLever"). */
  readonly badge?: string;
  /** Visual tone for the badge. */
  readonly badgeTone?: BadgeTone;
  /** Bar length mapping. Defaults to "linear"; use "log" for >18× spreads. */
  readonly scale?: ChartScale;
  /** Ordered bars to display. */
  readonly bars: readonly BenchmarkBar[];
  /** Optional caption noting dataset, host, or timing contract. */
  readonly caption?: string;
  /** Optional link to the dedicated workload report. */
  readonly href?: string;
  /** Optional link label. */
  readonly hrefLabel?: string;
}

export interface BenchmarkTab {
  /** Tab label shown in the tab strip. */
  readonly label: string;
  /** Charts rendered inside this tab panel. */
  readonly charts: readonly BenchmarkChart[];
}

export interface BenchmarkChartSection {
  /** Monospace eyebrow above the chart deck heading. */
  readonly eyebrow: string;
  /** Visual summary heading. */
  readonly heading: string;
  /** Short one-sentence context line. */
  readonly summary: string;
  /** Flat chart grid when one view covers the workload. */
  readonly charts?: readonly BenchmarkChart[];
  /** Tabbed chart panels when a workload has multiple key views or scales. */
  readonly tabs?: readonly BenchmarkTab[];
  /** Footnote below the charts noting hardware or timing contract. */
  readonly footnote?: string;
}

export interface ParsedTable {
  /** Nearest preceding Markdown heading text (empty if none). */
  readonly heading: string;
  /** Header cell strings. */
  readonly headers: readonly string[];
  /** Data rows (excluding the header row). */
  readonly rows: readonly (readonly string[])[];
}

/** Parse all GFM tables from a Markdown document with their nearest heading. */
export function parseMarkdownTables(markdown: string): ParsedTable[] {
  const { markdown: body } = splitFrontmatter(markdown);
  const tree: Root = fromMarkdown(body, {
    extensions: [gfm()],
    mdastExtensions: [gfmFromMarkdown()],
  });
  const tables: ParsedTable[] = [];
  let currentHeading = "";

  for (const child of tree.children as Nodes[]) {
    if (child.type === "heading") {
      currentHeading = toString(child as Heading).trim();
    } else if (child.type === "table") {
      const table = child as Table;
      const [headerRow, ...bodyRows] = table.children;
      if (!headerRow) continue;
      const headers = headerRow.children.map((cell) => toString(cell).trim());
      const rows = bodyRows.map((row) => row.children.map((cell) => toString(cell).trim()));
      tables.push({ heading: currentHeading, headers, rows });
    }
  }
  return tables;
}

/** Extract the first numeric literal from a cell (handles commas, `±`, units, footnotes). */
export function parseLeadingNumber(cell: string): number {
  const cleaned = cell.replace(/,/g, "").replace(/−/g, "-");
  const match = /-?\d+(?:\.\d+)?/.exec(cleaned);
  if (!match) {
    throw new Error(`benchmark-charts: could not parse number from cell "${cell}"`);
  }
  return Number(match[0]);
}

/** Parse a latency cell into milliseconds (supports µs, ms, s). */
export function parseTimeMs(cell: string): number {
  const val = parseLeadingNumber(cell);
  if (/(?:^|[\s\d])(?:µs|μs|us)(?:$|[^a-z])/i.test(cell)) return val / 1000;
  if (/(?:^|[\s\d])ms(?:$|[^a-z])/i.test(cell)) return val;
  if (/(?:^|[\s\d])s(?:$|[^a-z])/i.test(cell)) return val * 1000;
  return val;
}

/** Parse a memory or disk size cell into MiB (supports MiB/MB and GiB/GB). */
export function parseSizeMiB(cell: string): number {
  const val = parseLeadingNumber(cell);
  if (/\bGiB\b|\bGB\b/i.test(cell)) return val * 1024;
  return val;
}

/** Parse the midpoint of a range like "63 to 66 MiB" or "1.31 to 1.39 s". */
export function parseRangeMidpoint(cell: string): number {
  const cleaned = cell.replace(/,/g, "");
  const range = /(\d+(?:\.\d+)?)\s*(?:to|–|-)\s*(\d+(?:\.\d+)?)/.exec(cleaned);
  if (range) return (Number(range[1]) + Number(range[2])) / 2;
  return parseLeadingNumber(cell);
}

/** Parse a slash-separated triple like "2241.88 / 57.43 / 57.22". */
function parseSlashTriple(cellValue: string): [number, number, number] {
  const parts = cellValue.split("/").map((p) => p.trim());
  if (parts.length !== 3) {
    throw new Error(`benchmark-charts: expected 3 slash-separated values in "${cellValue}"`);
  }
  return [parseLeadingNumber(parts[0]!), parseLeadingNumber(parts[1]!), parseLeadingNumber(parts[2]!)];
}

/** Format a number with commas and compact precision. */
export function fmtNum(value: number, maxDecimals = 2): string {
  const abs = Math.abs(value);
  const decimals =
    abs >= 1000
      ? 0
      : abs >= 100
        ? Math.min(maxDecimals, 1)
        : abs >= 10
          ? Math.min(maxDecimals, 2)
          : maxDecimals;
  return value.toLocaleString("en-US", {
    minimumFractionDigits: decimals > 0 && abs < 10 && !Number.isInteger(value) ? 1 : 0,
    maximumFractionDigits: decimals,
  });
}

function fmtMs(ms: number): string {
  if (ms >= 10000) return `${fmtNum(ms, 0)} ms`;
  if (ms >= 100) return `${fmtNum(ms, 1)} ms`;
  if (ms >= 10) return `${fmtNum(ms, 1)} ms`;
  if (ms >= 1) return `${fmtNum(ms, 2)} ms`;
  return `${fmtNum(ms, 3)} ms`;
}

function fmtSec(s: number): string {
  if (s >= 100) return `${fmtNum(s, 0)} s`;
  if (s >= 10) return `${fmtNum(s, 1)} s`;
  return `${fmtNum(s, 2)} s`;
}

function fmtMiB(mib: number): string {
  return `${fmtNum(mib, 0)} MiB`;
}

function fmtDiskSize(mib: number): string {
  if (mib >= 1024) return `${fmtNum(mib / 1024, 1)} GiB`;
  return `${fmtNum(mib, 0)} MiB`;
}

function fmtQps(qps: number): string {
  return qps < 10 ? `${fmtNum(qps, 1)} q/s` : `${fmtNum(qps, 0)} q/s`;
}

function fmtRatio(ratio: number): string {
  if (ratio >= 100) return `${Math.round(ratio).toLocaleString("en-US")}×`;
  if (ratio >= 10) return `${ratio.toFixed(1).replace(/\.0$/, "")}×`;
  if (ratio >= 1.005 && ratio < 1.05) return `${ratio.toFixed(2)}×`;
  return `${ratio.toFixed(1)}×`;
}

/** Compute speedup ratio (>1 means featured arm wins). */
export function speedupRatio(featured: number, peer: number, direction: MetricDirection): number {
  if (featured <= 0 || peer <= 0) return 1;
  return direction === "lower" ? peer / featured : featured / peer;
}

/** Normalize a peer bar label to its concise distinct engine name for badges. */
export function shortPeerName(label: string): string {
  const trimmed = label.trim();
  if (/^robot\b/i.test(trimmed)) return "ROBOT";
  return trimmed
    .replace(/\s*\(\d+T\)\s*$/i, "")
    .replace(/\s+\d+T$/i, "")
    .replace(/\s*\(Lucene\)\s*$/i, "")
    .replace(/\s+v?\d+(?:\.\d+)+$/i, "")
    .trim();
}

export interface PeerBadgeOptions {
  /** Include the second-best distinct peer (e.g. "1.5× Fluree · 2.9× Fuseki") when ≥ 2 distinct peers exist. */
  readonly includeSecond?: boolean;
  /** Override the featured Sparkles value when a chart plots multiple Sparkles modes and headlines a specific one. */
  readonly featuredValue?: number;
}

/**
 * Build a standardized comparison badge against the true next-best performing peer
 * (and optionally the second-best distinct peer when `includeSecond: true`).
 *
 * Always leads with the best-performing non-highlighted peer so no chart skips a
 * closer competitor in favor of a slower one.
 */
export function peerBadge(
  bars: readonly BenchmarkBar[],
  direction: MetricDirection,
  options: PeerBadgeOptions = {},
): string | undefined {
  const highlighted = bars.filter((b) => b.highlight && b.value > 0);
  const peers = bars.filter((b) => !b.highlight && b.value > 0);
  if (highlighted.length === 0 || peers.length === 0) return undefined;

  const isBetter = (a: number, b: number) => (direction === "lower" ? a < b : a > b);
  const featured =
    options.featuredValue ??
    highlighted.reduce((best, b) => (isBetter(b.value, best.value) ? b : best)).value;

  const sortedPeers = sortBars(peers, direction);
  const distinctPeers: { name: string; value: number }[] = [];
  const seen = new Set<string>();
  for (const p of sortedPeers) {
    const name = shortPeerName(p.label);
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    distinctPeers.push({ name, value: p.value });
  }

  const first = distinctPeers[0];
  if (!first) return undefined;

  const firstRatio = speedupRatio(featured, first.value, direction);
  if (Math.max(featured, first.value) / Math.min(featured, first.value) <= 1.1) {
    return `Tie with ${first.name}`;
  }
  if (firstRatio < 1) {
    const behindRatio = speedupRatio(first.value, featured, direction);
    const qualifier = direction === "lower" ? "above" : "below";
    return `${fmtRatio(behindRatio)} ${qualifier} ${first.name}`;
  }

  if (options.includeSecond && distinctPeers.length >= 2) {
    const second = distinctPeers[1]!;
    const secondRatio = speedupRatio(featured, second.value, direction);
    return `${fmtRatio(firstRatio)} ${first.name} · ${fmtRatio(secondRatio)} ${second.name}`;
  }

  return `${fmtRatio(firstRatio)} vs ${first.name}`;
}

/** Choose logarithmic scale automatically when bars span >18× so winners remain legible. */
function autoScale(bars: readonly BenchmarkBar[]): ChartScale {
  const positives = bars.map((b) => b.value).filter((v) => v > 0);
  if (positives.length < 2) return "linear";
  const min = Math.min(...positives);
  const max = Math.max(...positives);
  return max / min >= 18 ? "log" : "linear";
}

/** Order bars cleanly: best first (lowest for latency/memory, highest for throughput/accuracy). */
function sortBars(bars: readonly BenchmarkBar[], direction: MetricDirection): BenchmarkBar[] {
  return [...bars].sort((a, b) => (direction === "lower" ? a.value - b.value : b.value - a.value));
}

function readDocTables(docsDir: string, relPath: string): ParsedTable[] {
  const fullPath = path.join(docsDir, relPath);
  return parseMarkdownTables(fs.readFileSync(fullPath, "utf8"));
}

function requireTable(
  tables: readonly ParsedTable[],
  predicate: (t: ParsedTable) => boolean,
  desc: string,
): ParsedTable {
  const found = tables.find(predicate);
  if (!found) throw new Error(`benchmark-charts: missing table (${desc})`);
  return found;
}

function requireRow(
  table: ParsedTable,
  predicate: (row: readonly string[]) => boolean,
  desc: string,
): readonly string[] {
  const found = table.rows.find(predicate);
  if (!found) throw new Error(`benchmark-charts: missing row (${desc}) in table "${table.heading}"`);
  return found;
}

function colIndex(table: ParsedTable, pattern: RegExp): number {
  const idx = table.headers.findIndex((h) => pattern.test(h));
  if (idx === -1) {
    throw new Error(`benchmark-charts: missing column ${pattern} in [${table.headers.join(", ")}]`);
  }
  return idx;
}

function cell(row: readonly string[], idx: number): string {
  const val = row[idx];
  if (val === undefined) throw new Error(`benchmark-charts: missing cell index ${idx}`);
  return val;
}

function engineBarsFromRow(
  table: ParsedTable,
  row: readonly string[],
  engines: readonly { label: string; col: RegExp; highlight?: boolean; note?: string }[],
  parse: (s: string) => number,
  format: (n: number) => string,
  direction: MetricDirection,
): BenchmarkBar[] {
  const bars: BenchmarkBar[] = [];
  for (const e of engines) {
    const raw = cell(row, colIndex(table, e.col));
    if (!raw || /^(—|-|error|timeout|wrong answer|OOM|unavailable|killed)/i.test(raw)) continue;
    const value = parse(raw);
    bars.push({
      label: e.label,
      value,
      display: format(value),
      ...(e.highlight ? { highlight: true } : {}),
      ...(e.note ? { note: e.note } : {}),
    });
  }
  return sortBars(bars, direction);
}

interface EngineCol {
  readonly label: string;
  readonly col: RegExp;
  readonly highlight?: boolean;
  readonly note?: string;
}

const FIVE_ENGINES: readonly EngineCol[] = [
  { label: "Sparkles", col: /^sparkles/i, highlight: true },
  { label: "QLever", col: /^qlever/i },
  { label: "Fluree", col: /^fluree/i },
  { label: "Fuseki", col: /fuseki|^jena/i },
  { label: "Oxigraph", col: /^oxigraph/i },
];

const THREE_ENGINES: readonly EngineCol[] = [
  { label: "Sparkles", col: /^sparkles/i, highlight: true },
  { label: "QLever", col: /^qlever/i },
  { label: "Fluree", col: /^fluree/i },
];

interface HornKoncludeRow {
  readonly sp1: number;
  readonly kon1: number;
  readonly sp4: number;
  readonly kon4: number;
  readonly hermit1?: number;
}

interface IncrDlRow {
  readonly fresh: number;
  readonly keptRemoval: number;
  readonly keptReturn: number;
}

interface RestartReloadRow {
  readonly coldMs: number;
  readonly reloadMs: number;
  readonly speedup: number;
}

interface NativeDlData {
  readonly hornSpeedup1: number;
  readonly hornSpeedup4: number;
  readonly hornGeomeanSp1Ms: number;
  readonly hornGeomeanKon1Ms: number;
  readonly hornGeomeanSp4Ms: number;
  readonly hornGeomeanKon4Ms: number;
  readonly hornGeomean44Sp1Ms: number;
  readonly hornGeomean44Sp4Ms: number;
  readonly hornGeomean44Kon1Ms: number;
  readonly hornGeomean44Kon4Ms: number;
  readonly hornGeomean44Hermit1Ms: number;
  readonly hornSpeedup44Kon4: number;
  readonly hornSpeedup44Hermit4: number;
  readonly ore16744: HornKoncludeRow;
  readonly ore8737: HornKoncludeRow;
  readonly ore3914: HornKoncludeRow;
  readonly ore10073: HornKoncludeRow;
  readonly ore1370: HornKoncludeRow;
  readonly incrHornTbox1: IncrDlRow;
  readonly incrHornTbox4: IncrDlRow;
  readonly incrHornAbox1: IncrDlRow;
  readonly incrHornAbox4: IncrDlRow;
  readonly incrAlchiq4: IncrDlRow;
  readonly incrTierD4: IncrDlRow;
  readonly restartGo: RestartReloadRow;
  readonly restartChebi: RestartReloadRow;
  readonly restartSnomed: RestartReloadRow;
  readonly phase8: {
    readonly inputs: number;
    readonly complete: number;
    readonly partial: number;
    readonly koncludeExact: string;
    readonly hermitExact: string;
  };
}

function extractNativeDlData(docsDir: string, preParsedTables?: readonly ParsedTable[]): NativeDlData {
  const fullPath = path.join(docsDir, "benchmarks/el-classification/RESULTS.md");
  const raw = fs.readFileSync(fullPath, "utf8");
  const tables = preParsedTables ?? parseMarkdownTables(raw);

  const hornRecordPath = path.join(
    docsDir,
    "benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json",
  );
  const hornRecord = JSON.parse(fs.readFileSync(hornRecordPath, "utf8")) as {
    results: Record<
      string,
      {
        t1: { sparkles_ms: number; konclude_ms: number };
        t4: { sparkles_ms: number; konclude_ms: number };
      }
    >;
  };
  const hornEntries = Object.values(hornRecord.results);
  if (hornEntries.length !== 47) throw new Error("Expected the 47-file Horn comparison");
  const gmean = (vals: readonly number[]): number =>
    Math.exp(vals.reduce((acc, v) => acc + Math.log(v), 0) / vals.length);
  const hornGeomeanSp1Ms = gmean(hornEntries.map((e) => e.t1.sparkles_ms));
  const hornGeomeanKon1Ms = gmean(hornEntries.map((e) => e.t1.konclude_ms));
  const hornGeomeanSp4Ms = gmean(hornEntries.map((e) => e.t4.sparkles_ms));
  const hornGeomeanKon4Ms = gmean(hornEntries.map((e) => e.t4.konclude_ms));

  const hermitRecordPath = path.join(
    docsDir,
    "benchmarks/el-classification/runs/2026-12-07-horn-hermit-atlas/record.json",
  );
  const hermitRecord = JSON.parse(fs.readFileSync(hermitRecordPath, "utf8")) as {
    results: Record<string, { status: string; median_classify_ms?: number }>;
  };
  const completedKeys = Object.entries(hermitRecord.results)
    .filter(([, v]) => v.status === "ok" && typeof v.median_classify_ms === "number")
    .map(([k]) => k);
  const hornGeomean44Sp1Ms = gmean(completedKeys.map((k) => hornRecord.results[k]!.t1.sparkles_ms));
  const hornGeomean44Sp4Ms = gmean(completedKeys.map((k) => hornRecord.results[k]!.t4.sparkles_ms));
  const hornGeomean44Kon1Ms = gmean(completedKeys.map((k) => hornRecord.results[k]!.t1.konclude_ms));
  const hornGeomean44Kon4Ms = gmean(completedKeys.map((k) => hornRecord.results[k]!.t4.konclude_ms));
  const hornGeomean44Hermit1Ms = gmean(
    completedKeys.map((k) => hermitRecord.results[k]!.median_classify_ms!),
  );

  const hornTable = requireTable(
    tables,
    (t) => /horn rules with individuals against konclude/i.test(t.heading) && t.headers.includes("Konclude 4"),
    "Horn rules with individuals against Konclude",
  );
  const sp1Col = colIndex(hornTable, /^Classifier 1$/);
  const kon1Col = colIndex(hornTable, /^Konclude 1$/);
  const sp4Col = colIndex(hornTable, /^Classifier 4$/);
  const kon4Col = colIndex(hornTable, /^Konclude 4$/);
  const hornRow = (name: string): HornKoncludeRow => {
    const r = requireRow(hornTable, (row) => (row[0] ?? "").includes(name), `Horn Konclude ${name}`);
    const hm = hermitRecord.results[name];
    return {
      sp1: parseLeadingNumber(cell(r, sp1Col)),
      kon1: parseLeadingNumber(cell(r, kon1Col)),
      sp4: parseLeadingNumber(cell(r, sp4Col)),
      kon4: parseLeadingNumber(cell(r, kon4Col)),
      ...(hm?.status === "ok" && typeof hm.median_classify_ms === "number"
        ? { hermit1: hm.median_classify_ms }
        : {}),
    };
  };

  const incrAtlasTable = requireTable(
    tables,
    (t) => /^Atlas confirmation$/i.test(t.heading) && t.headers.includes("All edits"),
    "Incremental DL Atlas confirmation",
  );
  const allEditsCol = colIndex(incrAtlasTable, /^All edits$/);
  const incrRow = (workload: string, threads: string): IncrDlRow => {
    const r = requireRow(
      incrAtlasTable,
      (row) => row[0] === workload && row[1] === threads,
      `Incremental DL ${workload} ${threads}T`,
    );
    const [fresh, keptRemoval, keptReturn] = parseSlashTriple(cell(r, allEditsCol));
    return { fresh, keptRemoval, keptReturn };
  };

  const restartTable = requireTable(
    tables,
    (t) => /kept classification reload after a restart/i.test(t.heading) && t.headers.some((h) => /reload kept read/i.test(h)),
    "Kept classification reload after a restart",
  );
  const coldClsCol = colIndex(restartTable, /cold.*classify median/i);
  const reloadReadCol = colIndex(restartTable, /reload kept read median/i);
  const reloadSpdCol = colIndex(restartTable, /speedup vs cold.*classify/i);
  const restartRow = (pattern: RegExp, label: string): RestartReloadRow => {
    const r = requireRow(restartTable, (row) => pattern.test(row[0] ?? ""), `Kept restart ${label}`);
    return {
      coldMs: parseTimeMs(cell(r, coldClsCol)),
      reloadMs: parseTimeMs(cell(r, reloadReadCol)),
      speedup: parseLeadingNumber(cell(r, reloadSpdCol)),
    };
  };

  const phase8Table = requireTable(
    tables,
    (t) => /ore 2015 dl held-out and final set/i.test(t.heading) && t.headers.includes("Konclude exact"),
    "ORE 2015 DL Phase 8 parity",
  );
  const combinedRow = requireRow(phase8Table, (row) => row[0] === "Combined", "Phase 8 Combined");

  return {
    hornSpeedup1: hornGeomeanKon1Ms / hornGeomeanSp1Ms,
    hornSpeedup4: hornGeomeanKon4Ms / hornGeomeanSp4Ms,
    hornGeomeanSp1Ms,
    hornGeomeanKon1Ms,
    hornGeomeanSp4Ms,
    hornGeomeanKon4Ms,
    hornGeomean44Sp1Ms,
    hornGeomean44Sp4Ms,
    hornGeomean44Kon1Ms,
    hornGeomean44Kon4Ms,
    hornGeomean44Hermit1Ms,
    hornSpeedup44Kon4: hornGeomean44Kon4Ms / hornGeomean44Sp4Ms,
    hornSpeedup44Hermit4: hornGeomean44Hermit1Ms / hornGeomean44Sp4Ms,
    ore16744: hornRow("ore_ont_16744"),
    ore8737: hornRow("ore_ont_8737"),
    ore3914: hornRow("ore_ont_3914"),
    ore10073: hornRow("ore_ont_10073"),
    ore1370: hornRow("ore_ont_1370"),
    incrHornTbox1: incrRow("Horn TBox", "1"),
    incrHornTbox4: incrRow("Horn TBox", "4"),
    incrHornAbox1: incrRow("Horn ABox", "1"),
    incrHornAbox4: incrRow("Horn ABox", "4"),
    incrAlchiq4: incrRow("ALCHIQ cautious", "4"),
    incrTierD4: incrRow("Tier D cautious", "4"),
    restartGo: restartRow(/Gene Ontology/i, "GO"),
    restartChebi: restartRow(/ChEBI lite/i, "ChEBI lite"),
    restartSnomed: restartRow(/SNOMED-scale/i, "SNOMED-scale"),
    phase8: {
      inputs: parseLeadingNumber(cell(combinedRow, colIndex(phase8Table, /^Inputs$/))),
      complete: parseLeadingNumber(cell(combinedRow, colIndex(phase8Table, /^Complete$/))),
      partial: parseLeadingNumber(cell(combinedRow, colIndex(phase8Table, /^Partial$/))),
      koncludeExact: cell(combinedRow, colIndex(phase8Table, /^Konclude exact$/)),
      hermitExact: cell(combinedRow, colIndex(phase8Table, /^HermiT exact$/)),
    },
  };
}

/** Build charts for `/benchmarks/` overview from `loading`, `watdiv`, `dbpedia`, `synthetic`, `reasoning`, `el-classification`, `memory`. */
function buildOverviewCharts(docsDir: string): BenchmarkChartSection {
  const loadingTables = readDocTables(docsDir, "benchmarks/loading/RESULTS.md");
  const bulkTable = requireTable(loadingTables, (t) => /bulk loading/i.test(t.heading), "loading bulk");
  const load10mRow = requireRow(bulkTable, (r) => /^10\.5M triples, time/i.test(r[0] ?? ""), "10.5M load time");
  const loadDbpRow = requireRow(bulkTable, (r) => /^DBpedia, 1\.24B lines, time/i.test(r[0] ?? ""), "DBpedia load time");

  const load10mBars = engineBarsFromRow(
    bulkTable,
    load10mRow,
    [
      { label: "Sparkles", col: /^sparkles/i, highlight: true },
      { label: "QLever", col: /^qlever/i },
      { label: "Fluree", col: /^fluree/i },
      { label: "Oxigraph", col: /^oxigraph/i },
      { label: "TDB2", col: /jena/i },
    ],
    parseLeadingNumber,
    fmtSec,
    "lower",
  );
  const loadDbpBars = engineBarsFromRow(bulkTable, loadDbpRow, THREE_ENGINES, parseLeadingNumber, fmtSec, "lower");

  const watdivTables = readDocTables(docsDir, "benchmarks/watdiv/RESULTS.md");
  const watdivCat = requireTable(watdivTables, (t) => t.headers[0] === "category", "watdiv category");
  const watdivAllRow = requireRow(watdivCat, (r) => /all templates/i.test(r[0] ?? ""), "watdiv all templates");
  const watdivBars = engineBarsFromRow(watdivCat, watdivAllRow, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");

  const synthTables = readDocTables(docsDir, "benchmarks/synthetic/RESULTS.md");
  const synth10m = requireTable(synthTables, (t) => /10\.5M triples/i.test(t.heading), "synthetic 10.5M");
  const synthTputRow = requireRow(synth10m, (r) => /throughput/i.test(r[0] ?? ""), "synthetic 10.5M throughput");
  const synthTputBars = engineBarsFromRow(synth10m, synthTputRow, FIVE_ENGINES, parseLeadingNumber, fmtQps, "higher");

  const reasonTables = readDocTables(docsDir, "benchmarks/reasoning/RESULTS.md");
  const lubmTable = requireTable(reasonTables, (t) => /LUBM\(100\)/i.test(t.heading), "LUBM(100)");
  const lubmQ2Row = requireRow(lubmTable, (r) => r[0] === "q2", "LUBM q2");
  const lubmQ2Bars = engineBarsFromRow(lubmTable, lubmQ2Row, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");

  const nemoTable = requireTable(reasonTables, (t) => /against nemo/i.test(t.heading), "Against Nemo");
  const nemoLubm100 = requireRow(
    nemoTable,
    (r) => r[0] === "LUBM(100)" && /owl-rl/i.test(r[1] ?? ""),
    "Nemo LUBM(100) owl-rl",
  );
  const nemoVal = parseLeadingNumber(cell(nemoLubm100, colIndex(nemoTable, /^Nemo$/)));
  const sp1Val = parseLeadingNumber(cell(nemoLubm100, colIndex(nemoTable, /Sparkles, 1 thread/i)));
  const sp20Val = parseLeadingNumber(cell(nemoLubm100, colIndex(nemoTable, /Sparkles, 20 threads/i)));
  const nemoBars = sortBars(
    [
      { label: "Sparkles (20T)", value: sp20Val, display: fmtSec(sp20Val), highlight: true },
      { label: "Sparkles (1T)", value: sp1Val, display: fmtSec(sp1Val), highlight: true },
      { label: "Nemo 0.10.1", value: nemoVal, display: fmtSec(nemoVal), note: "1T" },
    ],
    "lower",
  );

  const elTables = readDocTables(docsDir, "benchmarks/el-classification/RESULTS.md");
  const dlData = extractNativeDlData(docsDir, elTables);
  const elkTable = requireTable(elTables, (t) => /against elk/i.test(t.heading) && t.headers.includes("ELK"), "Against ELK");
  const go8Idx = elkTable.rows.findIndex((r) => /GO 2026/i.test(r[0] ?? "")) + 1;
  const chebi8Idx = elkTable.rows.findIndex((r) => /ChEBI lite/i.test(r[0] ?? "")) + 1;
  const go8Row = elkTable.rows[go8Idx];
  const chebi8Row = elkTable.rows[chebi8Idx];
  if (!go8Row || !chebi8Row) throw new Error("benchmark-charts: missing GO/ChEBI 8T rows in Against ELK");

  const clsCol = colIndex(elkTable, /^Classifier$/);
  const elkCol = colIndex(elkTable, /^ELK$/);
  const goSp = parseLeadingNumber(cell(go8Row, clsCol));
  const goElk = parseLeadingNumber(cell(go8Row, elkCol));
  const chebiSp = parseLeadingNumber(cell(chebi8Row, clsCol));
  const chebiElk = parseLeadingNumber(cell(chebi8Row, elkCol));

  const refTable = requireTable(
    elTables,
    (t) => /reference reasoners/i.test(t.heading) && t.headers.includes("Classes"),
    "EL reference reasoners ORE",
  );
  const ore868Row = requireRow(refTable, (r) => /ore_ont_868/.test(r[0] ?? ""), "ore_ont_868");
  const ore868Bars = engineBarsFromRow(
    refTable,
    ore868Row,
    [
      { label: "Sparkles", col: /^Classifier 1$/, highlight: true },
      { label: "ELK 0.6.0", col: /^ELK 1$/ },
      { label: "Konclude", col: /^Konclude 1$/ },
      { label: "Whelk", col: /^Whelk$/ },
      { label: "HermiT", col: /^HermiT$/ },
    ],
    parseLeadingNumber,
    fmtSec,
    "lower",
  );

  const memTables = readDocTables(docsDir, "benchmarks/memory/RESULTS.md");
  const mem10m = requireTable(memTables, (t) => /^10\.5M triples/i.test(t.headers[0] ?? ""), "memory 10.5M");
  const rssAfterRow = requireRow(mem10m, (r) => /RSS after the run/i.test(r[0] ?? ""), "RSS after run 10.5M");
  const rssAfterBars = engineBarsFromRow(
    mem10m,
    rssAfterRow,
    FIVE_ENGINES,
    parseLeadingNumber,
    fmtMiB,
    "lower",
  );

  const spLoad10m = load10mBars.find((b) => b.label === "Sparkles")!.value;
  const spWatdiv = watdivBars.find((b) => b.label === "Sparkles")!.value;
  const spDbp = loadDbpBars.find((b) => b.label === "Sparkles")!.value;
  const spQ2 = lubmQ2Bars.find((b) => b.label === "Sparkles")!.value;
  const spTput = synthTputBars.find((b) => b.label === "Sparkles")!.value;
  const spOre = ore868Bars.find((b) => b.label === "Sparkles")!.value;

  const goElkBars: BenchmarkBar[] = [
    { label: "Sparkles", value: goSp, display: fmtMs(goSp), highlight: true },
    { label: "ELK 0.6.0", value: goElk, display: fmtMs(goElk) },
  ];
  const chebiElkBars: BenchmarkBar[] = [
    { label: "Sparkles", value: chebiSp, display: fmtMs(chebiSp), highlight: true },
    { label: "ELK 0.6.0", value: chebiElk, display: fmtMs(chebiElk) },
  ];
  const overviewDlHornBars = sortBars(
    [
      { label: "Sparkles (4T)", value: dlData.hornGeomean44Sp4Ms, display: fmtMs(dlData.hornGeomean44Sp4Ms), highlight: true },
      { label: "Sparkles (1T)", value: dlData.hornGeomean44Sp1Ms, display: fmtMs(dlData.hornGeomean44Sp1Ms), highlight: true },
      { label: "Konclude (4T)", value: dlData.hornGeomean44Kon4Ms, display: fmtMs(dlData.hornGeomean44Kon4Ms) },
      { label: "Konclude (1T)", value: dlData.hornGeomean44Kon1Ms, display: fmtMs(dlData.hornGeomean44Kon1Ms) },
      { label: "HermiT 1.4.5 (1T)", value: dlData.hornGeomean44Hermit1Ms, display: fmtMs(dlData.hornGeomean44Hermit1Ms) },
    ],
    "lower",
  );

  return {
    eyebrow: "Published results",
    heading: "Performance at a glance",
    summary: "Headline measurements across SPARQL queries, bulk loading, reasoning, and ontology classification.",
    tabs: [
      {
        label: "Queries & Loading",
        charts: [
          {
            id: "overview-load-10m",
            title: "Bulk load · 10.5M triples",
            subtitle: "Lower is better · end-to-end index build",
            direction: "lower",
            headline: fmtSec(spLoad10m),
            badge: peerBadge(load10mBars, "lower", { includeSecond: true }),
            bars: load10mBars,
            href: "/benchmarks/loading/",
            hrefLabel: "Loading report",
          },
          {
            id: "overview-watdiv",
            title: "WatDiv geomean · 20 templates",
            subtitle: "Lower is better · 10.97M triples, 88 instances",
            direction: "lower",
            headline: fmtMs(spWatdiv),
            badge: peerBadge(watdivBars, "lower", { includeSecond: true }),
            bars: watdivBars,
            href: featured.report,
            hrefLabel: "WatDiv report",
          },
          {
            id: "overview-load-dbpedia",
            title: "English DBpedia load · 1.24B lines",
            subtitle: "Lower is better · 14 GiB memory cap, no swap",
            direction: "lower",
            headline: fmtSec(spDbp),
            badge: peerBadge(loadDbpBars, "lower", { includeSecond: true }),
            bars: loadDbpBars,
            href: "/benchmarks/dbpedia/",
            hrefLabel: "DBpedia report",
          },
          {
            id: "overview-lubm-q2",
            title: "LUBM(100) q2 · 24.3M closure",
            subtitle: "Lower is better · log scale · paired mean",
            direction: "lower",
            scale: "log",
            headline: fmtMs(spQ2),
            badge: peerBadge(lubmQ2Bars, "lower", { includeSecond: true }),
            bars: lubmQ2Bars,
            href: "/benchmarks/reasoning/",
            hrefLabel: "Reasoning report",
          },
        ],
      },
      {
        label: "Reasoning & Classification",
        charts: [
          {
            id: "overview-nemo-lubm100",
            title: "OWL 2 RL closure · LUBM(100)",
            subtitle: "Lower is better · 10.9M derived triples",
            direction: "lower",
            headline: fmtSec(sp20Val),
            badge: peerBadge(nemoBars, "lower", { featuredValue: sp20Val }),
            bars: nemoBars,
            href: "/benchmarks/reasoning/",
            hrefLabel: "Reasoning report",
          },
          {
            id: "overview-elk-go",
            title: "OWL 2 EL · Gene Ontology (8 threads)",
            subtitle: "Lower is better · 51,986 classes",
            direction: "lower",
            headline: fmtMs(goSp),
            badge: peerBadge(goElkBars, "lower"),
            bars: goElkBars,
            href: "/benchmarks/el-classification/",
            hrefLabel: "Classification report",
          },
          {
            id: "overview-elk-chebi",
            title: "OWL 2 EL · ChEBI lite (8 threads)",
            subtitle: "Lower is better · 238,150 classes",
            direction: "lower",
            headline: fmtMs(chebiSp),
            badge: peerBadge(chebiElkBars, "lower"),
            bars: chebiElkBars,
            href: "/benchmarks/el-classification/",
            hrefLabel: "Classification report",
          },
          {
            id: "overview-ore-868",
            title: "OWL 2 EL · 981k-class ORE (1 thread)",
            subtitle: "Lower is better · log scale · ore_ont_868",
            direction: "lower",
            scale: "log",
            headline: fmtSec(spOre),
            badge: peerBadge(ore868Bars, "lower", { includeSecond: true }),
            bars: ore868Bars,
            href: "/benchmarks/el-classification/",
            hrefLabel: "Classification report",
          },
          {
            id: "overview-dl-horn-konclude",
            title: "OWL 2 DL · ORE Horn-with-individuals",
            subtitle: "Lower is better · log scale · 44-file geomean · Intel atlas",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.hornGeomean44Sp4Ms),
            badge: peerBadge(overviewDlHornBars, "lower", { includeSecond: true, featuredValue: dlData.hornGeomean44Sp4Ms }),
            bars: overviewDlHornBars,
            caption: `All 47 files vs Konclude: ${dlData.hornSpeedup1.toFixed(1)}× at 1T and ${dlData.hornSpeedup4.toFixed(1)}× at 4T · HermiT timed out/OOMed on 3 OBO files`,
            href: "/benchmarks/el-classification/",
            hrefLabel: "Classification report",
          },
          {
            id: "overview-dl-incremental",
            title: "Incremental native DL · Horn TBox edits",
            subtitle: "Lower is better · log scale · Intel atlas",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.incrHornTbox1.keptRemoval),
            badge: `${fmtRatio(speedupRatio(dlData.incrHornTbox1.keptRemoval, dlData.incrHornTbox1.fresh, "lower"))} vs fresh (1T)`,
            bars: sortBars(
              [
                { label: "Kept edit (1T)", value: dlData.incrHornTbox1.keptRemoval, display: fmtMs(dlData.incrHornTbox1.keptRemoval), highlight: true },
                { label: "Kept edit (4T)", value: dlData.incrHornTbox4.keptRemoval, display: fmtMs(dlData.incrHornTbox4.keptRemoval), highlight: true },
                { label: "Fresh rebuild (4T)", value: dlData.incrHornTbox4.fresh, display: fmtMs(dlData.incrHornTbox4.fresh) },
                { label: "Fresh rebuild (1T)", value: dlData.incrHornTbox1.fresh, display: fmtMs(dlData.incrHornTbox1.fresh) },
              ],
              "lower",
            ),
            caption: `150/150 removals & returns exact · kept restart reload ${fmtRatio(dlData.restartChebi.speedup)}–${fmtRatio(dlData.restartGo.speedup)}`,
            href: "/benchmarks/el-classification/",
            hrefLabel: "Classification report",
          },
        ],
      },
      {
        label: "Throughput & Memory",
        charts: [
          {
            id: "overview-tput-10m",
            title: "Star-join throughput · 16 clients, 10.5M",
            subtitle: "Higher is better · queries/s",
            direction: "higher",
            headline: fmtQps(spTput),
            badge: peerBadge(synthTputBars, "higher", { includeSecond: true }),
            bars: synthTputBars,
            href: "/benchmarks/synthetic/",
            hrefLabel: "Synthetic report",
          },
          {
            id: "overview-rss-10m",
            title: "Server RSS after suite · 10.5M triples",
            subtitle: "Lower is better · includes default 1 GiB block cache",
            direction: "lower",
            headline: fmtMiB(rssAfterBars.find((b) => b.label === "Sparkles")!.value),
            badge: peerBadge(rssAfterBars, "lower", { includeSecond: true }),
            bars: rssAfterBars,
            href: "/benchmarks/memory/",
            hrefLabel: "Memory report",
          },
        ],
      },
    ],
    footnote:
      "Reference comparisons run alone on an Intel Core i5-13500 (16 GiB RAM, NVMe SSD) with result caches disabled and verified answers. Full raw tables sit in expandable panels below.",
  };
}

function buildSyntheticCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/synthetic/RESULTS.md");
  const t1m = requireTable(tables, (t) => /1\.05M triples/i.test(t.heading), "synthetic 1.05M");
  const t10m = requireTable(tables, (t) => /10\.5M triples/i.test(t.heading), "synthetic 10.5M");

  const makePanel = (table: ParsedTable, scaleLabel: string, idPrefix: string): BenchmarkChart[] => {
    const tputRow = requireRow(table, (r) => /throughput/i.test(r[0] ?? ""), `${scaleLabel} throughput`);
    const starRow = requireRow(table, (r) => r[0] === "star-join", `${scaleLabel} star-join`);
    const orderRow = requireRow(table, (r) => r[0] === "order-by-full", `${scaleLabel} order-by-full`);
    const expRow = requireRow(table, (r) => r[0] === "export-500k", `${scaleLabel} export-500k`);

    const tputBars = engineBarsFromRow(table, tputRow, FIVE_ENGINES, parseLeadingNumber, fmtQps, "higher");
    const starBars = engineBarsFromRow(table, starRow, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
    const orderBars = engineBarsFromRow(table, orderRow, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
    const expBars = engineBarsFromRow(table, expRow, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");

    const spTput = tputBars.find((b) => b.highlight)!;
    const spStar = starBars.find((b) => b.highlight)!;
    const spOrder = orderBars.find((b) => b.highlight)!;
    const spExp = expBars.find((b) => b.highlight)!;

    return [
      {
        id: `${idPrefix}-throughput`,
        title: `Star-join throughput · 16 clients (${scaleLabel})`,
        subtitle: "Higher is better · queries/s",
        direction: "higher",
        headline: spTput.display,
        badge: peerBadge(tputBars, "higher"),
        bars: tputBars,
      },
      {
        id: `${idPrefix}-star-join`,
        title: `star-join latency (${scaleLabel})`,
        subtitle: `Lower is better · ${autoScale(starBars) === "log" ? "log scale · " : ""}mean HTTP time`,
        direction: "lower",
        scale: autoScale(starBars),
        headline: spStar.display,
        badge: peerBadge(starBars, "lower"),
        bars: starBars,
      },
      {
        id: `${idPrefix}-order-by`,
        title: `order-by-full latency (${scaleLabel})`,
        subtitle: `Lower is better · ${autoScale(orderBars) === "log" ? "log scale · " : ""}full result sort`,
        direction: "lower",
        scale: autoScale(orderBars),
        headline: spOrder.display,
        badge: peerBadge(orderBars, "lower"),
        bars: orderBars,
      },
      {
        id: `${idPrefix}-export`,
        title: `export-500k latency (${scaleLabel})`,
        subtitle: `Lower is better · ${autoScale(expBars) === "log" ? "log scale · " : ""}500,000-row TSV stream`,
        direction: "lower",
        scale: autoScale(expBars),
        headline: spExp.display,
        badge: peerBadge(expBars, "lower"),
        bars: expBars,
      },
    ];
  };

  return {
    eyebrow: "Synthetic suite",
    heading: "28-query suite across five engines",
    summary: "Sparkles records the lowest native mean on 27 of 28 queries at both 1.05M and 10.5M triples, with a 3.8× median speedup over QLever at 10.5M.",
    tabs: [
      { label: "10.5M triples", charts: makePanel(t10m, "10.5M", "synth-10m") },
      { label: "1.05M triples", charts: makePanel(t1m, "1.05M", "synth-1m") },
    ],
    footnote: "Measured on forge (Intel Core i5-13500, 12 GiB limit) over 10 runs after 2 warm-ups via hyperfine + curl (~3.5 ms client floor).",
  };
}

function buildWatdivCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/watdiv/RESULTS.md");
  const catTable = requireTable(tables, (t) => t.headers[0] === "category" && t.headers[2] === "sparkles (ms)", "WatDiv category in ms");
  requireRow(catTable, (r) => r[0] === "all templates" && r[1] === "20 of 20", "WatDiv 20-template cohort");

  const makeCat = (
    id: string,
    match: RegExp,
    title: string,
    subtitle: string,
    includeSecond = false,
  ): BenchmarkChart => {
    const row = requireRow(catTable, (r) => match.test(r[0] ?? ""), title);
    const bars = engineBarsFromRow(catTable, row, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `${subtitle}${scale === "log" ? " · log scale" : ""}`,
      direction: "lower",
      scale,
      headline: sp.display,
      badge: peerBadge(bars, "lower", { includeSecond }),
      bars,
    };
  };

  return {
    eyebrow: "WatDiv scale 100",
    heading: "Template category geometric means",
    summary: "Across 20 templates (88 instances, 10.97M triples), Sparkles has the lowest displayed mean on 19 templates and shares it on S7. L1, L3 and S7 are among the ties within 10%.",
    charts: [
      makeCat("watdiv-all", /all templates/i, "All 20 templates (geomean)", "Lower is better · 88 instances", true),
      makeCat("watdiv-complex", /complex/i, "Complex templates (C1–C3)", "Lower is better · multi-join + C3 420k rows"),
      makeCat("watdiv-snowflake", /snowflake/i, "Snowflake templates (F1–F5)", "Lower is better · 5 templates"),
      makeCat("watdiv-star", /star/i, "Star templates (S1–S7)", "Lower is better · 7 templates"),
    ],
    footnote: "Measured on forge (10.97M triples). Every engine's answers matched by RDF value multiset on all 88 instances.",
  };
}

function buildSp2benchCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/sp2bench/RESULTS.md");
  const forgeTable = requireTable(tables, (t) => /SP²Bench on Forge/i.test(t.heading), "SP2Bench on Forge");

  const makeQ = (id: string, q: string, title: string, desc: string): BenchmarkChart => {
    const row = requireRow(forgeTable, (r) => r[0] === q, `sp2b ${q}`);
    const bars = engineBarsFromRow(forgeTable, row, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower");
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${desc}`,
      direction: "lower",
      scale,
      headline: sp.display,
      ...(badge ? { badge } : {}),
      bars,
    };
  };

  return {
    eyebrow: "SP²Bench · 10M triples",
    heading: "Complete-response query latencies on Forge",
    summary: "With a 12 GiB server cap and a 4 GiB response limit (default 1 GiB), q4 took 30.6 s. Only Sparkles completed q5a. Fuseki also finished q6.",
    charts: [
      makeQ("sp2b-q2", "q2", "q2 · large OPTIONAL join", "full TSV response"),
      makeQ("sp2b-q5b", "q5b", "q5b · co-author join", "full TSV response"),
      makeQ("sp2b-q9", "q9", "q9 · schema-free UNION", "full TSV response"),
      makeQ("sp2b-q11", "q11", "q11 · ordered slice with OFFSET", "paired QLever recheck"),
    ],
    footnote: "Measured on forge under a 12 GiB server cap and 600 s request budget. Cells that timed out, errored, or returned wrong answers are omitted from bars and retained in the full table below.",
  };
}

function buildDbpediaCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/dbpedia/RESULTS.md");
  const loadingTables = readDocTables(docsDir, "benchmarks/loading/RESULTS.md");

  const bulkTable = requireTable(loadingTables, (t) => /bulk loading/i.test(t.heading), "loading bulk");
  const dbpLoadRow = requireRow(bulkTable, (r) => /^DBpedia, 1\.24B lines, time/i.test(r[0] ?? ""), "DBpedia 1.24B load");
  const dbpLoadBars = engineBarsFromRow(bulkTable, dbpLoadRow, THREE_ENGINES, parseLeadingNumber, fmtSec, "lower");

  const fullWarm = requireTable(tables, (t) => /1\.24 billion/i.test(t.heading) && t.headers[0] === "query", "DBpedia 1.24B warm");
  const efTputRow = requireRow(fullWarm, (r) => /entity-facts-1, 16 clients/i.test(r[0] ?? ""), "1.24B entity-facts-1 tput");
  const pbTputRow = requireRow(fullWarm, (r) => /place-births-1, 16 clients/i.test(r[0] ?? ""), "1.24B place-births-1 tput");
  const topLinkedFull = requireRow(fullWarm, (r) => r[0] === "top-linked", "1.24B top-linked");

  const efTputBars = engineBarsFromRow(fullWarm, efTputRow, THREE_ENGINES, parseLeadingNumber, fmtQps, "higher");
  const pbTputBars = engineBarsFromRow(fullWarm, pbTputRow, THREE_ENGINES, parseLeadingNumber, fmtQps, "higher");
  const topFullBars = engineBarsFromRow(fullWarm, topLinkedFull, THREE_ENGINES, parseLeadingNumber, fmtMs, "lower");

  const slice50mLoad = requireTable(tables, (t) => t.headers[0] === "load measurement", "DBpedia 50M load");
  const sliceLoadRow = requireRow(slice50mLoad, (r) => /Time in seconds/i.test(r[0] ?? ""), "50M load time");
  const sliceSizeRow = requireRow(slice50mLoad, (r) => /Index size in GiB/i.test(r[0] ?? ""), "50M index size");
  const sliceLoadBars = engineBarsFromRow(
    slice50mLoad,
    sliceLoadRow,
    [
      { label: "Sparkles", col: /^Sparkles$/i, highlight: true },
      { label: "QLever", col: /^QLever$/i },
      { label: "Oxigraph", col: /^Oxigraph$/i },
      { label: "Fluree", col: /^Fluree$/i },
      { label: "TDB2", col: /^TDB2$/i },
    ],
    parseLeadingNumber,
    fmtSec,
    "lower",
  );
  const sliceSizeBars = engineBarsFromRow(
    slice50mLoad,
    sliceSizeRow,
    [
      { label: "Sparkles", col: /^Sparkles$/i, highlight: true },
      { label: "QLever", col: /^QLever$/i },
      { label: "Fluree", col: /^Fluree$/i },
      { label: "TDB2", col: /^TDB2$/i },
      { label: "Oxigraph", col: /^Oxigraph$/i },
    ],
    parseLeadingNumber,
    (v) => `${fmtNum(v, 2)} GiB`,
    "lower",
  );

  const sliceWarm = requireTable(tables, (t) => /50M slice/i.test(t.heading) && /Sparkles warm/i.test(t.headers[1] ?? ""), "DBpedia 50M warm");
  const classCounts50m = requireRow(sliceWarm, (r) => r[0] === "class-counts", "50M class-counts");
  const topLinked50m = requireRow(sliceWarm, (r) => r[0] === "top-linked", "50M top-linked");
  const cc50mBars = engineBarsFromRow(sliceWarm, classCounts50m, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
  // Exclude Oxigraph from top-linked 50M bar chart since its answer check timed out (unverified footnote ‡)
  const top50mBars = engineBarsFromRow(
    sliceWarm,
    topLinked50m,
    FIVE_ENGINES.filter((e) => e.label !== "Oxigraph"),
    parseLeadingNumber,
    fmtMs,
    "lower",
  );

  return {
    eyebrow: "English DBpedia",
    heading: "Billion-triple scale and 50M slice comparisons",
    summary: "Sparkles loads 1.24B DBpedia lines in 480 s under a 14 GiB cap and leads QLever on all 29 ranked warm queries and 29 of 31 cold queries.",
    tabs: [
      {
        label: "1.24B English DBpedia",
        charts: [
          {
            id: "dbp-full-load",
            title: "Bulk load · 1.24B input lines",
            subtitle: "Lower is better · 1.01B distinct triples, 14 GiB cap",
            direction: "lower",
            headline: dbpLoadBars[0]!.display,
            badge: peerBadge(dbpLoadBars, "lower", { includeSecond: true }),
            bars: dbpLoadBars,
          },
          {
            id: "dbp-full-top-linked",
            title: "top-linked warm latency",
            subtitle: "Lower is better · 1.01B distinct triples",
            direction: "lower",
            headline: topFullBars[0]!.display,
            badge: peerBadge(topFullBars, "lower"),
            bars: topFullBars,
          },
          {
            id: "dbp-full-ef-tput",
            title: "entity-facts-1 throughput · 16 clients",
            subtitle: "Higher is better · queries/s",
            direction: "higher",
            headline: efTputBars[0]!.display,
            badge: peerBadge(efTputBars, "higher"),
            bars: efTputBars,
          },
          {
            id: "dbp-full-pb-tput",
            title: "place-births-1 throughput · 16 clients",
            subtitle: "Higher is better · queries/s",
            direction: "higher",
            headline: pbTputBars[0]!.display,
            badge: peerBadge(pbTputBars, "higher"),
            bars: pbTputBars,
          },
        ],
      },
      {
        label: "50M Slice",
        charts: [
          {
            id: "dbp-50m-load",
            title: "Bulk load · 50M slice",
            subtitle: "Lower is better · log scale · 41.1M distinct triples",
            direction: "lower",
            scale: "log",
            headline: sliceLoadBars[0]!.display,
            badge: peerBadge(sliceLoadBars, "lower"),
            bars: sliceLoadBars,
          },
          {
            id: "dbp-50m-size",
            title: "Index size on disk · 50M slice",
            subtitle: "Lower is better · GiB on disk",
            direction: "lower",
            headline: sliceSizeBars[0]!.display,
            badge: peerBadge(sliceSizeBars, "lower"),
            bars: sliceSizeBars,
          },
          {
            id: "dbp-50m-class-counts",
            title: "class-counts warm latency",
            subtitle: "Lower is better · log scale · median ms",
            direction: "lower",
            scale: "log",
            headline: cc50mBars[0]!.display,
            badge: peerBadge(cc50mBars, "lower"),
            bars: cc50mBars,
          },
          {
            id: "dbp-50m-top-linked",
            title: "top-linked warm latency (verified)",
            subtitle: "Lower is better · log scale · median ms",
            direction: "lower",
            scale: "log",
            headline: top50mBars[0]!.display,
            badge: peerBadge(top50mBars, "lower"),
            bars: top50mBars,
          },
        ],
      },
    ],
    footnote: "Measured on forge. At 1.24B triples, the 28.7 GiB index runs under a 14 GiB memory cap with no swap; Fluree hit the 14 GiB limit during warm queries.",
  };
}

function buildBsbmCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/bsbm/RESULTS.md");
  const explore = requireTable(tables, (t) => /BSBM Explore/i.test(t.heading) && /Template/i.test(t.headers[0] ?? ""), "BSBM Explore");
  const bi = requireTable(tables, (t) => /BSBM BI/i.test(t.heading) && /Template/i.test(t.headers[0] ?? ""), "BSBM BI");

  const makeBsbm = (
    table: ParsedTable,
    id: string,
    q: string,
    title: string,
    excludeUnranked = false,
  ): BenchmarkChart => {
    const row = requireRow(table, (r) => r[0] === q, `bsbm ${q}`);
    const bars: BenchmarkBar[] = [];
    for (const e of FIVE_ENGINES) {
      const raw = cell(row, colIndex(table, e.col));
      if (!raw || /^(—|error|timeout)/i.test(raw)) continue;
      if (excludeUnranked && raw.includes("†")) continue;
      const value = parseLeadingNumber(raw);
      bars.push({ label: e.label, value, display: fmtMs(value), ...(e.highlight ? { highlight: true } : {}) });
    }
    const sorted = sortBars(bars, "lower");
    const sp = sorted.find((b) => b.highlight)!;
    const scale = autoScale(sorted);
    const badge = peerBadge(sorted, "lower");
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}pooled median ms`,
      direction: "lower",
      scale,
      headline: sp.display,
      ...(badge ? { badge } : {}),
      bars: sorted,
    };
  };

  return {
    eyebrow: "BSBM · 10M triples",
    heading: "Explore and Business Intelligence query latencies",
    summary: "Sparkles holds the lowest verified median across every ranked Explore and Business Intelligence template on 10.1M triples.",
    tabs: [
      {
        label: "Business Intelligence",
        charts: [
          makeBsbm(bi, "bsbm-bi-q1", "q1", "BI q1 · top product types"),
          makeBsbm(bi, "bsbm-bi-q2", "q2", "BI q2 · product similarity (paired)", true),
          makeBsbm(bi, "bsbm-bi-q4", "q4", "BI q4 · feature price averages"),
          makeBsbm(bi, "bsbm-bi-q5", "q5", "BI q5 · top products by review ratio"),
        ],
      },
      {
        label: "Explore",
        charts: [
          makeBsbm(explore, "bsbm-ex-q5", "q5", "Explore q5 · similar products (paired)"),
          makeBsbm(explore, "bsbm-ex-q7", "q7", "Explore q7 · product offers & reviews (paired)"),
          makeBsbm(explore, "bsbm-ex-q10", "q10", "Explore q10 · best offers"),
        ],
      },
    ],
    footnote: "Measured on forge over 10,095,035 triples (28,480 products). Unresolved answer disagreements (†) are excluded from ranked bars and preserved in the tables below.",
  };
}

function buildReasoningCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/reasoning/RESULTS.md");
  const nemoTable = requireTable(tables, (t) => /against nemo/i.test(t.heading), "Against Nemo");
  const lubmTable = requireTable(tables, (t) => /LUBM\(100\)/i.test(t.heading), "LUBM(100)");
  const demandTable = requireTable(tables, (t) => /Query-time closure operators/i.test(t.heading), "Query-time closure operators");

  const makeNemo = (id: string, input: string, profile: string, title: string, derivedLabel: string): BenchmarkChart => {
    const row = requireRow(
      nemoTable,
      (r) => r[0] === input && r[1]?.toLowerCase() === profile.toLowerCase(),
      `${input} ${profile}`,
    );
    const nemo = parseLeadingNumber(cell(row, colIndex(nemoTable, /^Nemo$/)));
    const sp1 = parseLeadingNumber(cell(row, colIndex(nemoTable, /Sparkles, 1 thread/i)));
    const sp20 = parseLeadingNumber(cell(row, colIndex(nemoTable, /Sparkles, 20 threads/i)));
    const bars = sortBars(
      [
        { label: "Sparkles (20T)", value: sp20, display: fmtSec(sp20), highlight: true },
        { label: "Sparkles (1T)", value: sp1, display: fmtSec(sp1), highlight: true },
        { label: "Nemo 0.10.1", value: nemo, display: fmtSec(nemo), note: "1T" },
      ],
      "lower",
    );
    return {
      id,
      title,
      subtitle: `Lower is better · ${derivedLabel}`,
      direction: "lower",
      headline: fmtSec(sp20),
      badge: peerBadge(bars, "lower", { featuredValue: sp20 }),
      bars,
    };
  };

  const makeLubmQ = (id: string, q: string, title: string): BenchmarkChart => {
    const row = requireRow(lubmTable, (r) => r[0] === q, `LUBM ${q}`);
    const bars = engineBarsFromRow(lubmTable, row, FIVE_ENGINES, parseLeadingNumber, fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}24.3M closure`,
      direction: "lower",
      scale,
      headline: sp.display,
      badge: peerBadge(bars, "lower"),
      bars,
    };
  };

  const dQ2 = requireRow(demandTable, (r) => r[0] === "q2", "demand q2");
  const dQ7 = requireRow(demandTable, (r) => r[0] === "q7", "demand q7");
  const joinsCol = colIndex(demandTable, /^Joins$/);
  const opsCol = colIndex(demandTable, /^Operators$/);
  const jRssCol = colIndex(demandTable, /Joins, peak RSS/i);
  const oRssCol = colIndex(demandTable, /Operators, peak RSS/i);

  const q2Joins = parseLeadingNumber(cell(dQ2, joinsCol));
  const q2Ops = parseLeadingNumber(cell(dQ2, opsCol));
  const q7Joins = parseLeadingNumber(cell(dQ7, joinsCol));
  const q7Ops = parseLeadingNumber(cell(dQ7, opsCol));
  const q2JRss = parseLeadingNumber(cell(dQ2, jRssCol));
  const q2ORss = parseLeadingNumber(cell(dQ2, oRssCol));

  return {
    eyebrow: "LUBM & Reasoning",
    heading: "Materialization speed and materialized query latency",
    summary: "Sparkles starts from loaded data. Nemo uses one thread and includes parsing. In a separate study Sparkles recorded the lowest displayed means for 14 LUBM queries, including ties within 10% on q1 and q7.",
    tabs: [
      {
        label: "OWL 2 RL Materialization",
        charts: [
          makeNemo("reas-nemo-lubm100-rl", "LUBM(100)", "owl-rl", "LUBM(100) · OWL 2 RL", "10.9M derived triples"),
          makeNemo("reas-nemo-o2b5-rl", "OWL2Bench(5)", "owl-rl", "OWL2Bench(5) · OWL 2 RL", "53.0M derived triples"),
          makeNemo("reas-nemo-lubm100-rdfs", "LUBM(100)", "rdfs", "LUBM(100) · RDFS", "5.5M derived triples"),
          makeNemo("reas-nemo-o2b1-rl", "OWL2Bench(1)", "owl-rl", "OWL2Bench(1) · OWL 2 RL", "1.4M derived triples"),
        ],
      },
      {
        label: "LUBM(100) Queries",
        charts: [
          makeLubmQ("reas-lubm-q2", "q2", "LUBM q2 · triangle join (paired)"),
          makeLubmQ("reas-lubm-q6", "q6", "LUBM q6 · all students"),
          makeLubmQ("reas-lubm-q9", "q9", "LUBM q9 · advisor-course triangle"),
          makeLubmQ("reas-lubm-q14", "q14", "LUBM q14 · undergraduate students"),
        ],
      },
      {
        label: "Demand Closure Operators",
        charts: [
          {
            id: "reas-demand-q2",
            title: "OWL2Bench(1) demand q2 · runtime",
            subtitle: "Lower is better · unmaterialized store",
            direction: "lower",
            headline: fmtSec(q2Ops),
            badge: `${fmtRatio(speedupRatio(q2Ops, q2Joins, "lower"))} faster`,
            bars: [
              { label: "Closure operators", value: q2Ops, display: fmtSec(q2Ops), highlight: true },
              { label: "Join evaluation", value: q2Joins, display: fmtSec(q2Joins) },
            ],
          },
          {
            id: "reas-demand-q7",
            title: "OWL2Bench(1) demand q7 · runtime",
            subtitle: "Lower is better · unmaterialized store",
            direction: "lower",
            headline: fmtSec(q7Ops),
            badge: `${fmtRatio(speedupRatio(q7Ops, q7Joins, "lower"))} faster`,
            bars: [
              { label: "Closure operators", value: q7Ops, display: fmtSec(q7Ops), highlight: true },
              { label: "Join evaluation", value: q7Joins, display: fmtSec(q7Joins) },
            ],
          },
          {
            id: "reas-demand-rss",
            title: "OWL2Bench(1) demand q2 · peak RSS",
            subtitle: "Lower is better · MiB",
            direction: "lower",
            headline: fmtMiB(q2ORss),
            badge: `${fmtRatio(speedupRatio(q2ORss, q2JRss, "lower"))} less RSS`,
            bars: [
              { label: "Closure operators", value: q2ORss, display: fmtMiB(q2ORss), highlight: true },
              { label: "Join evaluation", value: q2JRss, display: fmtMiB(q2JRss) },
            ],
          },
        ],
      },
    ],
    footnote: "LUBM(100) queries and demand operators ran on forge; Nemo comparisons ran on atlas (same Core i5-13500 hardware). Nemo uses less peak memory on 7 of 8 cases.",
  };
}

function buildElClassificationCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/el-classification/RESULTS.md");
  const dlData = extractNativeDlData(docsDir, tables);
  const elkTable = requireTable(tables, (t) => /against elk/i.test(t.heading) && t.headers.includes("ELK"), "Against ELK");
  const refGo = requireTable(
    tables,
    (t) => /reference reasoners/i.test(t.heading) && t.headers.includes("Threads"),
    "EL ref GO/ChEBI",
  );
  const refOre = requireTable(
    tables,
    (t) => /reference reasoners/i.test(t.heading) && t.headers.includes("Classes"),
    "EL ref ORE",
  );
  const refOreMem = requireTable(
    tables,
    (t) => /reference reasoners/i.test(t.heading) && t.rows.some((r) => /ore_ont_868/.test(r[0] ?? "")) && !t.headers.includes("Classes"),
    "EL ref ORE peak memory",
  );
  const robotTable = requireTable(
    tables,
    (t) => /ROBOT workflows/i.test(t.heading) && t.headers.includes("GO time"),
    "ROBOT workflows forge",
  );

  const elkRow8T = (pattern: RegExp, label: string): [number, number] => {
    const idx = elkTable.rows.findIndex((r) => pattern.test(r[0] ?? ""));
    if (idx === -1 || !elkTable.rows[idx + 1]) throw new Error(`benchmark-charts: missing 8T row for ${label}`);
    const row = elkTable.rows[idx + 1]!;
    return [
      parseLeadingNumber(cell(row, colIndex(elkTable, /^Classifier$/))),
      parseLeadingNumber(cell(row, colIndex(elkTable, /^ELK$/))),
    ];
  };

  const makeElkChart = (id: string, pattern: RegExp, title: string, classes: string): BenchmarkChart => {
    const [sp, elk] = elkRow8T(pattern, title);
    const bars: BenchmarkBar[] = [
      { label: "Sparkles", value: sp, display: fmtMs(sp), highlight: true },
      { label: "ELK 0.6.0", value: elk, display: fmtMs(elk) },
    ];
    return {
      id,
      title,
      subtitle: `Lower is better · ${classes} · 8 threads`,
      direction: "lower",
      headline: fmtMs(sp),
      badge: peerBadge(bars, "lower"),
      bars,
    };
  };

  const refGoRow = requireRow(refGo, (r) => r[0] === "GO" && r[1] === "1", "ref GO 1T");
  const refChebiRow = requireRow(refGo, (r) => r[0] === "ChEBI lite" && r[1] === "1", "ref ChEBI 1T");
  const refOre868 = requireRow(refOre, (r) => /ore_ont_868/.test(r[0] ?? ""), "ref ore_ont_868");
  const refOreMem868 = requireRow(refOreMem, (r) => /ore_ont_868/.test(r[0] ?? ""), "ref ore_ont_868 mem");

  const refCols5 = [
    { label: "Sparkles", col: /^Classifier$/, highlight: true },
    { label: "ELK 0.6.0", col: /^ELK$/ },
    { label: "Konclude", col: /^Konclude$/ },
    { label: "Whelk", col: /^Whelk$/ },
    { label: "HermiT", col: /^HermiT$/ },
  ] as const;

  const goRefBars = engineBarsFromRow(refGo, refGoRow, refCols5, parseLeadingNumber, fmtSec, "lower");
  const chebiRefBars = engineBarsFromRow(refGo, refChebiRow, refCols5, parseLeadingNumber, fmtSec, "lower");
  const oreRefBars = engineBarsFromRow(
    refOre,
    refOre868,
    [
      { label: "Sparkles", col: /^Classifier 1$/, highlight: true },
      { label: "ELK 0.6.0", col: /^ELK 1$/ },
      { label: "Konclude", col: /^Konclude 1$/ },
      { label: "Whelk", col: /^Whelk$/ },
      { label: "HermiT", col: /^HermiT$/ },
    ],
    parseLeadingNumber,
    fmtSec,
    "lower",
  );
  const oreMemBars = engineBarsFromRow(refOreMem, refOreMem868, refCols5, parseLeadingNumber, fmtMiB, "lower");

  const robotRow = requireRow(robotTable, (r) => /robot reason/i.test(r[0] ?? ""), "robot reason");
  const spReasonRow = requireRow(robotTable, (r) => /sparkles ontology reason$/i.test(r[0] ?? ""), "sparkles ontology reason");
  const spClassifyRow = requireRow(robotTable, (r) => /sparkles ontology classify/i.test(r[0] ?? ""), "sparkles ontology classify");
  const goTimeCol = colIndex(robotTable, /^GO time$/);
  const chebiTimeCol = colIndex(robotTable, /^ChEBI lite time$/);

  const robotGoVal = parseLeadingNumber(cell(robotRow, goTimeCol));
  const spReasonGo = parseLeadingNumber(cell(spReasonRow, goTimeCol));
  const spClassifyGo = parseLeadingNumber(cell(spClassifyRow, goTimeCol));
  const robotChebiVal = parseLeadingNumber(cell(robotRow, chebiTimeCol));
  const spReasonChebi = parseLeadingNumber(cell(spReasonRow, chebiTimeCol));
  const spClassifyChebi = parseLeadingNumber(cell(spClassifyRow, chebiTimeCol));

  const makeHornKoncludeChart = (
    id: string,
    title: string,
    subtitle: string,
    row: HornKoncludeRow,
    caption?: string,
  ): BenchmarkChart => {
    const rawBars: BenchmarkBar[] = [
      { label: "Sparkles (4T)", value: row.sp4, display: fmtMs(row.sp4), highlight: true },
      { label: "Sparkles (1T)", value: row.sp1, display: fmtMs(row.sp1), highlight: true },
      { label: "Konclude (4T)", value: row.kon4, display: fmtMs(row.kon4) },
      { label: "Konclude (1T)", value: row.kon1, display: fmtMs(row.kon1) },
    ];
    if (typeof row.hermit1 === "number") {
      rawBars.push({ label: "HermiT (1T)", value: row.hermit1, display: fmtMs(row.hermit1) });
    }
    const bars = sortBars(rawBars, "lower");
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${subtitle}`,
      direction: "lower",
      scale,
      headline: fmtMs(row.sp4),
      badge: peerBadge(bars, "lower", { includeSecond: true, featuredValue: row.sp4 }),
      bars,
      ...(caption ? { caption } : {}),
    };
  };

  const dlHornGeomeanBars = sortBars(
    [
      { label: "Sparkles (4T)", value: dlData.hornGeomean44Sp4Ms, display: fmtMs(dlData.hornGeomean44Sp4Ms), highlight: true },
      { label: "Sparkles (1T)", value: dlData.hornGeomean44Sp1Ms, display: fmtMs(dlData.hornGeomean44Sp1Ms), highlight: true },
      { label: "Konclude (4T)", value: dlData.hornGeomean44Kon4Ms, display: fmtMs(dlData.hornGeomean44Kon4Ms) },
      { label: "Konclude (1T)", value: dlData.hornGeomean44Kon1Ms, display: fmtMs(dlData.hornGeomean44Kon1Ms) },
      { label: "HermiT 1.4.5 (1T)", value: dlData.hornGeomean44Hermit1Ms, display: fmtMs(dlData.hornGeomean44Hermit1Ms) },
    ],
    "lower",
  );
  const robotGoBars: BenchmarkBar[] = [
    { label: "sparkles classify", value: spClassifyGo, display: fmtSec(spClassifyGo), highlight: true, note: "taxonomy" },
    { label: "sparkles reason", value: spReasonGo, display: fmtSec(spReasonGo), highlight: true },
    { label: "robot reason", value: robotGoVal, display: fmtSec(robotGoVal) },
  ];
  const robotChebiBars: BenchmarkBar[] = [
    { label: "sparkles classify", value: spClassifyChebi, display: fmtSec(spClassifyChebi), highlight: true, note: "taxonomy" },
    { label: "sparkles reason", value: spReasonChebi, display: fmtSec(spReasonChebi), highlight: true },
    { label: "robot reason", value: robotChebiVal, display: fmtSec(robotChebiVal) },
  ];

  const tboxSpd1 = speedupRatio(dlData.incrHornTbox1.keptRemoval, dlData.incrHornTbox1.fresh, "lower");
  const aboxSpd1 = speedupRatio(dlData.incrHornAbox1.keptRemoval, dlData.incrHornAbox1.fresh, "lower");
  const alchiqSpd4 = speedupRatio(dlData.incrAlchiq4.keptRemoval, dlData.incrAlchiq4.fresh, "lower");
  const tierDSpd4 = speedupRatio(dlData.incrTierD4.keptRemoval, dlData.incrTierD4.fresh, "lower");

  return {
    eyebrow: "OWL 2 EL & Native DL Classification",
    heading: "Classification latency and memory against ELK, Konclude, Whelk, HermiT and ROBOT",
    summary: `Sparkles leads ELK 0.6.0 by 6.6–20.5× on OWL 2 EL (8T), beats Konclude by ${dlData.hornSpeedup1.toFixed(1)}× at 1T and ${dlData.hornSpeedup4.toFixed(1)}× at 4T geomean across 47 ORE Horn-with-individuals ontologies on Intel atlas, reuses incremental DL state up to ${fmtRatio(tboxSpd1)} faster, and reloads kept classifications ${fmtRatio(dlData.restartChebi.speedup)}–${fmtRatio(dlData.restartGo.speedup)} faster.`,
    tabs: [
      {
        label: "OWL 2 EL (8T)",
        charts: [
          makeElkChart("el-elk-go", /GO 2026/i, "Gene Ontology (GO)", "51,986 classes"),
          makeElkChart("el-elk-chebi", /ChEBI lite/i, "ChEBI lite 256", "238,150 classes"),
          makeElkChart("el-elk-ore868", /ore_ont_868/i, "ore_ont_868 (largest ORE)", "981,151 classes"),
          makeElkChart("el-elk-ore3836", /ore_ont_3836/i, "ore_ont_3836", "58,887 classes"),
        ],
      },
      {
        label: "Horn DL (ORE)",
        charts: [
          {
            id: "dl-horn-geomean",
            title: "ORE Horn-with-individuals · 44-file 3-way geomean",
            subtitle: "Lower is better · log scale · geomean latency · Intel atlas",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.hornGeomean44Sp4Ms),
            badge: peerBadge(dlHornGeomeanBars, "lower", { includeSecond: true, featuredValue: dlData.hornGeomean44Sp4Ms }),
            bars: dlHornGeomeanBars,
            caption: `All 47 files vs Konclude: ${fmtMs(dlData.hornGeomeanSp4Ms)} vs ${fmtMs(dlData.hornGeomeanKon4Ms)} (${dlData.hornSpeedup1.toFixed(1)}× at 1T and ${dlData.hornSpeedup4.toFixed(1)}× at 4T) · HermiT timed out/OOMed on 3 OBO files`,
          },
          makeHornKoncludeChart(
            "dl-horn-ore16744",
            "ore_ont_16744 · large OBO Horn DL",
            "1T & 4T median",
            dlData.ore16744,
            "Intel atlas · 4T peak RSS 2.5 GiB vs Konclude 7.8 GiB · HermiT timed out (>180 s)",
          ),
          makeHornKoncludeChart(
            "dl-horn-ore8737",
            "ore_ont_8737 · large OBO Horn DL",
            "1T & 4T median",
            dlData.ore8737,
            "Intel atlas · 4T peak RSS 2.2 GiB vs Konclude 6.7 GiB · HermiT OOMed under 10 GiB heap",
          ),
          makeHornKoncludeChart(
            "dl-horn-ore3914",
            "ore_ont_3914 · ORE Horn DL",
            "1T & 4T median",
            dlData.ore3914,
            "Intel atlas · exact HermiT & Konclude taxonomy parity",
          ),
          makeHornKoncludeChart(
            "dl-horn-ore10073",
            "ore_ont_10073 · ORE Horn DL",
            "1T & 4T median",
            dlData.ore10073,
            "Intel atlas · 17.5× faster on 4T, 15.1× faster on 1T",
          ),
          makeHornKoncludeChart(
            "dl-horn-ore1370",
            "ore_ont_1370 · ORE Horn DL",
            "1T & 4T median",
            dlData.ore1370,
            "Intel atlas · 29.4× faster on 4T, 13.1× faster on 1T",
          ),
        ],
      },
      {
        label: "Incremental DL & Restart",
        charts: [
          {
            id: "dl-incr-horn-tbox",
            title: "Incremental Horn DL · TBox edits",
            subtitle: "Lower is better · log scale · kept vs fresh removal (Intel atlas)",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.incrHornTbox1.keptRemoval),
            badge: `${fmtRatio(tboxSpd1)} vs fresh (1T)`,
            bars: sortBars(
              [
                { label: "Kept edit (1T)", value: dlData.incrHornTbox1.keptRemoval, display: fmtMs(dlData.incrHornTbox1.keptRemoval), highlight: true },
                { label: "Kept edit (4T)", value: dlData.incrHornTbox4.keptRemoval, display: fmtMs(dlData.incrHornTbox4.keptRemoval), highlight: true },
                { label: "Fresh rebuild (4T)", value: dlData.incrHornTbox4.fresh, display: fmtMs(dlData.incrHornTbox4.fresh) },
                { label: "Fresh rebuild (1T)", value: dlData.incrHornTbox1.fresh, display: fmtMs(dlData.incrHornTbox1.fresh) },
              ],
              "lower",
            ),
            caption: "150/150 removals & returns exact · < 0.34% retained classifier memory growth",
          },
          {
            id: "dl-incr-horn-abox",
            title: "Incremental Horn DL · ABox edits",
            subtitle: "Lower is better · log scale · kept vs fresh removal (Intel atlas)",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.incrHornAbox1.keptRemoval),
            badge: `${fmtRatio(aboxSpd1)} vs fresh (1T)`,
            bars: sortBars(
              [
                { label: "Kept edit (1T)", value: dlData.incrHornAbox1.keptRemoval, display: fmtMs(dlData.incrHornAbox1.keptRemoval), highlight: true },
                { label: "Kept edit (4T)", value: dlData.incrHornAbox4.keptRemoval, display: fmtMs(dlData.incrHornAbox4.keptRemoval), highlight: true },
                { label: "Fresh rebuild (4T)", value: dlData.incrHornAbox4.fresh, display: fmtMs(dlData.incrHornAbox4.fresh) },
                { label: "Fresh rebuild (1T)", value: dlData.incrHornAbox1.fresh, display: fmtMs(dlData.incrHornAbox1.fresh) },
              ],
              "lower",
            ),
            caption: "11,517 axioms · 1,500 individuals · HasKey, inverse roles & datatype restrictions",
          },
          {
            id: "dl-incr-counting",
            title: "Incremental Counting ALCHIQ & Tier D (4T)",
            subtitle: "Lower is better · cautious mode · kept vs fresh removal (Intel atlas)",
            direction: "lower",
            headline: fmtMs(dlData.incrAlchiq4.keptRemoval),
            badge: `${fmtRatio(tierDSpd4)}–${fmtRatio(alchiqSpd4)} vs fresh`,
            bars: sortBars(
              [
                { label: "ALCHIQ kept", value: dlData.incrAlchiq4.keptRemoval, display: fmtMs(dlData.incrAlchiq4.keptRemoval), highlight: true },
                { label: "Tier D kept", value: dlData.incrTierD4.keptRemoval, display: fmtMs(dlData.incrTierD4.keptRemoval), highlight: true },
                { label: "Tier D fresh", value: dlData.incrTierD4.fresh, display: fmtMs(dlData.incrTierD4.fresh) },
                { label: "ALCHIQ fresh", value: dlData.incrAlchiq4.fresh, display: fmtMs(dlData.incrAlchiq4.fresh) },
              ],
              "lower",
            ),
            caption: "Disjunctions, qualified cardinality & datatype restrictions · state reused on 232/240 edits",
          },
          {
            id: "dl-kept-restart",
            title: "Kept-classification restart reload (8T)",
            subtitle: "Lower is better · log scale · reload vs cold classify (Intel atlas)",
            direction: "lower",
            scale: "log",
            headline: fmtMs(dlData.restartGo.reloadMs),
            badge: `${fmtRatio(dlData.restartChebi.speedup)}–${fmtRatio(dlData.restartGo.speedup)} vs cold`,
            bars: sortBars(
              [
                { label: "GO reload (52k)", value: dlData.restartGo.reloadMs, display: fmtMs(dlData.restartGo.reloadMs), highlight: true },
                { label: "ChEBI reload (238k)", value: dlData.restartChebi.reloadMs, display: fmtMs(dlData.restartChebi.reloadMs), highlight: true },
                { label: "SNOMED reload (370k)", value: dlData.restartSnomed.reloadMs, display: fmtMs(dlData.restartSnomed.reloadMs), highlight: true },
                { label: "GO cold classify", value: dlData.restartGo.coldMs, display: fmtMs(dlData.restartGo.coldMs) },
                { label: "ChEBI cold classify", value: dlData.restartChebi.coldMs, display: fmtMs(dlData.restartChebi.coldMs) },
                { label: "SNOMED cold classify", value: dlData.restartSnomed.coldMs, display: fmtMs(dlData.restartSnomed.coldMs) },
              ],
              "lower",
            ),
            caption: `SPKCLSF v1 reload with SHA-256 verification · ${fmtRatio(dlData.restartGo.speedup)} GO, ${fmtRatio(dlData.restartSnomed.speedup)} SNOMED, ${fmtRatio(dlData.restartChebi.speedup)} ChEBI`,
          },
        ],
      },
      {
        label: "Reference Reasoners (1T)",
        charts: [
          {
            id: "el-ref-go",
            title: "Gene Ontology · 1 thread",
            subtitle: "Lower is better · log scale · classification time",
            direction: "lower",
            scale: "log",
            headline: goRefBars[0]!.display,
            badge: peerBadge(goRefBars, "lower"),
            bars: goRefBars,
          },
          {
            id: "el-ref-chebi",
            title: "ChEBI lite · 1 thread",
            subtitle: "Lower is better · log scale · classification time",
            direction: "lower",
            scale: "log",
            headline: chebiRefBars[0]!.display,
            badge: peerBadge(chebiRefBars, "lower"),
            bars: chebiRefBars,
          },
          {
            id: "el-ref-ore868",
            title: "ore_ont_868 (981k classes) · 1 thread",
            subtitle: "Lower is better · log scale · classification time",
            direction: "lower",
            scale: "log",
            headline: oreRefBars[0]!.display,
            badge: peerBadge(oreRefBars, "lower", { includeSecond: true }),
            bars: oreRefBars,
          },
          {
            id: "el-ref-ore868-mem",
            title: "ore_ont_868 · peak RSS",
            subtitle: "Lower is better · MiB (8T where supported)",
            direction: "lower",
            headline: oreMemBars[0]!.display,
            badge: peerBadge(oreMemBars, "lower"),
            bars: oreMemBars,
          },
        ],
      },
      {
        label: "ROBOT CLI Workflows",
        charts: [
          {
            id: "el-robot-go",
            title: "GO end-to-end RDF/XML pipeline",
            subtitle: "Lower is better · parse, classify & write OFN",
            direction: "lower",
            headline: fmtSec(spReasonGo),
            badge: peerBadge(robotGoBars, "lower", { featuredValue: spReasonGo }),
            bars: robotGoBars,
          },
          {
            id: "el-robot-chebi",
            title: "ChEBI lite end-to-end RDF/XML pipeline",
            subtitle: "Lower is better · parse, classify & write OFN",
            direction: "lower",
            headline: fmtSec(spReasonChebi),
            badge: peerBadge(robotChebiBars, "lower", { featuredValue: spReasonChebi }),
            bars: robotChebiBars,
          },
        ],
      },
    ],
    footnote: `ELK and ROBOT comparisons ran on forge. Horn, incremental DL and restart runs used atlas. In the separate Phase 8 reference sweep at d8c62b212, ${dlData.phase8.complete} of ${dlData.phase8.inputs} inputs completed. Taxonomy agreement was ${dlData.phase8.koncludeExact} with Konclude and ${dlData.phase8.hermitExact} with HermiT. That sweep recorded ${dlData.phase8.partial} partial results, one timeout and two parse refusals.`,
  };
}

function buildFullTextCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/full-text/RESULTS.md");
  const ft = requireTable(tables, (t) => t.headers[0] === "query", "full-text table");

  const makePanel = (scale: "1.05M" | "10.5M", prefix: string): BenchmarkChart[] => {
    const cols = [
      { label: "Sparkles", col: new RegExp(`^sparkles ${scale}$`, "i"), highlight: true },
      { label: "QLever", col: new RegExp(`^qlever ${scale}$`, "i") },
      { label: "Fuseki (Lucene)", col: new RegExp(`^jena-fuseki ${scale}$`, "i") },
    ] as const;

    const queries = [
      { q: "text-join", title: `text-join (${scale})`, desc: "text match + RDF join" },
      { q: "stemmed", title: `stemmed (${scale})`, desc: "English stemmed search" },
      { q: "conjunction", title: `conjunction (${scale})`, desc: "multi-term AND query" },
      { q: "highlight", title: `highlight (${scale})`, desc: "matched snippet highlighting" },
    ];

    return queries.map(({ q, title, desc }) => {
      const row = requireRow(ft, (r) => r[0] === q, `full-text ${q}`);
      const bars = engineBarsFromRow(ft, row, cols, parseLeadingNumber, fmtMs, "lower");
      const sp = bars.find((b) => b.highlight)!;
      const barScale = autoScale(bars);
      return {
        id: `${prefix}-${q}`,
        title,
        subtitle: `Lower is better · ${barScale === "log" ? "log scale · " : ""}${desc}`,
        direction: "lower",
        scale: barScale,
        headline: sp.display,
        badge: peerBadge(bars, "lower"),
        bars,
      };
    });
  };

  return {
    eyebrow: "Full-Text Search",
    heading: "Tantivy-backed text:query against Fuseki jena-text and QLever",
    summary: "Sparkles leads all 7 queries at 1.05M triples and 6 of 7 at 10.5M (tying QLever within 10% on common-count).",
    tabs: [
      { label: "10.5M triples", charts: makePanel("10.5M", "ft-10m") },
      { label: "1.05M triples", charts: makePanel("1.05M", "ft-1m") },
    ],
    footnote: "Measured on forge. Times are mean TSV HTTP latencies including curl overhead.",
  };
}

function buildEntitySearchCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/entity-search/RESULTS.md");
  const latTable = requireTable(tables, (t) => /Typeahead latency/i.test(t.heading), "entity search latency");
  const idxTable = requireTable(tables, (t) => /Index build/i.test(t.heading), "entity search index build");

  const p50Col = colIndex(latTable, /^p50$/);
  const p95Col = colIndex(latTable, /^p95$/);
  const p99Col = colIndex(latTable, /^p99$/);
  const maxCol = colIndex(latTable, /^Max$/);

  const chebiAll = requireRow(latTable, (r) => r[0] === "ChEBI lite" && r[1] === "all", "ChEBI all");
  const goAll = requireRow(latTable, (r) => r[0] === "GO" && r[1] === "all", "GO all");
  const chebi0 = requireRow(latTable, (r) => r[0] === "ChEBI lite" && r[1] === "0", "ChEBI 0 typos");
  const chebi1 = requireRow(latTable, (r) => r[0] === "ChEBI lite" && r[1] === "1", "ChEBI 1 typo");
  const chebi2 = requireRow(latTable, (r) => r[0] === "ChEBI lite" && r[1] === "2", "ChEBI 2 typos");

  const makePctChart = (id: string, title: string, row: readonly string[], entities: string): BenchmarkChart => {
    const p50 = parseTimeMs(cell(row, p50Col));
    const p95 = parseTimeMs(cell(row, p95Col));
    const p99 = parseTimeMs(cell(row, p99Col));
    const max = parseTimeMs(cell(row, maxCol));
    return {
      id,
      title,
      subtitle: `Lower is better · ${entities} · 7,800 searches`,
      direction: "lower",
      headline: `${fmtMs(p50)} p50`,
      badge: `${fmtMs(p99)} p99`,
      badgeTone: "brand",
      bars: [
        { label: "p50 (median)", value: p50, display: fmtMs(p50), highlight: true },
        { label: "p95", value: p95, display: fmtMs(p95) },
        { label: "p99", value: p99, display: fmtMs(p99) },
        { label: "Max", value: max, display: fmtMs(max) },
      ],
    };
  };

  const buildCol = colIndex(idxTable, /^Build$/);
  const resCol = colIndex(idxTable, /Resident growth/i);
  const chebiIdx = requireRow(idxTable, (r) => r[0] === "ChEBI lite", "ChEBI index");
  const goIdx = requireRow(idxTable, (r) => r[0] === "GO", "GO index");

  const c0 = parseTimeMs(cell(chebi0, p50Col));
  const c1 = parseTimeMs(cell(chebi1, p50Col));
  const c2 = parseTimeMs(cell(chebi2, p50Col));
  const chebiBuild = parseLeadingNumber(cell(chebiIdx, buildCol));
  const goBuild = parseLeadingNumber(cell(goIdx, buildCol));
  const chebiMem = parseLeadingNumber(cell(chebiIdx, resCol));
  const goMem = parseLeadingNumber(cell(goIdx, resCol));

  return {
    eyebrow: "Ontology Entity Search",
    heading: "Sub-10 ms p99 typeahead latency across GO and ChEBI lite",
    summary: "Every one of 15,600 prefix and typo-tolerant searches answers under 20 ms, with p99 under 8.4 ms on ChEBI lite and 4.9 ms on GO.",
    charts: [
      makePctChart("es-chebi-pct", "ChEBI lite typeahead percentiles", chebiAll, "238,190 entities"),
      makePctChart("es-go-pct", "Gene Ontology typeahead percentiles", goAll, "52,057 entities"),
      {
        id: "es-typos",
        title: "ChEBI lite median latency by typo budget",
        subtitle: "Lower is better · p50 across 0–2 edit distance",
        direction: "lower",
        headline: fmtMs(c0),
        badge: "0 typos",
        badgeTone: "neutral",
        bars: [
          { label: "0 typos", value: c0, display: fmtMs(c0), highlight: true },
          { label: "1 typo", value: c1, display: fmtMs(c1) },
          { label: "2 typos", value: c2, display: fmtMs(c2) },
        ],
      },
      {
        id: "es-build",
        title: "First-search index build time",
        subtitle: "Lower is better · lazy build per branch",
        direction: "lower",
        headline: fmtSec(goBuild),
        badge: `${fmtMiB(goMem)}–${fmtMiB(chebiMem)} RSS`,
        badgeTone: "neutral",
        bars: [
          { label: "GO (52k entities)", value: goBuild, display: fmtSec(goBuild), highlight: true },
          { label: "ChEBI lite (238k)", value: chebiBuild, display: fmtSec(chebiBuild) },
        ],
      },
    ],
    footnote: "Measured on atlas (Intel Core i5-13500, quiet host). Incremental commit updates take 0.25 ms median on GO and 1.10 ms on ChEBI lite.",
  };
}

function buildVectorCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/vector/RESULTS.md");
  const vt = requireTable(tables, (t) => t.headers[0] === "Search", "vector search");
  const recallCol = colIndex(vt, /Recall@10/i);
  const p50Col = colIndex(vt, /^p50/i);

  const latencyBars: BenchmarkBar[] = [];
  const recallBars: BenchmarkBar[] = [];

  for (const row of vt.rows) {
    const label = cell(row, 0);
    const p50 = parseLeadingNumber(cell(row, p50Col));
    const recall = parseLeadingNumber(cell(row, recallCol)) * 100;
    const isHnsw64 = /ef=64/.test(label);
    const isExact = /^Exact$/i.test(label);
    latencyBars.push({
      label,
      value: p50,
      display: fmtMs(p50),
      highlight: isHnsw64,
    });
    recallBars.push({
      label,
      value: recall,
      display: `${recall.toFixed(2)}%`,
      highlight: isHnsw64 || isExact,
    });
  }

  const exactLat = latencyBars.find((b) => /^Exact$/i.test(b.label))!.value;
  const bestLat = latencyBars.find((b) => /ef=64/.test(b.label))!.value;

  return {
    eyebrow: "Vector Search · 100k × 384-d",
    heading: "HNSW approximate search versus exact cosine scan",
    summary: "Half-precision HNSW reaches 99.94% Recall@10 at sub-millisecond median latency over 100,000 clustered 384-dimensional vectors.",
    charts: [
      {
        id: "vec-latency",
        title: "Top-10 cosine latency (p50)",
        subtitle: "Lower is better · 1,000 queries over persistent HTTP",
        direction: "lower",
        headline: fmtMs(bestLat),
        badge: `${fmtRatio(speedupRatio(bestLat, exactLat, "lower"))} vs exact`,
        bars: sortBars(latencyBars, "lower"),
      },
      {
        id: "vec-recall",
        title: "Recall@10 against exact search",
        subtitle: "Higher is better · percentage of exact top-10 found",
        direction: "higher",
        headline: "99.94%",
        badge: "ef ≥ 32",
        badgeTone: "brand",
        bars: recallBars,
      },
    ],
    footnote: "Sparkles-only measurement on forge (100,000 clustered 384-d vectors, TSV HTTP responses).",
  };
}

function buildSpatialCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/spatial/RESULTS.md");
  const st = requireTable(tables, (t) => t.headers[0] === "query", "spatial queries");
  const withCol = colIndex(st, /with the index/i);
  const withoutCol = colIndex(st, /^without/i);

  const makeGeo = (id: string, q: string, title: string): BenchmarkChart => {
    const row = requireRow(st, (r) => r[0] === q, `spatial ${q}`);
    const w = parseLeadingNumber(cell(row, withCol));
    const wo = parseLeadingNumber(cell(row, withoutCol));
    const bars: BenchmarkBar[] = [
      { label: "With spatial index", value: w, display: fmtMs(w), highlight: true },
      { label: "Without index", value: wo, display: fmtMs(wo) },
    ];
    return {
      id,
      title,
      subtitle: `Lower is better · ${autoScale(bars) === "log" ? "log scale · " : ""}180,640 indexed geometries`,
      direction: "lower",
      scale: autoScale(bars),
      headline: fmtMs(w),
      badge: `${fmtRatio(speedupRatio(w, wo, "lower"))} speedup`,
      bars,
    };
  };

  return {
    eyebrow: "GeoSPARQL Spatial Index",
    heading: "Indexed versus unindexed spatial query latency",
    summary: "The 13.8 MiB spatial index builds in 0.54 s and accelerates k-NN, containment and distance queries by 26.2–68× on the four queries shown. The nine-query range is 1.3–68×.",
    charts: [
      makeGeo("geo-knn", "geo-q7-knn", "geo-q7-knn · nearest neighbors"),
      makeGeo("geo-within", "geo-q1-within", "geo-q1-within · polygon containment"),
      makeGeo("geo-star", "geo-q9-star", "geo-q9-star · spatial star join"),
      makeGeo("geo-dist", "geo-q2-distance", "geo-q2-distance · distance filter"),
    ],
    footnote: "Sparkles-only run on 100,000 points and polygons (180,640 geometries). Sparkles also scores 187/206 on the GeoSPARQL Compliance Benchmark.",
  };
}

function buildGraphCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/graph/RESULTS.md");
  const pathTable = requireTable(tables, (t) => /Path search/i.test(t.heading), "path search");
  const weightedTable = requireTable(tables, (t) => /Weighted pair searches/i.test(t.heading), "weighted pair");
  const algoTable = requireTable(tables, (t) => /Graph algorithm polling/i.test(t.heading), "graph algorithms");

  const med10mCol = colIndex(pathTable, /10\.5M median/i);
  const askPair = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ask-pair", "ask-pair"), med10mCol));
  const psPair = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair", "ps-pair"), med10mCol));
  const psAll = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-all", "ps-pair-all"), med10mCol));
  const psBoth = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-both", "ps-pair-both"), med10mCol));

  const oneEndCol = colIndex(weightedTable, /one end/i);
  const bothEndsCol = colIndex(weightedTable, /both ends/i);
  const w1 = requireRow(weightedTable, (r) => r[0] === "ps-pair" && r[1] === "all 1", "weighted all 1");
  const w100 = requireRow(weightedTable, (r) => r[0] === "ps-pair" && r[1] === "1 to 100", "weighted 1..100");
  const wBoth100 = requireRow(
    weightedTable,
    (r) => /path:both/.test(r[0] ?? "") && r[1] === "1 to 100",
    "weighted both 1..100",
  );

  const w1One = parseLeadingNumber(cell(w1, oneEndCol));
  const w1Both = parseLeadingNumber(cell(w1, bothEndsCol));
  const w100One = parseLeadingNumber(cell(w100, oneEndCol));
  const w100Both = parseLeadingNumber(cell(w100, bothEndsCol));
  const wbOne = parseLeadingNumber(cell(wBoth100, oneEndCol));
  const wbBoth = parseLeadingNumber(cell(wBoth100, bothEndsCol));

  const timeCol = colIndex(algoTable, /^Time \(ms\)$/i);
  const threadsCol = colIndex(algoTable, /^Threads$/i);
  const algo4Bars: BenchmarkBar[] = algoTable.rows
    .filter((r) => cell(r, threadsCol) === "4")
    .map((r) => {
      const val = parseLeadingNumber(cell(r, timeCol));
      const label = cell(r, 0).replace(/, 20 iterations/i, " (20)");
      return { label, value: val, display: fmtMs(val), highlight: val < 200 };
    });

  const pr1 = parseLeadingNumber(
    cell(requireRow(algoTable, (r) => /PageRank/i.test(r[0] ?? "") && r[1] === "1", "PR 1T"), timeCol),
  );
  const pr4 = parseLeadingNumber(
    cell(requireRow(algoTable, (r) => /PageRank/i.test(r[0] ?? "") && r[1] === "4", "PR 4T"), timeCol),
  );
  const lp1 = parseLeadingNumber(
    cell(requireRow(algoTable, (r) => /Label propagation/i.test(r[0] ?? "") && r[1] === "1", "LP 1T"), timeCol),
  );
  const lp4 = parseLeadingNumber(
    cell(requireRow(algoTable, (r) => /Label propagation/i.test(r[0] ?? "") && r[1] === "4", "LP 4T"), timeCol),
  );

  return {
    eyebrow: "Paths & Graph Algorithms",
    heading: "Bidirectional path search and 1M-node graph algorithms",
    summary: "Bidirectional search accelerates unweighted pair queries 40× over property-path ASK and default-direction weighted pair searches by 170–234×.",
    tabs: [
      {
        label: "Path Search (10.5M)",
        charts: [
          {
            id: "graph-unweighted",
            title: "Shortest pair path vs property-path ASK",
            subtitle: "Lower is better · log scale · 10.5M triples",
            direction: "lower",
            scale: "log",
            headline: fmtMs(psPair),
            badge: `${fmtRatio(speedupRatio(psPair, askPair, "lower"))} vs ASK`,
            bars: [
              { label: "ps-pair-both", value: psBoth, display: fmtMs(psBoth), highlight: true },
              { label: "ps-pair-all", value: psAll, display: fmtMs(psAll), highlight: true },
              { label: "ps-pair", value: psPair, display: fmtMs(psPair), highlight: true },
              { label: "ask-pair (knows+)", value: askPair, display: fmtMs(askPair) },
            ],
          },
          {
            id: "graph-weighted-100",
            title: "Weighted Dijkstra pair search (weights 1–100)",
            subtitle: "Lower is better · log scale · server execution ms",
            direction: "lower",
            scale: "log",
            headline: fmtMs(w100Both),
            badge: `${fmtRatio(speedupRatio(w100Both, w100One, "lower"))} faster`,
            bars: [
              { label: "Bidirectional", value: w100Both, display: fmtMs(w100Both), highlight: true },
              { label: "Single-ended", value: w100One, display: fmtMs(w100One) },
            ],
          },
          {
            id: "graph-weighted-both-100",
            title: "Weighted path:both search (weights 1–100)",
            subtitle: "Lower is better · log scale · server execution ms",
            direction: "lower",
            scale: "log",
            headline: fmtMs(wbBoth),
            badge: `${fmtRatio(speedupRatio(wbBoth, wbOne, "lower"))} faster`,
            bars: [
              { label: "Bidirectional", value: wbBoth, display: fmtMs(wbBoth), highlight: true },
              { label: "Single-ended", value: wbOne, display: fmtMs(wbOne) },
            ],
          },
          {
            id: "graph-weighted-unit",
            title: "Weighted pair search (unit weights)",
            subtitle: "Lower is better · log scale · server execution ms",
            direction: "lower",
            scale: "log",
            headline: fmtMs(w1Both),
            badge: `${fmtRatio(speedupRatio(w1Both, w1One, "lower"))} faster`,
            bars: [
              { label: "Bidirectional", value: w1Both, display: fmtMs(w1Both), highlight: true },
              { label: "Single-ended", value: w1One, display: fmtMs(w1One) },
            ],
          },
        ],
      },
      {
        label: "Graph Algorithms (1M / 5M)",
        charts: [
          {
            id: "graph-algo-4t",
            title: "4-thread runtime · 1M nodes, 5M edges",
            subtitle: "Lower is better · median of 8 runs",
            direction: "lower",
            scale: "log",
            headline: fmtMs(sortBars(algo4Bars, "lower")[0]!.value),
            badge: "4 threads",
            badgeTone: "neutral",
            bars: sortBars(algo4Bars, "lower"),
          },
          {
            id: "graph-algo-scale",
            title: "Parallel scaling · 1 vs 4 threads",
            subtitle: "Lower is better · PageRank & Label Propagation",
            direction: "lower",
            headline: `${fmtRatio(speedupRatio(lp4, lp1, "lower"))}`,
            badge: "4-core speedup",
            bars: [
              { label: "PageRank (4T)", value: pr4, display: fmtMs(pr4), highlight: true },
              { label: "Label Prop (4T)", value: lp4, display: fmtMs(lp4), highlight: true },
              { label: "PageRank (1T)", value: pr1, display: fmtMs(pr1) },
              { label: "Label Prop (1T)", value: lp1, display: fmtMs(lp1) },
            ],
          },
        ],
      },
    ],
    footnote: "Sparkles-only measurements on forge with deadline/cancellation polling enabled.",
  };
}

function buildEngineCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/engine/RESULTS.md");
  const writerTable = requireTable(tables, (t) => /Unified result writers/i.test(t.heading), "unified result writers");
  const streamTable = requireTable(
    tables,
    (t) => /cost of result serialization/i.test(t.heading) && t.headers.some((h) => /Streamed, writing to the buffer/i.test(h)),
    "streamed serialization wall time",
  );
  const predTable = requireTable(tables, (t) => /Predicate patterns/i.test(t.heading), "predicate patterns");
  const estTable = requireTable(tables, (t) => /Cardinality estimates/i.test(t.heading) && t.headers.includes("Joins"), "cardinality estimates");

  const wExp = requireRow(writerTable, (r) => /export-500k/.test(r[0] ?? ""), "writer export-500k");
  const wBase = parseTimeMs(cell(wExp, 1));
  const wTip = parseTimeMs(cell(wExp, 2));

  const sExp = requireRow(streamTable, (r) => /export-500k/.test(r[0] ?? ""), "stream export-500k");
  const sDirect = parseTimeMs(cell(sExp, 1));
  const sBuf = parseTimeMs(cell(sExp, 2));
  const sEager = parseTimeMs(cell(sExp, 3));

  const pDbp = requireRow(predTable, (r) => /COUNT\(DISTINCT \?s\) per predicate over every subject/i.test(r[0] ?? ""), "pred patterns DBpedia");
  const pWithout = parseTimeMs(cell(pDbp, 1));
  const pWith = parseTimeMs(cell(pDbp, 2));

  const eWatdiv = requireRow(estTable, (r) => /WatDiv/i.test(r[0] ?? ""), "q-error WatDiv");
  const gmParts = cell(eWatdiv, 2).split(/\s+to\s+/i);
  const gmBefore = parseLeadingNumber(gmParts[0] ?? "");
  const gmAfter = parseLeadingNumber(gmParts[1] ?? gmParts[0] ?? "");

  return {
    eyebrow: "Engine Features & Overheads",
    heading: "Impact of key execution, serialization and planning optimizations",
    summary: "Measured ablations for unified columnar writers, buffered streaming, predicate patterns and correlation-aware cardinality estimates.",
    charts: [
      {
        id: "eng-unified-writers",
        title: "Unified columnar result writers · export-500k",
        subtitle: "Lower is better · 10.5M triples, 12 threads (atlas)",
        direction: "lower",
        headline: fmtMs(wTip),
        badge: `${fmtRatio(speedupRatio(wTip, wBase, "lower"))} faster`,
        bars: [
          { label: "Unified writer", value: wTip, display: fmtMs(wTip), highlight: true },
          { label: "Previous writer", value: wBase, display: fmtMs(wBase) },
        ],
      },
      {
        id: "eng-stream-buf",
        title: "Buffered streaming serialization · export-500k",
        subtitle: "Lower is better · 1.05M triples, 12 threads (atlas)",
        direction: "lower",
        headline: fmtMs(sBuf),
        badge: `${fmtRatio(speedupRatio(sBuf, sDirect, "lower"))} vs direct`,
        bars: [
          { label: "Streamed (buffered)", value: sBuf, display: fmtMs(sBuf), highlight: true },
          { label: "Eager", value: sEager, display: fmtMs(sEager) },
          { label: "Streamed (direct)", value: sDirect, display: fmtMs(sDirect) },
        ],
      },
      {
        id: "eng-pred-patterns",
        title: "Predicate patterns · DBpedia 50M distinct subjects",
        subtitle: "Lower is better · log scale · server execution ms",
        direction: "lower",
        scale: "log",
        headline: fmtMs(pWith),
        badge: `${fmtRatio(speedupRatio(pWith, pWithout, "lower"))} faster`,
        bars: [
          { label: "With patterns", value: pWith, display: fmtMs(pWith), highlight: true },
          { label: "Without patterns", value: pWithout, display: fmtMs(pWithout) },
        ],
      },
      {
        id: "eng-qerror",
        title: "WatDiv join cardinality q-error (geomean)",
        subtitle: "Lower is better · closer to 1.0 is exact",
        direction: "lower",
        headline: fmtNum(gmAfter, 2),
        badge: `${fmtRatio(speedupRatio(gmAfter, gmBefore, "lower"))} lower error`,
        bars: [
          { label: "Correlation-aware", value: gmAfter, display: fmtNum(gmAfter, 2), highlight: true },
          { label: "Base estimator", value: gmBefore, display: fmtNum(gmBefore, 2) },
        ],
      },
    ],
    footnote: "Each card retains its own host and measurement contract from the detailed sections below.",
  };
}

function buildLoadingCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/loading/RESULTS.md");
  const bulk = requireTable(tables, (t) => /Bulk loading/i.test(t.heading), "bulk loading");
  const comp = requireTable(tables, (t) => /Compressed inputs/i.test(t.heading), "compressed inputs");
  const compact = requireTable(tables, (t) => /Compaction/i.test(t.heading), "compaction");

  const loadCols = [
    { label: "Sparkles", col: /^sparkles/i, highlight: true },
    { label: "QLever", col: /^qlever/i },
    { label: "Fluree", col: /^fluree/i },
    { label: "Oxigraph", col: /^oxigraph/i },
    { label: "TDB2", col: /jena/i },
  ] as const;

  const makeLoad = (id: string, rowPattern: RegExp, title: string, subtitle: string, isRss = false): BenchmarkChart => {
    const row = requireRow(bulk, (r) => rowPattern.test(r[0] ?? ""), title);
    const bars = engineBarsFromRow(bulk, row, loadCols, parseLeadingNumber, isRss ? fmtMiB : fmtSec, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `${subtitle}${scale === "log" ? " · log scale" : ""}`,
      direction: "lower",
      scale,
      headline: sp.display,
      badge: peerBadge(bars, "lower"),
      bars,
    };
  };

  const c1k = requireRow(compact, (r) => /1,000 concentrated/i.test(r[0] ?? ""), "1k concentrated compaction");
  const part1k = parseLeadingNumber(cell(c1k, colIndex(compact, /Partial build/i)));
  const full1k = parseLeadingNumber(cell(c1k, colIndex(compact, /Full build/i)));

  const secCol = colIndex(comp, /^Seconds$/i);
  const compBars: BenchmarkBar[] = comp.rows.map((r) => {
    const val = parseLeadingNumber(cell(r, secCol));
    const label = cell(r, 0);
    return { label, value: val, display: fmtSec(val), highlight: label === "raw" || label === "zstd-3" };
  });

  return {
    eyebrow: "Loading & Index Builds",
    heading: "Parallel single-pass bulk loading and partial compaction",
    summary: "Sparkles loaded the five smaller inputs about 8–12× faster than TDB2. Only QLever and Fluree ran against Sparkles on DBpedia. Each load ran once, with Oxigraph reading standard input where measured.",
    tabs: [
      {
        label: "Cross-Engine Bulk Load",
        charts: [
          makeLoad("load-10m", /^10\.5M triples, time/i, "Synthetic · 10.5M triples", "Lower is better · end-to-end load"),
          makeLoad("load-watdiv", /^WatDiv, 10\.97M/i, "WatDiv · 10.97M triples", "Lower is better · end-to-end load"),
          makeLoad("load-lubm", /^LUBM\(100\) closure/i, "LUBM(100) closure · 24.3M triples", "Lower is better · end-to-end load"),
          makeLoad("load-dbpedia", /^DBpedia, 1\.24B lines, time/i, "English DBpedia · 1.24B lines", "Lower is better · 14 GiB cap"),
        ],
      },
      {
        label: "Peak RSS & Compaction",
        charts: [
          makeLoad("load-dbp-rss", /^DBpedia, peak RSS/i, "DBpedia 1.24B load · peak RSS", "Lower is better · MiB", true),
          makeLoad("load-1m-rss", /^1\.05M triples, peak RSS/i, "Synthetic 1.05M load · peak RSS", "Lower is better · MiB", true),
          {
            id: "load-partial-compact",
            title: "Partial vs full compaction (10.5M, 1k delta)",
            subtitle: "Lower is better · log scale · concentrated delta",
            direction: "lower",
            scale: "log",
            headline: fmtSec(part1k),
            badge: `${fmtRatio(speedupRatio(part1k, full1k, "lower"))} faster`,
            bars: [
              { label: "Partial (102 blocks)", value: part1k, display: fmtSec(part1k), highlight: true },
              { label: "Full (2,254 blocks)", value: full1k, display: fmtSec(full1k) },
            ],
          },
          {
            id: "load-compressed",
            title: "Compressed N-Triples load · 10.5M triples",
            subtitle: "Lower is better · streaming decompression",
            direction: "lower",
            headline: fmtSec(compBars.find((b) => b.label === "zstd-3")!.value),
            badge: "0.1–0.5 s overhead",
            badgeTone: "neutral",
            bars: sortBars(compBars, "lower"),
          },
        ],
      },
    ],
    footnote: "Measured on forge. Each load includes engine preparation such as oxigraph optimize.",
  };
}

function buildWritesCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/writes/RESULTS.md");
  const churn = requireTable(tables, (t) => /Churn of 5,000 commits/i.test(t.headers[0] ?? ""), "5000-commit churn");
  const mixed = requireTable(tables, (t) => /Mixed load/i.test(t.headers[0] ?? ""), "mixed load");
  const gcTput = requireTable(tables, (t) => /50,000 changes, transactions\/s/i.test(t.headers[0] ?? ""), "group commit tput");
  const gcLat = requireTable(tables, (t) => /Request latency \(ms\)/i.test(t.headers[0] ?? ""), "group commit latency");

  const writeEngines = [
    { label: "Sparkles", col: /^sparkles/i, highlight: true, note: "synced" },
    { label: "Oxigraph", col: /^oxigraph/i, note: "unsynced" },
    { label: "QLever", col: /^qlever/i, note: "in-memory" },
    { label: "Fluree", col: /^fluree/i },
    { label: "Fuseki", col: /fuseki/i, note: "synced" },
  ] as const;

  const churn1mRow = requireRow(churn, (r) => /1\.05M: commits\/s/i.test(r[0] ?? ""), "churn 1.05M");
  const churn1mBars = engineBarsFromRow(churn, churn1mRow, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 0)} tx/s`, "higher");

  const mixRead1m = requireRow(mixed, (r) => /1\.05M: reads\/s/i.test(r[0] ?? ""), "mixed reads 1.05M");
  const mixRead10m = requireRow(mixed, (r) => /10\.5M: reads\/s/i.test(r[0] ?? ""), "mixed reads 10.5M");
  const mixWrite1m = requireRow(mixed, (r) => /1\.05M: writes\/s/i.test(r[0] ?? ""), "mixed writes 1.05M");

  const mixR1Bars = engineBarsFromRow(mixed, mixRead1m, FIVE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} r/s`, "higher");
  const mixR10Bars = engineBarsFromRow(mixed, mixRead10m, FIVE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} r/s`, "higher");
  const mixW1Bars = engineBarsFromRow(mixed, mixWrite1m, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 1)} w/s`, "higher");

  const gc16Row = requireRow(gcTput, (r) => /Sixteen writers/i.test(r[0] ?? ""), "16 writers gc tput");
  const gc4Row = requireRow(gcTput, (r) => /Four writers/i.test(r[0] ?? ""), "4 writers gc tput");
  const ord10mCol = colIndex(gcTput, /10\.5M ordinary/i);
  const grp10mCol = colIndex(gcTput, /10\.5M group commit/i);
  const gc16Ord = parseLeadingNumber(cell(gc16Row, ord10mCol));
  const gc16Grp = parseLeadingNumber(cell(gc16Row, grp10mCol));
  const gc4Ord = parseLeadingNumber(cell(gc4Row, ord10mCol));
  const gc4Grp = parseLeadingNumber(cell(gc4Row, grp10mCol));

  const gcLat16 = requireRow(gcLat, (r) => /Sixteen writers/i.test(r[0] ?? ""), "16 writers gc lat");
  const latOrd = parseLeadingNumber(cell(gcLat16, colIndex(gcLat, /10\.5M ordinary/i)));
  const latGrp = parseLeadingNumber(cell(gcLat16, colIndex(gcLat, /10\.5M group commit/i)));

  return {
    eyebrow: "Writes & Updates",
    heading: "Durable commits, mixed read/write load and group commit scaling",
    summary: "The 1.05M mixed workload reached 2,198 reads/s across runs at 98f1728d and b62d3722. Separately, 16 writers on 10.5M triples achieved 18,304 durable transactions/s with group commit and 1.445 ms p99 latency on 758a6a25.",
    tabs: [
      {
        label: "Churn & Mixed Load",
        charts: [
          {
            id: "writes-churn-1m",
            title: "5,000-commit churn · 1.05M triples",
            subtitle: "Higher is better · commits/s (durability differs)",
            direction: "higher",
            headline: churn1mBars.find((b) => b.highlight)!.display,
            badge: peerBadge(churn1mBars, "higher"),
            bars: churn1mBars,
          },
          {
            id: "writes-mixed-reads-1m",
            title: "Mixed-load read throughput · 1.05M",
            subtitle: "Higher is better · 16 readers + 1 writer",
            direction: "higher",
            scale: "log",
            headline: mixR1Bars[0]!.display,
            badge: peerBadge(mixR1Bars, "higher"),
            bars: mixR1Bars,
          },
          {
            id: "writes-mixed-reads-10m",
            title: "Mixed-load read throughput · 10.5M",
            subtitle: "Higher is better · 16 readers + 1 writer (Oxigraph: 0)",
            direction: "higher",
            headline: mixR10Bars[0]!.display,
            badge: peerBadge(mixR10Bars, "higher"),
            bars: mixR10Bars,
          },
          {
            id: "writes-mixed-writes-1m",
            title: "Mixed-load write throughput · 1.05M (tradeoff)",
            subtitle: "Higher is better · unsynced Oxigraph leads writes while completing 16 reads/s",
            direction: "higher",
            headline: mixW1Bars.find((b) => b.highlight)!.display,
            badge: peerBadge(mixW1Bars, "higher"),
            badgeTone: "caution",
            bars: mixW1Bars,
          },
        ],
      },
      {
        label: "Group Commit (10.5M)",
        charts: [
          {
            id: "writes-gc-tput",
            title: "Concurrent durable writers · throughput",
            subtitle: "Higher is better · synchronized tx/s (10.5M)",
            direction: "higher",
            headline: `${fmtNum(gc16Grp, 0)} tx/s`,
            badge: `${fmtRatio(speedupRatio(gc16Grp, gc16Ord, "higher"))} with 16 writers`,
            bars: [
              { label: "16 writers (grouped)", value: gc16Grp, display: `${fmtNum(gc16Grp, 0)} tx/s`, highlight: true },
              { label: "4 writers (grouped)", value: gc4Grp, display: `${fmtNum(gc4Grp, 0)} tx/s`, highlight: true },
              { label: "4 writers (ordinary)", value: gc4Ord, display: `${fmtNum(gc4Ord, 0)} tx/s` },
              { label: "16 writers (ordinary)", value: gc16Ord, display: `${fmtNum(gc16Ord, 0)} tx/s` },
            ],
          },
          {
            id: "writes-gc-lat",
            title: "16 concurrent writers · median latency",
            subtitle: "Lower is better · p50 commit latency (10.5M)",
            direction: "lower",
            headline: fmtMs(latGrp),
            badge: `${fmtRatio(speedupRatio(latGrp, latOrd, "lower"))} lower p50`,
            bars: [
              { label: "Group commit", value: latGrp, display: fmtMs(latGrp), highlight: true },
              { label: "Ordinary writer", value: latOrd, display: fmtMs(latOrd) },
            ],
          },
        ],
      },
    ],
    footnote: "Measured on forge. Only Sparkles and Fuseki/TDB2 synchronize every commit by default; Oxigraph writes unsynced RocksDB WAL transactions and QLever keeps updates in memory.",
  };
}

function buildBindingsCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/bindings/RESULTS.md");
  const jvm = requireTable(tables, (t) => /^JVM$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "JVM bindings");
  const py = requireTable(tables, (t) => /^Python$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "Python bindings");
  const node = requireTable(tables, (t) => /^Node\.js$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "Node bindings");

  const jvmCols = [
    { label: "Sparkles (memory)", col: /Sparkles in memory/i, highlight: true },
    { label: "Sparkles (disk)", col: /Sparkles on disk/i, highlight: true },
    { label: "Jena TIM", col: /^TIM$/i },
    { label: "Jena TDB2", col: /^TDB2$/i },
  ] as const;

  const pyCols = [
    { label: "sparkles (native)", col: /^sparkles$/i, highlight: true },
    { label: "rdflib + Sparkles", col: /rdflib on Sparkles/i, highlight: true },
    { label: "pyoxigraph", col: /^pyoxigraph$/i },
    { label: "rdflib Memory", col: /rdflib Memory/i },
  ] as const;

  const nodeCols = [
    { label: "@sparkles-rdf/engine", col: /@sparkles-rdf/i, highlight: true },
    { label: "oxigraph (JS)", col: /oxigraph/i },
    { label: "N3.js + Comunica", col: /N3\.js/i },
  ] as const;

  const makeBindingChart = (
    table: ParsedTable,
    cols: readonly { label: string; col: RegExp; highlight?: boolean }[],
    id: string,
    rowPattern: RegExp,
    title: string,
    isMem = false,
  ): BenchmarkChart => {
    const row = requireRow(table, (r) => rowPattern.test(r[0] ?? ""), title);
    const bars = engineBarsFromRow(table, row, cols, parseLeadingNumber, isMem ? fmtMiB : fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower");
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${isMem ? "peak RSS MiB" : "median ms"}`,
      direction: "lower",
      scale,
      headline: sp.display,
      ...(badge ? { badge } : {}),
      bars,
    };
  };

  return {
    eyebrow: "Embedded Language Bindings",
    heading: "In-process query speed across JVM, Python and Node.js",
    summary: "Over all 28 suite queries (105k triples), Sparkles beats Jena TDB2 by 8.1× geomean, pyoxigraph by 7.5× and Oxigraph JS by 9.9×.",
    tabs: [
      {
        label: "JVM (Jena)",
        charts: [
          makeBindingChart(jvm, jvmCols, "bind-jvm-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-order", /^order-by-full$/i, "order-by-full"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-rss", /Peak RSS, load process/i, "Load process peak RSS", true),
        ],
      },
      {
        label: "Python",
        charts: [
          makeBindingChart(py, pyCols, "bind-py-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(py, pyCols, "bind-py-star", /^star-join$/i, "star-join"),
          makeBindingChart(py, pyCols, "bind-py-export", /^export-500k$/i, "export-500k"),
        ],
      },
      {
        label: "Node.js",
        charts: [
          makeBindingChart(node, nodeCols, "bind-node-star", /^star-join$/i, "star-join"),
          makeBindingChart(node, nodeCols, "bind-node-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(node, nodeCols, "bind-node-rss", /Peak RSS, read process/i, "Read process peak RSS", true),
        ],
      },
    ],
    footnote: "Measured on atlas (105,302 triples). Tiny point lookups have a known fixed FFI/JNI overhead tradeoff documented in the tables below.",
  };
}

function buildNaturalLanguageCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/natural-language/RESULTS.md");
  // The three provider tables under "Ask across providers" appear in order: QALD-9-plus, db25, Unseen
  const providerTables = tables.filter(
    (t) => /Ask across providers/i.test(t.heading) && t.headers.includes("Macro-F1"),
  );
  if (providerTables.length < 3) {
    throw new Error(`benchmark-charts: expected 3 Ask provider tables, found ${providerTables.length}`);
  }
  const qaldTable = providerTables[0]!;
  const unseenTable = providerTables[2]!;

  const strictCol = colIndex(unseenTable, /^Strict$/);
  const costCorrectCol = colIndex(unseenTable, /Cost per correct/i);
  const buildCol = colIndex(unseenTable, /^Build$/);

  const unseenFinalRows = unseenTable.rows.filter((r) => /Final|d51f1c0d/i.test(cell(r, buildCol)));
  const unseenAccBars: BenchmarkBar[] = unseenFinalRows.map((r) => {
    const model = cell(r, 0);
    const strictCell = cell(r, strictCol);
    const pctMatch = /\((\d+(?:\.\d+)?)%\)/.exec(strictCell);
    const pct = pctMatch ? Number(pctMatch[1]) : (parseLeadingNumber(strictCell) / 150) * 100;
    return {
      label: model,
      value: pct,
      display: `${parseLeadingNumber(strictCell)}/150 (${Math.round(pct)}%)`,
      highlight: /Sol|Opus|Luna/i.test(model),
    };
  });

  const unseenCostBars: BenchmarkBar[] = unseenFinalRows.map((r) => {
    const model = cell(r, 0);
    const cost = parseLeadingNumber(cell(r, costCorrectCol));
    return {
      label: model,
      value: cost,
      display: `$${cost.toFixed(4)}`,
      highlight: /Luna|Haiku/i.test(model),
    };
  });

  const qaldFinalRows = qaldTable.rows.filter(
    (r) => /Final|d51f1c0d/i.test(cell(r, buildCol)) && !/Deferred/i.test(cell(r, strictCol)),
  );
  const qaldAccBars: BenchmarkBar[] = qaldFinalRows.map((r) => {
    const model = cell(r, 0);
    const strictCell = cell(r, strictCol);
    const pctMatch = /\((\d+(?:\.\d+)?)%\)/.exec(strictCell);
    const pct = pctMatch ? Number(pctMatch[1]) : (parseLeadingNumber(strictCell) / 107) * 100;
    return {
      label: model,
      value: pct,
      display: `${Math.round(pct)}%`,
      highlight: /Opus|Sonnet/i.test(model),
    };
  });

  const valuesTable = requireTable(tables, (t) => /VALUES tables in the memory reader/i.test(t.heading) && t.headers.includes("Before (ms)"), "VALUES rewrite");
  const graphUnionRow = requireRow(valuesTable, (r) => /GRAPH \?g/i.test(r[0] ?? ""), "GRAPH ?g UNION");
  const vBefore = parseLeadingNumber(cell(graphUnionRow, 1));
  const vAfter = parseLeadingNumber(cell(graphUnionRow, 2));

  const globalTable = requireTable(tables, (t) => /Global answering/i.test(t.heading) && t.headers.includes("Comprehensiveness"), "Global answering");
  const gLocal = parseLeadingNumber(cell(requireRow(globalTable, (r) => /Local Ask/i.test(r[0] ?? ""), "vs Local Ask"), 1)) * 100;
  const gBm25 = parseLeadingNumber(cell(requireRow(globalTable, (r) => /BM25/i.test(r[0] ?? ""), "vs BM25"), 1)) * 100;
  const gCoarse = parseLeadingNumber(cell(requireRow(globalTable, (r) => /coarsest/i.test(r[0] ?? ""), "vs Coarse"), 1)) * 100;

  const sortedUnseen = sortBars(unseenAccBars, "higher");
  const sortedCost = sortBars(unseenCostBars, "lower");
  const sortedQald = sortBars(qaldAccBars, "higher");

  return {
    eyebrow: "Natural-Language Questions",
    heading: "DBpedia question answering accuracy and cost efficiency",
    summary: "On 150 held-out QALD-9-plus questions, final scores ranged from 95 to 113 correct. Opus had no baseline. GPT-6 Luna cost $0.0029 per correct answer.",
    tabs: [
      {
        label: "Unseen (150 Qs)",
        charts: [
          {
            id: "nl-unseen-acc",
            title: "Strict accuracy · 150 unseen questions",
            subtitle: "Higher is better · Final grounding build",
            direction: "higher",
            headline: sortedUnseen[0]!.display,
            badge: "GPT-6.1 Sol",
            bars: sortedUnseen,
          },
          {
            id: "nl-unseen-cost",
            title: "Cost per correct answer · unseen set",
            subtitle: "Lower is better · log scale · USD per correct answer",
            direction: "lower",
            scale: "log",
            headline: sortedCost[0]!.display,
            badge: "GPT-6 Luna default",
            bars: sortedCost,
          },
        ],
      },
      {
        label: "QALD-9-plus & Global",
        charts: [
          {
            id: "nl-qald-acc",
            title: "QALD-9-plus strict accuracy · 107 questions",
            subtitle: "Higher is better · Final grounding build",
            direction: "higher",
            headline: sortedQald[0]!.display,
            badge: "Opus 5.5",
            bars: sortedQald,
          },
          {
            id: "nl-global-win",
            title: "Global answering win rate (comprehensiveness)",
            subtitle: "Higher is better · fine-level community reports vs modes",
            direction: "higher",
            headline: `${Math.round(gBm25)}%`,
            badge: "vs BM25",
            bars: [
              { label: "vs BM25 (20 docs)", value: gBm25, display: `${Math.round(gBm25)}%`, highlight: true },
              { label: "vs Local Ask", value: gLocal, display: `${Math.round(gLocal)}%`, highlight: true },
              { label: "vs Coarse Global", value: gCoarse, display: `${Math.round(gCoarse)}%` },
            ],
          },
        ],
      },
      {
        label: "Grounding Query Rewrite",
        charts: [
          {
            id: "nl-values-rewrite",
            title: "VALUES pushdown into GRAPH ?g UNION",
            subtitle: "Lower is better · log scale · 10.1M quads (atlas)",
            direction: "lower",
            scale: "log",
            headline: fmtMs(vAfter),
            badge: `${fmtRatio(speedupRatio(vAfter, vBefore, "lower"))} faster`,
            bars: [
              { label: "With pushdown", value: vAfter, display: fmtMs(vAfter), highlight: true },
              { label: "Before pushdown", value: vBefore, display: fmtMs(vBefore) },
            ],
          },
        ],
      },
    ],
    footnote: "The provider comparison used dfc799dc for Anthropic, 3a138901 for OpenAI and d51f1c0d for Gemini. The later ace00e4b study separately checks seven possible overlaps.",
  };
}

function buildMemoryCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/memory/RESULTS.md");
  const mem10m = requireTable(tables, (t) => /^10\.5M triples/i.test(t.headers[0] ?? ""), "memory 10.5M");
  const memDbp = requireTable(tables, (t) => /^DBpedia, 1\.24B/i.test(t.headers[0] ?? ""), "memory DBpedia");
  const cacheTable = requireTable(tables, (t) => /^Block cache$/i.test(t.headers[0] ?? ""), "block cache");
  const streamTable = requireTable(tables, (t) => /^10\.5M, one request$/i.test(t.headers[0] ?? ""), "streaming one request");
  const backupTable = requireTable(tables, (t) => /^Codec$/i.test(t.headers[0] ?? ""), "backup codecs");

  const rssAfter = requireRow(mem10m, (r) => /RSS after the run/i.test(r[0] ?? ""), "10.5M RSS after");
  const peakTput = requireRow(mem10m, (r) => /Peak RSS during throughput/i.test(r[0] ?? ""), "10.5M peak RSS");
  const idx10m = requireRow(mem10m, (r) => /Index size on disk/i.test(r[0] ?? ""), "10.5M index size");
  const idxDbp = requireRow(memDbp, (r) => /Index size on disk/i.test(r[0] ?? ""), "DBpedia index size");

  const rssBars = engineBarsFromRow(mem10m, rssAfter, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const peakBars = engineBarsFromRow(mem10m, peakTput, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const idx10mBars = engineBarsFromRow(mem10m, idx10m, FIVE_ENGINES, parseSizeMiB, fmtDiskSize, "lower");
  const idxDbpBars = engineBarsFromRow(memDbp, idxDbp, THREE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} GiB`, "lower");

  const cacheLatBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const ms = parseLeadingNumber(cell(r, colIndex(cacheTable, /Sum of 28/i)));
    return { label, value: ms, display: fmtMs(ms), highlight: /256|default/i.test(label) };
  });
  const cacheRssBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const mib = parseLeadingNumber(cell(r, colIndex(cacheTable, /Suite RSS/i)));
    return { label, value: mib, display: fmtMiB(mib), highlight: /0 MiB|256 MiB/i.test(label) };
  });

  const scan10Rss = requireRow(streamTable, (r) => /first 10 rows, server peak RSS/i.test(r[0] ?? ""), "scan 10 peak RSS");
  const eagerRss = parseRangeMidpoint(cell(scan10Rss, 1));
  const autoRss = parseRangeMidpoint(cell(scan10Rss, 2));

  const backupBars: BenchmarkBar[] = backupTable.rows.map((r) => {
    const label = cell(r, 0);
    const sec = parseLeadingNumber(cell(r, 1));
    const size = cell(r, 2);
    return { label: `${label} (${size})`, value: sec, display: fmtSec(sec), highlight: /zstd|lz4/i.test(label) };
  });

  const spPeak = peakBars.find((b) => b.highlight)!;

  return {
    eyebrow: "Memory & Disk",
    heading: "Footprint, block-cache tradeoffs and streaming memory savings",
    summary: "Sparkles holds the smallest 1.24B DBpedia index (28.7 GiB) and lowest post-run RSS at 10.5M, while its configurable block cache trades memory for 3.4× faster queries.",
    tabs: [
      {
        label: "Server Memory & Disk",
        charts: [
          {
            id: "mem-rss-10m",
            title: "Server RSS after suite · 10.5M",
            subtitle: "Lower is better · MiB",
            direction: "lower",
            headline: rssBars.find((b) => b.highlight)!.display,
            badge: peerBadge(rssBars, "lower"),
            bars: rssBars,
          },
          {
            id: "mem-idx-10m",
            title: "Index size on disk · 10.5M",
            subtitle: "Lower is better · compressed quad store",
            direction: "lower",
            headline: idx10mBars.find((b) => b.highlight)!.display,
            badge: "Within 4% of QLever",
            badgeTone: "neutral",
            bars: idx10mBars,
          },
          {
            id: "mem-idx-dbp",
            title: "Index size on disk · 1.24B DBpedia",
            subtitle: "Lower is better · GiB on disk",
            direction: "lower",
            headline: idxDbpBars[0]!.display,
            badge: peerBadge(idxDbpBars, "lower"),
            bars: idxDbpBars,
          },
          {
            id: "mem-peak-10m",
            title: "Peak RSS under 16 readers · 10.5M (tradeoff)",
            subtitle: "Lower is better · MiB (QLever leads by 1.43×)",
            direction: "lower",
            headline: spPeak.display,
            badge: peerBadge(peakBars, "lower"),
            badgeTone: "caution",
            bars: peakBars,
          },
        ],
      },
      {
        label: "Block Cache Tradeoff",
        charts: [
          {
            id: "mem-cache-lat",
            title: "28-query total latency vs block cache",
            subtitle: "Lower is better · 10.5M triples",
            direction: "lower",
            headline: fmtMs(cacheLatBars.find((b) => /256/.test(b.label))!.value),
            badge: `${fmtRatio(speedupRatio(cacheLatBars.find((b) => /256/.test(b.label))!.value, cacheLatBars[0]!.value, "lower"))} vs uncached`,
            bars: cacheLatBars,
          },
          {
            id: "mem-cache-rss",
            title: "Server RSS after suite vs block cache",
            subtitle: "Lower is better · --cache-mb setting",
            direction: "lower",
            headline: cacheRssBars[0]!.display,
            badge: "547 MiB saved at 0 MiB",
            badgeTone: "neutral",
            bars: cacheRssBars,
          },
        ],
      },
      {
        label: "Streaming & Backups",
        charts: [
          {
            id: "mem-stream-rss",
            title: "Full scan (LIMIT 10) · server peak RSS",
            subtitle: "Lower is better · 10.5M triples",
            direction: "lower",
            headline: "63–66 MiB",
            badge: `${fmtRatio(speedupRatio(autoRss, eagerRss, "lower"))} less RSS`,
            bars: [
              { label: "Automatic (streaming)", value: autoRss, display: "63–66 MiB", highlight: true },
              { label: "Eager", value: eagerRss, display: fmtMiB(eagerRss) },
            ],
          },
          {
            id: "mem-backup",
            title: "Full N-Quads backup time by codec",
            subtitle: "Lower is better · 10.5M triples (1.12 GB raw)",
            direction: "lower",
            headline: backupBars.find((b) => /zstd/.test(b.label))!.display,
            badge: "13.8× smaller (zstd-3)",
            bars: sortBars(backupBars, "lower"),
          },
        ],
      },
    ],
    footnote: "Measured on forge. Use --cache-mb or --memory-profile small to lower resident memory in constrained deployments.",
  };
}

function buildWebUiCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/web-ui-scale/RESULTS.md");
  const openTable = requireTable(tables, (t) => /Opening the editor/i.test(t.heading) && t.headers.includes("First row"), "UI opening editor");
  const scrollTable = requireTable(tables, (t) => /Scrolling through 10,000 rows/i.test(t.heading), "UI scrolling");
  const headTable = requireTable(tables, (t) => /head of the summary/i.test(t.heading), "UI summary head");

  const chebiOld = requireRow(openTable, (r) => /ChEBI lite, older/i.test(r[0] ?? ""), "ChEBI older");
  const chebiNew = requireRow(openTable, (r) => /ChEBI lite, newer/i.test(r[0] ?? ""), "ChEBI newer");
  const taxOld = requireRow(openTable, (r) => /300,000 classes, older/i.test(r[0] ?? ""), "300k older");
  const taxNew = requireRow(openTable, (r) => /300,000 classes, newer/i.test(r[0] ?? ""), "300k newer");

  const firstRowCol = colIndex(openTable, /^First row$/i);
  const heapCol = colIndex(openTable, /^JS heap$/i);

  const cOldMs = parseTimeMs(cell(chebiOld, firstRowCol));
  const cNewMs = parseTimeMs(cell(chebiNew, firstRowCol));
  const tOldMs = parseTimeMs(cell(taxOld, firstRowCol));
  const tNewMs = parseTimeMs(cell(taxNew, firstRowCol));
  const cOldHeap = parseLeadingNumber(cell(chebiOld, heapCol));
  const cNewHeap = parseLeadingNumber(cell(chebiNew, heapCol));

  const domRow = requireRow(scrollTable, (r) => /^DOM nodes$/i.test(r[0] ?? ""), "scroll DOM nodes");
  const domOld = parseLeadingNumber(cell(domRow, 1));
  const domNew = parseLeadingNumber(cell(domRow, 2));

  const head1m = requireRow(headTable, (r) => /1 million classes/i.test(r[0] ?? ""), "1M summary head");
  const fullColdMs = parseTimeMs(cell(head1m, colIndex(headTable, /Full summary, cold/i)));
  const headColdMs = parseTimeMs(cell(head1m, colIndex(headTable, /Head, cold/i)));

  return {
    eyebrow: "Web UI at Scale",
    heading: "Virtualized Workbench trees and lightweight ontology headers",
    summary: "Paging hierarchy rows and loading ?view=head cut ChEBI lite startup latency by 11×, JS heap by 28× and 10,000-row DOM nodes by 161×.",
    charts: [
      {
        id: "ui-open-chebi",
        title: "Editor first row · ChEBI lite",
        subtitle: "Lower is better · time to first rendered row",
        direction: "lower",
        headline: fmtMs(cNewMs),
        badge: `${fmtRatio(speedupRatio(cNewMs, cOldMs, "lower"))} faster`,
        bars: [
          { label: "Newer UI", value: cNewMs, display: fmtMs(cNewMs), highlight: true },
          { label: "Older UI", value: cOldMs, display: fmtMs(cOldMs) },
        ],
      },
      {
        id: "ui-open-300k",
        title: "Editor first row · 300k-class taxonomy",
        subtitle: "Lower is better · time to first rendered row",
        direction: "lower",
        headline: fmtMs(tNewMs),
        badge: `${fmtRatio(speedupRatio(tNewMs, tOldMs, "lower"))} faster`,
        bars: [
          { label: "Newer UI", value: tNewMs, display: fmtMs(tNewMs), highlight: true },
          { label: "Older UI", value: tOldMs, display: fmtMs(tOldMs) },
        ],
      },
      {
        id: "ui-chebi-heap",
        title: "JS heap on open · ChEBI lite",
        subtitle: "Lower is better · log scale · MB",
        direction: "lower",
        scale: "log",
        headline: `${fmtNum(cNewHeap, 1)} MB`,
        badge: `${fmtRatio(speedupRatio(cNewHeap, cOldHeap, "lower"))} smaller`,
        bars: [
          { label: "Newer UI", value: cNewHeap, display: `${fmtNum(cNewHeap, 1)} MB`, highlight: true },
          { label: "Older UI", value: cOldHeap, display: `${fmtNum(cOldHeap, 0)} MB` },
        ],
      },
      {
        id: "ui-scroll-dom",
        title: "DOM nodes scrolling 10,000 rows",
        subtitle: "Lower is better · log scale · 300k taxonomy",
        direction: "lower",
        scale: "log",
        headline: `${fmtNum(domNew, 0)} nodes`,
        badge: `${fmtRatio(speedupRatio(domNew, domOld, "lower"))} fewer`,
        bars: [
          { label: "Newer UI (virtualized)", value: domNew, display: fmtNum(domNew, 0), highlight: true },
          { label: "Older UI", value: domOld, display: fmtNum(domOld, 0) },
        ],
      },
      {
        id: "ui-summary-head",
        title: "Ontology summary cold latency · 1M classes",
        subtitle: "Lower is better · log scale · ?view=head vs full (wally)",
        direction: "lower",
        scale: "log",
        headline: fmtMs(headColdMs),
        badge: `${fmtRatio(speedupRatio(headColdMs, fullColdMs, "lower"))} faster`,
        bars: [
          { label: "Head (?view=head)", value: headColdMs, display: fmtMs(headColdMs), highlight: true },
          { label: "Full summary", value: fullColdMs, display: fmtMs(fullColdMs) },
        ],
      },
    ],
    footnote: "Browser measurements compare UI build 4ab93ecb against a199a8ae in headless Chromium; summary head measurements ran on wally.",
  };
}

type ChartBuilder = (docsDir: string) => BenchmarkChartSection;

const BUILDERS: Readonly<Record<string, ChartBuilder>> = {
  "benchmarks/index": buildOverviewCharts,
  "benchmarks/synthetic": buildSyntheticCharts,
  "benchmarks/watdiv": buildWatdivCharts,
  "benchmarks/sp2bench": buildSp2benchCharts,
  "benchmarks/dbpedia": buildDbpediaCharts,
  "benchmarks/bsbm": buildBsbmCharts,
  "benchmarks/reasoning": buildReasoningCharts,
  "benchmarks/el-classification": buildElClassificationCharts,
  "benchmarks/full-text": buildFullTextCharts,
  "benchmarks/entity-search": buildEntitySearchCharts,
  "benchmarks/vector": buildVectorCharts,
  "benchmarks/spatial": buildSpatialCharts,
  "benchmarks/graph": buildGraphCharts,
  "benchmarks/engine": buildEngineCharts,
  "benchmarks/loading": buildLoadingCharts,
  "benchmarks/writes": buildWritesCharts,
  "benchmarks/bindings": buildBindingsCharts,
  "benchmarks/natural-language": buildNaturalLanguageCharts,
  "benchmarks/memory": buildMemoryCharts,
  "benchmarks/web-ui-scale": buildWebUiCharts,
};

/** Every entry id that has a visual benchmark chart section. */
export const BENCHMARK_CHART_PAGE_IDS: readonly string[] = Object.keys(BUILDERS);

const cache = new Map<string, BenchmarkChartSection>();

/**
 * Locate the repository's `docs/` directory whether called from unbundled
 * `src/lib/` (tests, Astro config) or Vite's bundled `dist/.prerender/chunks/`.
 */
function resolveDefaultDocsDir(): string {
  const candidates = [
    DOCS_DIR,
    path.resolve(process.cwd(), "docs"),
    path.resolve(process.cwd(), "..", "docs"),
  ];
  for (const dir of candidates) {
    if (fs.existsSync(path.join(dir, "BENCHMARKS.md"))) return dir;
  }
  return DOCS_DIR;
}

/** Return the visual benchmark chart section for a docs entry id, if any. */
export function getBenchmarkCharts(entryId: string, docsDir?: string): BenchmarkChartSection | undefined {
  const builder = BUILDERS[entryId];
  if (!builder) return undefined;
  const resolvedDir = docsDir ?? resolveDefaultDocsDir();
  const key = `${resolvedDir}::${entryId}`;
  const cached = cache.get(key);
  if (cached) return cached;
  const built = builder(resolvedDir);
  cache.set(key, built);
  return built;
}

/**
 * Linear bars start at zero. Log bars start below the smallest positive value.
 */
export function barWidthPercent(value: number, values: readonly number[], scale: ChartScale = "linear"): number {
  if (value <= 0) return 0;
  const positives = values.filter((v) => v > 0);
  if (positives.length === 0) return 0;
  const max = Math.max(...positives);
  if (max <= 0) return 0;

  if (scale === "log") {
    const min = Math.min(...positives);
    // Anchor the floor slightly below the minimum positive value so the smallest
    // bar sits near ~18% and orders-of-magnitude differences stay clear.
    const floor = min / 2.2;
    const denom = Math.log10(max / floor);
    if (denom <= 0) return 100;
    const pct = (Math.log10(value / floor) / denom) * 100;
    return Math.max(8, Math.min(100, Math.round(pct * 10) / 10));
  }

  return Math.min(100, (value / max) * 100);
}

/** Editorial selection v1. Both surfaces use the published milliseconds column. */
const featured = {
  page: "benchmarks/watdiv",
  chart: "watdiv-all",
  report: "/benchmarks/watdiv/#watdiv",
};

export function featuredMeasurement(docsDir?: string) {
  const chart = getBenchmarkCharts(featured.page, docsDir)?.charts?.find((c) => c.id === featured.chart);
  const sparkles = chart?.bars.find((b) => b.label === "Sparkles");
  if (!sparkles || !chart?.title.includes("20 templates") || !sparkles.display.endsWith(" ms")) {
    throw new Error("Review the homepage WatDiv cohort and units");
  }
  return { value: sparkles.display, href: featured.report };
}

/** Keep the chart's scope, displayed values and caveats in both Nimbus exports. */
export function chartMarkdown(section: BenchmarkChartSection): string {
  const text = (s: string) => s.replace(/([\\`*_[\]<>])/g, "\\$1");
  const parts = [`**${text(section.heading)}**`, text(section.summary)];
  for (const tab of section.tabs ?? [{ label: "", charts: section.charts ?? [] }]) {
    if (tab.label) parts.push(`**${text(tab.label)}**`);
    for (const chart of tab.charts) {
      const values = chart.bars.map((bar) =>
        `- ${text(bar.label)}${bar.note ? ` (${text(bar.note)})` : ""} · ${text(bar.display)}`
      );
      const readout = [chart.headline, chart.badge].filter(Boolean).join(" · ");
      parts.push(`**${text(chart.title)}** · ${text(chart.subtitle)}`, text(readout), values.join("\n"));
      if (chart.caption) parts.push(text(chart.caption));
      if (chart.href) parts.push(`[${text(chart.hrefLabel ?? "Full report")}](${chart.href})`);
    }
  }
  if (section.footnote) parts.push(text(section.footnote));
  return parts.join("\n\n") + "\n\n";
}
