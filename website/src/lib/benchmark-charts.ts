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
import { DOCS_DIR, splitFrontmatter, type InlineChartId } from "./docs-source.ts";

export type MetricDirection = "lower" | "higher";
export type ChartScale = "linear" | "log";
export type BadgeTone = "brand" | "neutral" | "caution";

export interface BenchmarkBar {
  /** Engine, configuration, or workload label. */
  readonly label: string;
  /** Numeric value in the chart's common unit (always >= 0; 0 when `missing` is true). */
  readonly value: number;
  /** Formatted display value with unit (e.g. "3.67 s", "4.63 ms", "239 q/s", "OOM"). */
  readonly display: string;
  /** True for Sparkles or the featured/improved arm. */
  readonly highlight?: boolean;
  /** True when the measurement is unavailable/missing/failed rather than a measured zero. */
  readonly missing?: boolean;
  /** Optional short annotation beside the bar label (e.g. "unsynced", "1T"). */
  readonly note?: string;
  /** Optional concise secondary line under the bar label (e.g. workload and host). */
  readonly detail?: string;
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
  /** Optional fixed upper domain bound for linear charts (e.g. 100 for 0–100% scales). */
  readonly maxValue?: number;
  /** Ordered bars to display. */
  readonly bars: readonly BenchmarkBar[];
  /** Optional caption noting dataset, host, or timing contract. */
  readonly caption?: string;
  /** Optional link to the dedicated workload report. */
  readonly href?: string;
  /** Optional link label. */
  readonly hrefLabel?: string;
  /** Optional link to the workload methodology or reference method. */
  readonly methodHref?: string;
  /** Optional method link label. */
  readonly methodLabel?: string;
}

export type DotPlotShape = "circle" | "square" | "diamond" | "triangle" | "ring";

export interface DotPlotSeries {
  /** Engine identifier matching benchmark records (e.g. "sparkles", "qlever"). */
  readonly id: string;
  /** Human-readable series label shown in legend and tooltips. */
  readonly label: string;
  /** Distinct colorblind-safe geometric marker shape. */
  readonly shape: DotPlotShape;
  /** True for the highlighted Sparkles series. */
  readonly highlight?: boolean;
}

export interface DotPlotPoint {
  /** Engine id matching a `DotPlotSeries.id`. */
  readonly seriesId: string;
  /** Display label for tooltips and screen readers. */
  readonly label: string;
  /** Qualified median in the chart's unit, or null when failed/unqualified. */
  readonly value: number | null;
  /** Formatted display readout (e.g. "3.483 ms") or omission status ("error"). */
  readonly display: string;
  /** True when the result failed, was missing, or did not pass answer agreement. */
  readonly omitted?: boolean;
  /** Status text explaining why a point is omitted. */
  readonly status?: string;
}

export interface DotPlotRow {
  /** Query name (e.g. "contains", "star-join"). */
  readonly query: string;
  /** Points in series order, including omitted entries for screen readers and exports. */
  readonly points: readonly DotPlotPoint[];
}

export interface DotPlotChart {
  /** Stable id within the page. */
  readonly id: string;
  /** Short chart title. */
  readonly title: string;
  /** Concise subtitle noting direction, scale and units. */
  readonly subtitle: string;
  /** Whether lower or higher values are better. */
  readonly direction: MetricDirection;
  /** Prominent headline readout. */
  readonly headline: string;
  /** Optional summary badge. */
  readonly badge?: string;
  /** Visual tone for the badge. */
  readonly badgeTone?: BadgeTone;
  /** Ordered series definitions for legend and markers. */
  readonly series: readonly DotPlotSeries[];
  /** Ordered query rows. */
  readonly rows: readonly DotPlotRow[];
  /** Lower decade exponent (inclusive, e.g. 0 for 1 ms). */
  readonly minPower: number;
  /** Upper decade exponent (inclusive, e.g. 4 for 10,000 ms or 6 for 1,000,000 ms). */
  readonly maxPower: number;
  /** Axis unit (e.g. "ms"). */
  readonly unit: string;
  /** Optional caption noting host, memory cap and omission rules. */
  readonly caption?: string;
  /** Optional link to the dedicated workload report. */
  readonly href?: string;
  /** Optional link label. */
  readonly hrefLabel?: string;
  /** Optional link to the workload methodology. */
  readonly methodHref?: string;
  /** Optional method link label. */
  readonly methodLabel?: string;
}

export interface BenchmarkTab {
  /** Tab label shown in the tab strip. */
  readonly label: string;
  /** Charts rendered inside this tab panel. */
  readonly charts: readonly BenchmarkChart[];
  /** Optional full-width log-scale dot-plot charts rendered inside this tab panel. */
  readonly dotPlots?: readonly DotPlotChart[];
}

export interface BenchmarkChartSection {
  /** Monospace eyebrow above the chart deck heading. */
  readonly eyebrow: string;
  /** Visual summary heading. */
  readonly heading: string;
  /** Category pages already introduce the charts in the page header. */
  readonly usePageIntro?: boolean;
  /** Short one-sentence context line. */
  readonly summary: string;
  /** Flat chart grid when one view covers the workload. */
  readonly charts?: readonly BenchmarkChart[];
  /** Optional full-width log-scale dot-plot charts when no tabs are used. */
  readonly dotPlots?: readonly DotPlotChart[];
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
  const highlighted = bars.filter((b) => b.highlight && !b.missing && b.value > 0);
  const peers = bars.filter((b) => !b.highlight && !b.missing && b.value > 0);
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
  const positives = bars.filter((b) => !b.missing).map((b) => b.value).filter((v) => v > 0);
  if (positives.length < 2) return "linear";
  const min = Math.min(...positives);
  const max = Math.max(...positives);
  return max / min >= 18 ? "log" : "linear";
}

/** Order bars cleanly: best first (lowest for latency/memory, highest for throughput/accuracy), missing last. */
function sortBars(bars: readonly BenchmarkBar[], direction: MetricDirection): BenchmarkBar[] {
  return [...bars].sort((a, b) => {
    if (Boolean(a.missing) !== Boolean(b.missing)) return a.missing ? 1 : -1;
    return direction === "lower" ? a.value - b.value : b.value - a.value;
  });
}

let activeFileTracker: Set<string> | null = null;

function readChartText(fullPath: string): string {
  activeFileTracker?.add(fullPath);
  return fs.readFileSync(fullPath, "utf8");
}

function isDevMode(): boolean {
  return Boolean((import.meta as { env?: { DEV?: boolean } }).env?.DEV);
}

function statFilesStamp(files: readonly string[]): string {
  return files
    .map((file) => {
      try {
        const st = fs.statSync(file);
        return `${file}:${st.mtimeMs}:${st.size}`;
      } catch {
        return `${file}:missing`;
      }
    })
    .join("|");
}

function trackChartBuild<T>(build: () => T): { value: T; files: string[]; stamp: string } {
  const prev = activeFileTracker;
  const files = new Set<string>();
  activeFileTracker = files;
  try {
    const value = build();
    const list = [...files];
    if (prev) for (const f of list) prev.add(f);
    return { value, files: list, stamp: statFilesStamp(list) };
  } finally {
    activeFileTracker = prev;
  }
}

function readDocTables(docsDir: string, relPath: string): ParsedTable[] {
  const fullPath = path.join(docsDir, relPath);
  return parseMarkdownTables(readChartText(fullPath));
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

const MISSING_CELL_RE = /^(—|-|error|timeout|wrong answer|OOM|unavailable|killed)/i;

function isMissingCell(raw: string): boolean {
  return !raw || MISSING_CELL_RE.test(raw);
}

function formatMissingCell(raw: string): string {
  const cleaned = raw.replace(/\s*[†‡§¶*]+$/, "").trim();
  return cleaned || "—";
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
    if (isMissingCell(raw)) {
      bars.push({
        label: e.label,
        value: 0,
        display: formatMissingCell(raw),
        missing: true,
        ...(e.highlight ? { highlight: true } : {}),
        ...(e.note ? { note: e.note } : {}),
      });
      continue;
    }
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
  const raw = readChartText(fullPath);
  const tables = preParsedTables ?? parseMarkdownTables(raw);

  const hornRecordPath = path.join(
    docsDir,
    "benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json",
  );
  const hornRecord = JSON.parse(readChartText(hornRecordPath)) as {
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
  const hermitRecord = JSON.parse(readChartText(hermitRecordPath)) as {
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

interface ElFiveEngine8T {
  readonly goSpMs: number;
  readonly goBars: readonly BenchmarkBar[];
  readonly chebiSpMs: number;
  readonly chebiBars: readonly BenchmarkBar[];
  readonly ore868SpMs: number;
  readonly ore868Bars: readonly BenchmarkBar[];
}

function fmtDurationMs(ms: number): string {
  return ms >= 1000 ? fmtSec(ms / 1000) : fmtMs(ms);
}

function buildElFiveEngineBars(
  spMs: number,
  elkMs: number,
  koncludeSec: number,
  whelkSec: number,
  hermitSec: number,
): BenchmarkBar[] {
  const konMs = koncludeSec * 1000;
  const whelkMs = whelkSec * 1000;
  const hermitMs = hermitSec * 1000;
  return sortBars(
    [
      { label: "Sparkles", value: spMs, display: fmtDurationMs(spMs), highlight: true },
      { label: "ELK 0.6.0", value: elkMs, display: fmtDurationMs(elkMs) },
      { label: "Konclude", value: konMs, display: fmtDurationMs(konMs) },
      { label: "Whelk", value: whelkMs, display: fmtDurationMs(whelkMs), note: "1T" },
      { label: "HermiT", value: hermitMs, display: fmtDurationMs(hermitMs), note: "1T" },
    ],
    "lower",
  );
}

function extractElFiveEngine8T(elTables: readonly ParsedTable[]): ElFiveEngine8T {
  const elkTable = requireTable(elTables, (t) => /against elk/i.test(t.heading) && t.headers.includes("ELK"), "Against ELK");
  const refGo = requireTable(
    elTables,
    (t) => /reference reasoners/i.test(t.heading) && t.headers.includes("Threads"),
    "EL ref GO/ChEBI",
  );
  const refOre = requireTable(
    elTables,
    (t) => /reference reasoners/i.test(t.heading) && t.headers.includes("Classes"),
    "EL ref ORE",
  );

  const elkClsCol = colIndex(elkTable, /^Classifier$/);
  const elkPeerCol = colIndex(elkTable, /^ELK$/);
  const elkRow8T = (pattern: RegExp, label: string): [number, number] => {
    const idx = elkTable.rows.findIndex((r) => pattern.test(r[0] ?? ""));
    const row = idx === -1 ? undefined : elkTable.rows[idx + 1];
    if (!row || row[2] !== "8") throw new Error(`benchmark-charts: missing 8T row for ${label}`);
    return [parseLeadingNumber(cell(row, elkClsCol)), parseLeadingNumber(cell(row, elkPeerCol))];
  };

  const refKonCol = colIndex(refGo, /^Konclude$/);
  const refWhelkCol = colIndex(refGo, /^Whelk$/);
  const refHermitCol = colIndex(refGo, /^HermiT$/);
  const refGoRowPair = (ontology: string): [number, number, number] => {
    const idx = refGo.rows.findIndex((r) => r[0] === ontology && r[1] === "1");
    const row1 = idx === -1 ? undefined : refGo.rows[idx];
    const row8 = idx === -1 ? undefined : refGo.rows[idx + 1];
    if (!row1 || !row8 || row8[1] !== "8") {
      throw new Error(`benchmark-charts: missing 1T/8T reference rows for ${ontology}`);
    }
    return [
      parseLeadingNumber(cell(row8, refKonCol)),
      parseLeadingNumber(cell(row1, refWhelkCol)),
      parseLeadingNumber(cell(row1, refHermitCol)),
    ];
  };

  const [goSpMs, goElkMs] = elkRow8T(/GO 2026/i, "GO");
  const [goKonSec, goWhelkSec, goHermitSec] = refGoRowPair("GO");

  const [chebiSpMs, chebiElkMs] = elkRow8T(/ChEBI lite/i, "ChEBI lite");
  const [chebiKonSec, chebiWhelkSec, chebiHermitSec] = refGoRowPair("ChEBI lite");

  const [ore868SpMs, ore868ElkMs] = elkRow8T(/ore_ont_868/i, "ore_ont_868");
  const refOre868 = requireRow(refOre, (r) => /ore_ont_868/.test(r[0] ?? ""), "ref ore_ont_868");
  const oreKon8Sec = parseLeadingNumber(cell(refOre868, colIndex(refOre, /^Konclude 8$/)));
  const oreWhelkSec = parseLeadingNumber(cell(refOre868, colIndex(refOre, /^Whelk$/)));
  const oreHermitSec = parseLeadingNumber(cell(refOre868, colIndex(refOre, /^HermiT$/)));

  return {
    goSpMs,
    goBars: buildElFiveEngineBars(goSpMs, goElkMs, goKonSec, goWhelkSec, goHermitSec),
    chebiSpMs,
    chebiBars: buildElFiveEngineBars(chebiSpMs, chebiElkMs, chebiKonSec, chebiWhelkSec, chebiHermitSec),
    ore868SpMs,
    ore868Bars: buildElFiveEngineBars(ore868SpMs, ore868ElkMs, oreKon8Sec, oreWhelkSec, oreHermitSec),
  };
}

interface ForgeDlSummary {
  readonly host: string;
  readonly dl_commit: string;
  readonly dl: {
    readonly sparkles_t4_strict_ok: number;
    readonly sparkles_t4_lenient_ok: number;
    readonly sparkles_t4_120s_complete: number;
    readonly sparkles_t4_all_complete: number;
    readonly sparkles_t4_1194_s: number;
    readonly sparkles_t1_120s_complete: number;
    readonly vs_konclude_t4: {
      readonly common_ok: number;
      readonly geomean_speedup: number;
      readonly a_wins: number;
      readonly b_wins: number;
      readonly a_total_s: number;
      readonly b_total_s: number;
      readonly total_speedup: number;
      readonly a_median_ms: number;
      readonly b_median_ms: number;
      readonly a_p95_ms: number;
      readonly b_p95_ms: number;
    };
    readonly vs_konclude_t1: {
      readonly common_ok: number;
      readonly geomean_speedup: number;
      readonly a_wins: number;
      readonly b_wins: number;
      readonly a_total_s: number;
      readonly b_total_s: number;
      readonly total_speedup: number;
      readonly a_median_ms: number;
      readonly b_median_ms: number;
      readonly a_p95_ms: number;
      readonly b_p95_ms: number;
    };
    readonly vs_hermit_t1: {
      readonly common_ok: number;
      readonly geomean_speedup: number;
      readonly a_wins: number;
      readonly b_wins: number;
      readonly a_total_s: number;
      readonly b_total_s: number;
      readonly total_speedup: number;
      readonly a_median_ms: number;
      readonly b_median_ms: number;
      readonly a_p95_ms: number;
      readonly b_p95_ms: number;
    };
    readonly spotlight: Record<
      string,
      {
        readonly sparkles_t4_ms: number;
        readonly sparkles_t1_ms: number;
        readonly konclude_t4_ms: number;
        readonly konclude_t4_status: string;
      }
    >;
  };
}

interface ForgeUnifiedSummary {
  readonly host: string;
  readonly dl_commit: string;
  readonly el_rl_commit: string;
  readonly el: {
    readonly ore2015_t4: { readonly ok: number; readonly total: number; readonly total_s: number; readonly median_ms: number; readonly p95_ms: number };
    readonly ore2015_t1: { readonly ok: number; readonly total: number; readonly total_s: number; readonly median_ms: number; readonly p95_ms: number };
  };
}

function readForgeDlSummary(docsDir: string): ForgeDlSummary {
  const fullPath = path.join(
    docsDir,
    "benchmarks/el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json",
  );
  return JSON.parse(readChartText(fullPath)) as ForgeDlSummary;
}

function readForgeUnifiedSummary(docsDir: string): ForgeUnifiedSummary {
  const fullPath = path.join(
    docsDir,
    "benchmarks/el-classification/runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json",
  );
  return JSON.parse(readChartText(fullPath)) as ForgeUnifiedSummary;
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
  const nemoProfileCol = colIndex(nemoTable, /^Profile$/i);
  const nemoLubm100 = requireRow(
    nemoTable,
    (r) => r[0] === "LUBM(100)" && /owl-rl/i.test(r[nemoProfileCol] ?? ""),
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

  const forgeDlSummary = readForgeDlSummary(docsDir);
  const ore591Kon4Bars = sortBars(
    [
      { label: "Sparkles (4T)", value: forgeDlSummary.dl.vs_konclude_t4.a_total_s, display: fmtSec(forgeDlSummary.dl.vs_konclude_t4.a_total_s), highlight: true },
      { label: "Konclude (4T)", value: forgeDlSummary.dl.vs_konclude_t4.b_total_s, display: fmtSec(forgeDlSummary.dl.vs_konclude_t4.b_total_s) },
    ],
    "lower",
  );

  const elTables = readDocTables(docsDir, "benchmarks/el-classification/RESULTS.md");
  const dlData = extractNativeDlData(docsDir, elTables);
  const el5 = extractElFiveEngine8T(elTables);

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
    heading: "Performance highlights",
    summary: "Compare query latency, loading time and reasoning on the same workload within each chart.",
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
            methodHref: "/benchmarks/loading/#workload-method",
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
            methodHref: "/benchmarks/watdiv/#workload-method",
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
            methodHref: "/benchmarks/dbpedia/#workload-method",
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
            href: "/benchmarks/owl-rl-ql/",
            hrefLabel: "OWL 2 RL & QL report",
            methodHref: "/benchmarks/methodology/",
          },
        ],
      },
      {
        label: "Reasoning & Classification",
        charts: [
          {
            id: "overview-dl-ore591",
            title: "OWL 2 DL · ORE 2015 corpus (580 common ok · 4T)",
            subtitle: "Lower is better · total wall time · quiet forge",
            direction: "lower",
            headline: fmtSec(forgeDlSummary.dl.vs_konclude_t4.a_total_s),
            badge: peerBadge(ore591Kon4Bars, "lower"),
            bars: ore591Kon4Bars,
            caption: `${forgeDlSummary.dl.sparkles_t4_120s_complete}/591 complete within 120 s (0 timeouts, 0 OOMs) · ${forgeDlSummary.dl.vs_konclude_t4.geomean_speedup.toFixed(2)}× geomean · ${forgeDlSummary.dl.vs_konclude_t4.a_wins}/${forgeDlSummary.dl.vs_konclude_t4.common_ok} wins`,
            href: "/benchmarks/owl-dl/",
            hrefLabel: "OWL 2 DL report",
            methodHref: "/benchmarks/methodology/",
          },
          {
            id: "overview-nemo-lubm100",
            title: "OWL 2 RL closure · LUBM(100)",
            subtitle: "Lower is better · 10.9M derived triples · quiet forge",
            direction: "lower",
            headline: fmtSec(sp20Val),
            badge: peerBadge(nemoBars, "lower", { featuredValue: sp20Val }),
            bars: nemoBars,
            href: "/benchmarks/owl-rl-ql/",
            hrefLabel: "OWL 2 RL & QL report",
            methodHref: "/benchmarks/methodology/",
          },
          {
            id: "overview-elk-go",
            title: "OWL 2 EL · Gene Ontology (8 threads)",
            subtitle: "Lower is better · log scale · 51,986 classes",
            direction: "lower",
            scale: "log",
            headline: fmtMs(el5.goSpMs),
            badge: peerBadge(el5.goBars, "lower", { includeSecond: true }),
            bars: el5.goBars,
            caption: "Whelk and HermiT are single-threaded; Konclude and HermiT derive 7 extra direct edges from GO's single inverse axiom.",
            href: "/benchmarks/owl-el/",
            hrefLabel: "OWL 2 EL report",
            methodHref: "/benchmarks/methodology/",
          },
          {
            id: "overview-elk-chebi",
            title: "OWL 2 EL · ChEBI lite (8 threads)",
            subtitle: "Lower is better · log scale · 238,150 classes",
            direction: "lower",
            scale: "log",
            headline: fmtMs(el5.chebiSpMs),
            badge: peerBadge(el5.chebiBars, "lower", { includeSecond: true }),
            bars: el5.chebiBars,
            caption: "Whelk and HermiT are single-threaded; all five engines derive identical taxonomies.",
            href: "/benchmarks/owl-el/",
            hrefLabel: "OWL 2 EL report",
            methodHref: "/benchmarks/methodology/",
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
            href: "/benchmarks/owl-el/",
            hrefLabel: "OWL 2 EL report",
            methodHref: "/benchmarks/methodology/",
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
            caption: `All 47 files vs Konclude: ${dlData.hornSpeedup1.toFixed(1)}× at 1T and ${dlData.hornSpeedup4.toFixed(1)}× at 4T · HermiT matched all 44 it completed`,
            href: "/benchmarks/owl-dl/",
            hrefLabel: "OWL 2 DL report",
            methodHref: "/benchmarks/methodology/",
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
            href: "/benchmarks/owl-dl/",
            hrefLabel: "OWL 2 DL report",
            methodHref: "/benchmarks/methodology/",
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
            methodHref: "/benchmarks/synthetic/#workload-method",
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
            methodHref: "/benchmarks/memory/#workload-method",
          },
        ],
      },
    ],
    footnote: "For reasoning, Sparkles starts with loaded data. Nemo includes parsing.",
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
    summary: "Run the same lookups, joins and filters on two graph sizes.",
    tabs: [
      {
        label: "10.5M triples",
        charts: makePanel(t10m, "10.5M", "synth-10m"),
        dotPlots: [buildSyntheticDotPlotChart("10.5m", docsDir, { includeLinks: false })],
      },
      {
        label: "1.05M triples",
        charts: makePanel(t1m, "1.05M", "synth-1m"),
        dotPlots: [buildSyntheticDotPlotChart("1.05m", docsDir, { includeLinks: false })],
      },
    ],
    footnote: "Client overhead accounts for about 3.5 ms of each request.",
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
    summary: "WatDiv varies how query patterns connect. Each of the 20 templates has equal weight.",
    charts: [
      makeCat("watdiv-all", /all templates/i, "All 20 templates (geomean)", "Lower is better · 88 instances", true),
      makeCat("watdiv-complex", /complex/i, "Complex templates (C1–C3)", "Lower is better · multi-join + C3 420k rows"),
      makeCat("watdiv-snowflake", /snowflake/i, "Snowflake templates (F1–F5)", "Lower is better · 5 templates"),
      makeCat("watdiv-star", /star/i, "Star templates (S1–S7)", "Lower is better · 7 templates"),
    ],
    footnote: "All five engines agreed on all 88 answers, including duplicate rows.",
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
    summary: "Queries over bibliographic records test joins and the cost of returning large results.",
    charts: [
      makeQ("sp2b-q2", "q2", "q2 · large OPTIONAL join", "full TSV response"),
      makeQ("sp2b-q5b", "q5b", "q5b · co-author join", "full TSV response"),
      makeQ("sp2b-q9", "q9", "q9 · schema-free UNION", "full TSV response"),
      makeQ("sp2b-q11", "q11", "q11 · ordered slice with OFFSET", "paired QLever recheck"),
    ],
    footnote: "The response limit rose to 4 GiB for large results. The tables include timeouts, errors and incorrect answers omitted from the bars.",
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
    summary: "Compare loading and querying RDF extracted from Wikipedia at two scales.",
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
    footnote: "Two cold queries returned different counts. Fluree reached the memory limit during warm queries on the full dataset.",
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
      if (isMissingCell(raw)) {
        bars.push({
          label: e.label,
          value: 0,
          display: formatMissingCell(raw),
          missing: true,
          ...(e.highlight ? { highlight: true } : {}),
        });
        continue;
      }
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
    summary: "The store simulation covers product searches, comparisons and business intelligence queries.",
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
    footnote: "The charts exclude disputed answers marked † in the tables.",
  };
}

function buildOwlRlQlCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/reasoning/RESULTS.md");
  const nemoTable = requireTable(tables, (t) => /against nemo/i.test(t.heading), "Against Nemo");
  const nemoProfileCol = colIndex(nemoTable, /^Profile$/i);
  const qlTable = requireTable(tables, (t) => /owl 2 ql query answers/i.test(t.heading), "OWL 2 QL query answers");
  const lubmTable = requireTable(tables, (t) => /LUBM\(100\)/i.test(t.heading), "LUBM(100)");
  const incrTable = requireTable(
    tables,
    (t) => /Small incremental runs/i.test(t.heading) && t.headers.includes("Full run"),
    "Small incremental runs",
  );
  const makeNemo = (id: string, input: string, profile: string, title: string, derivedLabel: string): BenchmarkChart => {
    const row = requireRow(
      nemoTable,
      (r) => r[0] === input && r[nemoProfileCol]?.toLowerCase() === profile.toLowerCase(),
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

  const makeQl = (id: string, pattern: RegExp, title: string, caption: string): BenchmarkChart => {
    const row = requireRow(qlTable, (r) => pattern.test(r[0] ?? ""), `QL ${title}`);
    const spTotal = parseLeadingNumber(cell(row, colIndex(qlTable, /^Sparkles total/i)));
    const onTotal = parseLeadingNumber(cell(row, colIndex(qlTable, /^Ontop total/i)));
    const spMed = parseLeadingNumber(cell(row, colIndex(qlTable, /^Sparkles median/i)));
    const onMed = parseLeadingNumber(cell(row, colIndex(qlTable, /^Ontop median/i)));
    const bars = sortBars(
      [
        { label: "Sparkles QL", value: spTotal, display: fmtSec(spTotal), highlight: true },
        { label: "Ontop 5.5.0", value: onTotal, display: fmtSec(onTotal) },
      ],
      "lower",
    );
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}total cold wall · quiet forge`,
      direction: "lower",
      scale,
      headline: fmtSec(spTotal),
      badge: peerBadge(bars, "lower"),
      bars,
      caption: `${caption} · median ${fmtMs(spMed)} vs ${fmtMs(onMed)}`,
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

  const makeIncr = (id: string, profile: string, title: string): BenchmarkChart => {
    const row = requireRow(incrTable, (r) => r[0] === profile, `incremental ${profile}`);
    const chg = parseTimeMs(cell(row, colIndex(incrTable, /^Change$/)));
    const undo = parseTimeMs(cell(row, colIndex(incrTable, /^Undo$/)));
    const chg2 = parseTimeMs(cell(row, colIndex(incrTable, /^Change again$/)));
    const full = parseTimeMs(cell(row, colIndex(incrTable, /^Full run$/)));
    const kept = cell(row, colIndex(incrTable, /^Kept closure$/));
    const bars = sortBars(
      [
        { label: "Change again (1k)", value: chg2, display: fmtMs(chg2), highlight: true },
        { label: "Change (1k)", value: chg, display: fmtMs(chg), highlight: true },
        { label: "Undo (1k)", value: undo, display: fmtMs(undo), highlight: true },
        { label: "Full materialization", value: full, display: fmtSec(full / 1000) },
      ],
      "lower",
    );
    return {
      id,
      title,
      subtitle: "Lower is better · log scale · 13.1M triples, 16 threads",
      direction: "lower",
      scale: "log",
      headline: fmtMs(chg),
      badge: `${fmtRatio(speedupRatio(chg, full, "lower"))} vs full`,
      bars,
      caption: `Kept closure in memory: ${kept} · Forge`,
    };
  };

  return {
    eyebrow: "OWL 2 RL & QL",
    heading: "OWL 2 RL materialization against Nemo and OWL 2 QL rewriting against Ontop",
    summary: "Compare forward-chaining RL closures, query-time QL rewriting, materialized LUBM queries and incremental updates.",
    tabs: [
      {
        label: "OWL 2 RL Materialization",
        charts: [
          makeNemo("reas-nemo-lubm100-rl", "LUBM(100)", "owl-rl", "LUBM(100) · OWL 2 RL", "10.9M derived triples · quiet forge"),
          makeNemo("reas-nemo-o2b5-rl", "OWL2Bench(5)", "owl-rl", "OWL2Bench(5) · OWL 2 RL", "53.0M derived triples · Atlas (15,620 MiB RAM, 13 GiB cap)"),
          makeNemo("reas-nemo-lubm10-rl", "LUBM(10)", "owl-rl", "LUBM(10) · OWL 2 RL", "1.04M derived triples · quiet forge"),
          makeNemo("reas-nemo-o2b1-rl", "OWL2Bench(1)", "owl-rl", "OWL2Bench(1) · OWL 2 RL", "1.4M derived triples · quiet forge"),
        ],
      },
      {
        label: "OWL 2 QL vs Ontop",
        charts: [
          makeQl("reas-ql-lubm", /^LUBM$/i, "LUBM · 14/14 agreeing queries", "25.58× geomean · 14/14 exact bag match"),
          makeQl("reas-ql-npd", /^NPD/i, "NPD · 26 exact bag-match queries", "71.35× geomean · 26/31 exact bag agreement in npd.record.json"),
          makeQl("reas-ql-o2b1", /^OWL2Bench\(1\)/i, "OWL2Bench(1) · 9 agreeing queries (excl. q20)", "39.16× geomean · q20 excluded (known extra reflexive rows)"),
          makeQl("reas-ql-o2b5", /^OWL2Bench\(5\)/i, "OWL2Bench(5) · 9 agreeing queries (excl. q20)", "20.16× geomean · q20 excluded (known extra reflexive rows)"),
        ],
      },
      {
        label: "RDFS Materialization",
        charts: [
          makeNemo("reas-nemo-lubm100-rdfs", "LUBM(100)", "rdfs", "LUBM(100) · RDFS", "5.5M derived triples · Atlas"),
          makeNemo("reas-nemo-o2b5-rdfs", "OWL2Bench(5)", "rdfs", "OWL2Bench(5) · RDFS", "148K derived triples · Atlas"),
          makeNemo("reas-nemo-lubm10-rdfs", "LUBM(10)", "rdfs", "LUBM(10) · RDFS", "526K derived triples · Atlas"),
          makeNemo("reas-nemo-o2b1-rdfs", "OWL2Bench(1)", "rdfs", "OWL2Bench(1) · RDFS", "23K derived triples · Atlas"),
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
        label: "Incremental Updates",
        charts: [
          makeIncr("reas-incr-rl", "OWL 2 RL", "Incremental 1k-triple update · OWL 2 RL"),
          makeIncr("reas-incr-rdfs", "RDFS", "Incremental 1k-triple update · RDFS"),
        ],
      },
    ],
    footnote: "RL runs start from a loaded store in Sparkles; Nemo includes parsing and runs single-threaded. QL runs compare cold-process wall time.",
  };
}

function buildOwlElCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/el-classification/RESULTS.md");
  const forgeSummary = readForgeUnifiedSummary(docsDir);
  const el5 = extractElFiveEngine8T(tables);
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

  const makeElkChart = (
    id: string,
    pattern: RegExp,
    title: string,
    classes: string,
    caption?: string,
  ): BenchmarkChart => {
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
      ...(caption ? { caption } : {}),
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

  const oreElWallBars = sortBars(
    [
      { label: "Sparkles (4T)", value: forgeSummary.el.ore2015_t4.total_s, display: fmtSec(forgeSummary.el.ore2015_t4.total_s), highlight: true },
      { label: "Sparkles (1T)", value: forgeSummary.el.ore2015_t1.total_s, display: fmtSec(forgeSummary.el.ore2015_t1.total_s) },
    ],
    "lower",
  );
  const oreElP95Bars = sortBars(
    [
      { label: "Sparkles (4T)", value: forgeSummary.el.ore2015_t4.p95_ms, display: fmtDurationMs(forgeSummary.el.ore2015_t4.p95_ms), highlight: true },
      { label: "Sparkles (1T)", value: forgeSummary.el.ore2015_t1.p95_ms, display: fmtDurationMs(forgeSummary.el.ore2015_t1.p95_ms) },
    ],
    "lower",
  );

  return {
    eyebrow: "OWL 2 EL Classification",
    heading: "Classification latency and memory against ELK, Konclude, Whelk, HermiT and ROBOT",
    summary: "Classify GO, ChEBI lite and all 298 ORE 2015 EL ontologies in memory or through ROBOT-compatible pipelines.",
    tabs: [
      {
        label: "OWL 2 EL (8T)",
        charts: [
          {
            id: "el-elk-go",
            title: "Gene Ontology (GO)",
            subtitle: "Lower is better · log scale · 51,986 classes · 8 threads",
            direction: "lower",
            scale: "log",
            headline: fmtMs(el5.goSpMs),
            badge: peerBadge(el5.goBars, "lower", { includeSecond: true }),
            bars: el5.goBars,
            caption: "Whelk and HermiT are single-threaded; Konclude and HermiT derive 7 extra direct edges from GO's single inverse axiom.",
          },
          {
            id: "el-elk-chebi",
            title: "ChEBI lite 256",
            subtitle: "Lower is better · log scale · 238,150 classes · 8 threads",
            direction: "lower",
            scale: "log",
            headline: fmtMs(el5.chebiSpMs),
            badge: peerBadge(el5.chebiBars, "lower", { includeSecond: true }),
            bars: el5.chebiBars,
            caption: "Whelk and HermiT are single-threaded; all five engines derive identical taxonomies.",
          },
          {
            id: "el-elk-ore868",
            title: "ore_ont_868 (largest ORE)",
            subtitle: "Lower is better · log scale · 981,151 classes · 8 threads",
            direction: "lower",
            scale: "log",
            headline: fmtMs(el5.ore868SpMs),
            badge: peerBadge(el5.ore868Bars, "lower", { includeSecond: true }),
            bars: el5.ore868Bars,
            caption: "Whelk and HermiT are single-threaded; all five engines derive identical taxonomies.",
          },
          makeElkChart(
            "el-elk-ore3836",
            /ore_ont_3836/i,
            "ore_ont_3836",
            "58,887 classes",
            "Measured against ELK 0.6.0 on Forge; identical taxonomies.",
          ),
        ],
      },
      {
        label: "ORE 2015 EL (298)",
        charts: [
          {
            id: "el-ore298-total",
            title: "ORE 2015 EL corpus · total wall (298/298 ok)",
            subtitle: "Lower is better · quiet forge · build c02d0ffd8",
            direction: "lower",
            headline: fmtSec(forgeSummary.el.ore2015_t4.total_s),
            badge: `${fmtRatio(speedupRatio(forgeSummary.el.ore2015_t4.total_s, forgeSummary.el.ore2015_t1.total_s, "lower"))} 4T vs 1T`,
            bars: oreElWallBars,
            caption: `Median ${fmtMs(forgeSummary.el.ore2015_t4.median_ms)} (4T) and ${fmtMs(forgeSummary.el.ore2015_t1.median_ms)} (1T) · completion and wall timings only (298/298 ELK and Konclude agreement verified in dedicated runs)`,
          },
          {
            id: "el-ore298-p95",
            title: "ORE 2015 EL corpus · p95 latency",
            subtitle: "Lower is better · quiet forge · 298 ontologies",
            direction: "lower",
            headline: fmtDurationMs(forgeSummary.el.ore2015_t4.p95_ms),
            badge: `${fmtRatio(speedupRatio(forgeSummary.el.ore2015_t4.p95_ms, forgeSummary.el.ore2015_t1.p95_ms, "lower"))} 4T vs 1T`,
            bars: oreElP95Bars,
            caption: "Zero timeouts and zero errors at both thread counts.",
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
    footnote: "All ELK, Konclude, Whelk, HermiT, ROBOT and ORE 2015 EL comparisons ran on quiet Forge.",
  };
}

function buildOwlDlCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/el-classification/RESULTS.md");
  const forgeSummary = readForgeDlSummary(docsDir);
  const dlData = extractNativeDlData(docsDir, tables);

  const kon4 = forgeSummary.dl.vs_konclude_t4;
  const kon1 = forgeSummary.dl.vs_konclude_t1;
  const her1 = forgeSummary.dl.vs_hermit_t1;

  const oreKon4WallBars = sortBars(
    [
      { label: "Sparkles (4T)", value: kon4.a_total_s, display: fmtSec(kon4.a_total_s), highlight: true },
      { label: "Konclude (4T)", value: kon4.b_total_s, display: fmtSec(kon4.b_total_s) },
    ],
    "lower",
  );
  const oreKon1WallBars = sortBars(
    [
      { label: "Sparkles (1T)", value: kon1.a_total_s, display: fmtSec(kon1.a_total_s), highlight: true },
      { label: "Konclude (1T)", value: kon1.b_total_s, display: fmtSec(kon1.b_total_s) },
    ],
    "lower",
  );
  const oreHer1WallBars = sortBars(
    [
      { label: "Sparkles (1T)", value: her1.a_total_s, display: fmtSec(her1.a_total_s), highlight: true },
      { label: "HermiT (1T)", value: her1.b_total_s, display: fmtSec(her1.b_total_s) },
    ],
    "lower",
  );
  const oreKon4MedBars = sortBars(
    [
      { label: "Sparkles (4T)", value: kon4.a_median_ms, display: fmtMs(kon4.a_median_ms), highlight: true },
      { label: "Konclude (4T)", value: kon4.b_median_ms, display: fmtMs(kon4.b_median_ms) },
    ],
    "lower",
  );

  const makeSpotlight = (id: string, file: string, label: string): BenchmarkChart => {
    const entry = forgeSummary.dl.spotlight[file];
    if (!entry) throw new Error(`benchmark-charts: missing DL spotlight entry ${file}`);
    const bars = sortBars(
      [
        { label: "Sparkles (4T)", value: entry.sparkles_t4_ms, display: fmtDurationMs(entry.sparkles_t4_ms), highlight: true },
        { label: "Sparkles (1T)", value: entry.sparkles_t1_ms, display: fmtDurationMs(entry.sparkles_t1_ms), highlight: true },
        { label: "Konclude (4T)", value: entry.konclude_t4_ms, display: fmtDurationMs(entry.konclude_t4_ms) },
      ],
      "lower",
    );
    const scale = autoScale(bars);
    return {
      id,
      title: `${file.replace(/\.owl$/, "")} · ${label}`,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}quiet forge`,
      direction: "lower",
      scale,
      headline: fmtDurationMs(entry.sparkles_t4_ms),
      badge: peerBadge(bars, "lower", { featuredValue: entry.sparkles_t4_ms }),
      bars,
    };
  };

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

  const tboxSpd1 = speedupRatio(dlData.incrHornTbox1.keptRemoval, dlData.incrHornTbox1.fresh, "lower");
  const aboxSpd1 = speedupRatio(dlData.incrHornAbox1.keptRemoval, dlData.incrHornAbox1.fresh, "lower");
  const alchiqSpd4 = speedupRatio(dlData.incrAlchiq4.keptRemoval, dlData.incrAlchiq4.fresh, "lower");
  const tierDSpd4 = speedupRatio(dlData.incrTierD4.keptRemoval, dlData.incrTierD4.fresh, "lower");

  return {
    eyebrow: "OWL 2 DL Classification",
    heading: "Full 591-ontology ORE 2015 DL classification against Konclude and HermiT",
    summary: "Compare corpus wall time, hard ontologies, Horn DL profiles, incremental edits and kept-classification reload.",
    tabs: [
      {
        label: "ORE 2015 DL (591)",
        charts: [
          {
            id: "dl-ore591-konclude-4t",
            title: "ORE 2015 DL vs Konclude 0.7.0 (4T · 580 common ok)",
            subtitle: "Lower is better · total wall time · quiet forge",
            direction: "lower",
            headline: fmtSec(kon4.a_total_s),
            badge: peerBadge(oreKon4WallBars, "lower"),
            bars: oreKon4WallBars,
            caption: `${kon4.geomean_speedup.toFixed(2)}× geomean · ${kon4.a_wins}/${kon4.common_ok} wins (${((kon4.a_wins / kon4.common_ok) * 100).toFixed(1)}%) · p95 ${fmtDurationMs(kon4.a_p95_ms)} vs ${fmtDurationMs(kon4.b_p95_ms)}`,
          },
          {
            id: "dl-ore591-konclude-1t",
            title: "ORE 2015 DL vs Konclude 0.7.0 (1T · 579 common ok)",
            subtitle: "Lower is better · total wall time · quiet forge",
            direction: "lower",
            headline: fmtSec(kon1.a_total_s),
            badge: peerBadge(oreKon1WallBars, "lower"),
            bars: oreKon1WallBars,
            caption: `${kon1.geomean_speedup.toFixed(2)}× geomean · ${kon1.a_wins}/${kon1.common_ok} wins (${((kon1.a_wins / kon1.common_ok) * 100).toFixed(1)}%) · 590/590 byte-identical 1T/4T SHA-256`,
          },
          {
            id: "dl-ore591-hermit-1t",
            title: "ORE 2015 DL vs HermiT 1.4.5 (1T · 458 common ok)",
            subtitle: "Lower is better · log scale · total wall time · HermiT 30 s cap",
            direction: "lower",
            scale: "log",
            headline: fmtSec(her1.a_total_s),
            badge: peerBadge(oreHer1WallBars, "lower"),
            bars: oreHer1WallBars,
            caption: `${her1.geomean_speedup.toFixed(2)}× geomean · ${her1.a_wins}/${her1.common_ok} wins (${((her1.a_wins / her1.common_ok) * 100).toFixed(1)}%) · HermiT timed out on 128 inputs`,
          },
          {
            id: "dl-ore591-median-4t",
            title: "ORE 2015 DL median latency (4T · 580 common ok)",
            subtitle: "Lower is better · per-ontology median · quiet forge",
            direction: "lower",
            headline: fmtMs(kon4.a_median_ms),
            badge: peerBadge(oreKon4MedBars, "lower"),
            bars: oreKon4MedBars,
            caption: `${forgeSummary.dl.sparkles_t4_120s_complete}/591 complete within 120 s at 4T (0 timeouts, 0 partials, 0 OOMs; ore_ont_1194.owl in ${forgeSummary.dl.sparkles_t4_1194_s.toFixed(2)} s).`,
          },
        ],
      },
      {
        label: "Hard-Ontology Spotlight",
        charts: [
          makeSpotlight("dl-spot-3215", "ore_ont_3215.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-15803", "ore_ont_15803.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-4911", "ore_ont_4911.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-13647", "ore_ont_13647.owl", "hard ORE DL"),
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
            caption: `All 47 files vs Konclude: ${fmtMs(dlData.hornGeomeanSp4Ms)} vs ${fmtMs(dlData.hornGeomeanKon4Ms)} (${dlData.hornSpeedup1.toFixed(1)}× at 1T and ${dlData.hornSpeedup4.toFixed(1)}× at 4T) · HermiT matched all 44 it completed`,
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
            "Intel atlas · 4T peak RSS 2.2 GiB vs Konclude 6.7 GiB · HermiT exited with an error",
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
    ],
    footnote: "Full 591-ontology ORE 2015 DL comparisons ran on quiet Forge (build daed58f82). Horn, incremental DL and restart reload studies ran on Atlas.",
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
      { q: "rare-top10", title: `rare-top10 (${scale})`, desc: "rare term, first 10 hits" },
      { q: "common-count", title: `common-count (${scale})`, desc: "common term hit count" },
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
    summary: "Search for rare and common terms, then count matches or return the top hits.",
    tabs: [
      { label: "10.5M triples", charts: makePanel("10.5M", "ft-10m") },
      { label: "1.05M triples", charts: makePanel("1.05M", "ft-1m") },
    ],
    footnote: "HTTP times include the client and the TSV response.",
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
    heading: "Typeahead latency on GO and ChEBI lite",
    summary: "Find ontology terms as a user types a prefix or misspells a name.",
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
    const isHnsw64 = /ef=64\b/.test(label);
    const isEfAtLeast32 = /ef=(?:32|64|128|256)\b/.test(label);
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
      highlight: isEfAtLeast32,
    });
  }

  const exactLat = latencyBars.find((b) => /^Exact$/i.test(b.label))!.value;
  const bestLat = latencyBars.find((b) => /ef=64\b/.test(b.label))!.value;
  const ef32Recall = recallBars.find((b) => /ef=32\b/.test(b.label))!.display;

  return {
    eyebrow: "Vector Search · 100k × 384-d",
    heading: "HNSW approximate search versus exact cosine scan",
    summary: "Measure how many of the ten closest vectors an approximate search recovers and how long it takes.",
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
        headline: ef32Recall,
        badge: "ef ≥ 32",
        badgeTone: "brand",
        bars: recallBars,
      },
    ],
  };
}

function buildSpatialCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/spatial/RESULTS.md");
  const st = requireTable(tables, (t) => t.headers[0] === "query", "spatial queries");
  const withCol = colIndex(st, /with the index/i);
  const withoutCol = colIndex(st, /^without/i);
  const speedupCol = colIndex(st, /^speedup$/i);

  const makeGeo = (id: string, q: string, title: string): BenchmarkChart => {
    const row = requireRow(st, (r) => r[0] === q, `spatial ${q}`);
    const w = parseLeadingNumber(cell(row, withCol));
    const wo = parseLeadingNumber(cell(row, withoutCol));
    const publishedSpeedup = cell(row, speedupCol).trim();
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
      badge: `${publishedSpeedup} speedup`,
      bars,
    };
  };

  return {
    eyebrow: "GeoSPARQL Spatial Index",
    heading: "Indexed versus unindexed spatial query latency",
    summary: "Find nearby features, test containment and filter by distance.",
    charts: [
      makeGeo("geo-knn", "geo-q7-knn", "geo-q7-knn · nearest neighbors"),
      makeGeo("geo-within", "geo-q1-within", "geo-q1-within · polygon containment"),
      makeGeo("geo-star", "geo-q9-star", "geo-q9-star · spatial star join"),
      makeGeo("geo-dist", "geo-q2-distance", "geo-q2-distance · distance filter"),
    ],
    footnote: "The charts show four of the nine queries.",
  };
}

function buildGraphCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/graph/RESULTS.md");
  const pathTable = requireTable(tables, (t) => /Path search/i.test(t.heading), "path search");
  const weightedTable = requireTable(tables, (t) => /Weighted pair searches/i.test(t.heading), "weighted pair searches");
  const algoTable = requireTable(tables, (t) => /Graph algorithm polling/i.test(t.heading), "graph algorithms");

  const med10mCol = colIndex(pathTable, /10\.5M median/i);
  const askPair = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ask-pair", "ask-pair"), med10mCol));
  const psPair = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair", "ps-pair"), med10mCol));
  const psAll = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-all", "ps-pair-all"), med10mCol));
  const psBoth = parseLeadingNumber(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-both", "ps-pair-both"), med10mCol));

  const bothEndsCol = colIndex(weightedTable, /both ends/i);
  const rawWeightedBars: BenchmarkBar[] = sortBars(
    weightedTable.rows.map((r) => {
      const q = cell(r, 0);
      const weights = cell(r, 1);
      const ms = parseLeadingNumber(cell(r, bothEndsCol));
      const shortQ = /path:both/.test(q)
        ? "ps-pair (both)"
        : /k5/.test(q)
          ? "ps-pair-k5"
          : "ps-pair";
      const weightLabel = weights === "all 1" ? "unit" : weights.replace(" to ", "–");
      return {
        label: `${shortQ} · ${weightLabel}`,
        value: ms,
        display: fmtMs(ms),
      };
    }),
    "lower",
  );
  const weightedBars: BenchmarkBar[] = rawWeightedBars.map((b, i) => ({
    ...b,
    highlight: i === 0,
  }));

  const timeCol = colIndex(algoTable, /^Time \(ms\)$/i);
  const threadsCol = colIndex(algoTable, /^Threads$/i);
  const sortedAlgo4Bars: BenchmarkBar[] = sortBars(
    algoTable.rows
      .filter((r) => cell(r, threadsCol) === "4")
      .map((r) => {
        const val = parseLeadingNumber(cell(r, timeCol));
        const label = cell(r, 0).replace(/, 20 iterations/i, " (20)");
        return { label, value: val, display: fmtMs(val) };
      }),
    "lower",
  ).map((b, i) => ({
    ...b,
    highlight: i === 0,
  }));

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
    summary: "Path queries return edges. ASK tests whether a route exists.",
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
            badge: `ps-pair · ${fmtRatio(speedupRatio(psPair, askPair, "lower"))} vs ASK`,
            bars: [
              { label: "ps-pair-both", value: psBoth, display: fmtMs(psBoth) },
              { label: "ps-pair-all", value: psAll, display: fmtMs(psAll) },
              { label: "ps-pair", value: psPair, display: fmtMs(psPair), highlight: true },
              { label: "ask-pair (knows+)", value: askPair, display: fmtMs(askPair) },
            ],
          },
          {
            id: "graph-weighted-pairs",
            title: "Weighted Dijkstra & Yen pair searches",
            subtitle: "Lower is better · log scale · server execution ms (10.5M)",
            direction: "lower",
            scale: "log",
            headline: weightedBars[0]!.display,
            badge: weightedBars[0]!.label,
            badgeTone: "neutral",
            bars: weightedBars,
          },
        ],
      },
      {
        label: "Graph Algorithms (1M / 5M)",
        charts: [
          {
            id: "graph-algo-4t",
            title: "4-thread runtime · 1M nodes, 5M edges",
            subtitle: "Lower is better · log scale · median of 8 runs",
            direction: "lower",
            scale: "log",
            headline: sortedAlgo4Bars[0]!.display,
            badge: `${sortedAlgo4Bars[0]!.label} · 4 threads`,
            badgeTone: "neutral",
            bars: sortedAlgo4Bars,
          },
          {
            id: "graph-algo-scale",
            title: "Parallel scaling · 1 vs 4 threads",
            subtitle: "Lower is better · PageRank & Label Propagation",
            direction: "lower",
            headline: `${fmtRatio(speedupRatio(lp4, lp1, "lower"))}`,
            badge: "Label Prop · 4T vs 1T",
            bars: [
              { label: "PageRank (4T)", value: pr4, display: fmtMs(pr4) },
              { label: "Label Prop (4T)", value: lp4, display: fmtMs(lp4), highlight: true },
              { label: "PageRank (1T)", value: pr1, display: fmtMs(pr1) },
              { label: "Label Prop (1T)", value: lp1, display: fmtMs(lp1) },
            ],
          },
        ],
      },
    ],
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
    return { label, value: val, display: fmtSec(val), highlight: label === "zstd-3" };
  });

  return {
    eyebrow: "Loading & Index Builds",
    heading: "Parallel single-pass bulk loading and partial compaction",
    summary: "Load RDF into a queryable database or merge recent writes into an existing index.",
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
            subtitle: "Lower is better · streaming decompression (0.1–0.5 s across codecs)",
            direction: "lower",
            headline: fmtSec(compBars.find((b) => b.label === "zstd-3")!.value),
            badge: `zstd-3 · +${fmtSec(compBars.find((b) => b.label === "zstd-3")!.value - compBars.find((b) => b.label === "raw")!.value)} vs raw`,
            badgeTone: "neutral",
            bars: sortBars(compBars, "lower"),
          },
        ],
      },
    ],
    footnote: "Each load ran once and includes engine-specific preparation.",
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
    summary: "Measure commit latency and throughput as readers and writers compete.",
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
            subtitle: "Higher is better · log scale · 16 readers + 1 writer",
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
    footnote: "Sparkles and Fuseki/TDB2 synchronize each commit by default. Oxigraph uses an unsynced log and QLever keeps updates in memory.",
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

  const starRow = requireRow(jvm, (r) => /^star-lookup$/i.test(r[0] ?? ""), "JVM star-lookup");
  const jvmStarBars = engineBarsFromRow(jvm, starRow, jvmCols, parseLeadingNumber, fmtMs, "lower");
  const spDisk = jvmStarBars.find((b) => b.label === "Sparkles (disk)")!;
  const jvmStarChart: BenchmarkChart = {
    id: "bind-jvm-star",
    title: "star-lookup (tradeoff)",
    subtitle: "Lower is better · 105k triples · median ms",
    direction: "lower",
    headline: spDisk.display,
    badge: peerBadge(jvmStarBars, "lower", { featuredValue: spDisk.value }),
    badgeTone: "caution",
    bars: jvmStarBars,
  };

  return {
    eyebrow: "Embedded Language Bindings",
    heading: "In-process query speed across JVM, Python and Node.js",
    summary: "Run the same 28 queries through each language binding, including the cost of crossing into native code.",
    tabs: [
      {
        label: "JVM (Jena)",
        charts: [
          jvmStarChart,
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
    };
  });

  const unseenCostBars: BenchmarkBar[] = unseenFinalRows.map((r) => {
    const model = cell(r, 0);
    const cost = parseLeadingNumber(cell(r, costCorrectCol));
    return {
      label: model,
      value: cost,
      display: `$${cost.toFixed(4)}`,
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
    };
  });

  const globalTable = requireTable(tables, (t) => /Global answering/i.test(t.heading) && t.headers.includes("Comprehensiveness"), "Global answering");
  const gLocal = parseLeadingNumber(cell(requireRow(globalTable, (r) => /Local Ask/i.test(r[0] ?? ""), "vs Local Ask"), 1)) * 100;
  const gBm25 = parseLeadingNumber(cell(requireRow(globalTable, (r) => /BM25/i.test(r[0] ?? ""), "vs BM25"), 1)) * 100;
  const gCoarse = parseLeadingNumber(cell(requireRow(globalTable, (r) => /coarsest/i.test(r[0] ?? ""), "vs Coarse"), 1)) * 100;

  const sortedUnseen = sortBars(unseenAccBars, "higher").map((b, i) => ({ ...b, highlight: i === 0 }));
  const sortedCost = sortBars(unseenCostBars, "lower").map((b, i) => ({ ...b, highlight: i === 0 }));
  const sortedQald = sortBars(qaldAccBars, "higher").map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Natural-Language Questions",
    heading: "DBpedia question answering accuracy and cost efficiency",
    summary: "Compare answers to 150 held-out QALD-9-plus questions against reference results and measure cost per correct answer.",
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
            badge: sortedUnseen[0]!.label,
            bars: sortedUnseen,
          },
          {
            id: "nl-unseen-cost",
            title: "Cost per correct answer · unseen set",
            subtitle: "Lower is better · log scale · USD per correct answer",
            direction: "lower",
            scale: "log",
            headline: sortedCost[0]!.display,
            badge: `${sortedCost[0]!.label} default`,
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
            badge: sortedQald[0]!.label,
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
              { label: "vs Local Ask", value: gLocal, display: `${Math.round(gLocal)}%` },
              { label: "vs Coarse Global", value: gCoarse, display: `${Math.round(gCoarse)}%` },
            ],
          },
        ],
      },
    ],
    footnote: "A separate analysis checks seven possible overlaps with training examples.",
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
    return { label, value: ms, display: fmtMs(ms), highlight: /256 MiB/i.test(label) };
  });
  const cacheRssBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const mib = parseLeadingNumber(cell(r, colIndex(cacheTable, /Suite RSS/i)));
    return { label, value: mib, display: fmtMiB(mib), highlight: /^0 MiB/i.test(label) };
  });

  const scan10Rss = requireRow(streamTable, (r) => /first 10 rows, server peak RSS/i.test(r[0] ?? ""), "scan 10 peak RSS");
  const eagerRss = parseRangeMidpoint(cell(scan10Rss, 1));
  const autoRss = parseRangeMidpoint(cell(scan10Rss, 2));

  const backupBars: BenchmarkBar[] = backupTable.rows.map((r) => {
    const label = cell(r, 0);
    const sec = parseLeadingNumber(cell(r, 1));
    const size = cell(r, 2);
    return { label: `${label} (${size})`, value: sec, display: fmtSec(sec), highlight: /zstd/i.test(label) };
  });

  const spPeak = peakBars.find((b) => b.highlight)!;

  return {
    eyebrow: "Memory & Disk",
    heading: "Footprint, block-cache tradeoffs and streaming memory savings",
    summary: "Measure disk space and resident memory as the cache size and result delivery mode change.",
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
            badge: peerBadge(idx10mBars, "lower"),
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
            badge: `256 MiB · ${fmtRatio(speedupRatio(cacheLatBars.find((b) => /256/.test(b.label))!.value, cacheLatBars[0]!.value, "lower"))} vs uncached`,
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
  "benchmarks/owl-el": buildOwlElCharts,
  "benchmarks/owl-dl": buildOwlDlCharts,
  "benchmarks/owl-rl-ql": buildOwlRlQlCharts,
  "benchmarks/full-text": buildFullTextCharts,
  "benchmarks/entity-search": buildEntitySearchCharts,
  "benchmarks/vector": buildVectorCharts,
  "benchmarks/spatial": buildSpatialCharts,
  "benchmarks/graph": buildGraphCharts,
  "benchmarks/loading": buildLoadingCharts,
  "benchmarks/writes": buildWritesCharts,
  "benchmarks/bindings": buildBindingsCharts,
  "benchmarks/natural-language": buildNaturalLanguageCharts,
  "benchmarks/memory": buildMemoryCharts,
};

/** Every entry id that has a visual benchmark chart section. */
export const BENCHMARK_CHART_PAGE_IDS: readonly string[] = Object.keys(BUILDERS);

/** Every docs page id whose HTML or Markdown export embeds chart data (deck or inline). */
export const CHART_DEPENDENT_PAGE_IDS: readonly string[] = [
  ...BENCHMARK_CHART_PAGE_IDS,
  "internals/reasoning",
];

/**
 * Additional files inside `docs/` (including non-manifest records and cross-page
 * sources) that feed benchmark charts or inline replacement charts. `docsLoader`
 * watches these in dev mode so edits refresh cached charts and affected pages.
 */
export const CHART_DATA_SOURCES: readonly string[] = [
  "BENCHMARKS.md",
  "reasoning/optimizations.md",
  "benchmarks/synthetic/RECORDS.md",
  "benchmarks/reasoning/RESULTS.md",
  "benchmarks/el-classification/RESULTS.md",
  "benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json",
  "benchmarks/el-classification/runs/2026-12-07-horn-hermit-atlas/record.json",
  "benchmarks/el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json",
  "benchmarks/el-classification/runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json",
];

const SYNTHETIC_DOT_SERIES: readonly DotPlotSeries[] = [
  { id: "sparkles", label: "Sparkles", shape: "circle", highlight: true },
  { id: "qlever", label: "QLever", shape: "square" },
  { id: "fluree", label: "Fluree", shape: "diamond" },
  { id: "jena", label: "Fuseki", shape: "triangle" },
  { id: "oxigraph", label: "Oxigraph", shape: "ring" },
];

function fmtExactMs(raw: string): string {
  if (!/^\d+(?:\.\d+)?$/.test(raw)) {
    throw new Error(`benchmark-charts: fmtExactMs requires plain non-negative decimal input, got "${raw}"`);
  }
  const num = Number(raw);
  if (!Number.isFinite(num)) {
    throw new Error(`benchmark-charts: non-finite latency "${raw}"`);
  }
  const dot = raw.indexOf(".");
  const decimals = dot === -1 ? 0 : raw.length - dot - 1;
  return `${num.toLocaleString("en-US", {
    minimumFractionDigits: decimals,
    maximumFractionDigits: decimals,
  })} ms`;
}

function medianOf(values: readonly number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2;
}

function formatList(items: readonly string[]): string {
  if (items.length <= 1) return items[0] ?? "";
  if (items.length === 2) return `${items[0]} and ${items[1]}`;
  return `${items.slice(0, -1).join(", ")}, and ${items.at(-1)}`;
}

function buildSyntheticDotPlotCaption(
  envHostCell: string,
  rows: readonly DotPlotRow[],
  series: readonly DotPlotSeries[],
): string {
  const memMatch = /memory limit `?(\d+)G`?/i.exec(envHostCell);
  const capNote = memMatch ? `${memMatch[1]} GiB cap, ` : "";
  const prefix = `Forge (${capNote}warm HTTP medians including ~3.5 ms curl startup). Only qualified agreeing answers are plotted`;

  const omissionClauses: string[] = [];
  for (const s of series) {
    const byStatus = new Map<string, string[]>();
    for (const row of rows) {
      const point = row.points.find((p) => p.seriesId === s.id);
      if (!point || !point.omitted) continue;
      const status = point.status ?? point.display;
      const list = byStatus.get(status) ?? [];
      list.push(row.query);
      byStatus.set(status, list);
    }
    for (const [status, queries] of byStatus) {
      if (queries.length <= 3) {
        omissionClauses.push(`${s.label} ${formatList(queries)} (${status})`);
      } else if (status === "answer unqualified") {
        omissionClauses.push(`${queries.length} unqualified ${s.label} queries`);
      } else {
        omissionClauses.push(`${queries.length} ${s.label} queries (${status})`);
      }
    }
  }

  const baseSentence =
    omissionClauses.length > 0 ? `${prefix}; omits ${formatList(omissionClauses)}.` : `${prefix}.`;

  // Note any query where a peer edges Sparkles' median (e.g. a tie within 10%).
  const peerEdgeNotes: string[] = [];
  for (const row of rows) {
    const sp = row.points.find((p) => p.seriesId === "sparkles");
    if (!sp || sp.value === null) continue;
    const fasterPeers = row.points
      .filter((p) => p.seriesId !== "sparkles" && p.value !== null && p.value < sp.value!)
      .sort((a, b) => a.value! - b.value!);
    const best = fasterPeers[0];
    if (!best || best.value === null) continue;
    const spBare = sp.display.replace(/\s*ms$/, "");
    if (sp.value / best.value <= 1.1) {
      peerEdgeNotes.push(
        `Sparkles and ${best.label} tie within 10% on ${row.query} (${spBare} vs ${best.display}).`,
      );
    } else {
      peerEdgeNotes.push(`${best.label} leads on ${row.query} (${best.display} vs ${sp.display}).`);
    }
  }

  return peerEdgeNotes.length > 0 ? `${baseSentence} ${peerEdgeNotes.join(" ")}` : baseSentence;
}

/**
 * Parse a synthetic warm-query median dot-plot (`1.05m` or `10.5m`) from the
 * verified `docs/benchmarks/synthetic/RECORDS.md` tables (whose values and
 * qualified-answer rules are hash-checked against the raw Forge JSON records by
 * `scripts/bench-docs.py --check`).
 */
export function buildSyntheticDotPlotChart(
  scale: "1.05m" | "10.5m",
  docsDir?: string,
  options: { includeLinks?: boolean } = {},
): DotPlotChart {
  const resolvedDir = docsDir ?? resolveDefaultDocsDir();
  const includeLinks = options.includeLinks ?? true;
  const recordsPath = path.join(resolvedDir, "benchmarks/synthetic/RECORDS.md");
  const raw = readChartText(recordsPath);

  const sectionRe = new RegExp(`^## ${scale.replace(".", "\\.")}\\r?\\n([\\s\\S]*?)(?=^## |$(?!\\n))`, "m");
  const sectionMatch = sectionRe.exec(raw);
  if (!sectionMatch) {
    throw new Error(`benchmark-charts: missing "## ${scale}" section in benchmarks/synthetic/RECORDS.md`);
  }
  const tables = parseMarkdownTables(sectionMatch[1]!);
  const envTable = requireTable(tables, (t) => t.headers[0] === "Run", `synthetic ${scale} Run environment`);
  const envRow = requireRow(
    envTable,
    (r) => (r[0] ?? "").toLowerCase().includes(`synthetic ${scale} warm queries`),
    `synthetic ${scale} env row`,
  );
  if (!envRow[1]?.includes("forge")) {
    throw new Error(`benchmark-charts: unexpected host for synthetic ${scale} warm queries: ${envRow[1]}`);
  }

  const queryTable = requireTable(tables, (t) => t.headers[0] === "Query", `synthetic ${scale} query medians`);
  const colByEngine = new Map<string, number>();
  for (const s of SYNTHETIC_DOT_SERIES) {
    colByEngine.set(s.id, colIndex(queryTable, new RegExp(`^${s.id}$`, "i")));
  }

  const rows: DotPlotRow[] = [];
  const plottedValues: number[] = [];
  const qleverRatios: number[] = [];
  let lowestCount = 0;

  for (const row of queryTable.rows) {
    const query = cell(row, 0);
    const points: DotPlotPoint[] = [];
    let sparklesVal: number | null = null;
    let qleverVal: number | null = null;
    let rowMin = Number.POSITIVE_INFINITY;

    for (const s of SYNTHETIC_DOT_SERIES) {
      const rawCell = cell(row, colByEngine.get(s.id)!).trim();
      if (/^[+-]?(?:nan|infinity|inf)$/i.test(rawCell)) {
        throw new Error(
          `benchmark-charts: invalid non-finite latency "${rawCell}" for synthetic ${scale} ${query}/${s.id}`,
        );
      }
      if (/^[+-]?\d+(?:\.\d+)?e[+-]?\d+$/i.test(rawCell)) {
        throw new Error(
          `benchmark-charts: unsupported scientific notation latency "${rawCell}" for synthetic ${scale} ${query}/${s.id}`,
        );
      }
      if (/^[+-]?\d+(?:\.\d+)?$/.test(rawCell)) {
        const value = Number(rawCell);
        if (!Number.isFinite(value) || value <= 0) {
          throw new Error(
            `benchmark-charts: invalid non-positive latency "${rawCell}" for synthetic ${scale} ${query}/${s.id}`,
          );
        }
        plottedValues.push(value);
        if (value < rowMin) rowMin = value;
        if (s.id === "sparkles") sparklesVal = value;
        if (s.id === "qlever") qleverVal = value;
        points.push({
          seriesId: s.id,
          label: s.label,
          value,
          display: fmtExactMs(rawCell.replace(/^\+/, "")),
        });
      } else {
        points.push({
          seriesId: s.id,
          label: s.label,
          value: null,
          display: rawCell,
          omitted: true,
          status: rawCell,
        });
      }
    }

    if (sparklesVal !== null && sparklesVal <= rowMin) lowestCount += 1;
    if (sparklesVal !== null && qleverVal !== null && sparklesVal > 0) {
      qleverRatios.push(qleverVal / sparklesVal);
    }
    rows.push({ query, points });
  }

  if (rows.length !== 28 || plottedValues.length === 0) {
    throw new Error(`benchmark-charts: expected 28 synthetic ${scale} rows, got ${rows.length}`);
  }

  const minVal = Math.min(...plottedValues);
  const maxVal = Math.max(...plottedValues);
  if (!Number.isFinite(minVal) || !Number.isFinite(maxVal) || minVal <= 0 || maxVal <= 0) {
    throw new Error(`benchmark-charts: invalid log domain [${minVal}, ${maxVal}] for synthetic ${scale}`);
  }
  const minPower = Math.floor(Math.log10(minVal));
  const maxPower = Math.max(minPower + 1, Math.ceil(Math.log10(maxVal)));
  const qleverMedianRatio = medianOf(qleverRatios);
  const scaleTitle = scale === "10.5m" ? "10.5M" : "1.05M";
  const caption = buildSyntheticDotPlotCaption(envRow[1] ?? "", rows, SYNTHETIC_DOT_SERIES);

  return {
    id: `synthetic-${scale}-warm`,
    title: `Synthetic ${scaleTitle} warm query medians`,
    subtitle: "Lower is better · log scale · qualified medians (ms)",
    direction: "lower",
    headline: `${lowestCount} / ${rows.length} lowest`,
    badge: `Median ${fmtRatio(qleverMedianRatio)} vs QLever`,
    badgeTone: "brand",
    series: SYNTHETIC_DOT_SERIES,
    rows,
    minPower,
    maxPower,
    unit: "ms",
    caption,
    ...(includeLinks
      ? {
          href: "/benchmarks/synthetic/",
          hrefLabel: "Synthetic report",
          methodHref: "/benchmarks/synthetic/#workload-method",
          methodLabel: "Methods",
        }
      : {}),
  };
}

function parseBeforeAfterPair(
  text: string,
  pattern: RegExp,
  desc: string,
): { before: number; after: number } {
  const match = pattern.exec(text);
  if (!match) throw new Error(`benchmark-charts: could not locate ${desc}`);
  return {
    before: Number(match[1]!.replace(/,/g, "")),
    after: Number(match[2]!.replace(/,/g, "")),
  };
}

/**
 * Build the OWL reasoning optimization impact chart (linear 0–100% scale)
 * directly from `docs/BENCHMARKS.md`, `docs/reasoning/optimizations.md`,
 * `docs/benchmarks/reasoning/RESULTS.md`, and `docs/benchmarks/el-classification/RESULTS.md`.
 */
export function buildOwlReasoningImpactChart(
  docsDir?: string,
  options: { includeLinks?: boolean } = {},
): BenchmarkChart {
  const resolvedDir = docsDir ?? resolveDefaultDocsDir();
  const includeLinks = options.includeLinks ?? true;
  const benchmarksMd = readChartText(path.join(resolvedDir, "BENCHMARKS.md"));
  const optimizationsMd = readChartText(path.join(resolvedDir, "reasoning/optimizations.md"));
  const reasoningTables = readDocTables(resolvedDir, "benchmarks/reasoning/RESULTS.md");
  const elTables = readDocTables(resolvedDir, "benchmarks/el-classification/RESULTS.md");

  // 1. RL closure operators: OWL2Bench U1 query 7 (Forge)
  const q7Table = requireTable(
    reasoningTables,
    (t) => /query-time closure operators on owl2bench/i.test(t.heading),
    "OWL2Bench query-time closure operators",
  );
  const q7Row = requireRow(q7Table, (r) => r[0] === "q7", "OWL2Bench q7");
  const q7AfterSec = parseLeadingNumber(cell(q7Row, colIndex(q7Table, /^Operators$/i)));
  const rlPair = parseBeforeAfterPair(
    benchmarksMd,
    /OWL2Bench Q7\]\([^)]*\)\s+on Forge \((\d+(?:\.\d+)?)\s*s to (\d+(?:\.\d+)?)\s*s\)/i,
    "RL closure operators pair in BENCHMARKS.md",
  );
  if (Math.abs(rlPair.after - q7AfterSec) > 1e-6) {
    throw new Error(`benchmark-charts: OWL2Bench Q7 mismatch (${rlPair.after} vs ${q7AfterSec})`);
  }

  // 2. EL classifier redesign: ORE 1559, 8 threads (Atlas)
  const elRedesignOpt = parseBeforeAfterPair(
    optimizationsMd,
    /ORE 1559[\s\S]{0,200}?cut classification from ([\d,]+) to ([\d,]+) ms/i,
    "ORE 1559 pair in reasoning/optimizations.md",
  );
  const elRedesignBench = parseBeforeAfterPair(
    benchmarksMd,
    /ORE 1559\s+\(([\d,]+)\s+to\s+([\d,]+)\s*ms,\s*(?:8 threads|8T),\s*Atlas\)/i,
    "ORE 1559 pair in BENCHMARKS.md",
  );
  if (elRedesignOpt.before !== elRedesignBench.before || elRedesignOpt.after !== elRedesignBench.after) {
    throw new Error("benchmark-charts: ORE 1559 mismatch between optimizations.md and BENCHMARKS.md");
  }

  // 3. Horn automata reduction: ORE 9654, 1 thread (Forge)
  const automataTable = requireTable(
    elTables,
    (t) => /reduced automata of the horn rules/i.test(t.heading),
    "Reduced automata of the Horn rules",
  );
  const ore9654Row = requireRow(automataTable, (r) => r[0] === "9654", "ORE 9654 automata");
  const automataCell = cell(ore9654Row, colIndex(automataTable, /classification time/i));
  const automataPair = parseBeforeAfterPair(
    automataCell,
    /([\d,]+)\s*→\s*([\d,]+)\s*ms/i,
    "ORE 9654 automata reduction cell",
  );

  // 4. Parallel EL processing: ChEBI lite, 8 threads (Forge)
  const elkTable = requireTable(elTables, (t) => /against elk/i.test(t.heading) && t.headers.includes("ELK"), "Against ELK");
  const chebiIdx = elkTable.rows.findIndex((r) => /ChEBI lite/i.test(r[0] ?? ""));
  const chebi8Row = chebiIdx === -1 ? undefined : elkTable.rows[chebiIdx + 1];
  if (!chebi8Row || chebi8Row[2] !== "8") {
    throw new Error("benchmark-charts: missing 8-thread ChEBI lite row in el-classification/RESULTS.md");
  }
  const chebiAfterMs = parseLeadingNumber(cell(chebi8Row, colIndex(elkTable, /^Classifier$/)));
  const parallelElPair = parseBeforeAfterPair(
    benchmarksMd,
    /ChEBI lite\s+\(([\d,]+)\s+to\s+([\d,]+)\s*ms,\s*(?:8 threads|8T),\s*Forge\)/i,
    "ChEBI lite parallel EL pair in BENCHMARKS.md",
  );
  if (Math.abs(parallelElPair.after - chebiAfterMs) > 1e-6) {
    throw new Error(`benchmark-charts: ChEBI lite mismatch (${parallelElPair.after} vs ${chebiAfterMs})`);
  }

  // 5. Batched Horn links: ORE 8737 saturation, 4 threads (Atlas)
  const linksTable = requireTable(
    elTables,
    (t) => /link products in runs/i.test(t.heading),
    "Link products in runs",
  );
  const links4Row = requireRow(linksTable, (r) => r[0] === "4", "ORE 8737 4 threads");
  const linksAfterSec = parseLeadingNumber(cell(links4Row, colIndex(linksTable, /saturation/i)));
  const batchedLinksPair = parseBeforeAfterPair(
    benchmarksMd,
    /ORE 8737\]\([^)]*\)\s+saturation \((\d+(?:\.\d+)?) to (\d+(?:\.\d+)?)\s*s;/i,
    "ORE 8737 batched Horn links pair in BENCHMARKS.md",
  );
  if (Math.abs(batchedLinksPair.after - linksAfterSec) > 1e-6) {
    throw new Error(`benchmark-charts: ORE 8737 saturation mismatch (${batchedLinksPair.after} vs ${linksAfterSec})`);
  }

  const savedPct = (before: number, after: number): number =>
    Math.round(((before - after) / before) * 1000) / 10;

  const fmtPairMs = (before: number, after: number) =>
    `${before.toLocaleString("en-US")} → ${after.toLocaleString("en-US")} ms`;
  const fmtPairSec = (before: number, after: number) => `${before} → ${after} s`;

  const items = [
    {
      label: "RL closure operators",
      detail: "OWL2Bench U1, query 7 · Forge",
      pct: savedPct(rlPair.before, rlPair.after),
      pair: fmtPairSec(rlPair.before, rlPair.after),
    },
    {
      label: "EL classifier redesign",
      detail: "ORE 1559, 8 threads · Atlas",
      pct: savedPct(elRedesignOpt.before, elRedesignOpt.after),
      pair: fmtPairMs(elRedesignOpt.before, elRedesignOpt.after),
    },
    {
      label: "Horn automata reduction",
      detail: "ORE 9654, 1 thread · Forge",
      pct: savedPct(automataPair.before, automataPair.after),
      pair: fmtPairMs(automataPair.before, automataPair.after),
    },
    {
      label: "Parallel EL processing",
      detail: "ChEBI lite, 8 threads · Forge",
      pct: savedPct(parallelElPair.before, parallelElPair.after),
      pair: fmtPairMs(parallelElPair.before, parallelElPair.after),
    },
    {
      label: "Batched Horn links",
      detail: "ORE 8737, 4 threads · Atlas",
      pct: savedPct(batchedLinksPair.before, batchedLinksPair.after),
      pair: fmtPairSec(batchedLinksPair.before, batchedLinksPair.after),
    },
  ];

  const bars: BenchmarkBar[] = items.map((item) => ({
    label: item.label,
    detail: item.detail,
    value: item.pct,
    display: `${item.pct.toFixed(1)}% (${item.pair})`,
    highlight: true,
  }));

  const minSaved = Math.min(...items.map((i) => i.pct));
  const maxSaved = Math.max(...items.map((i) => i.pct));

  return {
    id: "owl-reasoning-impact",
    title: "Elapsed time saved on OWL reasoning workloads",
    subtitle: "Higher is better · % of earlier Sparkles time saved · 0–100% scale",
    direction: "higher",
    scale: "linear",
    maxValue: 100,
    headline: `${minSaved.toFixed(1)}–${maxSaved.toFixed(1)}%`,
    badge: "5 same-host pairs",
    badgeTone: "brand",
    bars,
    caption:
      "Each bar compares two Sparkles builds on one workload and host; percentages measure different stages and are not additive.",
    ...(includeLinks
      ? {
          href: "/internals/reasoning/#execution-time-reductions",
          hrefLabel: "Reasoning optimizations",
          methodHref: "/benchmarks/methodology/",
          methodLabel: "Methods",
        }
      : {}),
  };
}

export type InlineChart =
  | { readonly kind: "dotplot"; readonly chart: DotPlotChart }
  | { readonly kind: "bar"; readonly chart: BenchmarkChart };

interface CachedChartEntry<T> {
  readonly value: T;
  readonly files: readonly string[];
  readonly stamp: string;
}

const inlineChartCache = new Map<string, CachedChartEntry<InlineChart>>();

/** Build one inline replacement chart by its id (`synthetic-10.5m-warm`, `synthetic-1.05m-warm`, `owl-reasoning-impact`). */
export function getInlineChart(
  chartId: InlineChartId,
  docsDir?: string,
  options: { includeLinks?: boolean } = {},
): InlineChart {
  const resolvedDir = docsDir ?? resolveDefaultDocsDir();
  const includeLinks = options.includeLinks ?? true;
  const key = `${resolvedDir}::${chartId}::${includeLinks ? "links" : "nolinks"}`;

  if (!isDevMode()) {
    const cached = inlineChartCache.get(key);
    if (cached && statFilesStamp(cached.files) === cached.stamp) return cached.value;
  }

  const entry = trackChartBuild<InlineChart>(() => {
    if (chartId === "synthetic-10.5m-warm") {
      return { kind: "dotplot", chart: buildSyntheticDotPlotChart("10.5m", resolvedDir, { includeLinks }) };
    }
    if (chartId === "synthetic-1.05m-warm") {
      return { kind: "dotplot", chart: buildSyntheticDotPlotChart("1.05m", resolvedDir, { includeLinks }) };
    }
    return { kind: "bar", chart: buildOwlReasoningImpactChart(resolvedDir, { includeLinks }) };
  });
  if (!isDevMode()) inlineChartCache.set(key, entry);
  return entry.value;
}

/**
 * Horizontal position (0–100%) on a base-10 logarithmic dot-plot axis.
 */
export function logDotPositionPercent(value: number, minPower: number, maxPower: number): number {
  if (!Number.isFinite(value) || value <= 0 || maxPower <= minPower) return 0;
  const raw = ((Math.log10(value) - minPower) / (maxPower - minPower)) * 100;
  return Math.max(0, Math.min(100, Math.round(raw * 100) / 100));
}

const cache = new Map<string, CachedChartEntry<BenchmarkChartSection>>();

export function invalidateBenchmarkCharts() {
  cache.clear();
  inlineChartCache.clear();
}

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
  if (!isDevMode()) {
    const cached = cache.get(key);
    if (cached && statFilesStamp(cached.files) === cached.stamp) return cached.value;
  }
  const entry = trackChartBuild(() => builder(resolvedDir));
  if (!isDevMode()) cache.set(key, entry);
  return entry.value;
}

/**
 * Linear bars start at zero (optionally scaled against a fixed `maxValue` such
 * as 100 for a 0–100% chart). Log bars start below the smallest positive value.
 */
export function barWidthPercent(
  value: number,
  values: readonly number[],
  scale: ChartScale = "linear",
  maxValue?: number,
): number {
  if (value <= 0) return 0;
  const positives = values.filter((v) => v > 0);
  if (positives.length === 0) return 0;
  const max = scale === "linear" && maxValue !== undefined && maxValue > 0 ? maxValue : Math.max(...positives);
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

  return max === 100 ? Math.min(100, value) : Math.min(100, (value / max) * 100);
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

const escapeMarkdownText = (s: string) => s.replace(/([\\`*_[\]<>])/g, "\\$1");

function formatBenchmarkChartMarkdown(chart: BenchmarkChart): string[] {
  const text = escapeMarkdownText;
  const parts: string[] = [];
  const values = chart.bars.map((bar) => {
    const qualifiers = [bar.note, bar.detail]
      .filter((v): v is string => Boolean(v))
      .map(text)
      .join(" · ");
    return `- ${text(bar.label)}${qualifiers ? ` (${qualifiers})` : ""} · ${text(bar.display)}`;
  });
  const readout = [chart.headline, chart.badge].filter(Boolean).join(" · ");
  parts.push(`**${text(chart.title)}** · ${text(chart.subtitle)}`, text(readout), values.join("\n"));
  if (chart.caption) parts.push(text(chart.caption));
  const links = [
    chart.methodHref ? `[${text(chart.methodLabel ?? "Methods")}](${chart.methodHref})` : undefined,
    chart.href ? `[${text(chart.hrefLabel ?? "Full report")}](${chart.href})` : undefined,
  ].filter(Boolean);
  if (links.length > 0) parts.push(links.join(" · "));
  return parts;
}

function formatDotPlotMarkdown(chart: DotPlotChart): string[] {
  const text = escapeMarkdownText;
  const parts: string[] = [];
  const readout = [chart.headline, chart.badge].filter(Boolean).join(" · ");
  const header = `| Query | ${chart.series.map((s) => text(s.label)).join(" | ")} |`;
  const divider = `|---|${chart.series.map(() => "---:").join("|")}|`;
  const body = chart.rows.map(
    (row) => `| ${text(row.query)} | ${row.points.map((p) => text(p.display)).join(" | ")} |`,
  );
  parts.push(
    `**${text(chart.title)}** · ${text(chart.subtitle)}`,
    text(readout),
    [header, divider, ...body].join("\n"),
  );
  if (chart.caption) parts.push(text(chart.caption));
  const links = [
    chart.methodHref ? `[${text(chart.methodLabel ?? "Methods")}](${chart.methodHref})` : undefined,
    chart.href ? `[${text(chart.hrefLabel ?? "Full report")}](${chart.href})` : undefined,
  ].filter(Boolean);
  if (links.length > 0) parts.push(links.join(" · "));
  return parts;
}

/** Format one inline replacement chart for Markdown exports (`index.md`, `llms-full.txt`). */
export function inlineChartMarkdown(
  chartId: InlineChartId,
  docsDir?: string,
  options: { includeLinks?: boolean } = {},
): string {
  const inline = getInlineChart(chartId, docsDir, options);
  const parts = inline.kind === "dotplot" ? formatDotPlotMarkdown(inline.chart) : formatBenchmarkChartMarkdown(inline.chart);
  return parts.join("\n\n");
}

/** Keep the chart's scope, displayed values and caveats in both Nimbus exports. */
export function chartMarkdown(section: BenchmarkChartSection): string {
  const text = escapeMarkdownText;
  const parts = [`**${text(section.heading)}**`, text(section.summary)];
  const panels = section.tabs ?? [{ label: "", charts: section.charts ?? [], dotPlots: section.dotPlots }];
  for (const tab of panels) {
    if (tab.label) parts.push(`**${text(tab.label)}**`);
    for (const chart of tab.charts) {
      parts.push(...formatBenchmarkChartMarkdown(chart));
    }
    for (const dotPlot of tab.dotPlots ?? []) {
      parts.push(...formatDotPlotMarkdown(dotPlot));
    }
  }
  if (section.footnote) parts.push(text(section.footnote));
  return parts.join("\n\n") + "\n\n";
}
