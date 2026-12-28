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

const PLAIN_DECIMAL_TOKEN_RE = /^[+-]?(?:\d+(?:\.\d+)?|\d{1,3}(?:,\d{3})+(?:\.\d+)?)$/;
const SCI_NOTATION_TOKEN_RE = /^[+-]?(?:\d+\.?|\d*\.\d+)[eE][+-]?\d+$/;
const NON_FINITE_TOKEN_RE = /^[+-]?(?:nan|infinity|inf)$/i;

/**
 * Parse a strictly positive finite plain-decimal measurement (e.g. a latency).
 * Validates the entire measurement token (stripping only explicit unit, `±`,
 * footnote, and parenthetical suffixes) so malformed values such as `1.e-3 s`,
 * `6.4.5`, `1e-3 ± 11.2`, `0 ± 11.2`, `-5 ms`, `NaN`, and `-Infinity` are
 * rejected cleanly.
 */
export function parsePositivePlainDecimal(cell: string, context = "latency"): number {
  const normalized = cell.replace(/−/g, "-").trim();
  if (!normalized) {
    throw new Error(`benchmark-charts: empty ${context} cell`);
  }
  const withoutTrailing = normalized
    .replace(/\s*[†‡§¶*]+$/g, "")
    .replace(/\s*\([^)]*\)\s*$/g, "")
    .replace(/\s*[†‡§¶*]+$/g, "")
    .replace(/\s*±\s*[+-]?\d+(?:,\d{3})*(?:\.\d+)?(?:\s*(?:ns|µs|μs|us|ms|s))?(?:\s*[†‡§¶*]*)?$/i, "")
    .replace(/\s*(?:ns|µs|μs|us|ms|s|%|×)$/i, "")
    .trim();

  if (NON_FINITE_TOKEN_RE.test(withoutTrailing)) {
    throw new Error(`benchmark-charts: invalid non-finite ${context} "${cell}"`);
  }
  if (SCI_NOTATION_TOKEN_RE.test(withoutTrailing)) {
    throw new Error(`benchmark-charts: unsupported scientific notation ${context} "${cell}"`);
  }
  if (!PLAIN_DECIMAL_TOKEN_RE.test(withoutTrailing)) {
    throw new Error(`benchmark-charts: invalid plain-decimal ${context} "${cell}"`);
  }
  const val = Number(withoutTrailing.replace(/,/g, ""));
  if (!Number.isFinite(val)) {
    throw new Error(`benchmark-charts: invalid non-finite ${context} "${cell}"`);
  }
  if (val <= 0) {
    throw new Error(`benchmark-charts: invalid non-positive ${context} "${cell}"`);
  }
  return val;
}

/** Parse a latency cell into milliseconds (supports ns, µs, ms, s). */
export function parseTimeMs(cell: string): number {
  const val = parsePositivePlainDecimal(cell, "latency");
  let result = val;
  if (/(?:^|[\s\d])ns(?:$|[^a-z])/i.test(cell)) result = val / 1_000_000;
  else if (/(?:^|[\s\d])(?:µs|μs|us)(?:$|[^a-z])/i.test(cell)) result = val / 1000;
  else if (/(?:^|[\s\d])ms(?:$|[^a-z])/i.test(cell)) result = val;
  else if (/(?:^|[\s\d])s(?:$|[^a-z])/i.test(cell)) result = val * 1000;
  if (!Number.isFinite(result) || result <= 0) {
    throw new Error(`benchmark-charts: converted latency out of finite positive range for "${cell}"`);
  }
  return result;
}

/** Parse a short latency cell into microseconds (supports ns, µs, ms, s). */
export function parseTimeUs(cell: string): number {
  const val = parsePositivePlainDecimal(cell, "latency");
  let result = val;
  if (/(?:^|[\s\d])ns(?:$|[^a-z])/i.test(cell)) result = val / 1000;
  else if (/(?:^|[\s\d])(?:µs|μs|us)(?:$|[^a-z])/i.test(cell)) result = val;
  else if (/(?:^|[\s\d])ms(?:$|[^a-z])/i.test(cell)) result = val * 1000;
  else if (/(?:^|[\s\d])s(?:$|[^a-z])/i.test(cell)) result = val * 1_000_000;
  if (!Number.isFinite(result) || result <= 0) {
    throw new Error(`benchmark-charts: converted latency out of finite positive range for "${cell}"`);
  }
  return result;
}

/** Parse a fraction like "213/245 (86.9%)", "151/186 (7 packs)" or "24/27". */
export function parseFraction(cell: string): { num: number; den: number; pct: number } {
  const cleaned = cell.replace(/,/g, "");
  const frac = /(\d+(?:\.\d+)?)\s*\/\s*(\d+(?:\.\d+)?)/.exec(cleaned);
  if (!frac) {
    throw new Error(`benchmark-charts: could not parse fraction from cell "${cell}"`);
  }
  const num = Number(frac[1]);
  const den = Number(frac[2]);
  if (den <= 0) {
    throw new Error(`benchmark-charts: non-positive denominator in cell "${cell}"`);
  }
  const pctMatch = /\((\d+(?:\.\d+)?)%\)/.exec(cleaned);
  const pct = pctMatch ? Number(pctMatch[1]) : (num / den) * 100;
  return { num, den, pct };
}

/** Parse a USD amount from cells like "$0.0018", "$5.48 (7 packs)", or "Complete ($4.79)". */
export function parseDollar(cell: string): number {
  const cleaned = cell.replace(/,/g, "");
  const match = /\$(\d+(?:\.\d+)?)/.exec(cleaned);
  if (!match) {
    throw new Error(`benchmark-charts: could not parse USD amount from cell "${cell}"`);
  }
  return Number(match[1]);
}

/** Parse four slash-separated criteria ratios like "0.85 / 0.86 / 0.83 / 0.68". */
function parseFourCriteria(cellValue: string): [number, number, number, number] {
  const parts = cellValue.split("/").map((p) => p.trim());
  if (parts.length !== 4) {
    throw new Error(`benchmark-charts: expected 4 slash-separated values in "${cellValue}"`);
  }
  return [
    parseLeadingNumber(parts[0]!),
    parseLeadingNumber(parts[1]!),
    parseLeadingNumber(parts[2]!),
    parseLeadingNumber(parts[3]!),
  ];
}

/** Extract all numeric literals from a cell in order (handling commas and unicode minus). */
function parseAllNumbers(cellValue: string): number[] {
  const cleaned = cellValue.replace(/,/g, "").replace(/−/g, "-");
  return [...cleaned.matchAll(/-?\d+(?:\.\d+)?/g)].map((m) => Number(m[0]));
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

/** Parse the midpoint of a strictly positive plain-decimal latency range (e.g. "1.31 to 1.39 s"). */
function parsePositiveLatencyRangeMidpoint(cell: string, context = "latency range"): number {
  const parts = cell.trim().split(/\s+to\s+|\s*–\s*|\s+-\s+/i);
  if (parts.length === 2) {
    const lo = parsePositivePlainDecimal(parts[0]!, context);
    const hi = parsePositivePlainDecimal(parts[1]!, context);
    const mid = (lo + hi) / 2;
    if (!Number.isFinite(mid) || mid <= 0) {
      throw new Error(`benchmark-charts: invalid ${context} "${cell}"`);
    }
    return mid;
  }
  return parsePositivePlainDecimal(cell, context);
}

/** Parse a slash-separated triple like "2241.88 / 57.43 / 57.22". */
function parseSlashTriple(cellValue: string, context = "latency"): [number, number, number] {
  const parts = cellValue.split("/").map((p) => p.trim());
  if (parts.length !== 3) {
    throw new Error(`benchmark-charts: expected 3 slash-separated values in "${cellValue}"`);
  }
  return [
    parsePositivePlainDecimal(parts[0]!, context),
    parsePositivePlainDecimal(parts[1]!, context),
    parsePositivePlainDecimal(parts[2]!, context),
  ];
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

function fmtUs(us: number): string {
  if (us < 1) return `${Math.round(us * 1000)} ns`;
  if (us >= 1000) return fmtMs(us / 1000);
  if (us >= 100) return `${fmtNum(us, 1)} µs`;
  return `${fmtNum(us, 2)} µs`;
}

function fmtUsd(usd: number): string {
  if (usd < 0.1) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

function fmtPct(pct: number, decimals = 1): string {
  return `${pct.toFixed(decimals)}%`;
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

const MISSING_CELL_RE =
  /^(?:(?:—|–|-)(?:\s*[†‡§¶*]*$)|(?:error|timeout|wrong answer|OOM|unavailable|killed|not run|deferred|n\/a|ran out of memory)\b)/i;

function isMissingCell(raw: string): boolean {
  const trimmed = raw.trim();
  return !trimmed || MISSING_CELL_RE.test(trimmed);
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
      sp1: parsePositivePlainDecimal(cell(r, sp1Col), `Horn Konclude ${name} 1T`),
      kon1: parsePositivePlainDecimal(cell(r, kon1Col), `Horn Konclude ${name} Konclude 1T`),
      sp4: parsePositivePlainDecimal(cell(r, sp4Col), `Horn Konclude ${name} 4T`),
      kon4: parsePositivePlainDecimal(cell(r, kon4Col), `Horn Konclude ${name} Konclude 4T`),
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
    return [
      parsePositivePlainDecimal(cell(row, elkClsCol), `EL 8T ${label} Sparkles`),
      parsePositivePlainDecimal(cell(row, elkPeerCol), `EL 8T ${label} ELK`),
    ];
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
      parsePositivePlainDecimal(cell(row8, refKonCol), `EL ref ${ontology} Konclude`),
      parsePositivePlainDecimal(cell(row1, refWhelkCol), `EL ref ${ontology} Whelk`),
      parsePositivePlainDecimal(cell(row1, refHermitCol), `EL ref ${ontology} HermiT`),
    ];
  };

  const [goSpMs, goElkMs] = elkRow8T(/GO 2026/i, "GO");
  const [goKonSec, goWhelkSec, goHermitSec] = refGoRowPair("GO");

  const [chebiSpMs, chebiElkMs] = elkRow8T(/ChEBI lite/i, "ChEBI lite");
  const [chebiKonSec, chebiWhelkSec, chebiHermitSec] = refGoRowPair("ChEBI lite");

  const [ore868SpMs, ore868ElkMs] = elkRow8T(/ore_ont_868/i, "ore_ont_868");
  const refOre868 = requireRow(refOre, (r) => /ore_ont_868/.test(r[0] ?? ""), "ref ore_ont_868");
  const oreKon8Sec = parsePositivePlainDecimal(cell(refOre868, colIndex(refOre, /^Konclude 8$/)), "EL ref ore_ont_868 Konclude");
  const oreWhelkSec = parsePositivePlainDecimal(cell(refOre868, colIndex(refOre, /^Whelk$/)), "EL ref ore_ont_868 Whelk");
  const oreHermitSec = parsePositivePlainDecimal(cell(refOre868, colIndex(refOre, /^HermiT$/)), "EL ref ore_ont_868 HermiT");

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
        readonly sparkles_t1_status?: string;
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
    parsePositivePlainDecimal,
    fmtSec,
    "lower",
  );
  const loadDbpBars = engineBarsFromRow(bulkTable, loadDbpRow, THREE_ENGINES, parsePositivePlainDecimal, fmtSec, "lower");

  const watdivTables = readDocTables(docsDir, "benchmarks/watdiv/RESULTS.md");
  const watdivCat = requireTable(watdivTables, (t) => t.headers[0] === "category", "watdiv category");
  const watdivAllRow = requireRow(watdivCat, (r) => /all templates/i.test(r[0] ?? ""), "watdiv all templates");
  const watdivBars = engineBarsFromRow(watdivCat, watdivAllRow, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");

  const synthTables = readDocTables(docsDir, "benchmarks/synthetic/RESULTS.md");
  const synth10m = requireTable(synthTables, (t) => /10\.5M triples/i.test(t.heading), "synthetic 10.5M");
  const synthTputRow = requireRow(synth10m, (r) => /throughput/i.test(r[0] ?? ""), "synthetic 10.5M throughput");
  const synthTputBars = engineBarsFromRow(synth10m, synthTputRow, FIVE_ENGINES, parseLeadingNumber, fmtQps, "higher");

  const reasonTables = readDocTables(docsDir, "benchmarks/reasoning/RESULTS.md");
  const lubmTable = requireTable(reasonTables, (t) => /LUBM\(100\)/i.test(t.heading), "LUBM(100)");
  const lubmQ2Row = requireRow(lubmTable, (r) => r[0] === "q2", "LUBM q2");
  const lubmQ2Bars = engineBarsFromRow(lubmTable, lubmQ2Row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");

  const nemoTable = requireTable(reasonTables, (t) => /against nemo/i.test(t.heading), "Against Nemo");
  const nemoProfileCol = colIndex(nemoTable, /^Profile$/i);
  const nemoLubm100 = requireRow(
    nemoTable,
    (r) => r[0] === "LUBM(100)" && /owl-rl/i.test(r[nemoProfileCol] ?? ""),
    "Nemo LUBM(100) owl-rl",
  );
  const nemoVal = parsePositivePlainDecimal(cell(nemoLubm100, colIndex(nemoTable, /^Nemo$/)));
  const sp1Val = parsePositivePlainDecimal(cell(nemoLubm100, colIndex(nemoTable, /Sparkles, 1 thread/i)));
  const sp20Val = parsePositivePlainDecimal(cell(nemoLubm100, colIndex(nemoTable, /Sparkles, 20 threads/i)));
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
    parsePositivePlainDecimal,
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

  const nlTables = readDocTables(docsDir, "benchmarks/natural-language/RESULTS.md");
  const nlPackTable = requireTable(
    nlTables,
    (t) => t.headers.includes("8-pack strict") && t.headers.includes("6-pack strict"),
    "Overview Ask 8-pack",
  );
  const nlPackStrictCol = colIndex(nlPackTable, /^8-pack strict$/i);
  const nlOverviewBars: BenchmarkBar[] = sortBars(
    nlPackTable.rows
      .filter((r) => !isMissingCell(cell(r, nlPackStrictCol)) && !/\(7 packs\)/i.test(cell(r, nlPackStrictCol)))
      .map((r) => {
        const model = cell(r, 0);
        const frac = parseFraction(cell(r, nlPackStrictCol));
        return {
          label: model,
          value: frac.pct,
          display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
        };
      }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const nlGraphRagTable = requireTable(
    nlTables,
    (t) => t.headers.includes("Order agreement") && t.headers.includes("Median fine latency"),
    "Overview Multi-model GraphRAG",
  );
  const nlGrBm25Col = colIndex(nlGraphRagTable, /^vs BM25/i);
  const nlGrJudgeCol = colIndex(nlGraphRagTable, /^Judge model$/i);
  const nlGrOverviewBars: BenchmarkBar[] = nlGraphRagTable.rows.map((r) => {
    const model = cell(r, 0);
    const judge = cell(r, nlGrJudgeCol);
    const [c, d, e, dir] = parseFourCriteria(cell(r, nlGrBm25Col));
    const meanPct = ((c + d + e + dir) / 4) * 100;
    return {
      label: model,
      note: `judge: ${judge}`,
      value: meanPct,
      display: `${fmtPct(meanPct)} (${Math.round(c * 100)}/${Math.round(d * 100)}/${Math.round(e * 100)}/${Math.round(dir * 100)})`,
    };
  });
  const nlGrOverviewMin = Math.min(...nlGrOverviewBars.map((b) => b.value));
  const nlGrOverviewMax = Math.max(...nlGrOverviewBars.map((b) => b.value));

  const writesTables = readDocTables(docsDir, "benchmarks/writes/RESULTS.md");
  const gcTputTable = requireTable(
    writesTables,
    (t) => /50,000 changes, transactions\/s/i.test(t.headers[0] ?? ""),
    "Overview group commit",
  );
  const gc16Row = requireRow(gcTputTable, (r) => /Sixteen writers/i.test(r[0] ?? ""), "Overview 16 writers");
  const gc4Row = requireRow(gcTputTable, (r) => /Four writers/i.test(r[0] ?? ""), "Overview 4 writers");
  const gc10mOrdCol = colIndex(gcTputTable, /10\.5M ordinary/i);
  const gc10mGrpCol = colIndex(gcTputTable, /10\.5M group commit/i);
  const ovGc16Grp = parseLeadingNumber(cell(gc16Row, gc10mGrpCol));
  const ovGc16Ord = parseLeadingNumber(cell(gc16Row, gc10mOrdCol));
  const ovGc4Grp = parseLeadingNumber(cell(gc4Row, gc10mGrpCol));
  const ovGc4Ord = parseLeadingNumber(cell(gc4Row, gc10mOrdCol));

  const bsbmTables = readDocTables(docsDir, "benchmarks/bsbm/RESULTS.md");
  const bsbmBiTable = requireTable(bsbmTables, (t) => /BSBM BI/i.test(t.heading) && /Template/i.test(t.headers[0] ?? ""), "Overview BSBM BI");
  const bsbmBiQ1Bars = engineBarsFromRow(
    bsbmBiTable,
    requireRow(bsbmBiTable, (r) => r[0] === "q1", "Overview BSBM BI q1"),
    FIVE_ENGINES,
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );

  const sp2bTables = readDocTables(docsDir, "benchmarks/sp2bench/RESULTS.md");
  const sp2bTable = requireTable(sp2bTables, (t) => /SP²Bench on Forge/i.test(t.heading), "Overview SP2Bench");
  const sp2bQ2Bars = engineBarsFromRow(
    sp2bTable,
    requireRow(sp2bTable, (r) => r[0] === "q2", "Overview SP2Bench q2"),
    FIVE_ENGINES,
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );

  const ftTables = readDocTables(docsDir, "benchmarks/full-text/RESULTS.md");
  const ftTable = requireTable(ftTables, (t) => t.headers[0] === "query", "Overview full-text");
  const ftRare10mBars = engineBarsFromRow(
    ftTable,
    requireRow(ftTable, (r) => r[0] === "rare-top10", "Overview rare-top10"),
    [
      { label: "Sparkles", col: /^sparkles 10\.5M$/i, highlight: true },
      { label: "QLever", col: /^qlever 10\.5M$/i },
      { label: "Fuseki (Lucene)", col: /^jena-fuseki 10\.5M$/i },
    ],
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );

  const vecTables = readDocTables(docsDir, "benchmarks/vector/RESULTS.md");
  const vecTable = requireTable(vecTables, (t) => t.headers[0] === "Search", "Overview vector");
  const vecP50Col = colIndex(vecTable, /^p50/i);
  const vecRecallCol = colIndex(vecTable, /Recall@10/i);
  const vecExactMs = parsePositivePlainDecimal(cell(requireRow(vecTable, (r) => /^Exact$/i.test(r[0] ?? ""), "Overview vector exact"), vecP50Col));
  const vecEf64Row = requireRow(vecTable, (r) => /ef=64\b/.test(r[0] ?? ""), "Overview vector ef=64");
  const vecEf64Ms = parsePositivePlainDecimal(cell(vecEf64Row, vecP50Col));
  const vecEf64Recall = parseLeadingNumber(cell(vecEf64Row, vecRecallCol)) * 100;
  const vecEf32Ms = parsePositivePlainDecimal(cell(requireRow(vecTable, (r) => /ef=32\b/.test(r[0] ?? ""), "Overview vector ef=32"), vecP50Col));

  const spatialTables = readDocTables(docsDir, "benchmarks/spatial/RESULTS.md");
  const spatialTable = requireTable(spatialTables, (t) => t.headers[0] === "query", "Overview spatial");
  const spatialKnnRow = requireRow(spatialTable, (r) => r[0] === "geo-q7-knn", "Overview geo-q7-knn");
  const spatialKnnWith = parsePositivePlainDecimal(cell(spatialKnnRow, colIndex(spatialTable, /with the index/i)));
  const spatialKnnWithout = parsePositivePlainDecimal(cell(spatialKnnRow, colIndex(spatialTable, /^without/i)));
  const spatialKnnRewritesOff = parsePositivePlainDecimal(cell(spatialKnnRow, colIndex(spatialTable, /rewrites off/i)));
  const spatialKnnSpeedup = cell(spatialKnnRow, colIndex(spatialTable, /^speedup$/i));

  const bindTables = readDocTables(docsDir, "benchmarks/bindings/RESULTS.md");
  const bindPyTable = requireTable(bindTables, (t) => /^Python$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "Overview Python bindings");
  const bindPy2HopBars = engineBarsFromRow(
    bindPyTable,
    requireRow(bindPyTable, (r) => /^two-hop-count$/i.test(r[0] ?? ""), "Overview Py two-hop-count"),
    [
      { label: "sparkles (native)", col: /^sparkles$/i, highlight: true },
      { label: "rdflib + Sparkles", col: /rdflib on Sparkles/i, highlight: true },
      { label: "pyoxigraph", col: /^pyoxigraph$/i },
      { label: "rdflib Memory", col: /rdflib Memory/i },
    ],
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );

  return {
    eyebrow: "Published results",
    heading: "Performance highlights",
    summary: "Compare query latency, loading time, reasoning, search, writes and natural-language answering on the same workload within each chart.",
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
          {
            id: "overview-bsbm-bi",
            title: "BSBM BI q1 · 10M triples",
            subtitle: "Lower is better · log scale · pooled median ms",
            direction: "lower",
            scale: "log",
            headline: bsbmBiQ1Bars.find((b) => b.highlight)!.display,
            badge: peerBadge(bsbmBiQ1Bars, "lower", { includeSecond: true }),
            bars: bsbmBiQ1Bars,
            href: "/benchmarks/bsbm/",
            hrefLabel: "BSBM report",
            methodHref: "/benchmarks/bsbm/#workload-method",
          },
          {
            id: "overview-sp2b-q2",
            title: "SP²Bench q2 · 10M triples",
            subtitle: "Lower is better · log scale · large OPTIONAL join",
            direction: "lower",
            scale: "log",
            headline: sp2bQ2Bars.find((b) => b.highlight)!.display,
            badge: peerBadge(sp2bQ2Bars, "lower", { includeSecond: true }),
            bars: sp2bQ2Bars,
            href: "/benchmarks/sp2bench/",
            hrefLabel: "SP²Bench report",
            methodHref: "/benchmarks/sp2bench/#workload-method",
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
        label: "Throughput, Writes & Memory",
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
            id: "overview-writes-gc",
            title: "Durable group commit · 16 writers, 10.5M",
            subtitle: "Higher is better · synchronized transactions/s",
            direction: "higher",
            headline: `${fmtNum(ovGc16Grp, 0)} tx/s`,
            badge: `${fmtRatio(speedupRatio(ovGc16Grp, ovGc16Ord, "higher"))} vs ordinary`,
            bars: [
              { label: "16 writers (grouped)", value: ovGc16Grp, display: `${fmtNum(ovGc16Grp, 0)} tx/s`, highlight: true },
              { label: "4 writers (grouped)", value: ovGc4Grp, display: `${fmtNum(ovGc4Grp, 0)} tx/s`, highlight: true },
              { label: "4 writers (ordinary)", value: ovGc4Ord, display: `${fmtNum(ovGc4Ord, 0)} tx/s` },
              { label: "16 writers (ordinary)", value: ovGc16Ord, display: `${fmtNum(ovGc16Ord, 0)} tx/s` },
            ],
            href: "/benchmarks/writes/",
            hrefLabel: "Writes report",
            methodHref: "/benchmarks/writes/#workload-method",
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
          {
            id: "overview-bindings-py",
            title: "Python bindings · two-hop-count",
            subtitle: "Lower is better · log scale · median ms",
            direction: "lower",
            scale: "log",
            headline: bindPy2HopBars.find((b) => b.highlight)!.display,
            badge: peerBadge(bindPy2HopBars, "lower", { includeSecond: true }),
            bars: bindPy2HopBars,
            href: "/benchmarks/bindings/",
            hrefLabel: "Bindings report",
            methodHref: "/benchmarks/bindings/#workload-method",
          },
        ],
      },
      {
        label: "Natural Language & Search",
        charts: [
          {
            id: "overview-ask-8pack",
            title: "Ask on 8 domain RDF packs (245 answerable)",
            subtitle: "Higher is better · strict accuracy (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: nlOverviewBars[0]!.display,
            badge: nlOverviewBars[0]!.label,
            bars: nlOverviewBars,
            caption: "Dec 24 multi-model sweep across all 8 packs; Gemini 4 Helium (7 packs) and Neon (6 packs) appear in the full report.",
            href: "/benchmarks/natural-language/",
            hrefLabel: "Natural language report",
            methodHref: "/benchmarks/natural-language/#workload-method",
          },
          {
            id: "overview-graphrag-bm25",
            title: "GraphRAG fine vs BM25 · 4-criterion mean win rate",
            subtitle: "Higher is better · Comprehensiveness / Diversity / Empowerment / Directness",
            direction: "higher",
            maxValue: 100,
            headline: `${nlGrOverviewMin.toFixed(1)}–${nlGrOverviewMax.toFixed(1)}%`,
            bars: nlGrOverviewBars,
            caption: "Dec 25 multi-model GraphRAG sweep on the demo organisation graph; each row uses a different judge model, so win rates are not ranked across rows.",
            href: "/benchmarks/natural-language/",
            hrefLabel: "Natural language report",
            methodHref: "/benchmarks/natural-language/#workload-method",
          },
          {
            id: "overview-ft-rare",
            title: "Full-text rare-top10 · 10.5M triples",
            subtitle: "Lower is better · Tantivy text:query vs peers",
            direction: "lower",
            headline: ftRare10mBars.find((b) => b.highlight)!.display,
            badge: peerBadge(ftRare10mBars, "lower", { includeSecond: true }),
            bars: ftRare10mBars,
            href: "/benchmarks/full-text/",
            hrefLabel: "Full-text report",
            methodHref: "/benchmarks/full-text/#workload-method",
          },
          {
            id: "overview-vector-p50",
            title: "Vector search · HNSW vs exact (100k × 384-d)",
            subtitle: "Lower is better · p50 cosine top-10 latency",
            direction: "lower",
            headline: fmtMs(vecEf64Ms),
            badge: `${fmtRatio(speedupRatio(vecEf64Ms, vecExactMs, "lower"))} vs exact`,
            bars: [
              { label: "HNSW ef=64", value: vecEf64Ms, display: fmtMs(vecEf64Ms), highlight: true, note: `${vecEf64Recall.toFixed(2)}% recall` },
              { label: "HNSW ef=32", value: vecEf32Ms, display: fmtMs(vecEf32Ms), note: "99.94% recall" },
              { label: "Exact cosine", value: vecExactMs, display: fmtMs(vecExactMs) },
            ],
            href: "/benchmarks/vector/",
            hrefLabel: "Vector report",
            methodHref: "/benchmarks/vector/#workload-method",
          },
          {
            id: "overview-spatial-knn",
            title: "Spatial k-NN · 180k geometries",
            subtitle: "Lower is better · log scale · geo-q7-knn mean ms",
            direction: "lower",
            scale: "log",
            headline: fmtMs(spatialKnnWith),
            badge: `${spatialKnnSpeedup} speedup`,
            bars: [
              { label: "With spatial index", value: spatialKnnWith, display: fmtMs(spatialKnnWith), highlight: true },
              { label: "Rewrites off", value: spatialKnnRewritesOff, display: fmtMs(spatialKnnRewritesOff) },
              { label: "Without index", value: spatialKnnWithout, display: fmtMs(spatialKnnWithout) },
            ],
            href: "/benchmarks/spatial/",
            hrefLabel: "GeoSPARQL report",
            methodHref: "/benchmarks/spatial/#workload-method",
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
    const starBars = engineBarsFromRow(table, starRow, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
    const orderBars = engineBarsFromRow(table, orderRow, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
    const expBars = engineBarsFromRow(table, expRow, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");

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

  // Tab 3: Persistent Client (28 queries without curl) & Cold Starts
  const noCurlTable = requireTable(
    tables,
    (t) => /Request latency without client startup/i.test(t.heading) && t.headers.includes("10.5M (ms)"),
    "synthetic without client startup",
  );
  const nc1mCol = colIndex(noCurlTable, /^1\.05M/i);
  const nc10mCol = colIndex(noCurlTable, /^10\.5M/i);
  const ncSorted = sortBars(
    noCurlTable.rows.map((r) => {
      const q = cell(r, 0);
      const v1m = parsePositivePlainDecimal(cell(r, nc1mCol));
      const v10m = parsePositivePlainDecimal(cell(r, nc10mCol));
      return { label: q, detail: `1.05M: ${fmtMs(v1m)}`, value: v10m, display: fmtMs(v10m) };
    }),
    "lower",
  );
  const ncFastBars = ncSorted.slice(0, 14).map((b, i) => ({ ...b, highlight: i === 0 }));
  const ncHeavyBars = ncSorted.slice(14).map((b, i) => ({ ...b, highlight: i === 0 }));

  const coldFlureeTable = requireTable(
    tables,
    (t) => /Cold against Fluree at 1\.05M/i.test(t.heading) && /^Cold, ms$/i.test(t.headers[0] ?? ""),
    "synthetic cold vs Fluree",
  );
  const cfSpCol = colIndex(coldFlureeTable, /^Sparkles$/i);
  const cfFlCol = colIndex(coldFlureeTable, /^Fluree$/i);
  const coldFlureeBars: BenchmarkBar[] = sortBars(
    coldFlureeTable.rows.map((r) => {
      const q = cell(r, 0);
      const sp = parsePositivePlainDecimal(cell(r, cfSpCol));
      const fl = parsePositivePlainDecimal(cell(r, cfFlCol));
      const spd = fl / sp;
      return {
        label: q,
        detail: `Sparkles ${fmtMs(sp)} vs Fluree ${fmtMs(fl)}`,
        value: spd,
        display: `${fmtRatio(spd)} faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const coldOxTable = requireTable(
    tables,
    (t) => /Cold against Fluree/i.test(t.heading) && /Oxigraph 10\.5M/i.test(t.headers[3] ?? ""),
    "synthetic cold vs Oxigraph",
  );
  const coxOx10Col = colIndex(coldOxTable, /^Oxigraph 10\.5M$/i);
  const coxSp10Col = colIndex(coldOxTable, /^Sparkles 10\.5M$/i);
  const coldOxBars: BenchmarkBar[] = sortBars(
    coldOxTable.rows.map((r) => {
      const q = cell(r, 0);
      const ox = parsePositivePlainDecimal(cell(r, coxOx10Col));
      const sp = parsePositivePlainDecimal(cell(r, coxSp10Col));
      const spd = ox / sp;
      return {
        label: q,
        detail: `Sparkles ${fmtMs(sp)} vs Oxigraph ${fmtMs(ox)}`,
        value: spd,
        display: `${fmtRatio(spd)} faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const prewarmTable = requireTable(
    tables,
    (t) => /Cold, forge, median ms/i.test(t.headers[0] ?? ""),
    "synthetic cold prewarm",
  );
  const pwOff10Col = colIndex(prewarmTable, /^10\.5M off$/i);
  const pwOn10Col = colIndex(prewarmTable, /^10\.5M on$/i);
  const prewarmBars: BenchmarkBar[] = sortBars(
    prewarmTable.rows.map((r) => {
      const q = cell(r, 0);
      const off = parsePositivePlainDecimal(cell(r, pwOff10Col));
      const on = parsePositivePlainDecimal(cell(r, pwOn10Col));
      const spd = off / on;
      return {
        label: q,
        detail: `${fmtMs(off)} → ${fmtMs(on)}`,
        value: spd,
        display: `${fmtRatio(spd)} faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Tab 4: Eager-against-cursor matrix, sub-0.3 ms gate & Atlas external sort
  const matrixTable = requireTable(
    tables,
    (t) => /Eager-against-cursor matrix/i.test(t.heading) && t.headers.includes("10.5M, 12 threads"),
    "synthetic eager-against-cursor matrix",
  );
  const matGeoRow = requireRow(matrixTable, (r) => /geometric mean/i.test(r[0] ?? ""), "matrix geometric mean");
  const matrixGeoBars: BenchmarkBar[] = sortBars(
    [
      { label: "10.5M · 1 thread", value: parseLeadingNumber(cell(matGeoRow, 8)), display: `${parseLeadingNumber(cell(matGeoRow, 8)).toFixed(2)}×` },
      { label: "1.05M · 1 thread", value: parseLeadingNumber(cell(matGeoRow, 4)), display: `${parseLeadingNumber(cell(matGeoRow, 4)).toFixed(2)}×` },
      { label: "10.5M · 12 threads", value: parseLeadingNumber(cell(matGeoRow, 6)), display: `${parseLeadingNumber(cell(matGeoRow, 6)).toFixed(2)}×` },
      { label: "1.05M · 12 threads", value: parseLeadingNumber(cell(matGeoRow, 2)), display: `${parseLeadingNumber(cell(matGeoRow, 2)).toFixed(2)}×` },
    ],
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const sub300Table = requireTable(
    tables,
    (t) => /sub-0\.3 ms latency gate/i.test(t.heading) && t.headers.includes("Tip / base"),
    "synthetic sub-0.3 ms gate",
  );
  const subBaseCol = colIndex(sub300Table, /^Base \(ms\)$/i);
  const subRatioCol = colIndex(sub300Table, /^Tip \/ base$/i);
  const subAddedCol = colIndex(sub300Table, /^Added \(µs\)$/i);
  const sub300Bars: BenchmarkBar[] = sortBars(
    sub300Table.rows.map((r) => {
      const q = cell(r, 0);
      const ratio = parseLeadingNumber(cell(r, subRatioCol));
      return {
        label: q,
        detail: `base ${cell(r, subBaseCol)} ms · delta ${cell(r, subAddedCol)} µs`,
        value: ratio,
        display: `${ratio.toFixed(4)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const atlasInsnTable = requireTable(
    tables,
    (t) => /Quiet atlas instruction counts/i.test(t.heading) && t.headers.includes("CPU-time B/A"),
    "synthetic atlas instruction counts",
  );
  const aiModeCol = colIndex(atlasInsnTable, /^Mode$/i);
  const aiBaCol = colIndex(atlasInsnTable, /^B\/A$/i);
  const aiCpuCol = colIndex(atlasInsnTable, /^CPU-time B\/A$/i);
  const atlasSpillBars: BenchmarkBar[] = sortBars(
    atlasInsnTable.rows.map((r) => {
      const q = cell(r, 0);
      const mode = cell(r, aiModeCol);
      const ba = parseLeadingNumber(cell(r, aiBaCol));
      const cpuBa = parseLeadingNumber(cell(r, aiCpuCol));
      return {
        label: `${q} (${mode})`,
        detail: `CPU-time B/A: ${cpuBa.toFixed(3)}×`,
        value: ba,
        display: `${ba.toFixed(4)}× insn`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Synthetic suite",
    heading: "28-query suite across five engines, persistent client, cold starts and rewrite gates",
    summary: "Run the same lookups, joins and filters on two graph sizes, plus persistent-client latencies, cold starts and streaming/sub-0.3 ms gates.",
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
      {
        label: "Persistent & Cold Starts",
        charts: [
          {
            id: "synth-nocurl-fast",
            title: "Persistent-client latency · 14 fastest queries (10.5M, no curl)",
            subtitle: "Lower is better · log scale · pooled median of 40 HTTP TSV requests",
            direction: "lower",
            scale: "log",
            headline: ncFastBars[0]!.display,
            badge: "sub-ms lookups & counts",
            bars: ncFastBars,
          },
          {
            id: "synth-nocurl-heavy",
            title: "Persistent-client latency · 14 analytical queries (10.5M, no curl)",
            subtitle: "Lower is better · log scale · pooled median of 40 HTTP TSV requests",
            direction: "lower",
            scale: "log",
            headline: ncHeavyBars[0]!.display,
            badge: ncHeavyBars[0]!.label,
            bars: ncHeavyBars,
          },
          {
            id: "synth-cold-fluree",
            title: "Cold first-request speedup vs Fluree (1.05M, 8 queries)",
            subtitle: "Higher is better · median ratio immediately after readiness",
            direction: "higher",
            headline: coldFlureeBars[0]!.display,
            badge: coldFlureeBars[0]!.label,
            bars: coldFlureeBars,
          },
          {
            id: "synth-cold-oxigraph",
            title: "Cold first-request speedup vs Oxigraph (10.5M, 5 queries)",
            subtitle: "Higher is better · log scale · median of 10 cold restarts",
            direction: "higher",
            scale: "log",
            headline: coldOxBars[0]!.display,
            badge: coldOxBars[0]!.label,
            bars: coldOxBars,
          },
          {
            id: "synth-cold-prewarm",
            title: "serve --prewarm speedup · cold starts (10.5M, Forge)",
            subtitle: "Higher is better · off / on cold median ratio",
            direction: "higher",
            headline: prewarmBars[0]!.display,
            badge: prewarmBars[0]!.label,
            bars: prewarmBars,
          },
        ],
      },
      {
        label: "Streaming Matrix & Gates",
        charts: [
          {
            id: "synth-matrix-geomean",
            title: "Eager-against-cursor matrix · 31-query geometric mean",
            subtitle: "Lower is better · streaming / eager wall-time ratio (< 1 streaming faster)",
            direction: "lower",
            headline: matrixGeoBars[0]!.display,
            badge: "10.5M · 1 thread",
            bars: matrixGeoBars,
            caption: "Server execution ratios sit at 0.94–1.02×; 12T ratios include ~0.3 ms response-hand-off overhead on sub-ms queries.",
          },
          {
            id: "synth-sub300us-gate",
            title: "Position-corrected sub-0.3 ms latency gate (Forge, 1T)",
            subtitle: "Lower is better · tip / base ratio across all 10 short queries",
            direction: "lower",
            headline: "10 / 10 pass",
            badge: "all within 2% / 0.5 µs gate",
            bars: sub300Bars,
          },
          {
            id: "synth-atlas-spill",
            title: "Quiet Atlas 2 MiB spilled sort & knows-reach instructions",
            subtitle: "Lower is better · B / A instruction ratio (55cfccef0 vs b6365e2e8)",
            direction: "lower",
            headline: atlasSpillBars[0]!.display,
            badge: "30.1% fewer on knows-reach",
            bars: atlasSpillBars,
          },
        ],
      },
    ],
    footnote: "Comparative 5-engine HTTP times include ~3.5 ms curl startup; persistent-client and gate tabs isolate server and protocol costs.",
  };
}

function buildWatdivCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/watdiv/RESULTS.md");
  const tplTable = requireTable(tables, (t) => t.headers[0] === "template" && t.headers[2] === "sparkles (ms)", "WatDiv 20 templates");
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
    const bars = engineBarsFromRow(catTable, row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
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

  const makeTplGroup = (id: string, prefix: string, title: string, desc: string): BenchmarkChart => {
    const rows = tplTable.rows.filter((r) => (r[0] ?? "").startsWith(prefix));
    const bars: BenchmarkBar[] = sortBars(
      rows.map((row) => {
        const tpl = cell(row, 0);
        const engineBars = engineBarsFromRow(tplTable, row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
        const sp = engineBars.find((b) => b.highlight)!;
        const bestPeer = engineBars.find((b) => !b.highlight && !b.missing)!;
        return {
          label: tpl,
          detail: `next: ${bestPeer.label} ${bestPeer.display}`,
          value: sp.value,
          display: sp.display,
        };
      }),
      "lower",
    ).map((b, i) => ({ ...b, highlight: i === 0 }));
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${desc}`,
      direction: "lower",
      scale,
      headline: bars[0]!.display,
      badge: `${bars[0]!.label} fastest`,
      bars,
    };
  };

  const makeTplEngines = (id: string, tpl: string, title: string, desc: string): BenchmarkChart => {
    const row = requireRow(tplTable, (r) => r[0] === tpl, `WatDiv ${tpl}`);
    const bars = engineBarsFromRow(tplTable, row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${desc}`,
      direction: "lower",
      scale,
      headline: sp.display,
      badge: peerBadge(bars, "lower"),
      bars,
    };
  };

  return {
    eyebrow: "WatDiv scale 100",
    heading: "All 5 category geometric means and 20-template breakdown",
    summary: "WatDiv varies how query patterns connect across linear, star, snowflake and complex shapes. Each of the 20 templates has equal weight.",
    tabs: [
      {
        label: "Category Geomeans (5)",
        charts: [
          makeCat("watdiv-all", /all templates/i, "All 20 templates (geomean)", "Lower is better · 88 instances", true),
          makeCat("watdiv-linear", /linear/i, "Linear templates (L1–L5)", "Lower is better · 5 templates"),
          makeCat("watdiv-star", /star/i, "Star templates (S1–S7)", "Lower is better · 7 templates"),
          makeCat("watdiv-snowflake", /snowflake/i, "Snowflake templates (F1–F5)", "Lower is better · 5 templates"),
          makeCat("watdiv-complex", /complex/i, "Complex templates (C1–C3)", "Lower is better · multi-join + C3 420k rows"),
        ],
      },
      {
        label: "All 20 Templates",
        charts: [
          makeTplGroup("watdiv-tpl-linear", "L", "Linear templates L1–L5 (Sparkles mean)", "5 instances each · paired rerun confirmed L1 & L3"),
          makeTplGroup("watdiv-tpl-star", "S", "Star templates S1–S7 (Sparkles mean)", "5 instances each · paired rerun confirmed S7"),
          makeTplGroup("watdiv-tpl-snowflake", "F", "Snowflake templates F1–F5 (Sparkles mean)", "5 instances each"),
          makeTplEngines("watdiv-tpl-c1", "C1", "Complex template C1 · 5 engines", "1 instance · multi-pattern join"),
          makeTplEngines("watdiv-tpl-c2", "C2", "Complex template C2 · 5 engines", "1 instance · deep chain + optional"),
          makeTplEngines("watdiv-tpl-c3", "C3", "Complex template C3 · 5 engines (420k rows)", "1 instance · full HTTP TSV response"),
        ],
      },
    ],
    footnote: "All five engines agreed on all 88 answers, including duplicate rows. A paired Forge rerun confirmed Sparkles ahead on L1, L3 and S7.",
  };
}

function buildSp2benchCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/sp2bench/RESULTS.md");
  const forgeTable = requireTable(tables, (t) => /SP²Bench on Forge/i.test(t.heading), "SP2Bench on Forge");
  const wallyTable = requireTable(tables, (t) => /Separate Wally memory profile/i.test(t.heading), "SP2Bench on Wally");

  const makeQ = (
    table: ParsedTable,
    id: string,
    q: string,
    title: string,
    desc: string,
    isCaution = false,
  ): BenchmarkChart => {
    const row = requireRow(table, (r) => r[0] === q, `sp2b ${q}`);
    const bars = engineBarsFromRow(table, row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower") ?? "Only engine completing";
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${desc}`,
      direction: "lower",
      scale,
      headline: sp.display,
      badge,
      ...(isCaution ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  return {
    eyebrow: "SP²Bench · 10M triples",
    heading: "All 17 SP²Bench queries on Forge and separate 24 GiB Wally profile",
    summary: "Bibliographic queries test OPTIONAL blocks, filters, unions, duplicates and multi-gigabyte join outputs under a 600 s budget.",
    tabs: [
      {
        label: "Hard & Large Queries (8)",
        charts: [
          makeQ(forgeTable, "sp2b-q2", "q2", "q2 · large OPTIONAL join", "full TSV response"),
          makeQ(forgeTable, "sp2b-q4", "q4", "q4 · 41M-row self-join (1.82 GiB TSV)", "4 GiB response cap · peers timeout/error"),
          makeQ(forgeTable, "sp2b-q5a", "q5a", "q5a · co-author string filter", "385k rows · all 4 peers timeout"),
          makeQ(forgeTable, "sp2b-q5b", "q5b", "q5b · co-author join", "full TSV response"),
          makeQ(forgeTable, "sp2b-q6", "q6", "q6 · negation via OPTIONAL+!BOUND", "906k rows · QLever wrong answer"),
          makeQ(forgeTable, "sp2b-q7", "q7", "q7 · double negation", "Fuseki & Oxigraph timeout"),
          makeQ(forgeTable, "sp2b-q9", "q9", "q9 · schema-free UNION", "full TSV response"),
          makeQ(forgeTable, "sp2b-q11", "q11", "q11 · ordered slice with OFFSET", "paired QLever recheck"),
        ],
      },
      {
        label: "Filters, Unions & ASK (9)",
        charts: [
          makeQ(forgeTable, "sp2b-q1", "q1", "q1 · journal year lookup", "exact point lookup"),
          makeQ(forgeTable, "sp2b-q3a", "q3a", "q3a · articles with pages", "selective filter"),
          makeQ(forgeTable, "sp2b-q3b", "q3b", "q3b · articles with month", "selective filter"),
          makeQ(forgeTable, "sp2b-q3c", "q3c", "q3c · articles with isbn", "empty-result filter"),
          makeQ(forgeTable, "sp2b-q8", "q8", "q8 · Erdos-style co-author UNION", "QLever exceeds 8 GiB budget"),
          makeQ(forgeTable, "sp2b-q10", "q10", "q10 · Paul Erdos mentions", "reverse subject/object lookup"),
          makeQ(forgeTable, "sp2b-q12a", "q12a", "q12a · ASK article & proceedings author names (paired)", "JSON ASK response"),
          makeQ(forgeTable, "sp2b-q12b", "q12b", "q12b · ASK Erdős coauthor graph (tie)", "within 10% of Oxigraph", true),
          makeQ(forgeTable, "sp2b-q12c", "q12c", "q12c · ASK specific person", "JSON ASK response"),
        ],
      },
      {
        label: "Wally 24 GiB Profile (4)",
        charts: [
          makeQ(wallyTable, "sp2b-wally-q4", "q4", "Wally q4 · 24 GiB cap", "separate host · peers timeout/OOM/wrong"),
          makeQ(wallyTable, "sp2b-wally-q6", "q6", "Wally q6 · 24 GiB cap", "separate host · oracle-verified"),
          makeQ(wallyTable, "sp2b-wally-q8", "q8", "Wally q8 · 24 GiB cap", "separate host · QLever wrong answer"),
          makeQ(wallyTable, "sp2b-wally-q12b", "q12b", "Wally q12b · 24 GiB cap", "separate host · within 10% of Oxigraph", true),
        ],
      },
    ],
    footnote: "Forge used a 12 GiB cap (4 GiB response cap on q4). The Wally 24 GiB tab isolates the four Forge failure queries without cross-host speedups.",
  };
}

function buildDbpediaCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/dbpedia/RESULTS.md");
  const loadingTables = readDocTables(docsDir, "benchmarks/loading/RESULTS.md");

  const bulkTable = requireTable(loadingTables, (t) => /bulk loading/i.test(t.heading), "loading bulk");
  const dbpLoadRow = requireRow(bulkTable, (r) => /^DBpedia, 1\.24B lines, time/i.test(r[0] ?? ""), "DBpedia 1.24B load");
  const dbpRssRow = requireRow(bulkTable, (r) => /^DBpedia, peak RSS/i.test(r[0] ?? ""), "DBpedia 1.24B load RSS");
  const dbpLoadBars = engineBarsFromRow(bulkTable, dbpLoadRow, THREE_ENGINES, parsePositivePlainDecimal, fmtSec, "lower");
  const dbpLoadRssBars = engineBarsFromRow(bulkTable, dbpRssRow, THREE_ENGINES, parseLeadingNumber, fmtMiB, "lower");

  const fullWarm = requireTable(tables, (t) => /1\.24 billion/i.test(t.heading) && t.headers[0] === "query", "DBpedia 1.24B warm");
  const fullCold = requireTable(tables, (t) => /1\.24 billion/i.test(t.heading) && /query \(cold\)/i.test(t.headers[0] ?? ""), "DBpedia 1.24B cold");
  const efTputRow = requireRow(fullWarm, (r) => /entity-facts-1, 16 clients/i.test(r[0] ?? ""), "1.24B entity-facts-1 tput");
  const pbTputRow = requireRow(fullWarm, (r) => /place-births-1, 16 clients/i.test(r[0] ?? ""), "1.24B place-births-1 tput");
  const efTputBars = engineBarsFromRow(fullWarm, efTputRow, THREE_ENGINES, parseLeadingNumber, fmtQps, "higher");
  const pbTputBars = engineBarsFromRow(fullWarm, pbTputRow, THREE_ENGINES, parseLeadingNumber, fmtQps, "higher");

  const makeFullQ = (
    table: ParsedTable,
    id: string,
    q: string,
    title: string,
    subtitle: string,
    isCaution = false,
  ): BenchmarkChart => {
    const row = requireRow(table, (r) => r[0] === q, `DBpedia 1.24B ${q}`);
    const bars = engineBarsFromRow(table, row, THREE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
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
      ...(isCaution ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  // Numeric literals in vocabulary (7 rows)
  const numColTable = requireTable(
    tables,
    (t) => /Numeric literals in the vocabulary/i.test(t.heading) && t.headers[0] === "1.01B",
    "DBpedia numeric column",
  );
  const ncColdWith = colIndex(numColTable, /^cold, with/i);
  const ncColdWithout = colIndex(numColTable, /^cold, without/i);
  const ncWarmWith = colIndex(numColTable, /^warm, with/i);
  const ncWarmWithout = colIndex(numColTable, /^warm, without/i);
  const numColWarmBars: BenchmarkBar[] = sortBars(
    numColTable.rows.map((r) => {
      const q = cell(r, 0);
      const w = parsePositivePlainDecimal(cell(r, ncWarmWith));
      const wo = parsePositivePlainDecimal(cell(r, ncWarmWithout));
      const spd = wo / w;
      return { label: q, detail: `${fmtMs(wo)} → ${fmtMs(w)}`, value: spd, display: `${fmtRatio(spd)} faster` };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));
  const numColColdBars: BenchmarkBar[] = sortBars(
    numColTable.rows.map((r) => {
      const q = cell(r, 0);
      const w = parsePositivePlainDecimal(cell(r, ncColdWith));
      const wo = parsePositivePlainDecimal(cell(r, ncColdWithout));
      const spd = wo / w;
      return { label: q, detail: `${fmtMs(wo)} → ${fmtMs(w)}`, value: spd, display: `${fmtRatio(spd)} faster` };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const slice50mLoad = requireTable(tables, (t) => t.headers[0] === "load measurement", "DBpedia 50M load");
  const sliceLoadRow = requireRow(slice50mLoad, (r) => /Time in seconds/i.test(r[0] ?? ""), "50M load time");
  const sliceRssRow = requireRow(slice50mLoad, (r) => /Peak RSS in MiB/i.test(r[0] ?? ""), "50M load RSS");
  const sliceSizeRow = requireRow(slice50mLoad, (r) => /Index size in GiB/i.test(r[0] ?? ""), "50M index size");
  const sliceLoadCols = [
    { label: "Sparkles", col: /^Sparkles$/i, highlight: true },
    { label: "QLever", col: /^QLever$/i },
    { label: "Oxigraph", col: /^Oxigraph$/i },
    { label: "Fluree", col: /^Fluree$/i },
    { label: "TDB2", col: /^TDB2$/i },
  ] as const;
  const sliceLoadBars = engineBarsFromRow(slice50mLoad, sliceLoadRow, sliceLoadCols, parsePositivePlainDecimal, fmtSec, "lower");
  const sliceRssBars = engineBarsFromRow(slice50mLoad, sliceRssRow, sliceLoadCols, parseLeadingNumber, fmtMiB, "lower");
  const sliceSizeBars = engineBarsFromRow(
    slice50mLoad,
    sliceSizeRow,
    sliceLoadCols,
    parseLeadingNumber,
    (v) => `${fmtNum(v, 2)} GiB`,
    "lower",
  );

  const slice50mTput = requireTable(
    tables,
    (t) => /50M slice/i.test(t.heading) && /Sparkles \(q\/s\)/i.test(t.headers[1] ?? ""),
    "DBpedia 50M throughput",
  );
  const sliceEfTputBars = engineBarsFromRow(
    slice50mTput,
    requireRow(slice50mTput, (r) => r[0] === "entity-facts-1", "50M entity-facts-1 tput"),
    FIVE_ENGINES,
    parseLeadingNumber,
    fmtQps,
    "higher",
  );
  const slicePbTputBars = engineBarsFromRow(
    slice50mTput,
    requireRow(slice50mTput, (r) => r[0] === "place-births-1", "50M place-births-1 tput"),
    FIVE_ENGINES,
    parseLeadingNumber,
    fmtQps,
    "higher",
  );

  const sliceWarm = requireTable(tables, (t) => /50M slice/i.test(t.heading) && /Sparkles warm/i.test(t.headers[1] ?? ""), "DBpedia 50M warm");
  const sliceCold = requireTable(tables, (t) => /50M slice/i.test(t.heading) && /Sparkles cold/i.test(t.headers[1] ?? ""), "DBpedia 50M cold");
  const cc50mBars = engineBarsFromRow(sliceWarm, requireRow(sliceWarm, (r) => r[0] === "class-counts", "50M class-counts"), FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
  const top50mBars = engineBarsFromRow(
    sliceWarm,
    requireRow(sliceWarm, (r) => r[0] === "top-linked", "50M top-linked"),
    FIVE_ENGINES.filter((e) => e.label !== "Oxigraph"),
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );
  const births50mBars = engineBarsFromRow(
    sliceWarm,
    requireRow(sliceWarm, (r) => /^births-by-decade\b/.test(r[0] ?? ""), "50M births-by-decade"),
    FIVE_ENGINES,
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );
  const cc50mColdBars = engineBarsFromRow(sliceCold, requireRow(sliceCold, (r) => r[0] === "class-counts", "50M cold class-counts"), FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
  const top50mColdBars = engineBarsFromRow(
    sliceCold,
    requireRow(sliceCold, (r) => r[0] === "top-linked", "50M cold top-linked"),
    FIVE_ENGINES.filter((e) => e.label !== "Oxigraph"),
    parsePositivePlainDecimal,
    fmtMs,
    "lower",
  );

  return {
    eyebrow: "English DBpedia",
    heading: "Billion-triple warm/cold queries, numeric columns and 50M slice comparisons",
    summary: "Compare loading, RSS, warm and cold queries, throughput and numeric-column speedups on real-world Wikipedia RDF.",
    tabs: [
      {
        label: "1.24B Warm & Load",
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
            id: "dbp-full-load-rss",
            title: "Bulk load peak RSS · 1.24B lines",
            subtitle: "Lower is better · MiB under 14 GiB cap",
            direction: "lower",
            headline: dbpLoadRssBars[0]!.display,
            badge: peerBadge(dbpLoadRssBars, "lower", { includeSecond: true }),
            bars: dbpLoadRssBars,
          },
          makeFullQ(fullWarm, "dbp-full-top-linked", "top-linked", "top-linked warm latency", "Lower is better · 1.01B distinct triples"),
          makeFullQ(fullWarm, "dbp-full-abstract", "abstract-contains", "abstract-contains warm latency", "Lower is better · substring filter"),
          makeFullQ(fullWarm, "dbp-full-category-tree", "category-tree", "category-tree warm latency", "Lower is better · hierarchy traversal"),
          makeFullQ(fullWarm, "dbp-full-export-1m", "export-1m", "export-1m warm latency", "Lower is better · 1M-row TSV export"),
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
        label: "1.24B Cold & Numeric Column",
        charts: [
          makeFullQ(fullCold, "dbp-full-cold-top-linked", "top-linked", "top-linked cold latency", "Lower is better · post-eviction cold start"),
          makeFullQ(fullCold, "dbp-full-cold-class-counts", "class-counts", "class-counts cold latency", "Lower is better · post-eviction cold start"),
          makeFullQ(fullCold, "dbp-full-cold-abstract", "abstract-contains", "abstract-contains cold latency", "Lower is better · post-eviction cold start"),
          makeFullQ(fullCold, "dbp-full-cold-export-1m", "export-1m", "export-1m cold latency", "Lower is better · 1M-row cold export"),
          makeFullQ(fullCold, "dbp-full-cold-outlink2", "outlink-classes-2", "outlink-classes-2 cold (tradeoff)", "Lower is better · QLever leads cold by 1.3×", true),
          makeFullQ(fullCold, "dbp-full-cold-people", "people-no-birthdate", "people-no-birthdate cold (tie)", "Lower is better · within 10% of QLever"),
          {
            id: "dbp-numcol-warm",
            title: "Numeric column (vocab.num) warm speedup · 7 queries",
            subtitle: "Higher is better · 1.01B triples (20.7 MB on disk)",
            direction: "higher",
            headline: numColWarmBars[0]!.display,
            badge: numColWarmBars[0]!.label,
            bars: numColWarmBars,
          },
          {
            id: "dbp-numcol-cold",
            title: "Numeric column (vocab.num) cold speedup · 7 queries",
            subtitle: "Higher is better · 1.01B triples (10-round alternating medians)",
            direction: "higher",
            headline: numColColdBars[0]!.display,
            badge: numColColdBars[0]!.label,
            bars: numColColdBars,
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
            id: "dbp-50m-rss",
            title: "Bulk load peak RSS · 50M slice",
            subtitle: "Lower is better · MiB peak RAM",
            direction: "lower",
            headline: sliceRssBars[0]!.display,
            badge: peerBadge(sliceRssBars, "lower"),
            bars: sliceRssBars,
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
          {
            id: "dbp-50m-births",
            title: "births-by-decade warm latency (paired)",
            subtitle: "Lower is better · log scale · inline decimal & date arithmetic",
            direction: "lower",
            scale: "log",
            headline: births50mBars[0]!.display,
            badge: peerBadge(births50mBars, "lower"),
            bars: births50mBars,
          },
          {
            id: "dbp-50m-cold-cc",
            title: "class-counts cold latency · 50M slice",
            subtitle: "Lower is better · log scale · post-eviction median ms",
            direction: "lower",
            scale: "log",
            headline: cc50mColdBars[0]!.display,
            badge: peerBadge(cc50mColdBars, "lower"),
            bars: cc50mColdBars,
          },
          {
            id: "dbp-50m-cold-top",
            title: "top-linked cold latency (verified) · 50M slice",
            subtitle: "Lower is better · log scale · post-eviction median ms",
            direction: "lower",
            scale: "log",
            headline: top50mColdBars[0]!.display,
            badge: peerBadge(top50mColdBars, "lower"),
            bars: top50mColdBars,
          },
          {
            id: "dbp-50m-tput-ef",
            title: "entity-facts-1 throughput · 50M slice (16 clients)",
            subtitle: "Higher is better · queries/s (all 5 engines near curl cap)",
            direction: "higher",
            headline: sliceEfTputBars[0]!.display,
            badge: peerBadge(sliceEfTputBars, "higher"),
            bars: sliceEfTputBars,
          },
          {
            id: "dbp-50m-tput-pb",
            title: "place-births-1 throughput · 50M slice (16 clients)",
            subtitle: "Higher is better · queries/s (all 5 engines near curl cap)",
            direction: "higher",
            headline: slicePbTputBars[0]!.display,
            badge: peerBadge(slicePbTputBars, "higher"),
            bars: slicePbTputBars,
          },
        ],
      },
    ],
    footnote: "Two cold queries returned different counts. Fluree reached the 14 GiB cap during warm queries on 1.24B DBpedia after completing all 31 cold queries.",
  };
}

function buildBsbmCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/bsbm/RESULTS.md");
  const explore = requireTable(tables, (t) => /BSBM Explore/i.test(t.heading) && /Template/i.test(t.headers[0] ?? ""), "BSBM Explore");
  const exploreTput = requireTable(tables, (t) => /BSBM Explore/i.test(t.heading) && t.headers[0] === "Mix", "BSBM Explore driver throughput");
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
    const excludedPeers: string[] = [];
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
      if (excludeUnranked && raw.includes("†")) {
        excludedPeers.push(e.label);
        continue;
      }
      const value = parsePositivePlainDecimal(raw);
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
      ...(excludedPeers.length > 0 ? { caption: `Excludes unranked † answers from ${formatList(excludedPeers)}.` } : {}),
    };
  };

  const makeDriverQmph = (id: string, mix: string, clients: string, title: string): BenchmarkChart => {
    const row = requireRow(exploreTput, (r) => r[0] === mix && r[1] === clients, `BSBM ${mix} ${clients}c`);
    const bars: BenchmarkBar[] = [];
    for (const e of FIVE_ENGINES) {
      const raw = cell(row, colIndex(exploreTput, e.col));
      if (raw.includes("†")) continue;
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
      const val = parseLeadingNumber(raw);
      bars.push({
        label: e.label,
        value: val,
        display: `${fmtNum(val, 0)} QMpH`,
        ...(e.highlight ? { highlight: true } : {}),
      });
    }
    const sorted = sortBars(bars, "higher");
    const sp = sorted.find((b) => b.highlight)!;
    const scale = autoScale(sorted);
    const badge = peerBadge(sorted, "higher") ?? "Only ranked engine completing";
    return {
      id,
      title,
      subtitle: `Higher is better · ${scale === "log" ? "log scale · " : ""}500 measured mixes (${clients} client${clients === "1" ? "" : "s"})`,
      direction: "higher",
      scale,
      headline: sp.display,
      badge,
      bars: sorted,
      caption: "Fluree QMpH stays unranked (†) because its fixed q8, q11 and q12 answers disagree.",
    };
  };

  return {
    eyebrow: "BSBM · 10M triples",
    heading: "All 8 BI templates, 10 ranked Explore templates and QMpH driver throughput",
    summary: "The store simulation covers product searches, comparisons, business intelligence queries and multi-client driver throughput.",
    tabs: [
      {
        label: "Business Intelligence (8)",
        charts: [
          makeBsbm(bi, "bsbm-bi-q1", "q1", "BI q1 · top product types"),
          makeBsbm(bi, "bsbm-bi-q2", "q2", "BI q2 · product similarity (paired)", true),
          makeBsbm(bi, "bsbm-bi-q3", "q3", "BI q3 · review growth ratio (paired)", true),
          makeBsbm(bi, "bsbm-bi-q4", "q4", "BI q4 · feature price averages"),
          makeBsbm(bi, "bsbm-bi-q5", "q5", "BI q5 · review counts by country"),
          makeBsbm(bi, "bsbm-bi-q6", "q6", "BI q6 · reviewers above average"),
          makeBsbm(bi, "bsbm-bi-q7", "q7", "BI q7 · offer counts with country exclusions"),
          makeBsbm(bi, "bsbm-bi-q8", "q8", "BI q8 · vendor competitiveness", true),
        ],
      },
      {
        label: "Explore Queries (10)",
        charts: [
          makeBsbm(explore, "bsbm-ex-q1", "q1", "Explore q1 · products by feature"),
          makeBsbm(explore, "bsbm-ex-q2", "q2", "Explore q2 · product details"),
          makeBsbm(explore, "bsbm-ex-q3", "q3", "Explore q3 · products with optional feature"),
          makeBsbm(explore, "bsbm-ex-q4", "q4", "Explore q4 · feature UNION search"),
          makeBsbm(explore, "bsbm-ex-q5", "q5", "Explore q5 · similar products (paired)"),
          makeBsbm(explore, "bsbm-ex-q7", "q7", "Explore q7 · product offers & reviews (paired)"),
          makeBsbm(explore, "bsbm-ex-q8", "q8", "Explore q8 · recent product reviews (paired)", true),
          makeBsbm(explore, "bsbm-ex-q10", "q10", "Explore q10 · best offers"),
          makeBsbm(explore, "bsbm-ex-q11", "q11", "Explore q11 · offer details", true),
          makeBsbm(explore, "bsbm-ex-q12", "q12", "Explore q12 · CONSTRUCT offer export", true),
        ],
      },
      {
        label: "Explore Driver QMpH",
        charts: [
          makeDriverQmph("bsbm-qmph-std-1", "Standard QMpH", "1", "Standard mix · 1 client"),
          makeDriverQmph("bsbm-qmph-std-4", "Standard QMpH", "4", "Standard mix · 4 clients"),
          makeDriverQmph("bsbm-qmph-std-16", "Standard QMpH", "16", "Standard mix · 16 clients"),
          makeDriverQmph("bsbm-qmph-sel-1", "SELECT-only QMpH", "1", "SELECT-only mix · 1 client"),
          makeDriverQmph("bsbm-qmph-sel-4", "SELECT-only QMpH", "4", "SELECT-only mix · 4 clients"),
          makeDriverQmph("bsbm-qmph-sel-16", "SELECT-only QMpH", "16", "SELECT-only mix · 16 clients"),
        ],
      },
    ],
    footnote: "The charts exclude disputed answers marked † in the tables (q9 DESCRIBE is engine-dependent and unranked).",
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
    const nemo = parsePositivePlainDecimal(cell(row, colIndex(nemoTable, /^Nemo$/)));
    const sp1 = parsePositivePlainDecimal(cell(row, colIndex(nemoTable, /Sparkles, 1 thread/i)));
    const sp20 = parsePositivePlainDecimal(cell(row, colIndex(nemoTable, /Sparkles, 20 threads/i)));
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
    const spTotal = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Sparkles total/i)));
    const onTotal = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Ontop total/i)));
    const spMed = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Sparkles median/i)));
    const onMed = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Ontop median/i)));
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
    const bars = engineBarsFromRow(lubmTable, row, FIVE_ENGINES, parsePositivePlainDecimal, fmtMs, "lower");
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

  const makeQlMedian = (id: string, pattern: RegExp, title: string, caption: string): BenchmarkChart => {
    const row = requireRow(qlTable, (r) => pattern.test(r[0] ?? ""), `QL median ${title}`);
    const spMed = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Sparkles median/i)));
    const onMed = parsePositivePlainDecimal(cell(row, colIndex(qlTable, /^Ontop median/i)));
    const bars = sortBars(
      [
        { label: "Sparkles QL", value: spMed, display: fmtMs(spMed), highlight: true },
        { label: "Ontop 5.5.0", value: onMed, display: fmtMs(onMed) },
      ],
      "lower",
    );
    const scale = autoScale(bars);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}per-query cold median · quiet forge`,
      direction: "lower",
      scale,
      headline: fmtMs(spMed),
      badge: peerBadge(bars, "lower"),
      bars,
      caption,
    };
  };

  const makeNemoRss = (id: string, input: string, profile: string, title: string, hostNote: string): BenchmarkChart => {
    const row = requireRow(
      nemoTable,
      (r) => r[0] === input && r[nemoProfileCol]?.toLowerCase() === profile.toLowerCase(),
      `Nemo RSS ${input} ${profile}`,
    );
    const rssCell = cell(row, colIndex(nemoTable, /Peak RSS/i));
    const [nemoRss, spRss] = parseAllNumbers(rssCell);
    if (nemoRss === undefined || spRss === undefined) {
      throw new Error(`benchmark-charts: invalid Nemo peak RSS cell "${rssCell}"`);
    }
    const bars = sortBars(
      [
        { label: "Sparkles (20T)", value: spRss, display: fmtMiB(spRss), highlight: true },
        { label: "Nemo 0.10.1", value: nemoRss, display: fmtMiB(nemoRss), note: "1T" },
      ],
      "lower",
    );
    const isTradeoff = spRss > nemoRss * 1.1;
    return {
      id,
      title,
      subtitle: `Lower is better · peak RSS (MiB) · ${hostNote}`,
      direction: "lower",
      headline: fmtMiB(spRss),
      badge: peerBadge(bars, "lower"),
      ...(isTradeoff ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  // Query-time closure operators on OWL2Bench(1)
  const o2bOpsTable = requireTable(
    tables,
    (t) => /Query-time closure operators on OWL2Bench/i.test(t.heading),
    "OWL2Bench query-time closure operators",
  );
  const o2bOpsBars: BenchmarkBar[] = sortBars(
    o2bOpsTable.rows.map((r) => {
      const q = cell(r, 0);
      const sec = parsePositivePlainDecimal(cell(r, colIndex(o2bOpsTable, /^Operators$/i)));
      const rss = cell(r, colIndex(o2bOpsTable, /peak RSS/i));
      const rowsCnt = cell(r, colIndex(o2bOpsTable, /^Rows$/i));
      return {
        label: `OWL2Bench(1) ${q}`,
        detail: `${rss} peak RSS · ${rowsCnt} rows`,
        value: sec,
        display: fmtSec(sec),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Query-time reasoning latency (14 queries across modes)
  const qtimeTable = requireTable(
    tables,
    (t) => /Query-time reasoning latency/i.test(t.heading) && t.headers.includes("rdfs materialized"),
    "Query-time reasoning latency",
  );
  const qtRdfsMatCol = colIndex(qtimeTable, /^rdfs materialized$/i);
  const qtRdfsDemCol = colIndex(qtimeTable, /^rdfs demand$/i);
  const qtRdfsCacCol = colIndex(qtimeTable, /^rdfs demand, cached$/i);
  const qtRdfsReadCol = colIndex(qtimeTable, /^RDFS on read$/i);
  const qtRlMatCol = colIndex(qtimeTable, /^owl-rl materialized$/i);
  const qtRlDemCol = colIndex(qtimeTable, /^owl-rl demand$/i);

  const qtRdfsBars: BenchmarkBar[] = sortBars(
    qtimeTable.rows.map((r) => {
      const q = cell(r, 0);
      const cached = parsePositivePlainDecimal(cell(r, qtRdfsCacCol));
      const mat = parsePositivePlainDecimal(cell(r, qtRdfsMatCol));
      const dem = parsePositivePlainDecimal(cell(r, qtRdfsDemCol));
      const onRead = parsePositivePlainDecimal(cell(r, qtRdfsReadCol));
      return {
        label: q,
        detail: `mat ${fmtMs(mat)} · on-read ${fmtMs(onRead)} · uncached ${fmtMs(dem)}`,
        value: cached,
        display: fmtMs(cached),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const qtOwlRlBars: BenchmarkBar[] = sortBars(
    qtimeTable.rows.map((r) => {
      const q = cell(r, 0);
      const mat = parsePositivePlainDecimal(cell(r, qtRlMatCol));
      const dem = parsePositivePlainDecimal(cell(r, qtRlDemCol));
      return {
        label: q,
        detail: `on-demand ${fmtMs(dem)}`,
        value: mat,
        display: fmtMs(mat),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Reuse of tables across commits (14 queries)
  const reuseTable = requireTable(
    tables,
    (t) => /Reuse of tables across commits/i.test(t.heading) && t.headers.includes("unrelated, reuse"),
    "Reuse of tables across commits",
  );
  const ruUnrelCol = colIndex(reuseTable, /^unrelated, reuse$/i);
  const ruTablesCol = colIndex(reuseTable, /^tables read$/i);
  const ruRelCol = colIndex(reuseTable, /^relevant, reuse$/i);
  const reuseBars: BenchmarkBar[] = sortBars(
    reuseTable.rows.map((r) => {
      const q = cell(r, 0);
      const unrel = parsePositivePlainDecimal(cell(r, ruUnrelCol));
      const rel = parsePositivePlainDecimal(cell(r, ruRelCol));
      return {
        label: q,
        detail: `relevant commit ${fmtMs(rel)} · ${cell(r, ruTablesCol)} tables`,
        value: unrel,
        display: fmtMs(unrel),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Reasoner witnesses overhead (LUBM(10) rdfs)
  const witTable = requireTable(
    tables,
    (t) => /Reasoner witnesses/i.test(t.heading) && t.headers.includes("Without witnesses"),
    "Reasoner witnesses overhead",
  );
  const witWithoutCol = colIndex(witTable, /^Without witnesses$/i);
  const witWithCol = colIndex(witTable, /^With witnesses/i);
  const witRows = witTable.rows.filter((r) => !/Kept closure/i.test(r[0] ?? ""));
  const witKeptRow = requireRow(witTable, (r) => /Kept closure/i.test(r[0] ?? ""), "Witnesses kept closure");
  const witBars: BenchmarkBar[] = sortBars(
    witRows.map((r) => {
      const step = cell(r, 0);
      const withoutMs = parseTimeMs(cell(r, witWithoutCol));
      const withMs = parseTimeMs(cell(r, witWithCol));
      const mult = withMs / withoutMs;
      return {
        label: step,
        detail: `${cell(r, witWithoutCol)} → ${cell(r, witWithCol)}`,
        value: mult,
        display: `${fmtRatio(mult)} slower`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Directed closure second Forge comparison (d359588bd)
  const dcTables = tables.filter((t) => /Directed closure/i.test(t.heading) && t.headers.includes("Median B/A"));
  const dcTable = dcTables.at(-1)!;
  const dcShapeCol = colIndex(dcTable, /^Shape$/i);
  const dcACol = colIndex(dcTable, /^A in ms$/i);
  const dcBCol = colIndex(dcTable, /^B in ms$/i);
  const dcRatioCol = colIndex(dcTable, /^Median B\/A$/i);
  const dcBars: BenchmarkBar[] = sortBars(
    dcTable.rows.map((r) => {
      const label = `${cell(r, 0)}v ${cell(r, dcShapeCol)}`;
      const ratio = parseLeadingNumber(cell(r, dcRatioCol));
      return {
        label,
        detail: `${cell(r, dcACol)} → ${cell(r, dcBCol)} ms`,
        value: ratio,
        display: `${ratio.toFixed(4)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "OWL 2 RL & QL",
    heading: "OWL 2 RL materialization, peak RSS, OWL 2 QL rewriting, all 14 LUBM queries and demand reasoning",
    summary: "Compare forward-chaining RL closures and RAM against Nemo, QL rewriting against Ontop, all 14 LUBM(100) queries, incremental updates and demand reuse.",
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
          makeQlMedian("reas-ql-lubm-med", /^LUBM$/i, "LUBM · median query latency", "14/14 exact bag match"),
          makeQlMedian("reas-ql-npd-med", /^NPD/i, "NPD · median query latency", "26 exact bag-match queries"),
          makeQlMedian("reas-ql-o2b1-med", /^OWL2Bench\(1\)/i, "OWL2Bench(1) · median query latency", "9 agreeing queries (excl. q20)"),
          makeQlMedian("reas-ql-o2b5-med", /^OWL2Bench\(5\)/i, "OWL2Bench(5) · median query latency", "9 agreeing queries (excl. q20)"),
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
        label: "Peak RSS vs Nemo",
        charts: [
          makeNemoRss("reas-rss-lubm100-rl", "LUBM(100)", "owl-rl", "LUBM(100) OWL 2 RL · peak RSS", "quiet forge · Sparkles uses 27% less RAM"),
          makeNemoRss("reas-rss-lubm10-rl", "LUBM(10)", "owl-rl", "LUBM(10) OWL 2 RL · peak RSS (tradeoff)", "quiet forge"),
          makeNemoRss("reas-rss-o2b1-rl", "OWL2Bench(1)", "owl-rl", "OWL2Bench(1) OWL 2 RL · peak RSS (tradeoff)", "quiet forge"),
          makeNemoRss("reas-rss-o2b5-rl", "OWL2Bench(5)", "owl-rl", "OWL2Bench(5) OWL 2 RL · peak RSS (tradeoff)", "Atlas · 13 GiB cap"),
        ],
      },
      {
        label: "LUBM(100) Queries (14)",
        charts: [
          makeLubmQ("reas-lubm-q2", "q2", "LUBM q2 · triangle join (paired)"),
          makeLubmQ("reas-lubm-q6", "q6", "LUBM q6 · all students"),
          makeLubmQ("reas-lubm-q9", "q9", "LUBM q9 · advisor-course triangle"),
          makeLubmQ("reas-lubm-q14", "q14", "LUBM q14 · undergraduate students"),
          makeLubmQ("reas-lubm-q1", "q1", "LUBM q1 · course-taking grad students"),
          makeLubmQ("reas-lubm-q3", "q3", "LUBM q3 · publications by author"),
          makeLubmQ("reas-lubm-q4", "q4", "LUBM q4 · professors in department"),
          makeLubmQ("reas-lubm-q5", "q5", "LUBM q5 · department members"),
          makeLubmQ("reas-lubm-q7", "q7", "LUBM q7 · students & courses of professor"),
          makeLubmQ("reas-lubm-q8", "q8", "LUBM q8 · student-department email"),
          makeLubmQ("reas-lubm-q10", "q10", "LUBM q10 · students taking course"),
          makeLubmQ("reas-lubm-q11", "q11", "LUBM q11 · sub-organizations of university"),
          makeLubmQ("reas-lubm-q12", "q12", "LUBM q12 · department chairs"),
          makeLubmQ("reas-lubm-q13", "q13", "LUBM q13 · alumni of university"),
        ],
      },
      {
        label: "Incremental Updates",
        charts: [
          makeIncr("reas-incr-rl", "OWL 2 RL", "Incremental 1k-triple update · OWL 2 RL"),
          makeIncr("reas-incr-rdfs", "RDFS", "Incremental 1k-triple update · RDFS"),
        ],
      },
      {
        label: "Demand, Reuse & Witnesses",
        charts: [
          {
            id: "reas-owl2bench-ops",
            title: "Query-time closure operators · OWL2Bench(1) demand (Forge)",
            subtitle: "Lower is better · unmaterialized owl-rl demand (q7 cut 117.4 → 8.39 s)",
            direction: "lower",
            headline: o2bOpsBars[0]!.display,
            badge: "92.9% cut on q7",
            bars: o2bOpsBars,
          },
          {
            id: "reas-qtime-rdfs",
            title: "Query-time RDFS latency · 14 LUBM(10) queries (Forge, 12T)",
            subtitle: "Lower is better · log scale · rdfs demand cached (ms)",
            direction: "lower",
            scale: "log",
            headline: qtRdfsBars[0]!.display,
            badge: `${qtRdfsBars[0]!.label} fastest`,
            bars: qtRdfsBars,
          },
          {
            id: "reas-qtime-owlrl",
            title: "Materialized vs on-demand OWL 2 RL · 14 LUBM(10) queries (Forge)",
            subtitle: "Lower is better · log scale · materialized ms (demand ~2 s/query)",
            direction: "lower",
            scale: "log",
            headline: qtOwlRlBars[0]!.display,
            badge: `${qtOwlRlBars[0]!.label} fastest`,
            bars: qtOwlRlBars,
          },
          {
            id: "reas-table-reuse",
            title: "Table reuse across unrelated commits · 14 LUBM(10) queries (Atlas)",
            subtitle: "Lower is better · log scale · owl-rl demand ms after unrelated commit",
            direction: "lower",
            scale: "log",
            headline: reuseBars[0]!.display,
            badge: `${reuseBars[0]!.label} fastest`,
            bars: reuseBars,
          },
          {
            id: "reas-witnesses",
            title: "Reasoner witnesses overhead · LUBM(10) rdfs (bound 8)",
            subtitle: "Lower is better · log scale · slowdown multiplier with witnesses enabled",
            direction: "lower",
            scale: "log",
            headline: `${fmtRatio(witBars[0]!.value)}–${fmtRatio(witBars.at(-1)!.value)}`,
            badge: "Off by default",
            badgeTone: "caution",
            bars: witBars,
            caption: `Kept closure grows from ${cell(witKeptRow, witWithoutCol)} to ${cell(witKeptRow, witWithCol)} with bound-8 witnesses.`,
          },
          {
            id: "reas-directed-closure",
            title: "Directed closure verification · quiet Forge (d359588bd vs 0a5ce3938)",
            subtitle: "Lower is better · median B / A ratio (128 & 1,024 vertices)",
            direction: "lower",
            headline: dcBars[0]!.display,
            badge: "8.1% faster on 1,024v chain",
            bars: dcBars,
          },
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
      parsePositivePlainDecimal(cell(row, colIndex(elkTable, /^Classifier$/))),
      parsePositivePlainDecimal(cell(row, colIndex(elkTable, /^ELK$/))),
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

  const goRefBars = engineBarsFromRow(refGo, refGoRow, refCols5, parsePositivePlainDecimal, fmtSec, "lower");
  const chebiRefBars = engineBarsFromRow(refGo, refChebiRow, refCols5, parsePositivePlainDecimal, fmtSec, "lower");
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
    parsePositivePlainDecimal,
    fmtSec,
    "lower",
  );
  const oreMemBars = engineBarsFromRow(refOreMem, refOreMem868, refCols5, parseLeadingNumber, fmtMiB, "lower");

  const robotRow = requireRow(robotTable, (r) => /robot reason/i.test(r[0] ?? ""), "robot reason");
  const spReasonRow = requireRow(robotTable, (r) => /sparkles ontology reason$/i.test(r[0] ?? ""), "sparkles ontology reason");
  const spClassifyRow = requireRow(robotTable, (r) => /sparkles ontology classify/i.test(r[0] ?? ""), "sparkles ontology classify");
  const goTimeCol = colIndex(robotTable, /^GO time$/);
  const chebiTimeCol = colIndex(robotTable, /^ChEBI lite time$/);

  const robotGoVal = parsePositivePlainDecimal(cell(robotRow, goTimeCol));
  const spReasonGo = parsePositivePlainDecimal(cell(spReasonRow, goTimeCol));
  const spClassifyGo = parsePositivePlainDecimal(cell(spClassifyRow, goTimeCol));
  const robotChebiVal = parsePositivePlainDecimal(cell(robotRow, chebiTimeCol));
  const spReasonChebi = parsePositivePlainDecimal(cell(spReasonRow, chebiTimeCol));
  const spClassifyChebi = parsePositivePlainDecimal(cell(spClassifyRow, chebiTimeCol));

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

  const oreElMedBars = sortBars(
    [
      { label: "Sparkles (1T)", value: forgeSummary.el.ore2015_t1.median_ms, display: fmtMs(forgeSummary.el.ore2015_t1.median_ms), highlight: true },
      { label: "Sparkles (4T)", value: forgeSummary.el.ore2015_t4.median_ms, display: fmtMs(forgeSummary.el.ore2015_t4.median_ms) },
    ],
    "lower",
  );

  // Materialize & file classification tables
  const matTable = requireTable(
    tables,
    (t) => /^Materialize$/i.test(t.heading) && t.headers.includes("GO time"),
    "ROBOT Materialize forge",
  );
  const matGoCol = colIndex(matTable, /^GO time$/i);
  const matChebiCol = colIndex(matTable, /^ChEBI lite time$/i);
  const matGoBars: BenchmarkBar[] = sortBars(
    matTable.rows.map((r) => {
      const label = cell(r, 0).replace(/^sparkles ontology /i, "");
      const s = parsePositivePlainDecimal(cell(r, matGoCol));
      return { label, value: s, display: fmtSec(s) };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));
  const matChebiBars: BenchmarkBar[] = sortBars(
    matTable.rows
      .filter((r) => !isMissingCell(cell(r, matChebiCol)))
      .map((r) => {
        const label = cell(r, 0).replace(/^sparkles ontology /i, "");
        const s = parsePositivePlainDecimal(cell(r, matChebiCol));
        return { label, value: s, display: fmtSec(s) };
      }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const fileClsTable = requireTable(
    tables,
    (t) => /^File classification$/i.test(t.heading) && t.headers.includes("File path"),
    "EL file classification",
  );
  let lastFileLabel = "";
  const fileClsBars: BenchmarkBar[] = sortBars(
    fileClsTable.rows.map((r) => {
      if (cell(r, 0)) lastFileLabel = cell(r, 0);
      const thr = cell(r, 1);
      const sec = parsePositivePlainDecimal(cell(r, 2));
      const rss = parseLeadingNumber(cell(r, 3));
      return {
        label: `${lastFileLabel} (${thr}T)`,
        detail: `${fmtMiB(rss)} peak RSS`,
        value: sec,
        display: fmtSec(sec),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Incremental EL edits against ELK (--no-coverage table + full incremental table)
  const incrElkNoCov = requireTable(
    tables,
    (t) => /Incremental classification against ELK/i.test(t.heading) && t.headers.some((h) => /--no-coverage/i.test(h)),
    "Incremental EL vs ELK --no-coverage",
  );
  const spFreshCol = colIndex(incrElkNoCov, /--no-coverage/i);
  const spEditCol = colIndex(incrElkNoCov, /Sparkles later removal/i);
  const elkFreshCol = colIndex(incrElkNoCov, /^ELK cold/i);
  const elkEditCol = colIndex(incrElkNoCov, /ELK later removal/i);

  const makeIncrElkCompare = (
    id: string,
    casePattern: RegExp,
    threads: string,
    title: string,
    which: "fresh" | "edit",
  ): BenchmarkChart => {
    const row = requireRow(incrElkNoCov, (r) => casePattern.test(r[0] ?? "") && r[1] === threads, `Incr EL ${title}`);
    const spVal = parsePositivePlainDecimal(
      cell(row, which === "fresh" ? spFreshCol : spEditCol).split("/")[0]!,
      `Incr EL ${title} Sparkles`,
    );
    const elkVal = parsePositivePlainDecimal(
      cell(row, which === "fresh" ? elkFreshCol : elkEditCol).split("/")[0]!,
      `Incr EL ${title} ELK`,
    );
    const bars = sortBars(
      [
        { label: "Sparkles", value: spVal, display: fmtDurationMs(spVal), highlight: true, note: "--no-coverage" },
        { label: "ELK 0.6.0", value: elkVal, display: fmtDurationMs(elkVal) },
      ],
      "lower",
    );
    const scale = autoScale(bars);
    const isTradeoff = spVal > elkVal * 1.1;
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${threads}T Atlas post-parse`,
      direction: "lower",
      scale,
      headline: fmtDurationMs(spVal),
      badge: peerBadge(bars, "lower"),
      ...(isTradeoff ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  const elDlData = extractNativeDlData(docsDir, tables);

  return {
    eyebrow: "OWL 2 EL Classification",
    heading: "Classification latency, memory, ROBOT pipelines, incremental EL and restart reload",
    summary: "Classify GO, ChEBI lite and all 298 ORE 2015 EL ontologies in memory, via ROBOT-compatible CLI pipelines, incrementally or on restart.",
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
            id: "el-ore298-median",
            title: "ORE 2015 EL corpus · median latency",
            subtitle: "Lower is better · quiet forge · 298 ontologies",
            direction: "lower",
            headline: fmtMs(forgeSummary.el.ore2015_t1.median_ms),
            badge: "40.8 ms (1T) · 44.7 ms (4T)",
            badgeTone: "neutral",
            bars: oreElMedBars,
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
        label: "ROBOT CLI & File Workflows",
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
          {
            id: "el-robot-mat-go",
            title: "ROBOT-compatible materialize · GO (Forge)",
            subtitle: "Lower is better · RDF/XML to functional-style",
            direction: "lower",
            headline: matGoBars[0]!.display,
            badge: "Exact ROBOT axiom parity",
            bars: matGoBars,
          },
          {
            id: "el-robot-mat-chebi",
            title: "ROBOT-compatible materialize · ChEBI lite (Forge)",
            subtitle: "Lower is better · RDF/XML to functional-style",
            direction: "lower",
            headline: matChebiBars[0]!.display,
            badge: "Exact ROBOT axiom parity",
            bars: matChebiBars,
          },
          {
            id: "el-file-classify",
            title: "File classification · OFN vs RDF/XML (Forge)",
            subtitle: "Lower is better · log scale · end-to-end classify FILE",
            direction: "lower",
            scale: "log",
            headline: fileClsBars[0]!.display,
            badge: "OFN parses in parallel",
            bars: fileClsBars,
          },
        ],
      },
      {
        label: "Incremental EL & Restart",
        charts: [
          makeIncrElkCompare("el-incr-go-fresh", /^GO\b/i, "4", "GO fresh classification vs ELK (4T)", "fresh"),
          makeIncrElkCompare("el-incr-go-edit", /^GO\b/i, "4", "GO incremental edit vs ELK (4T, tradeoff)", "edit"),
          makeIncrElkCompare("el-incr-chebi-fresh", /^ChEBI lite/i, "4", "ChEBI lite fresh classification vs ELK (4T)", "fresh"),
          makeIncrElkCompare("el-incr-chebi-edit", /^ChEBI lite/i, "4", "ChEBI lite incremental edit vs ELK (4T, tradeoff)", "edit"),
          {
            id: "el-kept-restart",
            title: "Kept-classification restart reload (8T, Atlas)",
            subtitle: "Lower is better · log scale · SPKCLSF v1 reload vs cold classify",
            direction: "lower",
            scale: "log",
            headline: fmtMs(elDlData.restartGo.reloadMs),
            badge: `${fmtRatio(elDlData.restartChebi.speedup)}–${fmtRatio(elDlData.restartGo.speedup)} vs cold`,
            bars: sortBars(
              [
                { label: "GO reload (52k)", value: elDlData.restartGo.reloadMs, display: fmtMs(elDlData.restartGo.reloadMs), highlight: true },
                { label: "ChEBI reload (238k)", value: elDlData.restartChebi.reloadMs, display: fmtMs(elDlData.restartChebi.reloadMs), highlight: true },
                { label: "SNOMED reload (370k)", value: elDlData.restartSnomed.reloadMs, display: fmtMs(elDlData.restartSnomed.reloadMs), highlight: true },
                { label: "GO cold classify", value: elDlData.restartGo.coldMs, display: fmtMs(elDlData.restartGo.coldMs) },
                { label: "ChEBI cold classify", value: elDlData.restartChebi.coldMs, display: fmtMs(elDlData.restartChebi.coldMs) },
                { label: "SNOMED cold classify", value: elDlData.restartSnomed.coldMs, display: fmtMs(elDlData.restartSnomed.coldMs) },
              ],
              "lower",
            ),
          },
        ],
      },
    ],
    footnote: "ELK, Konclude, Whelk, HermiT, ROBOT and ORE 2015 EL comparisons ran on quiet Forge; incremental EL and kept restart ran on Atlas.",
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
    const sp1Ok = (entry.sparkles_t1_status ?? "ok") === "ok";
    const konOk = entry.konclude_t4_status === "ok";
    const rawBars: BenchmarkBar[] = [
      { label: "Sparkles (4T)", value: entry.sparkles_t4_ms, display: fmtDurationMs(entry.sparkles_t4_ms), highlight: true },
      sp1Ok
        ? { label: "Sparkles (1T)", value: entry.sparkles_t1_ms, display: fmtDurationMs(entry.sparkles_t1_ms), highlight: true }
        : { label: "Sparkles (1T)", value: 0, display: entry.sparkles_t1_status ?? "timeout", missing: true, highlight: true },
      konOk
        ? { label: "Konclude (4T)", value: entry.konclude_t4_ms, display: fmtDurationMs(entry.konclude_t4_ms) }
        : { label: "Konclude (4T)", value: 0, display: entry.konclude_t4_status.toUpperCase(), missing: true },
    ];
    const bars = sortBars(rawBars, "lower");
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower", { featuredValue: entry.sparkles_t4_ms }) ?? `Konclude ${entry.konclude_t4_status.toUpperCase()}`;
    const isTradeoff = konOk && entry.sparkles_t4_ms > entry.konclude_t4_ms * 1.1;
    return {
      id,
      title: `${file.replace(/\.owl$/, "")} · ${label}`,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}quiet forge`,
      direction: "lower",
      scale,
      headline: fmtDurationMs(entry.sparkles_t4_ms),
      badge,
      ...(isTradeoff ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  const oreKon4P95Bars = sortBars(
    [
      { label: "Sparkles (4T)", value: kon4.a_p95_ms / 1000, display: fmtSec(kon4.a_p95_ms / 1000), highlight: true },
      { label: "Konclude (4T)", value: kon4.b_p95_ms / 1000, display: fmtSec(kon4.b_p95_ms / 1000) },
    ],
    "lower",
  );
  const oreHer1P95Bars = sortBars(
    [
      { label: "Sparkles (1T)", value: her1.a_p95_ms / 1000, display: fmtSec(her1.a_p95_ms / 1000), highlight: true },
      { label: "HermiT (1T)", value: her1.b_p95_ms / 1000, display: fmtSec(her1.b_p95_ms / 1000) },
    ],
    "lower",
  );
  const oreCoverageBars = sortBars(
    [
      { label: "Sparkles (4T)", value: forgeSummary.dl.sparkles_t4_120s_complete, display: `${forgeSummary.dl.sparkles_t4_120s_complete}/591 (100%)`, highlight: true },
      { label: "Sparkles (1T)", value: forgeSummary.dl.sparkles_t1_120s_complete, display: `${forgeSummary.dl.sparkles_t1_120s_complete}/591`, highlight: true },
      { label: "Konclude (4T)", value: 583, display: "583/591 (4 OOM, 3 timeout)" },
      { label: "HermiT (1T)", value: 459, display: "459/591 (128 timeout)", note: "30 s cap" },
    ],
    "higher",
  );

  // Atlas incremental DL peak memory table
  const incrMemTable = requireTable(
    tables,
    (t) => /^Atlas confirmation$/i.test(t.heading) && t.headers.some((h) => /Process max edit HWM/i.test(h)),
    "Incremental DL Atlas memory",
  );
  const hwmCol = colIndex(incrMemTable, /Process max edit HWM/i);
  const incrMemBars: BenchmarkBar[] = sortBars(
    incrMemTable.rows
      .filter((r) => ["Horn TBox", "Horn ABox", "ALCHIQ cautious", "Tier D cautious"].includes(r[0] ?? "") && r[1] === "4")
      .map((r) => {
        const [maxEdit, finalRss, freshMax] = parseSlashTriple(cell(r, hwmCol));
        return {
          label: `${cell(r, 0)} (4T)`,
          detail: `final RSS ${fmtMiB(finalRss)} · fresh HWM ${fmtMiB(freshMax)}`,
          value: maxEdit,
          display: fmtMiB(maxEdit),
        };
      }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // DL-safe SWRL rule evaluation table
  const swrlTable = requireTable(
    tables,
    (t) => /DL-safe SWRL rule evaluation/i.test(t.heading) && t.headers.includes("Rules"),
    "DL-safe SWRL rule evaluation",
  );
  const swrlWallCol = colIndex(swrlTable, /wall time/i);
  const swrlBars: BenchmarkBar[] = sortBars(
    swrlTable.rows.map((r) => {
      const inp = cell(r, 0);
      const rules = cell(r, 1);
      const midSec = parsePositiveLatencyRangeMidpoint(cell(r, swrlWallCol), `SWRL wall time ${inp}`);
      return {
        label: inp,
        detail: `${rules} · ${cell(r, swrlWallCol)}`,
        value: midSec,
        display: fmtSec(midSec),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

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
          {
            id: "dl-ore591-p95-4t",
            title: "ORE 2015 DL p95 latency vs Konclude (4T)",
            subtitle: "Lower is better · 95th percentile · 580 common ok",
            direction: "lower",
            headline: fmtSec(kon4.a_p95_ms / 1000),
            badge: peerBadge(oreKon4P95Bars, "lower"),
            bars: oreKon4P95Bars,
          },
          {
            id: "dl-ore591-p95-1t",
            title: "ORE 2015 DL p95 latency vs HermiT (1T)",
            subtitle: "Lower is better · log scale · 95th percentile · 458 common ok",
            direction: "lower",
            scale: "log",
            headline: fmtSec(her1.a_p95_ms / 1000),
            badge: peerBadge(oreHer1P95Bars, "lower"),
            bars: oreHer1P95Bars,
          },
          {
            id: "dl-ore591-coverage",
            title: "ORE 2015 DL corpus completion (591 ontologies)",
            subtitle: "Higher is better · completed within time & 10 GiB memory caps",
            direction: "higher",
            maxValue: 591,
            headline: `${forgeSummary.dl.sparkles_t4_120s_complete} / 591`,
            badge: `+${forgeSummary.dl.sparkles_t4_120s_complete - 583} Konclude · +${forgeSummary.dl.sparkles_t4_120s_complete - 459} HermiT`,
            bars: oreCoverageBars,
            caption: `Phase 8 held-out/final baseline: ${dlData.phase8.complete}/${dlData.phase8.inputs} complete with ${dlData.phase8.koncludeExact} Konclude & ${dlData.phase8.hermitExact} HermiT exact parity.`,
          },
        ],
      },
      {
        label: "Hard-Ontology Spotlight (15)",
        charts: [
          makeSpotlight("dl-spot-3215", "ore_ont_3215.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-15803", "ore_ont_15803.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-4911", "ore_ont_4911.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-13647", "ore_ont_13647.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-7192", "ore_ont_7192.owl", "Konclude timeout"),
          makeSpotlight("dl-spot-1194", "ore_ont_1194.owl", "hardest ORE DL"),
          makeSpotlight("dl-spot-7646", "ore_ont_7646.owl", "Konclude OOM"),
          makeSpotlight("dl-spot-11196", "ore_ont_11196.owl", "Konclude OOM"),
          makeSpotlight("dl-spot-11553", "ore_ont_11553.owl", "Konclude OOM"),
          makeSpotlight("dl-spot-10621", "ore_ont_10621.owl", "hard ORE DL"),
          makeSpotlight("dl-spot-9899", "ore_ont_9899.owl", "ORE DL"),
          makeSpotlight("dl-spot-6132", "ore_ont_6132.owl", "ORE DL"),
          makeSpotlight("dl-spot-13912", "ore_ont_13912.owl", "ORE DL"),
          makeSpotlight("dl-spot-9151", "ore_ont_9151.owl", "Konclude leads (tradeoff)"),
          makeSpotlight("dl-spot-15682", "ore_ont_15682.owl", "Konclude leads (tradeoff)"),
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
          {
            id: "dl-incr-memory",
            title: "Incremental DL peak edit process HWM (4T, Atlas)",
            subtitle: "Lower is better · log scale · MiB vs fresh rebuild peak",
            direction: "lower",
            scale: "log",
            headline: incrMemBars[0]!.display,
            badge: "< 0.34% retained growth",
            bars: incrMemBars,
          },
          {
            id: "dl-swrl",
            title: "DL-safe SWRL rule evaluation (ORE 2015 DL, Forge)",
            subtitle: "Lower is better · wall time (s), byte-identical 1T/4T",
            direction: "lower",
            headline: swrlBars[0]!.display,
            badge: "3/3 ORE SWRL files complete",
            bars: swrlBars,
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
      { q: "common-top10", title: `common-top10 (${scale})`, desc: "common term, first 10 hits" },
      { q: "common-count", title: `common-count (${scale})`, desc: "common term hit count" },
      { q: "text-join", title: `text-join (${scale})`, desc: "text match + RDF join" },
      { q: "stemmed", title: `stemmed (${scale})`, desc: "English stemmed search" },
      { q: "conjunction", title: `conjunction (${scale})`, desc: "multi-term AND query" },
      { q: "highlight", title: `highlight (${scale})`, desc: "matched snippet highlighting" },
    ];

    return queries.map(({ q, title, desc }) => {
      const row = requireRow(ft, (r) => r[0] === q, `full-text ${q}`);
      const bars = engineBarsFromRow(ft, row, cols, parsePositivePlainDecimal, fmtMs, "lower");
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
  const fullPath = path.join(docsDir, "benchmarks/entity-search/RESULTS.md");
  const rawMd = readChartText(fullPath);
  const tables = parseMarkdownTables(rawMd);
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
  const go0 = requireRow(latTable, (r) => r[0] === "GO" && r[1] === "0", "GO 0 typos");
  const go1 = requireRow(latTable, (r) => r[0] === "GO" && r[1] === "1", "GO 1 typo");
  const go2 = requireRow(latTable, (r) => r[0] === "GO" && r[1] === "2", "GO 2 typos");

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
  const estCol = colIndex(idxTable, /^Estimate$/i);
  const resCol = colIndex(idxTable, /Resident growth/i);
  const chebiIdx = requireRow(idxTable, (r) => r[0] === "ChEBI lite", "ChEBI index");
  const goIdx = requireRow(idxTable, (r) => r[0] === "GO", "GO index");

  const c0 = parseTimeMs(cell(chebi0, p50Col));
  const c1 = parseTimeMs(cell(chebi1, p50Col));
  const c2 = parseTimeMs(cell(chebi2, p50Col));
  const g0 = parseTimeMs(cell(go0, p50Col));
  const g1 = parseTimeMs(cell(go1, p50Col));
  const g2 = parseTimeMs(cell(go2, p50Col));
  const chebiBuild = parsePositivePlainDecimal(cell(chebiIdx, buildCol));
  const goBuild = parsePositivePlainDecimal(cell(goIdx, buildCol));
  const chebiEst = parseLeadingNumber(cell(chebiIdx, estCol));
  const goEst = parseLeadingNumber(cell(goIdx, estCol));
  const chebiMem = parseLeadingNumber(cell(chebiIdx, resCol));
  const goMem = parseLeadingNumber(cell(goIdx, resCol));

  const typoP99Bars: BenchmarkBar[] = sortBars(
    [
      { label: "GO · 0 typos", detail: `p95 ${cell(go0, p95Col)} · max ${cell(go0, maxCol)}`, value: parseTimeMs(cell(go0, p99Col)), display: fmtMs(parseTimeMs(cell(go0, p99Col))) },
      { label: "GO · 1 typo", detail: `p95 ${cell(go1, p95Col)} · max ${cell(go1, maxCol)}`, value: parseTimeMs(cell(go1, p99Col)), display: fmtMs(parseTimeMs(cell(go1, p99Col))) },
      { label: "GO · 2 typos", detail: `p95 ${cell(go2, p95Col)} · max ${cell(go2, maxCol)}`, value: parseTimeMs(cell(go2, p99Col)), display: fmtMs(parseTimeMs(cell(go2, p99Col))) },
      { label: "ChEBI · 0 typos", detail: `p95 ${cell(chebi0, p95Col)} · max ${cell(chebi0, maxCol)}`, value: parseTimeMs(cell(chebi0, p99Col)), display: fmtMs(parseTimeMs(cell(chebi0, p99Col))) },
      { label: "ChEBI · 1 typo", detail: `p95 ${cell(chebi1, p95Col)} · max ${cell(chebi1, maxCol)}`, value: parseTimeMs(cell(chebi1, p99Col)), display: fmtMs(parseTimeMs(cell(chebi1, p99Col))) },
      { label: "ChEBI · 2 typos", detail: `p95 ${cell(chebi2, p95Col)} · max ${cell(chebi2, maxCol)}`, value: parseTimeMs(cell(chebi2, p99Col)), display: fmtMs(parseTimeMs(cell(chebi2, p99Col))) },
    ],
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const maintMatch =
    /taking\s+([^\s()]+)\s*ms median \(([^\s()]+)\s*ms max\) on ChEBI lite and\s+([^\s()]+)\s*ms\s+median \(([^\s()]+)\s*ms max\) on GO/i.exec(
      rawMd,
    );
  if (!maintMatch) {
    throw new Error("benchmark-charts: missing maintenance latencies in entity-search/RESULTS.md");
  }
  const maintChebiMed = parsePositivePlainDecimal(maintMatch[1]!, "entity-search ChEBI median");
  const maintChebiMax = parsePositivePlainDecimal(maintMatch[2]!, "entity-search ChEBI max");
  const maintGoMed = parsePositivePlainDecimal(maintMatch[3]!, "entity-search GO median");
  const maintGoMax = parsePositivePlainDecimal(maintMatch[4]!, "entity-search GO max");

  return {
    eyebrow: "Ontology Entity Search",
    heading: "Typeahead latency, typo budgets, memory and incremental maintenance on GO and ChEBI lite",
    summary: "Find ontology terms as a user types a prefix or misspells a name.",
    tabs: [
      {
        label: "Typeahead Latency",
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
              { label: "0 typos", detail: `p95 ${cell(chebi0, p95Col)} · p99 ${cell(chebi0, p99Col)}`, value: c0, display: fmtMs(c0), highlight: true },
              { label: "1 typo", detail: `p95 ${cell(chebi1, p95Col)} · p99 ${cell(chebi1, p99Col)}`, value: c1, display: fmtMs(c1) },
              { label: "2 typos", detail: `p95 ${cell(chebi2, p95Col)} · p99 ${cell(chebi2, p99Col)}`, value: c2, display: fmtMs(c2) },
            ],
          },
          {
            id: "es-go-typos",
            title: "Gene Ontology median latency by typo budget",
            subtitle: "Lower is better · p50 across 0–2 edit distance",
            direction: "lower",
            headline: fmtMs(g0),
            badge: "0 typos",
            badgeTone: "neutral",
            bars: [
              { label: "0 typos", detail: `p95 ${cell(go0, p95Col)} · p99 ${cell(go0, p99Col)}`, value: g0, display: fmtMs(g0), highlight: true },
              { label: "1 typo", detail: `p95 ${cell(go1, p95Col)} · p99 ${cell(go1, p99Col)}`, value: g1, display: fmtMs(g1) },
              { label: "2 typos", detail: `p95 ${cell(go2, p95Col)} · p99 ${cell(go2, p99Col)}`, value: g2, display: fmtMs(g2) },
            ],
          },
          {
            id: "es-typos-p99",
            title: "p99 tail latency across typo budgets (GO & ChEBI lite)",
            subtitle: "Lower is better · quiet Atlas (1,560 queries × 5 rounds)",
            direction: "lower",
            headline: typoP99Bars[0]!.display,
            badge: "all p99 < 9 ms",
            bars: typoP99Bars,
          },
        ],
      },
      {
        label: "Index Build, Memory & Commits",
        charts: [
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
          {
            id: "es-memory",
            title: "Branch-local entity index memory (estimate vs RSS)",
            subtitle: "Lower is better · MiB per searched branch",
            direction: "lower",
            headline: fmtMiB(goMem),
            badge: "GO resident growth",
            badgeTone: "neutral",
            bars: [
              { label: "GO estimate", value: goEst, display: fmtMiB(goEst), highlight: true },
              { label: "GO resident growth", value: goMem, display: fmtMiB(goMem), highlight: true },
              { label: "ChEBI lite estimate", value: chebiEst, display: fmtMiB(chebiEst) },
              { label: "ChEBI lite resident growth", value: chebiMem, display: fmtMiB(chebiMem) },
            ],
          },
          {
            id: "es-maintenance",
            title: "Incremental index update after 50 small commits",
            subtitle: "Lower is better · ms on next search (0 full rebuilds)",
            direction: "lower",
            headline: fmtMs(maintGoMed),
            badge: "GO median",
            bars: [
              { label: "GO median", value: maintGoMed, display: fmtMs(maintGoMed), highlight: true },
              { label: "ChEBI lite median", value: maintChebiMed, display: fmtMs(maintChebiMed), highlight: true },
              { label: "GO max", value: maintGoMax, display: fmtMs(maintGoMax) },
              { label: "ChEBI lite max", value: maintChebiMax, display: fmtMs(maintChebiMax) },
            ],
          },
        ],
      },
    ],
  };
}

function buildVectorCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/vector/RESULTS.md");
  const vt = requireTable(tables, (t) => t.headers[0] === "Search", "vector search");
  const recallCol = colIndex(vt, /Recall@10/i);
  const meanCol = colIndex(vt, /^Mean/i);
  const p50Col = colIndex(vt, /^p50/i);
  const p99Col = colIndex(vt, /^p99/i);

  const latencyBars: BenchmarkBar[] = [];
  const meanBars: BenchmarkBar[] = [];
  const p99Bars: BenchmarkBar[] = [];
  const recallBars: BenchmarkBar[] = [];

  for (const row of vt.rows) {
    const label = cell(row, 0);
    const mean = parsePositivePlainDecimal(cell(row, meanCol));
    const p50 = parsePositivePlainDecimal(cell(row, p50Col));
    const p99 = parsePositivePlainDecimal(cell(row, p99Col));
    const recall = parseLeadingNumber(cell(row, recallCol)) * 100;
    const isHnsw64 = /ef=64\b/.test(label);
    const isEfAtLeast32 = /ef=(?:32|64|128|256)\b/.test(label);
    latencyBars.push({ label, value: p50, display: fmtMs(p50), highlight: isHnsw64 });
    meanBars.push({ label, value: mean, display: fmtMs(mean), highlight: isHnsw64 });
    p99Bars.push({ label, value: p99, display: fmtMs(p99), highlight: /ef=16\b/.test(label) });
    recallBars.push({ label, value: recall, display: `${recall.toFixed(2)}%`, highlight: isEfAtLeast32 });
  }

  const exactLat = latencyBars.find((b) => /^Exact$/i.test(b.label))!.value;
  const bestLat = latencyBars.find((b) => /ef=64\b/.test(b.label))!.value;
  const exactMean = meanBars.find((b) => /^Exact$/i.test(b.label))!.value;
  const bestMean = meanBars.find((b) => /ef=64\b/.test(b.label))!.value;
  const exactP99 = p99Bars.find((b) => /^Exact$/i.test(b.label))!.value;
  const bestP99 = p99Bars.find((b) => /ef=16\b/.test(b.label))!.value;
  const ef32Recall = recallBars.find((b) => /ef=32\b/.test(b.label))!.display;

  return {
    eyebrow: "Vector Search · 100k × 384-d",
    heading: "HNSW approximate search versus exact cosine scan",
    summary: "Measure how many of the ten closest vectors an approximate search recovers and compare p50, mean and p99 latencies.",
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
        maxValue: 100,
        headline: ef32Recall,
        badge: "ef ≥ 32",
        badgeTone: "brand",
        bars: recallBars,
      },
      {
        id: "vec-mean",
        title: "Top-10 cosine latency (mean)",
        subtitle: "Lower is better · sub-0.7 ms rows sit within CPU idle-state noise",
        direction: "lower",
        headline: fmtMs(bestMean),
        badge: `${fmtRatio(speedupRatio(bestMean, exactMean, "lower"))} vs exact`,
        bars: sortBars(meanBars, "lower"),
      },
      {
        id: "vec-p99",
        title: "Top-10 cosine tail latency (p99)",
        subtitle: "Lower is better · 99th percentile ms over persistent HTTP",
        direction: "lower",
        headline: fmtMs(bestP99),
        badge: `${fmtRatio(speedupRatio(bestP99, exactP99, "lower"))} vs exact`,
        bars: sortBars(p99Bars, "lower"),
      },
    ],
  };
}

function buildSpatialCharts(docsDir: string): BenchmarkChartSection {
  const fullPath = path.join(docsDir, "benchmarks/spatial/RESULTS.md");
  const rawMd = readChartText(fullPath);
  const tables = parseMarkdownTables(rawMd);
  const st = requireTable(tables, (t) => t.headers[0] === "query", "spatial queries");
  const rowsCol = colIndex(st, /^rows$/i);
  const withCol = colIndex(st, /with the index/i);
  const withoutCol = colIndex(st, /^without/i);
  const speedupCol = colIndex(st, /^speedup$/i);
  const rewritesOffCol = colIndex(st, /rewrites off/i);

  const queryMeta: readonly { id: string; q: string; title: string }[] = [
    { id: "geo-knn", q: "geo-q7-knn", title: "geo-q7-knn · nearest neighbors" },
    { id: "geo-within", q: "geo-q1-within", title: "geo-q1-within · polygon containment" },
    { id: "geo-star", q: "geo-q9-star", title: "geo-q9-star · spatial star join" },
    { id: "geo-dist", q: "geo-q2-distance", title: "geo-q2-distance · distance filter" },
    { id: "geo-nearby", q: "geo-q3-nearby", title: "geo-q3-nearby · nearby features" },
    { id: "geo-withinbox", q: "geo-q4-withinbox", title: "geo-q4-withinbox · bounding box" },
    { id: "geo-points-per-state", q: "geo-q5-points-per-state", title: "geo-q5-points-per-state · join aggregate" },
    { id: "geo-touching-counties", q: "geo-q6-touching-counties", title: "geo-q6-touching-counties · polygon touches" },
    { id: "geo-area", q: "geo-q8-area", title: "geo-q8-area · geometry area filter" },
  ];

  const makeGeo = ({ id, q, title }: { id: string; q: string; title: string }): BenchmarkChart => {
    const row = requireRow(st, (r) => r[0] === q, `spatial ${q}`);
    const rowCount = cell(row, rowsCol);
    const withCell = cell(row, withCol);
    const withoutCell = cell(row, withoutCol);
    const rewritesOffCell = cell(row, rewritesOffCol);
    const w = parsePositivePlainDecimal(withCell);
    const wo = parsePositivePlainDecimal(withoutCell);
    const publishedSpeedup = cell(row, speedupCol).trim();
    const bars: BenchmarkBar[] = [
      { label: "With spatial index", value: w, display: `${withCell} ms`, highlight: true },
    ];
    if (!isMissingCell(rewritesOffCell)) {
      bars.push({ label: "Rewrites off", value: parsePositivePlainDecimal(rewritesOffCell), display: `${rewritesOffCell} ms` });
    }
    bars.push({ label: "Without index", value: wo, display: `${withoutCell} ms` });
    const sorted = sortBars(bars, "lower");
    const scale = autoScale(sorted);
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}180,640 geometries (${rowCount} rows)`,
      direction: "lower",
      scale,
      headline: fmtMs(w),
      badge: `${publishedSpeedup} speedup`,
      bars: sorted,
    };
  };

  // GeoSPARQL 1.0 Compliance (206 queries)
  const compTable = requireTable(
    tables,
    (t) => /GeoSPARQL Compliance/i.test(t.heading) && t.headers.includes("Requirement"),
    "GeoSPARQL compliance table",
  );
  const compCorrCol = colIndex(compTable, /^Correct$/i);
  const compQCol = colIndex(compTable, /^Queries$/i);
  const totalRow = requireRow(compTable, (r) => /^Total$/i.test(r[0] ?? ""), "GeoSPARQL Total");
  const spTotalCorrect = parseLeadingNumber(cell(totalRow, compCorrCol));
  const spTotalQueries = parseLeadingNumber(cell(totalRow, compQCol));

  const fusekiMatch = /vs\s+(\d+)\/(\d+)\s+published for GeoSPARQL Fuseki\s+([\d.]+)/i.exec(rawMd);
  const rdfsAllMatch = /with RDFS entailment and query rewrite enabled scores\s+(\d+)\/(\d+)/i.exec(rawMd);
  if (!fusekiMatch || !rdfsAllMatch) {
    throw new Error("benchmark-charts: missing GeoSPARQL Fuseki or RDFS+rewrite compliance totals in spatial/RESULTS.md");
  }
  const fusekiCorrect = Number(fusekiMatch[1]);
  const fusekiVer = fusekiMatch[3]!;
  const rdfsAllCorrect = Number(rdfsAllMatch[1]);

  const complianceTotalBars: BenchmarkBar[] = sortBars(
    [
      {
        label: "Sparkles",
        value: (spTotalCorrect / spTotalQueries) * 100,
        display: `${spTotalCorrect}/${spTotalQueries} (${fmtPct((spTotalCorrect / spTotalQueries) * 100)})`,
        highlight: true,
      },
      {
        label: `GeoSPARQL Fuseki ${fusekiVer}`,
        value: (fusekiCorrect / spTotalQueries) * 100,
        display: `${fusekiCorrect}/${spTotalQueries} (${fmtPct((fusekiCorrect / spTotalQueries) * 100)})`,
        note: "published",
      },
      {
        label: "Sparkles (RDFS + rewrite on all)",
        value: (rdfsAllCorrect / spTotalQueries) * 100,
        display: `${rdfsAllCorrect}/${spTotalQueries} (${fmtPct((rdfsAllCorrect / spTotalQueries) * 100)})`,
        note: "strict non-rewrite diffs",
      },
    ],
    "higher",
  );

  // Aggregate 29 requirement rows into their 6 GeoSPARQL 1.0 conformance classes
  const groups = [
    { label: "Core & topology vocabulary (R1–R12)", re: /^R(?:[1-9]|1[0-2])\b/ },
    { label: "Geometry functions (R20–R24)", re: /^R2[0-4]\b/ },
    { label: "RDFS entailment (R25–R27)", re: /^R2[5-7]\b/ },
    { label: "Query functions (R19)", re: /^R19\b/ },
    { label: "Query rewrite rules (R28–R30)", re: /^R(?:2[89]|30)\b/ },
    { label: "WKT & GML literals (R13–R18)", re: /^R1[3-8]\b/ },
  ];
  const groupBars: BenchmarkBar[] = sortBars(
    groups.map(({ label, re }) => {
      let c = 0;
      let q = 0;
      for (const r of compTable.rows) {
        if (!re.test(cell(r, 0))) continue;
        c += parseLeadingNumber(cell(r, compCorrCol));
        q += parseLeadingNumber(cell(r, compQCol));
      }
      if (q === 0) throw new Error(`benchmark-charts: empty GeoSPARQL group ${label}`);
      const pct = (c / q) * 100;
      return {
        label,
        value: pct,
        display: `${c}/${q} (${fmtPct(pct)})`,
        highlight: c === q,
      };
    }),
    "higher",
  );

  return {
    eyebrow: "GeoSPARQL Spatial Index",
    heading: "All nine spatial queries and GeoSPARQL 1.0 compliance",
    summary: "Compare indexed versus unindexed containment, distance, nearest-neighbor and polygon queries plus 206-query GeoSPARQL 1.0 conformance.",
    tabs: [
      {
        label: "Spatial Queries (9)",
        charts: queryMeta.map(makeGeo),
      },
      {
        label: "GeoSPARQL 1.0 Compliance",
        charts: [
          {
            id: "geo-compliance-total",
            title: "GeoSPARQL 1.0 benchmark · 206 queries",
            subtitle: "Higher is better · passing queries (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: `${spTotalCorrect} / ${spTotalQueries}`,
            badge: `+${spTotalCorrect - fusekiCorrect} vs GeoSPARQL Fuseki`,
            bars: complianceTotalBars,
            caption: "88.5% mean per requirement (R17 has no query); 19 differences are deliberate empty-geometry, geodesic-distance and DE-9IM semantics.",
          },
          {
            id: "geo-compliance-groups",
            title: "GeoSPARQL 1.0 pass rate by requirement group",
            subtitle: "Higher is better · 29 requirements aggregated by conformance class",
            direction: "higher",
            maxValue: 100,
            headline: "147 / 147",
            badge: "100% on R1–R12, R20–R27",
            bars: groupBars,
          },
        ],
      },
    ],
    footnote: "All nine spatial queries are Sparkles-only means ± σ with identical coordinate-normalized answers; R-tree builds in 0.54 s (13.8 MiB).",
  };
}

function buildGraphCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/graph/RESULTS.md");
  const pathTable = requireTable(tables, (t) => /Path search/i.test(t.heading), "path search");
  const weightedTable = requireTable(tables, (t) => /Weighted pair searches/i.test(t.heading), "weighted pair searches");
  const algoTable = requireTable(tables, (t) => /Graph algorithm polling/i.test(t.heading), "graph algorithms");

  const min1mCol = colIndex(pathTable, /1\.05M min/i);
  const med1mCol = colIndex(pathTable, /1\.05M median/i);
  const min10mCol = colIndex(pathTable, /10\.5M min/i);
  const med10mCol = colIndex(pathTable, /10\.5M median/i);
  const askPair = parsePositivePlainDecimal(cell(requireRow(pathTable, (r) => r[0] === "ask-pair", "ask-pair"), med10mCol));
  const psPair = parsePositivePlainDecimal(cell(requireRow(pathTable, (r) => r[0] === "ps-pair", "ps-pair"), med10mCol));
  const psAll = parsePositivePlainDecimal(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-all", "ps-pair-all"), med10mCol));
  const psBoth = parsePositivePlainDecimal(cell(requireRow(pathTable, (r) => r[0] === "ps-pair-both", "ps-pair-both"), med10mCol));

  const allPaths10mBars: BenchmarkBar[] = sortBars(
    pathTable.rows.map((r) => {
      const q = cell(r, 0);
      const min = parsePositivePlainDecimal(cell(r, min10mCol));
      const med = parsePositivePlainDecimal(cell(r, med10mCol));
      return {
        label: q,
        detail: `min ${fmtMs(min)}`,
        value: med,
        display: fmtMs(med),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const allPaths1mBars: BenchmarkBar[] = sortBars(
    pathTable.rows.map((r) => {
      const q = cell(r, 0);
      const min = parsePositivePlainDecimal(cell(r, min1mCol));
      const med = parsePositivePlainDecimal(cell(r, med1mCol));
      return {
        label: q,
        detail: `min ${fmtMs(min)}`,
        value: med,
        display: fmtMs(med),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const bothEndsCol = colIndex(weightedTable, /both ends/i);
  const rawWeightedBars: BenchmarkBar[] = sortBars(
    weightedTable.rows.map((r) => {
      const q = cell(r, 0);
      const weights = cell(r, 1);
      const ms = parsePositivePlainDecimal(cell(r, bothEndsCol));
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
  const rangeCol = colIndex(algoTable, /^Range$/i);
  const sortedAlgo4Bars: BenchmarkBar[] = sortBars(
    algoTable.rows
      .filter((r) => cell(r, threadsCol) === "4")
      .map((r) => {
        const val = parsePositivePlainDecimal(cell(r, timeCol));
        const label = cell(r, 0).replace(/, 20 iterations/i, " (20)");
        return { label, detail: `range ${cell(r, rangeCol)} ms`, value: val, display: fmtMs(val) };
      }),
    "lower",
  ).map((b, i) => ({
    ...b,
    highlight: i === 0,
  }));

  const sortedAlgo1Bars: BenchmarkBar[] = sortBars(
    algoTable.rows
      .filter((r) => cell(r, threadsCol) === "1")
      .map((r) => {
        const val = parsePositivePlainDecimal(cell(r, timeCol));
        const label = cell(r, 0).replace(/, 20 iterations/i, " (20)");
        return { label, detail: `range ${cell(r, rangeCol)} ms`, value: val, display: fmtMs(val) };
      }),
    "lower",
  ).map((b, i) => ({
    ...b,
    highlight: i === 0,
  }));

  const algoSpeedupBars: BenchmarkBar[] = sortBars(
    algoTable.rows
      .filter((r) => cell(r, threadsCol) === "1")
      .map((r) => {
        const name = cell(r, 0);
        const t1 = parsePositivePlainDecimal(cell(r, timeCol));
        const r4 = requireRow(algoTable, (x) => x[0] === name && x[threadsCol] === "4", `${name} 4T`);
        const t4 = parsePositivePlainDecimal(cell(r4, timeCol));
        const spd = t1 / t4;
        return {
          label: name.replace(/, 20 iterations/i, " (20)"),
          detail: `1T ${fmtMs(t1)} → 4T ${fmtMs(t4)}`,
          value: spd,
          display: fmtRatio(spd),
        };
      }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pr1 = parsePositivePlainDecimal(
    cell(requireRow(algoTable, (r) => /PageRank/i.test(r[0] ?? "") && r[1] === "1", "PR 1T"), timeCol),
  );
  const pr4 = parsePositivePlainDecimal(
    cell(requireRow(algoTable, (r) => /PageRank/i.test(r[0] ?? "") && r[1] === "4", "PR 4T"), timeCol),
  );
  const lp1 = parsePositivePlainDecimal(
    cell(requireRow(algoTable, (r) => /Label propagation/i.test(r[0] ?? "") && r[1] === "1", "LP 1T"), timeCol),
  );
  const lp4 = parsePositivePlainDecimal(
    cell(requireRow(algoTable, (r) => /Label propagation/i.test(r[0] ?? "") && r[1] === "4", "LP 4T"), timeCol),
  );

  return {
    eyebrow: "Paths & Graph Algorithms",
    heading: "All 11 path queries, weighted pairs and 8 graph algorithms at 1T & 4T",
    summary: "Path queries return edges across 1.05M and 10.5M triples; graph algorithms measure 1M-node, 5M-edge runtimes and 4-thread scaling.",
    tabs: [
      {
        label: "Path Search (11 Queries)",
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
          {
            id: "graph-paths-10m-all",
            title: "All 11 path queries · 10.5M triples (median & min)",
            subtitle: "Lower is better · log scale · warm HTTP TSV (892k reachable nodes)",
            direction: "lower",
            scale: "log",
            headline: allPaths10mBars[0]!.display,
            badge: allPaths10mBars[0]!.label,
            bars: allPaths10mBars,
          },
          {
            id: "graph-paths-1m-all",
            title: "All 11 path queries · 1.05M triples (median & min)",
            subtitle: "Lower is better · log scale · warm HTTP TSV (89k reachable nodes)",
            direction: "lower",
            scale: "log",
            headline: allPaths1mBars[0]!.display,
            badge: allPaths1mBars[0]!.label,
            bars: allPaths1mBars,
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
            id: "graph-algo-1t",
            title: "1-thread runtime · 1M nodes, 5M edges",
            subtitle: "Lower is better · log scale · median of 8 runs",
            direction: "lower",
            scale: "log",
            headline: sortedAlgo1Bars[0]!.display,
            badge: `${sortedAlgo1Bars[0]!.label} · 1 thread`,
            badgeTone: "neutral",
            bars: sortedAlgo1Bars,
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
          {
            id: "graph-algo-speedup",
            title: "4-thread speedup across all 8 graph algorithms",
            subtitle: "Higher is better · 1T / 4T median runtime ratio",
            direction: "higher",
            headline: algoSpeedupBars[0]!.display,
            badge: algoSpeedupBars[0]!.label,
            bars: algoSpeedupBars,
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
  const jenaSyn = requireTable(tables, (t) => /Jena's syntaxes/i.test(t.heading), "Jena syntaxes");
  const pyFiles = requireTable(tables, (t) => /Python file objects/i.test(t.heading), "Python file objects");
  const idxBuilds = requireTable(tables, (t) => /^Index builds$/i.test(t.heading), "Index builds");
  const valTable = requireTable(tables, (t) => /^Validation$/i.test(t.heading), "Validation");
  const compact = requireTable(tables, (t) => /Compaction/i.test(t.heading), "compaction");
  const mapTable = requireTable(tables, (t) => /Tables through mappings/i.test(t.heading), "Tables through mappings");
  const bulkLoadTable = requireTable(tables, (t) => /Bulk SPARQL LOAD/i.test(t.heading), "Bulk SPARQL LOAD");

  const loadCols = [
    { label: "Sparkles", col: /^sparkles/i, highlight: true },
    { label: "QLever", col: /^qlever/i },
    { label: "Fluree", col: /^fluree/i },
    { label: "Oxigraph", col: /^oxigraph/i },
    { label: "TDB2", col: /jena/i },
  ] as const;

  const makeLoad = (id: string, rowPattern: RegExp, title: string, subtitle: string, isRss = false): BenchmarkChart => {
    const row = requireRow(bulk, (r) => rowPattern.test(r[0] ?? ""), title);
    const bars = engineBarsFromRow(
      bulk,
      row,
      loadCols,
      isRss ? parseLeadingNumber : parsePositivePlainDecimal,
      isRss ? fmtMiB : fmtSec,
      "lower",
    );
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower");
    const isCaution = Boolean(badge && /\b(above|below)\b/i.test(badge));
    return {
      id,
      title,
      subtitle: `${subtitle}${scale === "log" ? " · log scale" : ""}`,
      direction: "lower",
      scale,
      headline: sp.display,
      ...(badge ? { badge } : {}),
      ...(isCaution ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  const c1k = requireRow(compact, (r) => /1,000 concentrated/i.test(r[0] ?? ""), "1k concentrated compaction");
  const partCol = colIndex(compact, /Partial build/i);
  const fullCol = colIndex(compact, /Full build/i);
  const blocksCol = colIndex(compact, /Blocks rewritten/i);
  const part1k = parsePositivePlainDecimal(cell(c1k, partCol));
  const full1k = parsePositivePlainDecimal(cell(c1k, fullCol));

  const compactAllBars: BenchmarkBar[] = sortBars(
    compact.rows.map((r) => {
      const delta = cell(r, 0);
      const p = parsePositivePlainDecimal(cell(r, partCol));
      const f = parsePositivePlainDecimal(cell(r, fullCol));
      return {
        label: delta,
        detail: `${cell(r, blocksCol)}/2,254 blocks · ${fmtRatio(f / p)} faster than full (${fmtSec(f)})`,
        value: p,
        display: fmtSec(p),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const secCol = colIndex(comp, /^Seconds$/i);
  const compBars: BenchmarkBar[] = comp.rows.map((r) => {
    const val = parsePositivePlainDecimal(cell(r, secCol));
    const label = cell(r, 0);
    return { label, value: val, display: fmtSec(val), highlight: label === "zstd-3" };
  });

  // Full-text index build comparisons from Index builds table
  const parseFtBuildRow = (pattern: RegExp, desc: string): BenchmarkBar[] => {
    const r = requireRow(idxBuilds, (row) => pattern.test(row[0] ?? ""), desc);
    const tCell = cell(r, 1);
    const spM = /^([^\s]+)\s*s/.exec(tCell.trim());
    const fuM = /Fuseki\s+([^\s)]+?)(?=,\s|\)|$)/.exec(tCell);
    const qlM = /QLever\s+([^\s)]+?)(?=,\s|\)|$)/.exec(tCell);
    if (!spM || !fuM || !qlM) throw new Error(`benchmark-charts: could not parse FT build cell "${tCell}"`);
    const spSec = parsePositivePlainDecimal(spM[1]!, `${desc} Sparkles`);
    const qlSec = parsePositivePlainDecimal(qlM[1]!, `${desc} QLever`);
    const fuSec = parsePositivePlainDecimal(fuM[1]!, `${desc} Fuseki`);
    return sortBars(
      [
        { label: "Sparkles", value: spSec, display: fmtSec(spSec), highlight: true },
        { label: "QLever", value: qlSec, display: fmtSec(qlSec) },
        { label: "Fuseki", value: fuSec, display: fmtSec(fuSec) },
      ],
      "lower",
    );
  };
  const ftBuild1mBars = parseFtBuildRow(/Full-text index, 1\.05M/i, "FT build 1.05M");
  const ftBuild10mBars = parseFtBuildRow(/Full-text index, 10\.5M/i, "FT build 10.5M");

  const idxAllBars: BenchmarkBar[] = sortBars(
    idxBuilds.rows.map((r) => {
      const label = cell(r, 0).replace(/,\s*in-process example/i, "");
      const leadMatch = /^([^\s]+)\s*s(?=$|[\s.,(;])/i.exec(cell(r, 1).trim());
      if (!leadMatch) {
        throw new Error(`benchmark-charts: could not parse index build time from "${cell(r, 1)}"`);
      }
      const sec = parsePositivePlainDecimal(leadMatch[1]!, `index build ${label}`);
      return {
        label,
        ...(cell(r, 2) && cell(r, 2) !== "—" ? { detail: cell(r, 2) } : {}),
        value: sec,
        display: fmtSec(sec),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const jenaSynBars: BenchmarkBar[] = sortBars(
    jenaSyn.rows.map((r) => {
      const label = cell(r, 0);
      const sec = parsePositivePlainDecimal(cell(r, 1));
      const rss = cell(r, 2);
      return {
        label,
        ...(rss && !/not measured/i.test(rss) ? { note: `${rss} RSS` } : {}),
        value: sec,
        display: fmtSec(sec),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pyFileBars: BenchmarkBar[] = sortBars(
    pyFiles.rows.map((r) => {
      const label = cell(r, 0);
      const ms = parseTimeMs(cell(r, 1));
      return { label, note: `${cell(r, 2)} RSS`, value: ms, display: fmtDurationMs(ms) };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const valParCol = colIndex(valTable, /^Parallel$/i);
  const valSeqCol = colIndex(valTable, /^Sequential$/i);
  const valBars: BenchmarkBar[] = valTable.rows.flatMap((r) => {
    const kind = /^SHACL/i.test(cell(r, 0)) ? "SHACL (20 shapes)" : "ShEx (152k)";
    const parMs = parseTimeMs(cell(r, valParCol));
    const seqMs = parseTimeMs(cell(r, valSeqCol));
    return [
      { label: `${kind} · parallel`, value: parMs, display: fmtDurationMs(parMs), highlight: true },
      { label: `${kind} · sequential`, value: seqMs, display: fmtDurationMs(seqMs) },
    ];
  });

  const mapBars: BenchmarkBar[] = sortBars(
    mapTable.rows.map((r) => {
      const label = cell(r, 0);
      const sec = parsePositivePlainDecimal(cell(r, 1));
      return { label, note: `${cell(r, 2)} peak`, value: sec, display: fmtSec(sec) };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const blBulkCol = colIndex(bulkLoadTable, /^Bulk wall$/i);
  const blTxCol = colIndex(bulkLoadTable, /^Transactional wall$/i);
  const blBulkRssCol = colIndex(bulkLoadTable, /^Bulk peak RSS$/i);
  const blTxRssCol = colIndex(bulkLoadTable, /^Transactional peak RSS$/i);
  const bulkSparqlBars: BenchmarkBar[] = sortBars(
    bulkLoadTable.rows.map((r) => {
      const mode = cell(r, 0);
      const bulkS = parsePositivePlainDecimal(cell(r, blBulkCol));
      const txS = parsePositivePlainDecimal(cell(r, blTxCol));
      return {
        label: mode,
        detail: `vs tx ${fmtSec(txS)} (${fmtRatio(txS / bulkS)} faster) · RSS ${cell(r, blBulkRssCol)} vs ${cell(r, blTxRssCol)}`,
        value: bulkS,
        display: fmtSec(bulkS),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Loading & Index Builds",
    heading: "Parallel single-pass bulk loading, secondary indexes, syntaxes, compaction and mappings",
    summary: "Load RDF across five engines, build secondary indexes, stream compressed and Jena syntaxes, compact deltas and map tables.",
    tabs: [
      {
        label: "Cross-Engine Bulk Load",
        charts: [
          makeLoad("load-10m", /^10\.5M triples, time/i, "Synthetic · 10.5M triples", "Lower is better · end-to-end load"),
          makeLoad("load-1m", /^1\.05M triples, time/i, "Synthetic · 1.05M triples", "Lower is better · end-to-end load"),
          makeLoad("load-sp2b", /^SP²Bench, 10M/i, "SP²Bench · 10M triples", "Lower is better · end-to-end load"),
          makeLoad("load-watdiv", /^WatDiv, 10\.97M/i, "WatDiv · 10.97M triples", "Lower is better · end-to-end load"),
          makeLoad("load-lubm", /^LUBM\(100\) closure/i, "LUBM(100) closure · 24.3M triples", "Lower is better · end-to-end load"),
          makeLoad("load-dbpedia", /^DBpedia, 1\.24B lines, time/i, "English DBpedia · 1.24B lines", "Lower is better · 14 GiB cap"),
        ],
      },
      {
        label: "Peak RSS & Compaction",
        charts: [
          makeLoad("load-dbp-rss", /^DBpedia, peak RSS/i, "DBpedia 1.24B load · peak RSS", "Lower is better · MiB", true),
          makeLoad("load-10m-rss", /^10\.5M triples, peak RSS/i, "Synthetic 10.5M load · peak RSS", "Lower is better · MiB (tie with QLever)", true),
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
            id: "load-compact-all",
            title: "Partial compaction across all 6 delta shapes (10.5M)",
            subtitle: "Lower is better · concentrated vs spread deltas (12–66× faster than full)",
            direction: "lower",
            headline: compactAllBars[0]!.display,
            badge: "1k concentrated",
            bars: compactAllBars,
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
      {
        label: "Indexes, Syntaxes & Mappings",
        charts: [
          {
            id: "load-ft-1m",
            title: "Full-text index build · 1.05M triples",
            subtitle: "Lower is better · seconds",
            direction: "lower",
            headline: ftBuild1mBars[0]!.display,
            badge: peerBadge(ftBuild1mBars, "lower", { includeSecond: true }),
            bars: ftBuild1mBars,
          },
          {
            id: "load-ft-10m",
            title: "Full-text index build · 10.5M triples",
            subtitle: "Lower is better · seconds",
            direction: "lower",
            headline: ftBuild10mBars[0]!.display,
            badge: peerBadge(ftBuild10mBars, "lower", { includeSecond: true }),
            bars: ftBuild10mBars,
          },
          {
            id: "load-index-builds",
            title: "All 9 secondary index & enrichment builds",
            subtitle: "Lower is better · log scale · build wall time (s)",
            direction: "lower",
            scale: "log",
            headline: idxAllBars[0]!.display,
            badge: "Predicate patterns (0.36 s)",
            bars: idxAllBars,
          },
          {
            id: "load-jena-syntaxes",
            title: "Jena binary, XML & JSON syntaxes (streaming load)",
            subtitle: "Lower is better · 1.05M (laptop) and 5.26M (Atlas)",
            direction: "lower",
            headline: jenaSynBars[0]!.display,
            badge: "RDF Protobuf 1.05M",
            bars: jenaSynBars,
          },
          {
            id: "load-py-files",
            title: "Python Dataset.load file objects · 7 scales (Atlas)",
            subtitle: "Lower is better · log scale · median load wall time",
            direction: "lower",
            scale: "log",
            headline: pyFileBars[0]!.display,
            badge: "1 triple to 5M triples",
            bars: pyFileBars,
          },
          {
            id: "load-validation",
            title: "SHACL & ShEx validation · parallel vs sequential (1.05M)",
            subtitle: "Lower is better · median of 5 runs",
            direction: "lower",
            headline: fmtDurationMs(valBars[0]!.value),
            badge: `${fmtRatio(valBars[1]!.value / valBars[0]!.value)} SHACL speedup`,
            bars: sortBars(valBars, "lower"),
          },
          {
            id: "load-mappings",
            title: "Tabular mappings · 1M rows to 4M triples (Atlas)",
            subtitle: "Lower is better · CSV default vs YARRRML mapping",
            direction: "lower",
            headline: mapBars[0]!.display,
            badge: "sparkles map run",
            bars: mapBars,
          },
          {
            id: "load-bulk-sparql",
            title: "Bulk SPARQL LOAD vs transactional · 1M quads (Boat)",
            subtitle: "Lower is better · default bulk rebuild wall time (s)",
            direction: "lower",
            headline: bulkSparqlBars[0]!.display,
            badge: "1.3–1.8× faster · ~45% less RSS",
            bars: bulkSparqlBars,
          },
        ],
      },
    ],
    footnote: "Cross-engine loads ran once on Forge and include engine-specific preparation.",
  };
}

function buildWritesCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/writes/RESULTS.md");
  const serialTable = requireTable(tables, (t) => /Serial commits, ms/i.test(t.headers[0] ?? ""), "serial commits");
  const churn = requireTable(tables, (t) => /Churn of 5,000 commits/i.test(t.headers[0] ?? ""), "5000-commit churn");
  const mixed = requireTable(tables, (t) => /Mixed load/i.test(t.headers[0] ?? ""), "mixed load");
  const gcTput = requireTable(tables, (t) => /50,000 changes, transactions\/s/i.test(t.headers[0] ?? ""), "group commit tput");
  const gcLat = requireTable(tables, (t) => /Request latency \(ms\)/i.test(t.headers[0] ?? ""), "group commit latency");
  const idx4w = requireTable(tables, (t) => /^Four writers$/i.test(t.heading) && t.headers.includes("Grouped tx/s"), "indexed 4 writers");
  const httpSnap = requireTable(tables, (t) => /HTTP write snapshot/i.test(t.heading) && t.headers.includes("Effective changes/s"), "HTTP write snapshot");
  const pcolTable = requireTable(tables, (t) => /Persistent collections/i.test(t.heading) && /imbl/i.test(t.headers[0] ?? ""), "persistent collections");
  const incrViews = requireTable(tables, (t) => /^Incremental views$/i.test(t.heading) && t.headers.includes("Pass median ms"), "incremental views");
  const provTable = requireTable(tables, (t) => /Provenance annotations/i.test(t.heading) && t.headers.includes("Provenance"), "provenance annotations");
  const pathViews = requireTable(tables, (t) => /Property path views/i.test(t.heading) && t.headers.includes("Maintained pass median ms"), "property path views");
  const aggViews = requireTable(tables, (t) => /Aggregates and correlated EXISTS/i.test(t.heading) && t.headers.includes("Pass median ms"), "aggregates views");
  const winViews = requireTable(tables, (t) => /Ordered windows in views/i.test(t.heading) && t.headers.includes("Pass max ms"), "ordered window views");

  const writeEngines = [
    { label: "Sparkles", col: /^sparkles/i, highlight: true, note: "synced" },
    { label: "Oxigraph", col: /^oxigraph/i, note: "unsynced" },
    { label: "QLever", col: /^qlever/i, note: "in-memory" },
    { label: "Fluree", col: /^fluree/i },
    { label: "Fuseki", col: /fuseki/i, note: "synced" },
  ] as const;

  const churn1mRow = requireRow(churn, (r) => /1\.05M: commits\/s/i.test(r[0] ?? ""), "churn 1.05M");
  const churn10mRow = requireRow(churn, (r) => /10\.5M: commits\/s/i.test(r[0] ?? ""), "churn 10.5M");
  const churn1mBars = engineBarsFromRow(churn, churn1mRow, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 0)} tx/s`, "higher");
  const churn10mBars = engineBarsFromRow(churn, churn10mRow, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 0)} tx/s`, "higher");

  const mixRead1m = requireRow(mixed, (r) => /1\.05M: reads\/s/i.test(r[0] ?? ""), "mixed reads 1.05M");
  const mixRead10m = requireRow(mixed, (r) => /10\.5M: reads\/s/i.test(r[0] ?? ""), "mixed reads 10.5M");
  const mixWrite1m = requireRow(mixed, (r) => /1\.05M: writes\/s/i.test(r[0] ?? ""), "mixed writes 1.05M");
  const mixWrite10m = requireRow(mixed, (r) => /10\.5M: writes\/s/i.test(r[0] ?? ""), "mixed writes 10.5M");

  const mixR1Bars = engineBarsFromRow(mixed, mixRead1m, FIVE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} r/s`, "higher");
  const mixR10Bars = engineBarsFromRow(mixed, mixRead10m, FIVE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} r/s`, "higher");
  const mixW1Bars = engineBarsFromRow(mixed, mixWrite1m, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 1)} w/s`, "higher");
  const mixW10Bars = engineBarsFromRow(mixed, mixWrite10m, writeEngines, parseLeadingNumber, (v) => `${fmtNum(v, 1)} w/s`, "higher");

  // Serial single-triple commits (6 rows, Sparkles synced vs Oxigraph unsynced ratio)
  const serSpMedCol = colIndex(serialTable, /^Sparkles median$/i);
  const serSpP90Col = colIndex(serialTable, /^Sparkles p90$/i);
  const serOxMedCol = colIndex(serialTable, /^Oxigraph median$/i);
  const serialBars: BenchmarkBar[] = sortBars(
    serialTable.rows.map((r) => {
      const label = cell(r, 0);
      const sp = parsePositivePlainDecimal(cell(r, serSpMedCol));
      const p90 = parsePositivePlainDecimal(cell(r, serSpP90Col));
      const ox = parsePositivePlainDecimal(cell(r, serOxMedCol));
      return {
        label,
        detail: `p90 ${fmtMs(p90)} · unsynced Oxigraph ${fmtMs(ox)}`,
        value: sp,
        display: fmtMs(sp),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const gc16Row = requireRow(gcTput, (r) => /Sixteen writers/i.test(r[0] ?? ""), "16 writers gc tput");
  const gc4Row = requireRow(gcTput, (r) => /Four writers/i.test(r[0] ?? ""), "4 writers gc tput");
  const ord1mCol = colIndex(gcTput, /1\.05M ordinary/i);
  const grp1mCol = colIndex(gcTput, /1\.05M group commit/i);
  const ord10mCol = colIndex(gcTput, /10\.5M ordinary/i);
  const grp10mCol = colIndex(gcTput, /10\.5M group commit/i);
  const gc16Ord1m = parseLeadingNumber(cell(gc16Row, ord1mCol));
  const gc16Grp1m = parseLeadingNumber(cell(gc16Row, grp1mCol));
  const gc4Ord1m = parseLeadingNumber(cell(gc4Row, ord1mCol));
  const gc4Grp1m = parseLeadingNumber(cell(gc4Row, grp1mCol));
  const gc16Ord = parseLeadingNumber(cell(gc16Row, ord10mCol));
  const gc16Grp = parseLeadingNumber(cell(gc16Row, grp10mCol));
  const gc4Ord = parseLeadingNumber(cell(gc4Row, ord10mCol));
  const gc4Grp = parseLeadingNumber(cell(gc4Row, grp10mCol));

  const gcLat16 = requireRow(gcLat, (r) => /Sixteen writers/i.test(r[0] ?? ""), "16 writers gc lat");
  const latOrd = parsePositivePlainDecimal(cell(gcLat16, colIndex(gcLat, /10\.5M ordinary/i)).split("/")[0]!, "group commit ordinary latency");
  const latGrp = parsePositivePlainDecimal(cell(gcLat16, colIndex(gcLat, /10\.5M group commit/i)).split("/")[0]!, "group commit grouped latency");

  // Indexed group commit 4 writers (6 cells)
  const idxOrdCol = colIndex(idx4w, /^Ordinary tx\/s$/i);
  const idxGrpCol = colIndex(idx4w, /^Grouped tx\/s$/i);
  const idxRatioCol = colIndex(idx4w, /^Paired ratio$/i);
  const idx4wBars: BenchmarkBar[] = sortBars(
    idx4w.rows.map((r) => {
      const label = `${cell(r, 0)} · ${cell(r, 1)}`;
      const ord = parseLeadingNumber(cell(r, idxOrdCol));
      const grp = parseLeadingNumber(cell(r, idxGrpCol));
      const ratio = parseLeadingNumber(cell(r, idxRatioCol));
      return {
        label,
        detail: `ordinary ${fmtNum(ord, 0)} tx/s · paired ${ratio.toFixed(2)}×`,
        value: grp,
        display: `${fmtNum(grp, 0)} tx/s`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // HTTP write snapshot (5 rows)
  const hsChgCol = colIndex(httpSnap, /^Effective changes\/s$/i);
  const hsP50Col = colIndex(httpSnap, /^Request p50/i);
  const httpSnapBars: BenchmarkBar[] = sortBars(
    httpSnap.rows.map((r) => {
      const label = cell(r, 0);
      const mid = parseRangeMidpoint(cell(r, hsChgCol));
      return {
        label,
        detail: `${cell(r, 1)}/req · p50 ${cell(r, hsP50Col)} ms`,
        value: mid,
        display: `${fmtNum(mid, 0)} chg/s`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Incremental views at 1M people (5 views)
  const ivPeopleCol = colIndex(incrViews, /^People$/i);
  const ivQueryCol = colIndex(incrViews, /^Query ms$/i);
  const ivPassCol = colIndex(incrViews, /^Pass median ms$/i);
  const ivSpdCol = colIndex(incrViews, /^Query \/ pass$/i);
  const ivStateCol = colIndex(incrViews, /^State MiB$/i);
  const incrView1mBars: BenchmarkBar[] = sortBars(
    incrViews.rows
      .filter((r) => parseLeadingNumber(cell(r, ivPeopleCol)) === 1_000_000)
      .map((r) => {
        const view = cell(r, 0);
        const spd = parseLeadingNumber(cell(r, ivSpdCol));
        return {
          label: view,
          detail: `query ${cell(r, ivQueryCol)} ms → pass ${cell(r, ivPassCol)} ms · ${cell(r, ivStateCol)} MiB`,
          value: spd,
          display: `${fmtNum(spd, 0)}× faster`,
        };
      }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Property path views (4 views)
  const pvQueryCol = colIndex(pathViews, /^Query ms$/i);
  const pvPassCol = colIndex(pathViews, /^Maintained pass median ms$/i);
  const pvStateCol = colIndex(pathViews, /^State MiB$/i);
  const pathViewBars: BenchmarkBar[] = sortBars(
    pathViews.rows.map((r) => {
      const view = cell(r, 0);
      const qMs = parsePositivePlainDecimal(cell(r, pvQueryCol));
      const pMs = parsePositivePlainDecimal(cell(r, pvPassCol));
      const spd = qMs / pMs;
      return {
        label: view,
        detail: `query ${qMs} ms → pass ${pMs} ms · ${cell(r, pvStateCol)} MiB`,
        value: spd,
        display: `${fmtRatio(spd)} faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Aggregates & correlated EXISTS views (4 views)
  const avQueryCol = colIndex(aggViews, /^Query ms$/i);
  const avPassCol = colIndex(aggViews, /^Pass median ms$/i);
  const avSpdCol = colIndex(aggViews, /^Query \/ pass$/i);
  const aggViewBars: BenchmarkBar[] = sortBars(
    aggViews.rows.map((r) => {
      const view = cell(r, 0);
      const spd = parseLeadingNumber(cell(r, avSpdCol));
      return {
        label: view,
        detail: `query ${cell(r, avQueryCol)} ms → pass ${cell(r, avPassCol)} ms`,
        value: spd,
        display: `${fmtNum(spd, 0)}× faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Ordered windows views (3 views)
  const wvQueryCol = colIndex(winViews, /^Query ms$/i);
  const wvPassCol = colIndex(winViews, /^Pass median ms$/i);
  const wvMaxCol = colIndex(winViews, /^Pass max ms$/i);
  const wvSpdCol = colIndex(winViews, /^Query \/ pass$/i);
  const winViewBars: BenchmarkBar[] = sortBars(
    winViews.rows.map((r) => {
      const view = cell(r, 0);
      const spd = parseLeadingNumber(cell(r, wvSpdCol));
      return {
        label: view,
        detail: `query ${cell(r, wvQueryCol)} ms → pass ${cell(r, wvPassCol)} ms (refill max ${cell(r, wvMaxCol)} ms)`,
        value: spd,
        display: `${fmtNum(spd, 0)}× faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Provenance annotations (team-sizes & team-ages across none/count/lineage/why)
  const prProvCol = colIndex(provTable, /^Provenance$/i);
  const prPassCol = colIndex(provTable, /^Pass median ms$/i);
  const prStateCol = colIndex(provTable, /^State MiB$/i);
  const provBars: BenchmarkBar[] = sortBars(
    provTable.rows
      .filter((r) => r[0] === "team-sizes" || r[0] === "team-ages")
      .map((r) => {
        const ms = parsePositivePlainDecimal(cell(r, prPassCol));
        return {
          label: `${cell(r, 0)} · ${cell(r, prProvCol)}`,
          detail: `${cell(r, prStateCol)} MiB state`,
          value: ms,
          display: fmtMs(ms),
        };
      }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Persistent collections (PMap/AppendVec ratio over imbl at 1M entries, 7 rows)
  const pc10kCol = colIndex(pcolTable, /^10,000 entries$/i);
  const pc1mCol = colIndex(pcolTable, /^1,000,000 entries$/i);
  const parseRatioPair = (raw: string, ctx: string): number => {
    const parts = raw.split(",").map((s) => parsePositivePlainDecimal(s.trim(), ctx));
    if (parts.length === 0) throw new Error(`benchmark-charts: empty ratio cell for ${ctx}`);
    return parts.reduce((sum, v) => sum + v, 0) / parts.length;
  };
  const pcolBars: BenchmarkBar[] = sortBars(
    pcolTable.rows.map((r) => {
      const label = cell(r, 0);
      const pair1m = cell(r, pc1mCol);
      const pair10k = cell(r, pc10kCol);
      const ratio = parseRatioPair(pair1m, `persistent collections ${label}`);
      return {
        label,
        detail: `1M: ${pair1m} · 10k: ${pair10k}`,
        value: ratio,
        display: `${ratio.toFixed(2)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Writes & Updates",
    heading: "Durable commits, mixed load, indexed group commit, incremental views and collections",
    summary: "Measure durable commit throughput, read/write interference, indexed group commit scaling and incremental view maintenance.",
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
            id: "writes-churn-10m",
            title: "5,000-commit churn · 10.5M triples",
            subtitle: "Higher is better · commits/s (tie with unsynced Oxigraph)",
            direction: "higher",
            headline: churn10mBars.find((b) => b.highlight)!.display,
            badge: peerBadge(churn10mBars, "higher"),
            bars: churn10mBars,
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
          {
            id: "writes-mixed-writes-10m",
            title: "Mixed-load write throughput · 10.5M (tradeoff)",
            subtitle: "Higher is better · unsynced Oxigraph leads writes while completing 0 reads/s",
            direction: "higher",
            headline: mixW10Bars.find((b) => b.highlight)!.display,
            badge: peerBadge(mixW10Bars, "higher"),
            badgeTone: "caution",
            bars: mixW10Bars,
          },
          {
            id: "writes-serial-commits",
            title: "Serial single-triple durable commits · 1.05M & 10.5M",
            subtitle: "Lower is better · Sparkles synced median ms (p90 & unsynced Oxigraph in detail)",
            direction: "lower",
            headline: serialBars[0]!.display,
            badge: "Synced WAL + vocab",
            badgeTone: "neutral",
            bars: serialBars,
          },
        ],
      },
      {
        label: "Group Commit & Indexed",
        charts: [
          {
            id: "writes-gc-tput",
            title: "Concurrent durable writers · 10.5M throughput",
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
            id: "writes-gc-tput-1m",
            title: "Concurrent durable writers · 1.05M throughput",
            subtitle: "Higher is better · synchronized tx/s (1.05M)",
            direction: "higher",
            headline: `${fmtNum(gc16Grp1m, 0)} tx/s`,
            badge: `${fmtRatio(speedupRatio(gc16Grp1m, gc16Ord1m, "higher"))} with 16 writers`,
            bars: [
              { label: "16 writers (grouped)", value: gc16Grp1m, display: `${fmtNum(gc16Grp1m, 0)} tx/s`, highlight: true },
              { label: "4 writers (grouped)", value: gc4Grp1m, display: `${fmtNum(gc4Grp1m, 0)} tx/s`, highlight: true },
              { label: "4 writers (ordinary)", value: gc4Ord1m, display: `${fmtNum(gc4Ord1m, 0)} tx/s` },
              { label: "16 writers (ordinary)", value: gc16Ord1m, display: `${fmtNum(gc16Ord1m, 0)} tx/s` },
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
          {
            id: "writes-indexed-4w",
            title: "Indexed group commit · 4 writers across 6 cells (Forge)",
            subtitle: "Higher is better · grouped tx/s (all 6 throughput & memory gates met)",
            direction: "higher",
            headline: idx4wBars[0]!.display,
            badge: "1.50×–2.38× vs ordinary",
            bars: idx4wBars,
          },
          {
            id: "writes-http-snapshot",
            title: "Single-client HTTP write snapshot · effective changes/s",
            subtitle: "Higher is better · log scale · 1 vs 100 quads per request",
            direction: "higher",
            scale: "log",
            headline: httpSnapBars[0]!.display,
            badge: "100-quad batches",
            bars: httpSnapBars,
          },
        ],
      },
      {
        label: "Incremental Views & Collections",
        charts: [
          {
            id: "writes-incr-views-1m",
            title: "Incremental views · 1M people (Atlas)",
            subtitle: "Higher is better · log scale · query / maintained-pass speedup",
            direction: "higher",
            scale: "log",
            headline: incrView1mBars[0]!.display,
            badge: "4/5 views > 100× target",
            bars: incrView1mBars,
          },
          {
            id: "writes-incr-paths",
            title: "Incremental property-path views · 200k people",
            subtitle: "Higher is better · log scale · query / maintained-pass speedup",
            direction: "higher",
            scale: "log",
            headline: pathViewBars[0]!.display,
            badge: "Fixed-point operator",
            bars: pathViewBars,
          },
          {
            id: "writes-incr-aggs",
            title: "Aggregates & correlated EXISTS views · 200k people (stanley)",
            subtitle: "Higher is better · log scale · query / maintained-pass speedup",
            direction: "higher",
            scale: "log",
            headline: aggViewBars[0]!.display,
            badge: "0 recompute nodes",
            bars: aggViewBars,
          },
          {
            id: "writes-incr-windows",
            title: "Ordered window views · 200k people (wally)",
            subtitle: "Higher is better · query / maintained-pass speedup",
            direction: "higher",
            headline: winViewBars[0]!.display,
            badge: "100-row reserve",
            bars: winViewBars,
          },
          {
            id: "writes-incr-prov",
            title: "Provenance annotations · pass median (200k people)",
            subtitle: "Lower is better · none / count / lineage / why modes",
            direction: "lower",
            headline: provBars[0]!.display,
            badge: "< 0.04 ms all modes",
            bars: provBars,
          },
          {
            id: "writes-persistent-collections",
            title: "Persistent collections · PMap/AppendVec over imbl 7.0.2 (1M entries)",
            subtitle: "Lower is better · PMap / imbl latency ratio (< 1.00× is faster)",
            direction: "lower",
            headline: pcolBars[0]!.display,
            badge: "2-run mean on wally",
            badgeTone: "brand",
            bars: pcolBars,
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
  const jvmOps = requireTable(tables, (t) => /^JVM$/i.test(t.heading) && /Operation, µs/i.test(t.headers[0] ?? ""), "JVM JNI ops");
  const py = requireTable(tables, (t) => /^Python$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "Python bindings");
  const node = requireTable(tables, (t) => /^Node\.js$/i.test(t.heading) && /Case, ms/i.test(t.headers[0] ?? ""), "Node bindings");
  const pyPerCall = requireTable(tables, (t) => /Per-call costs/i.test(t.heading) && /Python, per call/i.test(t.headers[0] ?? ""), "Python per-call");
  const nodePerCall = requireTable(tables, (t) => /Per-call costs/i.test(t.heading) && /Node\.js, per call/i.test(t.headers[0] ?? ""), "Node.js per-call");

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
    unit: "ms" | "s" | "mib" = "ms",
  ): BenchmarkChart => {
    const row = requireRow(table, (r) => rowPattern.test(r[0] ?? ""), title);
    const fmt = unit === "mib" ? fmtMiB : unit === "s" ? fmtSec : fmtMs;
    const bars = engineBarsFromRow(
      table,
      row,
      cols,
      unit === "mib" ? parseLeadingNumber : parsePositivePlainDecimal,
      fmt,
      "lower",
    );
    const sp = bars.find((b) => b.highlight)!;
    const scale = autoScale(bars);
    const badge = peerBadge(bars, "lower");
    const isCaution = Boolean(badge && /\b(above|below)\b/i.test(badge));
    const unitDesc = unit === "mib" ? "peak RSS MiB" : unit === "s" ? "N-Triples load time (s)" : "median ms";
    return {
      id,
      title,
      subtitle: `Lower is better · ${scale === "log" ? "log scale · " : ""}${unitDesc}`,
      direction: "lower",
      scale,
      headline: sp.display,
      ...(badge ? { badge } : {}),
      ...(isCaution ? { badgeTone: "caution" as const } : {}),
      bars,
    };
  };

  const starRow = requireRow(jvm, (r) => /^star-lookup$/i.test(r[0] ?? ""), "JVM star-lookup");
  const jvmStarBars = engineBarsFromRow(jvm, starRow, jvmCols, parsePositivePlainDecimal, fmtMs, "lower");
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

  const jvmOpsBars: BenchmarkBar[] = sortBars(
    jvmOps.rows.map((r) => {
      const op = cell(r, 0);
      const spUs = parsePositivePlainDecimal(cell(r, 1));
      const tdbUs = parsePositivePlainDecimal(cell(r, 2));
      const timUs = parsePositivePlainDecimal(cell(r, 3));
      return {
        label: op,
        detail: `TDB2 ${fmtUs(tdbUs)} · TIM ${fmtUs(timUs)}`,
        value: spUs,
        display: fmtUs(spUs),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pyPerCallBars: BenchmarkBar[] = sortBars(
    pyPerCall.rows.map((r) => {
      const op = cell(r, 0);
      const spUs = parseTimeUs(cell(r, 1));
      const oxUs = parseTimeUs(cell(r, 2));
      return {
        label: op,
        detail: `pyoxigraph ${fmtUs(oxUs)}`,
        value: spUs,
        display: fmtUs(spUs),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const nodePerCallBars: BenchmarkBar[] = sortBars(
    nodePerCall.rows.map((r) => {
      const op = cell(r, 0);
      const spUs = parseTimeUs(cell(r, 1));
      const n3Us = parseTimeUs(cell(r, 2));
      return {
        label: op,
        detail: `N3.js Store ${fmtUs(n3Us)}`,
        value: spUs,
        display: fmtUs(spUs),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Embedded Language Bindings",
    heading: "Full JVM, Python and Node.js binding suites plus per-call micro-benchmarks",
    summary: "Run all queries, bulk loads, RSS checks and per-call native-boundary operations across JVM (Jena), Python and Node.js.",
    tabs: [
      {
        label: "JVM (Jena)",
        charts: [
          jvmStarChart,
          makeBindingChart(jvm, jvmCols, "bind-jvm-load", /^Load the N-Triples/i, "N-Triples bulk load", "s"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-count", /^count-all$/i, "count-all"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-star-join", /^star-join$/i, "star-join"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-group-avg", /^group-avg$/i, "group-avg"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-order", /^order-by-full$/i, "order-by-full"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-export", /^export-500k$/i, "export-500k"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-knows", /^knows-reach$/i, "knows-reach (tradeoff)"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-values", /^values-star$/i, "values-star (tradeoff)"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-emp", /^employee-docs$/i, "employee-docs (tradeoff)"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-rss", /Peak RSS, load process/i, "Load process peak RSS", "mib"),
          makeBindingChart(jvm, jvmCols, "bind-jvm-read-rss", /Peak RSS, read process/i, "Read process peak RSS", "mib"),
          {
            id: "bind-jvm-percall",
            title: "JVM JNI point operations · 7 micro-benchmarks (1T, µs)",
            subtitle: "Lower is better · log scale · Sparkles in-memory JNI median µs",
            direction: "lower",
            scale: "log",
            headline: jvmOpsBars[0]!.display,
            badge: "1.68M contains/s at 4T",
            badgeTone: "neutral",
            bars: jvmOpsBars,
          },
        ],
      },
      {
        label: "Python",
        charts: [
          makeBindingChart(py, pyCols, "bind-py-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(py, pyCols, "bind-py-star", /^star-join$/i, "star-join"),
          makeBindingChart(py, pyCols, "bind-py-export", /^export-500k$/i, "export-500k"),
          makeBindingChart(py, pyCols, "bind-py-load", /^Load the N-Triples/i, "N-Triples bulk load", "s"),
          makeBindingChart(py, pyCols, "bind-py-count", /^count-all$/i, "count-all"),
          makeBindingChart(py, pyCols, "bind-py-group-avg", /^group-avg$/i, "group-avg"),
          makeBindingChart(py, pyCols, "bind-py-order", /^order-by-full$/i, "order-by-full"),
          makeBindingChart(py, pyCols, "bind-py-star-lookup", /^star-lookup$/i, "star-lookup"),
          makeBindingChart(py, pyCols, "bind-py-emp", /^employee-docs$/i, "employee-docs"),
          makeBindingChart(py, pyCols, "bind-py-knows", /^knows-reach$/i, "knows-reach (tradeoff)"),
          makeBindingChart(py, pyCols, "bind-py-values", /^values-star$/i, "values-star (tradeoff)"),
          makeBindingChart(py, pyCols, "bind-py-load-rss", /Peak RSS, load process/i, "Load process peak RSS", "mib"),
          makeBindingChart(py, pyCols, "bind-py-read-rss", /Peak RSS, read process/i, "Read process peak RSS (tradeoff)", "mib"),
          {
            id: "bind-py-percall",
            title: "Python per-call operations · 6 micro-benchmarks (Forge)",
            subtitle: "Lower is better · log scale · native sparkles median latency",
            direction: "lower",
            scale: "log",
            headline: pyPerCallBars[0]!.display,
            badge: "1.7× faster on `in`",
            badgeTone: "neutral",
            bars: pyPerCallBars,
          },
        ],
      },
      {
        label: "Node.js",
        charts: [
          makeBindingChart(node, nodeCols, "bind-node-star", /^star-join$/i, "star-join"),
          makeBindingChart(node, nodeCols, "bind-node-2hop", /^two-hop-count$/i, "two-hop-count"),
          makeBindingChart(node, nodeCols, "bind-node-rss", /Peak RSS, read process/i, "Read process peak RSS", "mib"),
          makeBindingChart(node, nodeCols, "bind-node-load", /^Load the N-Triples/i, "N-Triples bulk load", "s"),
          makeBindingChart(node, nodeCols, "bind-node-count", /^count-all$/i, "count-all"),
          makeBindingChart(node, nodeCols, "bind-node-group-avg", /^group-avg$/i, "group-avg"),
          makeBindingChart(node, nodeCols, "bind-node-order", /^order-by-full$/i, "order-by-full"),
          makeBindingChart(node, nodeCols, "bind-node-export", /^export-500k$/i, "export-500k (N3.js tradeoff)"),
          makeBindingChart(node, nodeCols, "bind-node-knows", /^knows-reach$/i, "knows-reach (tradeoff)"),
          makeBindingChart(node, nodeCols, "bind-node-star-lookup", /^star-lookup$/i, "star-lookup (tradeoff)"),
          makeBindingChart(node, nodeCols, "bind-node-values", /^values-star$/i, "values-star (tradeoff)"),
          makeBindingChart(node, nodeCols, "bind-node-emp", /^employee-docs$/i, "employee-docs (tradeoff)"),
          makeBindingChart(node, nodeCols, "bind-node-load-rss", /Peak RSS, load process/i, "Load process peak RSS", "mib"),
          {
            id: "bind-node-percall",
            title: "Node.js per-call operations · 7 micro-benchmarks",
            subtitle: "Lower is better · log scale · @sparkles-rdf/engine median latency",
            direction: "lower",
            scale: "log",
            headline: nodePerCallBars[0]!.display,
            badge: "2.1× faster full scan",
            badgeTone: "neutral",
            bars: nodePerCallBars,
          },
        ],
      },
    ],
  };
}

function buildNaturalLanguageCharts(docsDir: string): BenchmarkChartSection {
  const fullPath = path.join(docsDir, "benchmarks/natural-language/RESULTS.md");
  const rawMd = readChartText(fullPath);
  const tables = parseMarkdownTables(rawMd);

  // ---- 1. Dec 24 Multi-Model Ask on 8 Domain RDF Packs -----------------------
  const packSummary = requireTable(
    tables,
    (t) => t.headers.includes("8-pack strict") && t.headers.includes("6-pack strict"),
    "Ask on domain RDF packs summary",
  );
  const perPackTable = requireTable(
    tables,
    (t) => /Per-pack strict accuracy/i.test(t.heading) && t.headers.includes("agent-memory"),
    "Per-pack strict accuracy",
  );

  const p8StrictCol = colIndex(packSummary, /^8-pack strict$/i);
  const p8CostCol = colIndex(packSummary, /^8-pack cost$/i);
  const pCostCorrCol = colIndex(packSummary, /^Cost per correct$/i);
  const p8E2eCol = colIndex(packSummary, /^8-pack end-to-end$/i);
  const p6StrictCol = colIndex(packSummary, /^6-pack strict$/i);
  const p6CostCol = colIndex(packSummary, /^6-pack cost$/i);

  const splitModelAndCap = (rawModel: string): { label: string; capNote?: string } => {
    const m = /^(.+?)\s*\(([^)]+)\)\s*$/.exec(rawModel.trim());
    if (!m) return { label: rawModel.trim() };
    return { label: m[1]!.trim(), capNote: m[2]!.trim() };
  };
  const joinNotes = (...parts: (string | undefined)[]): string | undefined => {
    const clean = parts.filter((p): p is string => Boolean(p && p.trim()));
    return clean.length > 0 ? clean.join(" · ") : undefined;
  };
  const extractPackCountNote = (rawCell: string): string | undefined => {
    const m = /\((\d+\s+packs?)\)/i.exec(rawCell);
    return m ? m[1] : undefined;
  };

  const pack8StrictBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const rawCell = cell(r, p8StrictCol);
      if (isMissingCell(rawCell)) {
        const note = joinNotes("6 packs only", capNote);
        return { label, value: 0, display: formatMissingCell(rawCell), missing: true, ...(note ? { note } : {}) };
      }
      const frac = parseFraction(rawCell);
      const packNote = extractPackCountNote(rawCell);
      const note = joinNotes(packNote, capNote);
      return {
        label,
        value: frac.pct,
        display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
        ...(note ? { note } : {}),
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pack6StrictBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const frac = parseFraction(cell(r, p6StrictCol));
      return {
        label,
        value: frac.pct,
        display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
        ...(capNote ? { note: capNote } : {}),
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pack8E2eBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const rawCell = cell(r, p8E2eCol);
      if (isMissingCell(rawCell)) {
        const note = joinNotes("6 packs only", capNote);
        return { label, value: 0, display: formatMissingCell(rawCell), missing: true, ...(note ? { note } : {}) };
      }
      const frac = parseFraction(rawCell);
      const packNote = extractPackCountNote(rawCell);
      const note = joinNotes(packNote, capNote);
      return {
        label,
        value: frac.pct,
        display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
        ...(note ? { note } : {}),
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const packCostPerCorrectBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const rawCell = cell(r, pCostCorrCol);
      const cost = parseDollar(rawCell);
      const packNote = extractPackCountNote(rawCell);
      const note = joinNotes(packNote, capNote);
      return {
        label,
        value: cost,
        display: fmtUsd(cost),
        ...(note ? { note } : {}),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pack6SpendBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const cost = parseDollar(cell(r, p6CostCol));
      return {
        label,
        value: cost,
        display: fmtUsd(cost),
        ...(capNote ? { note: capNote } : {}),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const pack8SpendBars: BenchmarkBar[] = sortBars(
    packSummary.rows.map((r) => {
      const { label, capNote } = splitModelAndCap(cell(r, 0));
      const rawCell = cell(r, p8CostCol);
      if (isMissingCell(rawCell)) {
        const note = joinNotes("6 packs only", capNote);
        return { label, value: 0, display: formatMissingCell(rawCell), missing: true, ...(note ? { note } : {}) };
      }
      const cost = parseDollar(rawCell);
      const packNote = extractPackCountNote(rawCell);
      const note = joinNotes(packNote, capNote);
      return {
        label,
        value: cost,
        display: fmtUsd(cost),
        ...(note ? { note } : {}),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const makePerPackModelBars = (packHeaderRe: RegExp, heliumNoteOverride?: string): BenchmarkBar[] => {
    const col = colIndex(perPackTable, packHeaderRe);
    return sortBars(
      perPackTable.rows.map((r) => {
        const { label, capNote } = splitModelAndCap(cell(r, 0));
        const rawCell = cell(r, col);
        const note = /Helium/i.test(label) && heliumNoteOverride ? heliumNoteOverride : capNote;
        if (isMissingCell(rawCell)) {
          return { label, value: 0, display: formatMissingCell(rawCell), missing: true, ...(note ? { note } : {}) };
        }
        const frac = parseFraction(rawCell);
        return {
          label,
          value: frac.pct,
          display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
          ...(note ? { note } : {}),
        };
      }),
      "higher",
    ).map((b, i) => ({ ...b, highlight: i === 0 }));
  };

  const agentMemoryBars = makePerPackModelBars(/^agent-memory$/i, "16k");
  const multiDomainBars = makePerPackModelBars(/^multi-domain$/i, "4k cap");

  const opus56PerPackRow = requireRow(perPackTable, (r) => /Claude Opus 5\.6/i.test(r[0] ?? ""), "Opus 5.6 per-pack");
  const opus56ByPackBars: BenchmarkBar[] = sortBars(
    perPackTable.headers.slice(1).map((packName, i) => {
      const frac = parseFraction(cell(opus56PerPackRow, i + 1));
      return {
        label: packName,
        value: frac.pct,
        display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Gemini 4k -> 16k output cap audit on multi-domain-combined
  const capAuditMatch = /before-and-after cap comparison \(`(\d+)\/(\d+)` at 4,096 output tokens to `(\d+)\/(\d+)` at 16,384\)/i.exec(rawMd);
  if (!capAuditMatch) {
    throw new Error("benchmark-charts: missing Gemini 4k -> 16k cap audit figures in natural-language/RESULTS.md");
  }
  const neon4kNum = Number(capAuditMatch[1]);
  const neon4kDen = Number(capAuditMatch[2]);
  const neon16kNum = Number(capAuditMatch[3]);
  const neon16kDen = Number(capAuditMatch[4]);
  const heliumMdRow = requireRow(perPackTable, (r) => /Gemini 4 Helium/i.test(r[0] ?? ""), "Gemini 4 Helium multi-domain");
  const heliumMd = parseFraction(cell(heliumMdRow, colIndex(perPackTable, /^multi-domain$/i)));
  const geminiCapBars: BenchmarkBar[] = [
    {
      label: "Gemini 4 Neon (16,384 cap)",
      value: (neon16kNum / neon16kDen) * 100,
      display: `${neon16kNum}/${neon16kDen} (${fmtPct((neon16kNum / neon16kDen) * 100)})`,
      highlight: true,
    },
    {
      label: "Gemini 4 Helium (4,096 cap)",
      value: heliumMd.pct,
      display: `${heliumMd.num}/${heliumMd.den} (${fmtPct(heliumMd.pct)})`,
      note: "no 16k rerun",
    },
    {
      label: "Gemini 4 Neon (4,096 cap)",
      value: (neon4kNum / neon4kDen) * 100,
      display: `${neon4kNum}/${neon4kDen} (${fmtPct((neon4kNum / neon4kDen) * 100)})`,
      note: "14 schema fails",
    },
  ];

  // ---- 2. Dec 25 Multi-Model GraphRAG Sweep ----------------------------------
  const grTable = requireTable(
    tables,
    (t) => t.headers.includes("Order agreement") && t.headers.includes("Median fine latency"),
    "Multi-model GraphRAG comparison",
  );
  const grJudgeCol = colIndex(grTable, /^Judge model$/i);
  const grLocalCol = colIndex(grTable, /^vs Local/i);
  const grBm25Col = colIndex(grTable, /^vs BM25/i);
  const grCoarseCol = colIndex(grTable, /^vs Coarse/i);
  const grOrderCol = colIndex(grTable, /^Order agreement$/i);
  const grLatCol = colIndex(grTable, /^Median fine latency$/i);
  const grSpendCol = colIndex(grTable, /^Status and spend$/i);

  const buildGrWinBars = (col: number): BenchmarkBar[] =>
    grTable.rows.map((r) => {
      const model = cell(r, 0);
      const judge = cell(r, grJudgeCol);
      const [c, d, e, dir] = parseFourCriteria(cell(r, col));
      const meanPct = ((c + d + e + dir) / 4) * 100;
      return {
        label: model,
        note: `judge: ${judge}`,
        detail: `C ${Math.round(c * 100)}% · D ${Math.round(d * 100)}% · E ${Math.round(e * 100)}% · Dir ${Math.round(dir * 100)}%`,
        value: meanPct,
        display: fmtPct(meanPct),
      };
    });

  const rangePct = (bars: readonly BenchmarkBar[]): string => {
    const vals = bars.map((b) => b.value);
    return `${Math.min(...vals).toFixed(1)}–${Math.max(...vals).toFixed(1)}%`;
  };

  const grBm25Bars = buildGrWinBars(grBm25Col);
  const grLocalBars = buildGrWinBars(grLocalCol);
  const grCoarseBars = buildGrWinBars(grCoarseCol);

  const grOrderBars: BenchmarkBar[] = grTable.rows.map((r) => {
    const model = cell(r, 0);
    const judge = cell(r, grJudgeCol);
    const frac = parseFraction(cell(r, grOrderCol));
    return {
      label: model,
      note: `judge: ${judge}`,
      value: frac.pct,
      display: `${frac.num}/${frac.den} (${fmtPct(frac.pct)})`,
    };
  });

  const heliumFineLatMatch =
    /Gemini 4 Helium \(`org`\):[^\n]*?median latencies[^\n]*?([^\s,()]+)\s*s fine/i.exec(rawMd);
  if (!heliumFineLatMatch) {
    throw new Error("benchmark-charts: missing Gemini 4 Helium GraphRAG fine latency in natural-language/RESULTS.md");
  }
  const heliumFineSec = parsePositivePlainDecimal(heliumFineLatMatch[1]!, "Gemini 4 Helium GraphRAG latency");
  const grLatencyBars: BenchmarkBar[] = sortBars(
    [
      ...grTable.rows.map((r) => {
        const model = cell(r, 0);
        const sec = parseTimeMs(cell(r, grLatCol)) / 1000;
        return { label: model, value: sec, display: fmtSec(sec) };
      }),
      {
        label: "Gemini 4 Helium",
        value: heliumFineSec,
        display: fmtSec(heliumFineSec),
        note: "answers only · judge failed",
      },
    ],
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const grSpendBars: BenchmarkBar[] = sortBars(
    grTable.rows.map((r) => {
      const model = cell(r, 0);
      const statusCell = cell(r, grSpendCol);
      const usd = parseDollar(statusCell);
      const isComplete = /^Complete\b/i.test(statusCell);
      const note = isComplete
        ? "all phases complete"
        : /Opus/i.test(model)
          ? "partial · verdicts done ($15 cap)"
          : "partial · verdicts done";
      return {
        label: model,
        value: usd,
        display: fmtUsd(usd),
        note,
        highlight: isComplete,
      };
    }),
    "lower",
  );

  // GPT-6.2 Sol complete-run citation grounding & auto scope routing
  const citedMatch = /`global-fine`\s+([\d,]+)\/([\d,]+)/i.exec(rawMd);
  const globalRouteMatch = /classified (\d+)\/(\d+) global questions as global \(([\d.]+)% recall/i.exec(rawMd);
  const localRouteMatch = /(\d+)\/(\d+) local questions as local \(([\d.]+)% recall/i.exec(rawMd);
  const claimsMatch = /(\d+)\/(\d+) claims \(([\d.]+)%\) were judged fully supported,\s*(\d+)\s*\(([\d.]+)%\) partly supported/i.exec(rawMd);
  if (!citedMatch || !globalRouteMatch || !localRouteMatch || !claimsMatch) {
    throw new Error("benchmark-charts: missing GPT-6.2 Sol GraphRAG grounding metrics in natural-language/RESULTS.md");
  }
  const citedNum = Number(citedMatch[1]!.replace(/,/g, ""));
  const citedDen = Number(citedMatch[2]!.replace(/,/g, ""));
  const fullClaimsNum = Number(claimsMatch[1]);
  const fullClaimsDen = Number(claimsMatch[2]);
  const fullClaimsPct = Number(claimsMatch[3]);
  const partClaimsNum = Number(claimsMatch[4]);
  const supportedClaimsPct = ((fullClaimsNum + partClaimsNum) / fullClaimsDen) * 100;
  const citedPct = (citedNum / citedDen) * 100;
  const grGroundingBars: BenchmarkBar[] = [
    {
      label: "Cited facts verified",
      value: citedPct,
      display: `${citedNum.toLocaleString("en-US")}/${citedDen.toLocaleString("en-US")} (${citedPct === 100 ? "100%" : fmtPct(citedPct)})`,
      highlight: true,
    },
    {
      label: "Local scope routing recall",
      value: Number(localRouteMatch[3]),
      display: `${localRouteMatch[1]}/${localRouteMatch[2]} (${localRouteMatch[3]}%)`,
    },
    {
      label: "Fine claims supported (full + partial)",
      value: supportedClaimsPct,
      display: `${fullClaimsNum + partClaimsNum}/${fullClaimsDen} (${fmtPct(supportedClaimsPct)})`,
    },
    {
      label: "Global scope routing recall",
      value: Number(globalRouteMatch[3]),
      display: `${globalRouteMatch[1]}/${globalRouteMatch[2]} (${globalRouteMatch[3]}%)`,
    },
    {
      label: "Fine claims fully supported",
      value: fullClaimsPct,
      display: `${fullClaimsNum}/${fullClaimsDen} (${fmtPct(fullClaimsPct)})`,
    },
  ];

  // ---- 3. Historical DBpedia (Nov 2026) & Oct 24 GraphRAG Baseline -----------
  const providerTables = tables.filter(
    (t) => /Ask across providers/i.test(t.heading) && t.headers.includes("Macro-F1"),
  );
  if (providerTables.length < 3) {
    throw new Error(`benchmark-charts: expected 3 Ask provider tables, found ${providerTables.length}`);
  }
  const qaldTable = providerTables[0]!;
  const db25Table = providerTables[1]!;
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

  const buildProviderAccBars = (table: ParsedTable, total: number): BenchmarkBar[] => {
    const sCol = colIndex(table, /^Strict$/);
    const bCol = colIndex(table, /^Build$/);
    return sortBars(
      table.rows
        .filter((r) => /Final|d51f1c0d/i.test(cell(r, bCol)) && !/Deferred/i.test(cell(r, sCol)))
        .map((r) => {
          const model = cell(r, 0);
          const strictCell = cell(r, sCol);
          const pctMatch = /\((\d+(?:\.\d+)?)%\)/.exec(strictCell);
          const count = parseLeadingNumber(strictCell);
          const pct = pctMatch ? Number(pctMatch[1]) : (count / total) * 100;
          return {
            label: model,
            value: pct,
            display: `${count}/${total} (${Math.round(pct)}%)`,
          };
        }),
      "higher",
    ).map((b, i) => ({ ...b, highlight: i === 0 }));
  };

  const sortedQald = buildProviderAccBars(qaldTable, 107);
  const sortedDb25 = buildProviderAccBars(db25Table, 74);

  const repairTable = requireTable(
    tables,
    (t) => /Ask repair options/i.test(t.heading) && t.headers.includes("Mean"),
    "Ask repair options",
  );
  const repMeanCol = colIndex(repairTable, /^Mean$/);
  const repCostCol = colIndex(repairTable, /Cost per question/i);
  const repDefCol = colIndex(repairTable, /^Default$/);
  const repairBars: BenchmarkBar[] = sortBars(
    repairTable.rows.map((r) => {
      const opt = cell(r, 0);
      const mean = parseLeadingNumber(cell(r, repMeanCol));
      const cost = cell(r, repCostCol);
      const def = cell(r, repDefCol);
      const note = def ? `${def.toLowerCase()} · ${cost}/q` : `${cost}/q`;
      return {
        label: opt,
        value: (mean / 51) * 100,
        display: `${mean.toFixed(1)}/51 (${fmtPct((mean / 51) * 100)})`,
        note,
        highlight: /^On$/i.test(def),
      };
    }),
    "higher",
  );

  const globalTable = requireTable(
    tables,
    (t) => /Global answering/i.test(t.heading) && t.headers.includes("Comprehensiveness"),
    "Global answering baseline",
  );
  const gLocal = parseLeadingNumber(cell(requireRow(globalTable, (r) => /Local Ask/i.test(r[0] ?? ""), "vs Local Ask"), 1)) * 100;
  const gBm25 = parseLeadingNumber(cell(requireRow(globalTable, (r) => /BM25/i.test(r[0] ?? ""), "vs BM25"), 1)) * 100;
  const gCoarse = parseLeadingNumber(cell(requireRow(globalTable, (r) => /coarsest/i.test(r[0] ?? ""), "vs Coarse"), 1)) * 100;

  const sortedUnseen = sortBars(unseenAccBars, "higher").map((b, i) => ({ ...b, highlight: i === 0 }));
  const sortedCost = sortBars(unseenCostBars, "lower").map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Natural-Language Questions",
    heading: "Multi-model Ask on 8 domain RDF packs and GraphRAG global answering",
    summary: "Compare strict accuracy, end-to-end accuracy, cost per correct answer and GraphRAG win rates across Anthropic, OpenAI and Gemini models.",
    tabs: [
      {
        label: "Ask 8-Pack (Dec 24)",
        charts: [
          {
            id: "nl-packs-8-strict",
            title: "8-pack strict accuracy · 245 answerable questions",
            subtitle: "Higher is better · Dec 24 multi-model sweep (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: pack8StrictBars[0]!.display,
            badge: pack8StrictBars[0]!.label,
            bars: pack8StrictBars,
            caption: "Gemini 4 Helium ran 7 packs (omitting demo) with a 4k/16k output-token mix; Gemini 4 Neon ran 6 packs at 16k.",
          },
          {
            id: "nl-packs-6-strict",
            title: "6-pack common-subset strict accuracy · 159 answerable",
            subtitle: "Higher is better · all 10 models on the same 6 packs (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: pack6StrictBars[0]!.display,
            badge: pack6StrictBars[0]!.label,
            bars: pack6StrictBars,
            caption: "Shared subset where Gemini 4 Neon also completed; Helium mixed 4k on multi-domain-combined with 16k on the other 5 packs.",
          },
          {
            id: "nl-packs-8-e2e",
            title: "8-pack end-to-end accuracy · 300 questions",
            subtitle: "Higher is better · answerable + 26 clarifications + 29 unanswerables",
            direction: "higher",
            maxValue: 100,
            headline: pack8E2eBars[0]!.display,
            badge: pack8E2eBars[0]!.label,
            bars: pack8E2eBars,
          },
          {
            id: "nl-packs-gemini-cap",
            title: "Gemini output-cap audit · multi-domain-combined (36 Qs)",
            subtitle: "Higher is better · 4,096 vs 16,384 output token cap",
            direction: "higher",
            maxValue: 100,
            headline: geminiCapBars[0]!.display,
            badge: `+${neon16kNum - neon4kNum} answers at 16k`,
            bars: geminiCapBars,
            caption: `On multi-domain-combined, raising Gemini 4 Neon from 4,096 to 16,384 output tokens lifted strict accuracy from ${neon4kNum}/${neon4kDen} to ${neon16kNum}/${neon16kDen}; Gemini 4 Helium did not rerun at 16,384.`,
          },
        ],
      },
      {
        label: "Ask Cost & Per-Pack",
        charts: [
          {
            id: "nl-packs-cost-per-correct",
            title: "Ask cost per correct answer · domain RDF packs",
            subtitle: "Lower is better · log scale · USD per strictly correct answer",
            direction: "lower",
            scale: "log",
            headline: packCostPerCorrectBars[0]!.display,
            badge: packCostPerCorrectBars[0]!.label,
            bars: packCostPerCorrectBars,
            caption: "GPT-6.1 Terra trails GPT-6.2 Sol by one answer across all 8 packs (199 vs 200) at 64% of the cost per correct answer.",
          },
          {
            id: "nl-packs-6-spend",
            title: "6-pack common-subset total spend",
            subtitle: "Lower is better · log scale · USD across the same 198 questions",
            direction: "lower",
            scale: "log",
            headline: pack6SpendBars[0]!.display,
            badge: pack6SpendBars[0]!.label,
            bars: pack6SpendBars,
          },
          {
            id: "nl-packs-8-spend",
            title: "8-pack total spend per model",
            subtitle: "Lower is better · log scale · USD across all 300 questions",
            direction: "lower",
            scale: "log",
            headline: pack8SpendBars[0]!.display,
            badge: pack8SpendBars[0]!.label,
            bars: pack8SpendBars,
            caption: "Gemini 4 Helium spend covers 7 packs ($5.48); Gemini 4 Neon was not run on agent-memory or demo.",
          },
          {
            id: "nl-packs-agent-memory",
            title: "Per-pack spotlight · agent-memory (27 answerable)",
            subtitle: "Higher is better · largest spread across frontier models",
            direction: "higher",
            maxValue: 100,
            headline: agentMemoryBars[0]!.display,
            badge: agentMemoryBars[0]!.label,
            bars: agentMemoryBars,
          },
          {
            id: "nl-packs-multi-domain",
            title: "Per-pack spotlight · multi-domain-combined (36 answerable)",
            subtitle: "Higher is better · cross-domain schema & query planning",
            direction: "higher",
            maxValue: 100,
            headline: multiDomainBars[0]!.display,
            badge: multiDomainBars[0]!.label,
            bars: multiDomainBars,
          },
          {
            id: "nl-packs-opus56-by-pack",
            title: "Claude Opus 5.6 strict accuracy across all 8 packs",
            subtitle: "Higher is better · per-pack breakdown (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: opus56ByPackBars[0]!.display,
            badge: "86.9% overall (213/245)",
            bars: opus56ByPackBars,
          },
        ],
      },
      {
        label: "GraphRAG Multi-Model (Dec 25)",
        charts: [
          {
            id: "nl-graphrag-vs-bm25",
            title: "GraphRAG fine vs BM25 · 4-criterion mean win rate",
            subtitle: "Higher is better · 30 org questions, bidirectional verdicts",
            direction: "higher",
            maxValue: 100,
            headline: rangePct(grBm25Bars),
            bars: grBm25Bars,
            caption: "Each row uses a different judge model, so win rates are not ranked across models; bars show the mean across Comprehensiveness, Diversity, Empowerment and Directness.",
          },
          {
            id: "nl-graphrag-vs-local",
            title: "GraphRAG fine vs Local Ask · 4-criterion mean win rate",
            subtitle: "Higher is better · 30 org questions, bidirectional verdicts",
            direction: "higher",
            maxValue: 100,
            headline: rangePct(grLocalBars),
            bars: grLocalBars,
            caption: "Each row uses a different judge model and is not ranked across models. Local Ask answered 12/30 global questions for Terra and 15/30 for Opus 5.6; remaining replies were clarifications or refusals.",
          },
          {
            id: "nl-graphrag-vs-coarse",
            title: "GraphRAG fine vs Coarse Global · 4-criterion mean win rate",
            subtitle: "Higher is better · 46 fine vs 7 coarse communities",
            direction: "higher",
            maxValue: 100,
            headline: rangePct(grCoarseBars),
            bars: grCoarseBars,
            caption: "Each row uses a different judge model and is not ranked across models. GPT-6.2 Sol's 95% bootstrap interval for coarse-vs-fine diversity (0.308–0.575) spans 0.5.",
          },
          {
            id: "nl-graphrag-latency",
            title: "GraphRAG median fine-level answer latency (wally)",
            subtitle: "Lower is better · seconds per global answer (same host)",
            direction: "lower",
            headline: grLatencyBars[0]!.display,
            badge: grLatencyBars[0]!.label,
            bars: grLatencyBars,
            caption: "Median fine latency is comparable across models on wally. Gemini 4 Helium completed all 120 answers (23.4 s fine median) before judge Gemini 4 Neon returned empty completions.",
          },
          {
            id: "nl-graphrag-order",
            title: "Pairwise judge order agreement · 720 criterion pairs",
            subtitle: "Higher is better · consistent verdicts across A/B swaps",
            direction: "higher",
            maxValue: 100,
            headline: rangePct(grOrderBars),
            bars: grOrderBars,
            caption: "Order agreement depends on each row's judge model and is not ranked across models.",
          },
          {
            id: "nl-graphrag-spend",
            title: "GraphRAG evaluation spend (USD · mixed completion)",
            subtitle: "Lower is better · partial runs stopped during auto-routing",
            direction: "lower",
            headline: grSpendBars.find((b) => b.highlight)!.display,
            badge: "GPT-6.2 Sol complete",
            badgeTone: "neutral",
            bars: grSpendBars,
            caption: "Spend is not apples-to-apples: GPT-6.2 Sol completed all phases; Terra hit a provider timeout and Opus 5.6 hit the $15 cap after verdicts.",
          },
          {
            id: "nl-graphrag-grounding",
            title: "GPT-6.2 Sol complete run · grounding & scope routing",
            subtitle: "Higher is better · cited facts, claim support & auto routing",
            direction: "higher",
            maxValue: 100,
            headline: "100% cited",
            badge: "4,995 / 4,995 facts exist",
            bars: grGroundingBars,
            caption: "29/30 global answers spanned multiple communities; 2/159 fine claims (1.3%) were judged unsupported.",
          },
        ],
      },
      {
        label: "DBpedia History (Nov 2026)",
        charts: [
          {
            id: "nl-unseen-acc",
            title: "DBpedia Unseen · 150 QALD-9-plus training questions (Nov 2026)",
            subtitle: "Higher is better · Final grounding build",
            direction: "higher",
            maxValue: 100,
            headline: sortedUnseen[0]!.display,
            badge: sortedUnseen[0]!.label,
            bars: sortedUnseen,
          },
          {
            id: "nl-unseen-cost",
            title: "DBpedia Unseen · cost per correct answer (Nov 2026)",
            subtitle: "Lower is better · log scale · USD per correct answer",
            direction: "lower",
            scale: "log",
            headline: sortedCost[0]!.display,
            badge: `${sortedCost[0]!.label} default`,
            bars: sortedCost,
          },
          {
            id: "nl-qald-acc",
            title: "DBpedia QALD-9-plus test · 107 questions (Nov 2026)",
            subtitle: "Higher is better · Final grounding build",
            direction: "higher",
            maxValue: 100,
            headline: sortedQald[0]!.display,
            badge: sortedQald[0]!.label,
            bars: sortedQald,
          },
          {
            id: "nl-db25-acc",
            title: "DBpedia Text2SPARQL'25 db25 · 74 questions (Nov 2026)",
            subtitle: "Higher is better · Final grounding build",
            direction: "higher",
            maxValue: 100,
            headline: sortedDb25[0]!.display,
            badge: sortedDb25[0]!.label,
            bars: sortedDb25,
          },
          {
            id: "nl-repair-options",
            title: "Ask repair options · Haiku 5.5 on 51 validation Qs (Nov 1)",
            subtitle: "Higher is better · 3-run mean strict accuracy",
            direction: "higher",
            maxValue: 100,
            headline: repairBars.find((b) => b.highlight)!.display,
            badge: "Exploration default on",
            bars: repairBars,
          },
          {
            id: "nl-global-win",
            title: "GraphRAG baseline win rate · Sonnet 5.5 (Oct 24, 2026)",
            subtitle: "Higher is better · comprehensiveness, Opus 5.5 judge",
            direction: "higher",
            maxValue: 100,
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
    footnote: "Dec 24–25 sweeps ran on wally (binary e50d361d, harness 2f590616) through a cost-capped proxy; Nov 2026 DBpedia baselines ran on local/stanley stores.",
  };
}

function buildMemoryCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/memory/RESULTS.md");
  const extSortTable = requireTable(tables, (t) => /External sort memory/i.test(t.heading) && t.headers.includes("Heap peak"), "memory external sort");
  const mem1m = requireTable(tables, (t) => /^1\.05M triples/i.test(t.headers[0] ?? ""), "memory 1.05M");
  const mem10m = requireTable(tables, (t) => /^10\.5M triples/i.test(t.headers[0] ?? ""), "memory 10.5M");
  const memDbp = requireTable(tables, (t) => /^DBpedia, 1\.24B/i.test(t.headers[0] ?? ""), "memory DBpedia");
  const cacheTable = requireTable(tables, (t) => /^Block cache$/i.test(t.headers[0] ?? ""), "block cache");
  const streamTable = requireTable(tables, (t) => /^10\.5M, one request$/i.test(t.headers[0] ?? ""), "streaming one request");
  const batchTable = requireTable(tables, (t) => /Batch kernels and disk spill/i.test(t.heading) && t.headers.includes("10.5M, 8 threads"), "batch kernel ratios");
  const spill64Table = requireTable(tables, (t) => t.headers.some((h) => /Cursor with spill, 64 MiB, 1 thread/i.test(h)), "64 MiB spill");
  const spillBndTable = requireTable(tables, (t) => t.headers.includes("Cursor, 4 MiB"), "bounded spill");
  const httpCompTable = requireTable(tables, (t) => t.headers[0] === "Response" && t.headers.includes("Encoding"), "HTTP compression");
  const backupTable = requireTable(tables, (t) => /^Codec$/i.test(t.headers[0] ?? ""), "backup codecs");

  const rssAfter1m = requireRow(mem1m, (r) => /RSS after the run/i.test(r[0] ?? ""), "1.05M RSS after");
  const peakTput1m = requireRow(mem1m, (r) => /Peak RSS during throughput/i.test(r[0] ?? ""), "1.05M peak RSS");
  const idx1m = requireRow(mem1m, (r) => /Index size on disk/i.test(r[0] ?? ""), "1.05M index size");
  const rss1mBars = engineBarsFromRow(mem1m, rssAfter1m, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const peak1mBars = engineBarsFromRow(mem1m, peakTput1m, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const idx1mBars = engineBarsFromRow(mem1m, idx1m, FIVE_ENGINES, parseSizeMiB, fmtDiskSize, "lower");

  const rssAfter = requireRow(mem10m, (r) => /RSS after the run/i.test(r[0] ?? ""), "10.5M RSS after");
  const peakTput = requireRow(mem10m, (r) => /Peak RSS during throughput/i.test(r[0] ?? ""), "10.5M peak RSS");
  const idx10m = requireRow(mem10m, (r) => /Index size on disk/i.test(r[0] ?? ""), "10.5M index size");
  const rssDbp = requireRow(memDbp, (r) => /Server RSS after the run/i.test(r[0] ?? ""), "DBpedia RSS after");
  const idxDbp = requireRow(memDbp, (r) => /Index size on disk/i.test(r[0] ?? ""), "DBpedia index size");

  const rssBars = engineBarsFromRow(mem10m, rssAfter, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const peakBars = engineBarsFromRow(mem10m, peakTput, FIVE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const idx10mBars = engineBarsFromRow(mem10m, idx10m, FIVE_ENGINES, parseSizeMiB, fmtDiskSize, "lower");
  const rssDbpBars = engineBarsFromRow(memDbp, rssDbp, THREE_ENGINES, parseLeadingNumber, fmtMiB, "lower");
  const idxDbpBars = engineBarsFromRow(memDbp, idxDbp, THREE_ENGINES, parseLeadingNumber, (v) => `${fmtNum(v, 1)} GiB`, "lower");

  const cacheLatBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const ms = parsePositivePlainDecimal(cell(r, colIndex(cacheTable, /Sum of 28/i)));
    return { label, value: ms, display: fmtMs(ms), highlight: /256 MiB/i.test(label) };
  });
  const cacheRssBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const mib = parseLeadingNumber(cell(r, colIndex(cacheTable, /Suite RSS/i)));
    return { label, value: mib, display: fmtMiB(mib), highlight: /^0 MiB/i.test(label) };
  });
  const cacheTputBars: BenchmarkBar[] = cacheTable.rows.map((r) => {
    const label = cell(r, 0);
    const qps = parseLeadingNumber(cell(r, colIndex(cacheTable, /Throughput/i)));
    return { label, value: qps, display: fmtQps(qps), highlight: /256 MiB/i.test(label) };
  });

  const scan10Rss = requireRow(streamTable, (r) => /first 10 rows, server peak RSS/i.test(r[0] ?? ""), "scan 10 peak RSS");
  const eagerRss = parseRangeMidpoint(cell(scan10Rss, 1));
  const autoRss = parseRangeMidpoint(cell(scan10Rss, 2));

  const backupBars: BenchmarkBar[] = backupTable.rows.map((r) => {
    const label = cell(r, 0);
    const sec = parsePositivePlainDecimal(cell(r, 1));
    const size = cell(r, 2);
    return { label: `${label} (${size})`, value: sec, display: fmtSec(sec), highlight: /zstd/i.test(label) };
  });

  // HTTP export compression (Full N-Quads & 500k TSV, 5 codecs each)
  let currentResp = "";
  const nquadsCompBars: BenchmarkBar[] = [];
  const tsvCompBars: BenchmarkBar[] = [];
  const hcEncCol = colIndex(httpCompTable, /^Encoding$/i);
  const hcRatioCol = colIndex(httpCompTable, /^Ratio$/i);
  const hcWallCol = colIndex(httpCompTable, /^Wall \(s\)$/i);
  for (const r of httpCompTable.rows) {
    if (cell(r, 0)) currentResp = cell(r, 0);
    const enc = cell(r, hcEncCol);
    const ratio = parseLeadingNumber(cell(r, hcRatioCol));
    const wall = parsePositivePlainDecimal(cell(r, hcWallCol));
    const bar: BenchmarkBar = {
      label: `${enc} (${ratio.toFixed(1)}×)`,
      value: wall,
      display: fmtSec(wall),
      highlight: /zstd-3/i.test(enc),
    };
    if (/N-Quads/i.test(currentResp)) nquadsCompBars.push(bar);
    else tsvCompBars.push(bar);
  }

  // External sort memory audit (14 cases)
  const esAccCol = colIndex(extSortTable, /^Account$/i);
  const esBatchCol = colIndex(extSortTable, /^Batch rows$/i);
  const esDuringCol = colIndex(extSortTable, /^During$/i);
  const esHeapCol = colIndex(extSortTable, /^Heap peak$/i);
  const esLedgerCol = colIndex(extSortTable, /^Ledger peak$/i);
  const extSortGapBars: BenchmarkBar[] = sortBars(
    extSortTable.rows.map((r) => {
      const during = parseLeadingNumber(cell(r, esDuringCol));
      return {
        label: `${cell(r, 0)} · ${cell(r, esAccCol)} (${cell(r, esBatchCol)})`,
        detail: `heap ${cell(r, esHeapCol)} B · ledger ${cell(r, esLedgerCol)} B`,
        value: during,
        display: `${fmtNum(during, 0)} B`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Batch kernel streaming/eager ratios at 10.5M 8T (15 queries)
  const bk8tCol = colIndex(batchTable, /^10\.5M, 8 threads$/i);
  const bk1tCol = colIndex(batchTable, /^10\.5M, 1 thread$/i);
  const batchRatioBars: BenchmarkBar[] = sortBars(
    batchTable.rows.map((r) => {
      const q = cell(r, 0).split(",")[0]!.trim();
      const r8 = parseLeadingNumber(cell(r, bk8tCol));
      const r1 = parseLeadingNumber(cell(r, bk1tCol));
      return {
        label: q,
        detail: `10.5M 1T: ${r1.toFixed(2)}×`,
        value: r8,
        display: `${r8.toFixed(2)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 64 MiB spill (5 workloads, 1T cursor vs unlimited eager)
  const sp64Eag1 = colIndex(spill64Table, /^Eager, unlimited$/i);
  const sp64Cur1 = colIndex(spill64Table, /64 MiB, 1 thread/i);
  const sp64Cur8 = colIndex(spill64Table, /64 MiB, 8 threads/i);
  const spill64Bars: BenchmarkBar[] = sortBars(
    spill64Table.rows.map((r) => {
      const label = cell(r, 0).split(",")[0]!.trim();
      const eag = parsePositivePlainDecimal(cell(r, sp64Eag1));
      const cur1 = parsePositivePlainDecimal(cell(r, sp64Cur1));
      const cur8 = parsePositivePlainDecimal(cell(r, sp64Cur8));
      return {
        label,
        detail: `eager 1T ${fmtMs(eag)} · spill 8T ${fmtMs(cur8)}`,
        value: cur1,
        display: fmtMs(cur1),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // Bounded spill on Forge (4 workloads: 4 MiB / 16 MiB / unlimited / eager)
  const sbEagCol = colIndex(spillBndTable, /^Eager$/i);
  const sb16Col = colIndex(spillBndTable, /^Cursor, 16 MiB$/i);
  const sb4Col = colIndex(spillBndTable, /^Cursor, 4 MiB$/i);
  const sbWroteCol = colIndex(spillBndTable, /^Written at 4 MiB$/i);
  const spillBndBars: BenchmarkBar[] = sortBars(
    spillBndTable.rows.map((r) => {
      const label = cell(r, 0).split(",")[0]!.trim();
      const m4 = parsePositivePlainDecimal(cell(r, sb4Col));
      return {
        label,
        detail: `eager ${cell(r, sbEagCol)} ms · 16 MiB ${cell(r, sb16Col)} ms · wrote ${cell(r, sbWroteCol)}`,
        value: m4,
        display: fmtMs(m4),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const spPeak = peakBars.find((b) => b.highlight)!;
  const spRss1m = rss1mBars.find((b) => b.highlight)!;
  const spPeak1m = peak1mBars.find((b) => b.highlight)!;
  const spRssDbp = rssDbpBars.find((b) => b.highlight)!;

  return {
    eyebrow: "Memory & Disk",
    heading: "Footprint across scales, block-cache tradeoffs, streaming, spill and HTTP compression",
    summary: "Measure disk space, resident memory, block-cache sizing, external sort accounting, disk spill and response compression.",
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
          {
            id: "mem-rss-1m",
            title: "Server RSS after suite · 1.05M (tradeoff)",
            subtitle: "Lower is better · MiB",
            direction: "lower",
            headline: spRss1m.display,
            badge: peerBadge(rss1mBars, "lower"),
            badgeTone: "caution",
            bars: rss1mBars,
          },
          {
            id: "mem-idx-1m",
            title: "Index size on disk · 1.05M",
            subtitle: "Lower is better · MiB on disk",
            direction: "lower",
            headline: idx1mBars.find((b) => b.highlight)!.display,
            badge: peerBadge(idx1mBars, "lower"),
            badgeTone: "neutral",
            bars: idx1mBars,
          },
          {
            id: "mem-peak-1m",
            title: "Peak RSS under 16 readers · 1.05M (tradeoff)",
            subtitle: "Lower is better · MiB",
            direction: "lower",
            headline: spPeak1m.display,
            badge: peerBadge(peak1mBars, "lower"),
            badgeTone: "caution",
            bars: peak1mBars,
          },
          {
            id: "mem-rss-dbp",
            title: "Server RSS after suite · 1.24B DBpedia (mmap vs pread)",
            subtitle: "Lower is better · MiB (clean mmap pages count in Sparkles RSS)",
            direction: "lower",
            headline: spRssDbp.display,
            badge: peerBadge(rssDbpBars, "lower"),
            badgeTone: "caution",
            bars: rssDbpBars,
            caption: "Not directly comparable: Sparkles mmaps its index while QLever uses pread; Fluree was killed at 14 GiB.",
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
          {
            id: "mem-cache-tput",
            title: "16-client star-join throughput vs block cache",
            subtitle: "Higher is better · queries/s (10.5M triples)",
            direction: "higher",
            headline: cacheTputBars.find((b) => /256/.test(b.label))!.display,
            badge: "256 MiB matches 1 GiB",
            bars: sortBars(cacheTputBars, "higher"),
          },
        ],
      },
      {
        label: "Streaming & Compression",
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
          {
            id: "mem-http-nquads",
            title: "HTTP N-Quads export wall time by Content-Encoding (10.5M)",
            subtitle: "Lower is better · 1.12 GB raw payload (zstd matches raw wall time)",
            direction: "lower",
            headline: nquadsCompBars.find((b) => b.highlight)!.display,
            badge: "13.5× smaller · 0 s overhead",
            bars: sortBars(nquadsCompBars, "lower"),
          },
          {
            id: "mem-http-tsv",
            title: "HTTP 500k-row TSV export wall time by Content-Encoding",
            subtitle: "Lower is better · 45.4 MB raw payload (5-run hyperfine means)",
            direction: "lower",
            headline: tsvCompBars.find((b) => b.highlight)!.display,
            badge: "14.5× smaller (zstd-3)",
            bars: sortBars(tsvCompBars, "lower"),
          },
        ],
      },
      {
        label: "External Sort & Spill",
        charts: [
          {
            id: "mem-ext-sort-gap",
            title: "External sort heap-vs-ledger audit · 14 cases (X19, wally)",
            subtitle: "Lower is better · max bytes heap exceeded ledger during pull (limit 16,384 B)",
            direction: "lower",
            headline: extSortGapBars[0]!.display,
            badge: "all 14 < 9 KiB (16 KiB limit)",
            bars: extSortGapBars,
          },
          {
            id: "mem-batch-ratios",
            title: "Batch kernel streaming / eager ratios · 15 queries (10.5M, 8T)",
            subtitle: "Lower is better · ratio < 1 means streaming is faster",
            direction: "lower",
            headline: batchRatioBars[0]!.display,
            badge: "12/15 faster streaming",
            bars: batchRatioBars,
          },
          {
            id: "mem-spill-64m",
            title: "64 MiB disk-spill cursor latency · 5 workloads (10.5M, 1T)",
            subtitle: "Lower is better · log scale · ms (unlimited eager & 8T spill in detail)",
            direction: "lower",
            scale: "log",
            headline: spill64Bars[0]!.display,
            badge: "4/5 faster than 1T eager",
            bars: spill64Bars,
          },
          {
            id: "mem-spill-bounded",
            title: "Bounded 4 MiB disk spill latency · 4 workloads (10.5M, 8T Forge)",
            subtitle: "Lower is better · ms at 4 MiB cap (eager, 16 MiB & bytes written in detail)",
            direction: "lower",
            headline: spillBndBars[0]!.display,
            badge: "88/88 exact answers",
            bars: spillBndBars,
          },
        ],
      },
    ],
  };
}

function buildEngineCharts(docsDir: string): BenchmarkChartSection {
  const tables = readDocTables(docsDir, "benchmarks/engine/RESULTS.md");

  // 1. SPARKLES_DISABLE_OPTIMIZATIONS ablations (14 rows)
  const ablTable = requireTable(
    tables,
    (t) => /Query execution features/i.test(t.heading) && t.headers.includes("Feature disabled"),
    "Engine optimizer ablations",
  );
  const ablationBars: BenchmarkBar[] = sortBars(
    ablTable.rows.map((r) => {
      const feature = cell(r, 0);
      const effect = cell(r, 1);
      const multMatches = [...effect.matchAll(/(\d+(?:\.\d+)?)×\s*slower/gi)].map((m) => Number(m[1]));
      let maxMult: number;
      if (multMatches.length > 0) {
        maxMult = Math.max(...multMatches);
      } else {
        const tputMatch = /throughput\s+(\d+(?:\.\d+)?)\s+against\s+(\d+(?:\.\d+)?)\s*q\/s/i.exec(effect);
        if (!tputMatch) {
          throw new Error(`benchmark-charts: could not parse ablation multiplier for ${feature}: "${effect}"`);
        }
        maxMult = Number(tputMatch[2]) / Number(tputMatch[1]);
      }
      return {
        label: feature,
        detail: effect,
        value: maxMult,
        display: `${fmtRatio(maxMult)} slower`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 2. Predicate patterns (7 rows)
  const patTable = requireTable(
    tables,
    (t) => /Predicate patterns/i.test(t.heading) && t.headers.includes("With patterns"),
    "Engine predicate patterns",
  );
  const patWithoutCol = colIndex(patTable, /^Without patterns$/i);
  const patWithCol = colIndex(patTable, /^With patterns$/i);
  const patBars: BenchmarkBar[] = sortBars(
    patTable.rows.map((r) => {
      const query = cell(r, 0);
      const withoutMs = parseTimeMs(cell(r, patWithoutCol));
      const withMs = parseTimeMs(cell(r, patWithCol));
      const spd = speedupRatio(withMs, withoutMs, "lower");
      return {
        label: query,
        detail: `${fmtMs(withoutMs)} → ${fmtMs(withMs)}`,
        value: spd,
        display: `${fmtRatio(spd)} faster`,
      };
    }),
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 3. FSST vocabulary suffixes
  const fsstTable = requireTable(
    tables,
    (t) => /FSST vocabulary suffixes/i.test(t.heading) && t.headers.includes("10.5M FSST"),
    "Engine FSST vocabulary suffixes",
  );
  const f10FrontCol = colIndex(fsstTable, /^10\.5M front$/i);
  const f10FsstCol = colIndex(fsstTable, /^10\.5M FSST$/i);
  const f50FrontCol = colIndex(fsstTable, /^DBpedia 50M front$/i);
  const f50FsstCol = colIndex(fsstTable, /^DBpedia 50M FSST$/i);
  const fsstVocabRow = requireRow(fsstTable, (r) => /vocab\.dat/i.test(r[0] ?? ""), "FSST vocab.dat");
  const fsstStoreRow = requireRow(fsstTable, (r) => /Store on disk/i.test(r[0] ?? ""), "FSST Store on disk");
  const fsstWarm10 = parseLeadingNumber(cell(requireRow(fsstTable, (r) => /Warm geometric mean/i.test(r[0] ?? ""), "FSST warm geomean"), f10FsstCol));
  const fsstWarm50 = parseLeadingNumber(cell(requireRow(fsstTable, (r) => /Warm geometric mean/i.test(r[0] ?? ""), "FSST warm geomean"), f50FsstCol));
  const fsstCold10 = parseLeadingNumber(cell(requireRow(fsstTable, (r) => /Cold geometric mean/i.test(r[0] ?? ""), "FSST cold geomean"), f10FsstCol));
  const fsstCold50 = parseLeadingNumber(cell(requireRow(fsstTable, (r) => /Cold geometric mean/i.test(r[0] ?? ""), "FSST cold geomean"), f50FsstCol));

  const pctSaved = (before: number, after: number) => ((before - after) / before) * 100;
  const v10F = parseLeadingNumber(cell(fsstVocabRow, f10FrontCol));
  const v10S = parseLeadingNumber(cell(fsstVocabRow, f10FsstCol));
  const v50F = parseLeadingNumber(cell(fsstVocabRow, f50FrontCol));
  const v50S = parseLeadingNumber(cell(fsstVocabRow, f50FsstCol));
  const s10F = parseLeadingNumber(cell(fsstStoreRow, f10FrontCol));
  const s10S = parseLeadingNumber(cell(fsstStoreRow, f10FsstCol));
  const s50F = parseLeadingNumber(cell(fsstStoreRow, f50FrontCol));
  const s50S = parseLeadingNumber(cell(fsstStoreRow, f50FsstCol));

  const fsstSavingsBars: BenchmarkBar[] = sortBars(
    [
      { label: "10.5M vocab.dat", detail: `${v10F} → ${v10S} MB`, value: pctSaved(v10F, v10S), display: fmtPct(pctSaved(v10F, v10S)) },
      { label: "DBpedia 50M vocab.dat", detail: `${v50F} → ${v50S} MB`, value: pctSaved(v50F, v50S), display: fmtPct(pctSaved(v50F, v50S)) },
      { label: "DBpedia 50M total store", detail: `${s50F.toLocaleString("en-US")} → ${s50S.toLocaleString("en-US")} MB`, value: pctSaved(s50F, s50S), display: fmtPct(pctSaved(s50F, s50S)) },
      { label: "10.5M total store", detail: `${s10F} → ${s10S} MB`, value: pctSaved(s10F, s10S), display: fmtPct(pctSaved(s10F, s10S)) },
    ],
    "higher",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const fsstQueryRows = [
    { q: "Warm export-500k (10.5M)", pat: /Warm export-500k/i, fCol: f10FrontCol, sCol: f10FsstCol },
    { q: "Warm contains (10.5M)", pat: /Warm contains/i, fCol: f10FrontCol, sCol: f10FsstCol },
    { q: "Warm lang-filter (10.5M)", pat: /Warm lang-filter/i, fCol: f10FrontCol, sCol: f10FsstCol },
    { q: "Warm star-join (10.5M)", pat: /Warm star-join/i, fCol: f10FrontCol, sCol: f10FsstCol },
    { q: "Warm export-1m (DBpedia 50M)", pat: /Warm export-1m/i, fCol: f50FrontCol, sCol: f50FsstCol },
    { q: "Cold export-500k (10.5M)", pat: /Cold export-500k/i, fCol: f10FrontCol, sCol: f10FsstCol },
  ];
  const fsstTradeoffBars: BenchmarkBar[] = sortBars(
    [
      ...fsstQueryRows.map(({ q, pat, fCol, sCol }) => {
        const r = requireRow(fsstTable, (row) => pat.test(row[0] ?? ""), q);
        const front = parseTimeMs(cell(r, fCol));
        const fsst = parseTimeMs(cell(r, sCol));
        const ratio = fsst / front;
        return { label: q, detail: `${fmtMs(front)} → ${fmtMs(fsst)}`, value: ratio, display: `${ratio.toFixed(3)}×` };
      }),
      { label: "Warm geomean (10.5M)", value: fsstWarm10, display: `${fsstWarm10.toFixed(3)}×` },
      { label: "Warm geomean (DBpedia 50M)", value: fsstWarm50, display: `${fsstWarm50.toFixed(3)}×` },
      { label: "Cold geomean (10.5M)", value: fsstCold10, display: `${fsstCold10.toFixed(3)}×` },
      { label: "Cold geomean (DBpedia 50M)", value: fsstCold50, display: `${fsstCold50.toFixed(3)}×` },
    ],
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 4. Unified result writers (12T streaming confirmation, Atlas)
  const unifiedTable = requireTable(
    tables,
    (t) => /Unified result writers/i.test(t.heading) && t.headers.includes("Tip against base"),
    "Engine unified result writers",
  );
  const uniBaseCol = colIndex(unifiedTable, /^Base\b/i);
  const uniTipCol = colIndex(unifiedTable, /^Tip\b/i);
  const uniRatioCol = colIndex(unifiedTable, /^Tip against base$/i);
  const unifiedBars: BenchmarkBar[] = sortBars(
    unifiedTable.rows.map((r) => {
      const q = cell(r, 0);
      const baseMs = parseTimeMs(cell(r, uniBaseCol));
      const tipMs = parseTimeMs(cell(r, uniTipCol));
      const ratio = parseLeadingNumber(cell(r, uniRatioCol));
      return {
        label: q,
        detail: `${fmtMs(baseMs)} → ${fmtMs(tipMs)}`,
        value: ratio,
        display: `${ratio.toFixed(3)}× (${fmtRatio(1 / ratio)} faster)`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 5. Buffered streaming serialization (Atlas 1.05M wall times)
  const streamBufTable = requireTable(
    tables,
    (t) => /The cost of result serialization/i.test(t.heading) && t.headers.some((h) => /Streamed, writing to the buffer/i.test(h)),
    "Engine streamed buffer wall times",
  );
  const sbOldCol = colIndex(streamBufTable, /Streamed, writing to the response writer/i);
  const sbNewCol = colIndex(streamBufTable, /Streamed, writing to the buffer/i);
  const sbEagerCol = colIndex(streamBufTable, /^Eager$/i);
  const streamBufBars: BenchmarkBar[] = sortBars(
    streamBufTable.rows.map((r) => {
      const q = cell(r, 0);
      const oldMs = parseTimeMs(cell(r, sbOldCol));
      const newMs = parseTimeMs(cell(r, sbNewCol));
      const eagerMs = parseTimeMs(cell(r, sbEagerCol));
      const ratio = newMs / oldMs;
      return {
        label: q,
        detail: `${fmtMs(oldMs)} → ${fmtMs(newMs)} (eager ${fmtMs(eagerMs)})`,
        value: ratio,
        display: `${ratio.toFixed(2)}× (${fmtRatio(1 / ratio)} faster)`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 6. Query memory pool overhead (10 sub-0.3 ms queries, Forge)
  const poolTable = requireTable(
    tables,
    (t) => /The cost of the query memory pool/i.test(t.heading) && t.headers.includes("Pool on against off"),
    "Engine query memory pool",
  );
  const poolOffCol = colIndex(poolTable, /^Pool off$/i);
  const poolRatioCol = colIndex(poolTable, /^Pool on against off$/i);
  const poolAddedCol = colIndex(poolTable, /^Added time$/i);
  const poolBars: BenchmarkBar[] = sortBars(
    poolTable.rows.map((r) => {
      const q = cell(r, 0);
      const ratio = parseLeadingNumber(cell(r, poolRatioCol));
      const offStr = cell(r, poolOffCol);
      const addedStr = cell(r, poolAddedCol);
      return {
        label: q,
        detail: `off ${offStr} · delta ${addedStr}`,
        value: ratio,
        display: `${ratio.toFixed(3)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 7. Root scan sharing its block (Atlas 1T)
  const scanTable = requireTable(
    tables,
    (t) => /The cost of a root scan that shares its block/i.test(t.heading) && t.headers.includes("Current against base"),
    "Engine shared root scan",
  );
  const scanModeCol = colIndex(scanTable, /^Mode$/i);
  const scanBaseCol = colIndex(scanTable, /^Base$/i);
  const scanRatioCol = colIndex(scanTable, /^Current against base$/i);
  const scanAddedCol = colIndex(scanTable, /^Added time$/i);
  const scanBars: BenchmarkBar[] = sortBars(
    scanTable.rows.map((r) => {
      const q = cell(r, 0);
      const mode = cell(r, scanModeCol);
      const ratio = parseLeadingNumber(cell(r, scanRatioCol));
      return {
        label: `${q} (${mode})`,
        detail: `base ${cell(r, scanBaseCol)} · delta ${cell(r, scanAddedCol)}`,
        value: ratio,
        display: `${ratio.toFixed(3)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 8. Cardinality estimation q-error (6 workloads)
  const qerrTable = requireTable(
    tables,
    (t) => /Cardinality estimates/i.test(t.heading) && t.headers.includes("Joins"),
    "Engine cardinality q-error",
  );
  const qerrGeoCol = colIndex(qerrTable, /^Geometric mean$/i);
  const qerrP90Col = colIndex(qerrTable, /^90th percentile$/i);
  const qerrBars: BenchmarkBar[] = sortBars(
    qerrTable.rows.map((r) => {
      const wl = cell(r, 0);
      const [before, after] = parseAllNumbers(cell(r, qerrGeoCol));
      if (before === undefined || after === undefined) {
        throw new Error(`benchmark-charts: invalid q-error pair "${cell(r, qerrGeoCol)}"`);
      }
      return {
        label: wl,
        detail: `geomean ${before} → ${after} · p90 ${cell(r, qerrP90Col)}`,
        value: after,
        display: `${after.toFixed(2)}× (${fmtRatio(before / after)} lower)`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 9. Estimation timing on Forge (6 workloads)
  const estTimeTable = requireTable(
    tables,
    (t) => /Estimation timing on forge/i.test(t.heading) && t.headers.includes("Change to base"),
    "Engine estimation timing",
  );
  const estQCol = colIndex(estTimeTable, /^Queries$/i);
  const estRatioCol = colIndex(estTimeTable, /^Change to base$/i);
  const estTimeBars: BenchmarkBar[] = sortBars(
    estTimeTable.rows.map((r) => {
      const wl = cell(r, 0);
      const ratio = parseLeadingNumber(cell(r, estRatioCol));
      return {
        label: wl,
        note: `${cell(r, estQCol)} Qs`,
        value: ratio,
        display: `${ratio.toFixed(3)}×`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 10. Large BGP planning (12 shapes)
  const bgpTable = requireTable(
    tables,
    (t) => /Planning large basic graph patterns/i.test(t.heading) && t.headers.includes("Plan JSON"),
    "Engine large BGP planning",
  );
  const bgpExplainCol = colIndex(bgpTable, /^explain$/i);
  const bgpJsonCol = colIndex(bgpTable, /^Plan JSON$/i);
  const bgpBars: BenchmarkBar[] = sortBars(
    bgpTable.rows.map((r) => {
      const shape = cell(r, 0);
      const ms = parseTimeMs(cell(r, bgpExplainCol));
      return {
        label: shape,
        note: cell(r, bgpJsonCol),
        value: ms,
        display: fmtDurationMs(ms),
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  // 11. W3C suites under streaming execution
  const w3cTable = requireTable(
    tables,
    (t) => /W3C suites under streaming execution/i.test(t.heading) && t.headers.includes("Passed"),
    "Engine W3C streaming",
  );
  const w3cPassCol = colIndex(w3cTable, /^Passed$/i);
  const w3cFallCol = colIndex(w3cTable, /eager fallback/i);
  const w3cBars: BenchmarkBar[] = sortBars(
    w3cTable.rows.map((r) => {
      const suite = cell(r, 0);
      const passed = parseLeadingNumber(cell(r, w3cPassCol));
      const fallbacks = parseLeadingNumber(cell(r, w3cFallCol));
      return {
        label: suite,
        note: fallbacks === 0 ? "0 fallbacks" : `${fallbacks} fallbacks`,
        value: passed,
        display: `${fmtNum(passed, 0)} passed`,
        highlight: fallbacks === 0 && passed === Math.max(...w3cTable.rows.map((x) => parseLeadingNumber(cell(x, w3cPassCol)))),
      };
    }),
    "higher",
  );
  const totalW3cPassed = w3cBars.reduce((acc, b) => acc + b.value, 0);

  // 12. Vocabulary scan & WAL replay instructions (17 rows)
  const insnTable = requireTable(
    tables,
    (t) => /Instruction counts of vocabulary scans and WAL replay/i.test(t.heading) && t.headers.includes("Median"),
    "Engine vocab & WAL instructions",
  );
  const insnMedCol = colIndex(insnTable, /^Median$/i);
  const fmtInsn = (n: number) => (n >= 1_000_000 ? `${(n / 1_000_000).toFixed(2)}M` : `${(n / 1_000).toFixed(1)}k`);
  const frontRows = insnTable.rows.filter((r) => (r[0] ?? "").startsWith("vocab/front-coded/"));
  const fsstRows = insnTable.rows.filter((r) => (r[0] ?? "").startsWith("vocab/fsst/"));
  const walRows = insnTable.rows.filter((r) => (r[0] ?? "").startsWith("wal/"));

  const vocabFrontBars: BenchmarkBar[] = sortBars(
    frontRows.map((r) => {
      const op = cell(r, 0).replace("vocab/front-coded/", "");
      const frontMed = parseLeadingNumber(cell(r, insnMedCol));
      const fsstRow = fsstRows.find((x) => cell(x, 0) === `vocab/fsst/${op}`);
      const fsstMed = fsstRow ? parseLeadingNumber(cell(fsstRow, insnMedCol)) : undefined;
      return {
        label: op,
        ...(fsstMed !== undefined ? { detail: `FSST ${fmtInsn(fsstMed)} (${(fsstMed / frontMed).toFixed(2)}×)` } : {}),
        value: frontMed / 1_000_000,
        display: `${fmtInsn(frontMed)} insn`,
      };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  const walBars: BenchmarkBar[] = sortBars(
    walRows.map((r) => {
      const op = cell(r, 0).replace("wal/", "");
      const med = parseLeadingNumber(cell(r, insnMedCol));
      return { label: op, value: med / 1_000_000, display: `${fmtInsn(med)} insn` };
    }),
    "lower",
  ).map((b, i) => ({ ...b, highlight: i === 0 }));

  return {
    eyebrow: "Engine Features & Overheads",
    heading: "Optimizer ablations, serialization, estimation and rewrite gate baselines",
    summary: "Isolate individual SPARQL optimizer switches, columnar serialization, cardinality q-error, memory pool overhead and instruction baselines.",
    tabs: [
      {
        label: "Optimizers & Codecs",
        charts: [
          {
            id: "eng-ablations",
            title: "Optimizer ablations · 14 switches disabled (>25% effect, 10.5M)",
            subtitle: "Higher is better · log scale · peak slowdown when optimization is disabled",
            direction: "higher",
            scale: "log",
            headline: ablationBars[0]!.display,
            badge: ablationBars[0]!.label,
            bars: ablationBars,
            caption: "Each switch in SPARKLES_DISABLE_OPTIMIZATIONS was disabled one at a time on the warm 10.5M suite with full answer checks.",
          },
          {
            id: "eng-predicate-patterns",
            title: "Predicate patterns speedup · 7 queries (Forge)",
            subtitle: "Higher is better · log scale · server execution speedup",
            direction: "higher",
            scale: "log",
            headline: patBars[0]!.display,
            badge: "10.5M predicate-subjects",
            bars: patBars,
          },
          {
            id: "eng-fsst-savings",
            title: "FSST vocabulary suffix space savings (Forge)",
            subtitle: "Higher is better · % size saved vs front-coding (0–100% scale)",
            direction: "higher",
            maxValue: 100,
            headline: fsstSavingsBars[0]!.display,
            badge: "vocab.dat compression",
            bars: fsstSavingsBars,
          },
          {
            id: "eng-fsst-tradeoff",
            title: "FSST query latency tradeoff · FSST / front-coded (Forge)",
            subtitle: "Lower is better · ratio < 1 means FSST is faster",
            direction: "lower",
            headline: fsstTradeoffBars[0]!.display,
            badge: "1.012× warm 10.5M geomean",
            badgeTone: "neutral",
            bars: fsstTradeoffBars,
          },
        ],
      },
      {
        label: "Serialization & Memory Pool",
        charts: [
          {
            id: "eng-unified-writers",
            title: "Unified columnar result writers · 12T streaming (10.5M, Atlas)",
            subtitle: "Lower is better · tip / base wall-time ratio (0 of 16 rounds slower)",
            direction: "lower",
            headline: unifiedBars[0]!.display,
            badge: "export-500k",
            bars: unifiedBars,
          },
          {
            id: "eng-stream-buffer",
            title: "Buffered 8 KiB streaming serializer · 12T (1.05M, Atlas)",
            subtitle: "Lower is better · buffered / unbuffered streamed wall ratio",
            direction: "lower",
            headline: streamBufBars[0]!.display,
            badge: "export-500k",
            bars: streamBufBars,
          },
          {
            id: "eng-memory-pool",
            title: "Query memory pool overhead · 10 sub-0.3 ms queries (Forge)",
            subtitle: "Lower is better · pool on / pool off latency ratio (gate <= 1.02 or <= 0.5 µs)",
            direction: "lower",
            headline: "10 / 10 pass",
            badge: "all within gate",
            bars: poolBars,
          },
          {
            id: "eng-shared-scan",
            title: "Shared-block root scan overhead (100k people, 1T, Atlas)",
            subtitle: "Lower is better · current / base latency ratio",
            direction: "lower",
            headline: scanBars[0]!.display,
            badge: "export-500k automatic",
            badgeTone: "neutral",
            bars: scanBars,
          },
        ],
      },
      {
        label: "Estimation & Planning",
        charts: [
          {
            id: "eng-qerror-geomean",
            title: "Correlation-aware cardinality estimation · join q-error",
            subtitle: "Lower is better · post-change geometric mean q-error across 6 suites",
            direction: "lower",
            headline: qerrBars[0]!.display,
            badge: "2.21× lower on WatDiv",
            bars: qerrBars,
          },
          {
            id: "eng-estimation-timing",
            title: "Correlation-aware estimation timing ratio (Forge, 12T)",
            subtitle: "Lower is better · geomean plan+exec ratio (< 1 is faster)",
            direction: "lower",
            headline: estTimeBars[0]!.display,
            badge: estTimeBars[0]!.label,
            bars: estTimeBars,
          },
          {
            id: "eng-large-bgp",
            title: "Large BGP planning time · 4,000-level plan limit (12 shapes)",
            subtitle: "Lower is better · explain latency in ms",
            direction: "lower",
            headline: bgpBars[0]!.display,
            badge: "all 12 shapes < 0.8 s",
            bars: bgpBars,
          },
        ],
      },
      {
        label: "Rewrite Gates & Instructions",
        charts: [
          {
            id: "eng-w3c-streaming",
            title: "W3C SPARQL suites under streaming execution",
            subtitle: "Higher is better · passing tests with 0 failures",
            direction: "higher",
            headline: `${fmtNum(totalW3cPassed, 0)} passed`,
            badge: "0 failures",
            bars: w3cBars,
            caption: "Zero eager fallbacks on SPARQL 1.0/1.1, SPARQL 1.2 and Jena CDT/FOLD/UNFOLD; 24 constant-arg ARQ property functions fall back.",
          },
          {
            id: "eng-vocab-insn",
            title: "Vocabulary scan & lookup instructions · front-coded vs FSST (Forge)",
            subtitle: "Lower is better · log scale · user instructions per case (20k items)",
            direction: "lower",
            scale: "log",
            headline: vocabFrontBars[0]!.display,
            badge: "front-coded open",
            bars: vocabFrontBars,
          },
          {
            id: "eng-wal-insn",
            title: "WAL open & 2,000-commit replay instructions (Forge)",
            subtitle: "Lower is better · user instructions (median of 5 processes)",
            direction: "lower",
            headline: walBars[0]!.display,
            badge: "~32k insn / commit",
            bars: walBars,
          },
        ],
      },
    ],
    footnote: "Engine studies isolate internal Sparkles subsystems on Forge, Atlas and Stanley; timings from different hosts are never pooled.",
  };
}

function buildWebUiCharts(docsDir: string): BenchmarkChartSection {
  const stanleyTablesPath = path.join(
    docsDir,
    "benchmarks/web-ui-scale/runs/2026-11-04-stanley-4ab93ecb-a199a8ae/tables.md",
  );
  const wallyRunsPath = path.join(
    docsDir,
    "benchmarks/web-ui-scale/runs/2026-11-21-wally-0779d666-bd3bcea4/raw/runs.txt",
  );
  const stanleyTables = parseMarkdownTables(readChartText(stanleyTablesPath));
  const wallyRaw = readChartText(wallyRunsPath);

  const getMetric = (caseName: string, measurePattern: RegExp): { base: number | null; after: number } => {
    const tbl = requireTable(stanleyTables, (t) => t.heading === caseName, `web-ui-scale ${caseName}`);
    const row = requireRow(tbl, (r) => measurePattern.test(r[0] ?? ""), `${caseName} ${measurePattern}`);
    const baseRaw = cell(row, 1).trim();
    const afterRaw = cell(row, 2).trim();
    return {
      base: isMissingCell(baseRaw) ? null : parsePositivePlainDecimal(baseRaw, `web-ui-scale ${caseName} baseline`),
      after: parsePositivePlainDecimal(afterRaw, `web-ui-scale ${caseName} after3`),
    };
  };

  // Workbench open first row & JS heap
  const chebiFirst = getMetric("open-chebi", /^First row visible/i);
  const t300First = getMetric("open-taxon300k", /^First row visible/i);
  const t1mFirst = getMetric("open-taxon1m", /^First row visible/i);
  const chebiHeap = getMetric("open-chebi", /^JS heap after load/i);
  const t300Heap = getMetric("open-taxon300k", /^JS heap after load/i);
  const t1mHeap = getMetric("open-taxon1m", /^JS heap after load/i);

  // Scroll 10,000 rows DOM & frame times
  const scroll300Dom = getMetric("scroll-taxon300k-10k", /^DOM nodes after scroll/i);
  const scroll1mDom = getMetric("scroll-taxon1m-10k", /^DOM nodes after scroll/i);
  const scroll300P50 = getMetric("scroll-taxon300k-10k", /^scrollDown: frame p50/i);
  const scroll300P95 = getMetric("scroll-taxon300k-10k", /^scrollDown: frame p95/i);
  const scroll300Max = getMetric("scroll-taxon300k-10k", /^scrollDown: frame max/i);

  // Deep reveal
  const revDeep = getMetric("reveal-taxon300k-deepest", /^First row visible/i);
  const revPast = getMetric("reveal-taxon300k-past-first-page", /^First row visible/i);

  // Explore scale
  const exp1kNodes = getMetric("explore-1000", /^Nodes explored/i);
  const exp5kNodes = getMetric("explore-5000", /^Nodes explored/i);
  const exp20kNodes = getMetric("explore-20000", /^Nodes explored/i);
  const exp1kLat = getMetric("explore-1000", /^Expand latency, median/i);
  const exp5kLat = getMetric("explore-5000", /^Expand latency, median/i);
  const exp20kLat = getMetric("explore-20000", /^Expand latency, median/i);

  // Parse wally ?view=head 3-rep medians from raw/runs.txt
  const wallyMetrics = new Map<string, { fullMs: number[]; headMs: number[]; fullMiB: number[]; headMiB: number[] }>();
  for (const ds of ["chebi", "taxon300k", "taxon1m"]) {
    wallyMetrics.set(ds, { fullMs: [], headMs: [], fullMiB: [], headMiB: [] });
  }
  for (const line of wallyRaw.split(/\r?\n/)) {
    const dsMatch = /\bds=(chebi|taxon300k|taxon1m)\s+arm=(base|tip)\b/.exec(line);
    if (!dsMatch) continue;
    const ds = dsMatch[1]!;
    const arm = dsMatch[2]!;
    const bucket = wallyMetrics.get(ds)!;
    if (arm === "base") {
      const fullM = /full1\s+(\S+)\s+200\s+VmHWM:=(\S+)/.exec(line);
      if (fullM) {
        bucket.fullMs.push(parsePositivePlainDecimal(fullM[1]!, `web-ui-scale ${ds} full latency`) * 1000);
        bucket.fullMiB.push(parsePositivePlainDecimal(fullM[2]!, `web-ui-scale ${ds} full VmHWM`) / 1024);
      }
    } else {
      const headM = /head1\s+(\S+)\s+200\s+VmHWM:=(\S+)/.exec(line);
      if (headM) {
        bucket.headMs.push(parsePositivePlainDecimal(headM[1]!, `web-ui-scale ${ds} head latency`) * 1000);
        bucket.headMiB.push(parsePositivePlainDecimal(headM[2]!, `web-ui-scale ${ds} head VmHWM`) / 1024);
      }
    }
  }
  const wallySummary = (ds: string) => {
    const b = wallyMetrics.get(ds)!;
    if (b.fullMs.length !== 3 || b.headMs.length !== 3) {
      throw new Error(`benchmark-charts: expected 3 wally reps for ${ds}, got full=${b.fullMs.length}, head=${b.headMs.length}`);
    }
    return {
      fullMs: medianOf(b.fullMs),
      headMs: medianOf(b.headMs),
      fullMiB: medianOf(b.fullMiB),
      headMiB: medianOf(b.headMiB),
    };
  };
  const wChebi = wallySummary("chebi");
  const w300k = wallySummary("taxon300k");
  const w1m = wallySummary("taxon1m");

  return {
    eyebrow: "Web UI at Scale",
    heading: "Virtualized Workbench trees, Explore graph scale and ?view=head summaries",
    summary: "Compare older vs virtualized UI builds in headless Chromium on ChEBI lite and 300k–1M taxonomies alongside ?view=head server latencies.",
    tabs: [
      {
        label: "Workbench Open & Scroll",
        charts: [
          {
            id: "ui-open-first-row",
            title: "Workbench editor first row visible (stanley)",
            subtitle: "Lower is better · log scale · ms to first rendered class row",
            direction: "lower",
            scale: "log",
            headline: fmtMs(t300First.after),
            badge: `${fmtRatio(speedupRatio(t300First.after, t300First.base!, "lower"))} faster (300k)`,
            bars: sortBars(
              [
                { label: "300k taxonomy (after3)", value: t300First.after, display: fmtMs(t300First.after), highlight: true },
                { label: "1M taxonomy (after3)", value: t1mFirst.after, display: fmtMs(t1mFirst.after), highlight: true, note: "baseline unmeasured" },
                { label: "ChEBI lite (after3)", value: chebiFirst.after, display: fmtMs(chebiFirst.after), highlight: true },
                { label: "300k taxonomy (baseline)", value: t300First.base!, display: fmtMs(t300First.base!) },
                { label: "ChEBI lite (baseline)", value: chebiFirst.base!, display: fmtMs(chebiFirst.base!) },
              ],
              "lower",
            ),
            caption: `ChEBI lite cut ${fmtRatio(speedupRatio(chebiFirst.after, chebiFirst.base!, "lower"))} (${fmtMs(chebiFirst.base!)} → ${fmtMs(chebiFirst.after)}); baseline was unmeasured on 1M classes.`,
          },
          {
            id: "ui-open-heap",
            title: "Workbench JS heap after load (stanley)",
            subtitle: "Lower is better · log scale · MB post-GC browser heap",
            direction: "lower",
            scale: "log",
            headline: `${fmtNum(t300Heap.after, 1)} MB`,
            badge: `${fmtRatio(speedupRatio(t300Heap.after, t300Heap.base!, "lower"))} smaller (300k)`,
            bars: sortBars(
              [
                { label: "300k taxonomy (after3)", value: t300Heap.after, display: `${fmtNum(t300Heap.after, 1)} MB`, highlight: true },
                { label: "1M taxonomy (after3)", value: t1mHeap.after, display: `${fmtNum(t1mHeap.after, 1)} MB`, highlight: true },
                { label: "ChEBI lite (after3)", value: chebiHeap.after, display: `${fmtNum(chebiHeap.after, 1)} MB`, highlight: true },
                { label: "300k taxonomy (baseline)", value: t300Heap.base!, display: `${fmtNum(t300Heap.base!, 1)} MB` },
                { label: "ChEBI lite (baseline)", value: chebiHeap.base!, display: `${fmtNum(chebiHeap.base!, 1)} MB` },
              ],
              "lower",
            ),
          },
          {
            id: "ui-scroll-dom",
            title: "DOM nodes scrolling 10,000 rows (stanley)",
            subtitle: "Lower is better · log scale · virtualized tree window",
            direction: "lower",
            scale: "log",
            headline: `${fmtNum(scroll1mDom.after, 0)} nodes`,
            badge: `${fmtRatio(speedupRatio(scroll300Dom.after, scroll300Dom.base!, "lower"))} fewer (300k)`,
            bars: [
              { label: "1M taxonomy (after3)", value: scroll1mDom.after, display: fmtNum(scroll1mDom.after, 0), highlight: true },
              { label: "300k taxonomy (after3)", value: scroll300Dom.after, display: fmtNum(scroll300Dom.after, 0), highlight: true },
              { label: "300k taxonomy (baseline)", value: scroll300Dom.base!, display: fmtNum(scroll300Dom.base!, 0) },
            ],
          },
          {
            id: "ui-scroll-frames",
            title: "10,000-row scroll frame times · 300k taxonomy",
            subtitle: "Lower is better · scrollDown frame p50 / p95 / max ms",
            direction: "lower",
            headline: `${fmtNum(scroll300P95.after, 1)} ms p95`,
            badge: `${fmtRatio(speedupRatio(scroll300P95.after, scroll300P95.base!, "lower"))} lower p95`,
            bars: [
              { label: "after3 p50", value: scroll300P50.after, display: fmtMs(scroll300P50.after), highlight: true },
              { label: "after3 p95", value: scroll300P95.after, display: fmtMs(scroll300P95.after), highlight: true },
              { label: "after3 max", value: scroll300Max.after, display: fmtMs(scroll300Max.after), highlight: true },
              { label: "baseline p50", value: scroll300P50.base!, display: fmtMs(scroll300P50.base!) },
              { label: "baseline p95", value: scroll300P95.base!, display: fmtMs(scroll300P95.base!) },
              { label: "baseline max", value: scroll300Max.base!, display: fmtMs(scroll300Max.base!) },
            ],
          },
          {
            id: "ui-reveal-latency",
            title: "Deep & past-first-page tree reveal · 300k taxonomy",
            subtitle: "Lower is better · ms to first visible target row",
            direction: "lower",
            headline: fmtMs(revDeep.after),
            badge: `${fmtRatio(speedupRatio(revDeep.after, revDeep.base!, "lower"))} faster (deepest)`,
            bars: sortBars(
              [
                { label: "Deepest class (after3)", value: revDeep.after, display: fmtMs(revDeep.after), highlight: true },
                { label: "Past first page (after3)", value: revPast.after, display: fmtMs(revPast.after), highlight: true },
                { label: "Deepest class (baseline)", value: revDeep.base!, display: fmtMs(revDeep.base!) },
                { label: "Past first page (baseline)", value: revPast.base!, display: fmtMs(revPast.base!) },
              ],
              "lower",
            ),
          },
        ],
      },
      {
        label: "Summary ?view=head & Explore",
        charts: [
          {
            id: "ui-summary-head-cold",
            title: "Ontology summary cold latency · ?view=head vs full (wally)",
            subtitle: "Lower is better · log scale · 3-rep median ms",
            direction: "lower",
            scale: "log",
            headline: fmtMs(w1m.headMs),
            badge: `${fmtRatio(speedupRatio(w1m.headMs, w1m.fullMs, "lower"))} faster (1M)`,
            bars: sortBars(
              [
                { label: "300k ?view=head", value: w300k.headMs, display: fmtMs(w300k.headMs), highlight: true },
                { label: "ChEBI ?view=head", value: wChebi.headMs, display: fmtMs(wChebi.headMs), highlight: true },
                { label: "1M ?view=head", value: w1m.headMs, display: fmtMs(w1m.headMs), highlight: true },
                { label: "300k full summary", value: w300k.fullMs, display: fmtDurationMs(w300k.fullMs) },
                { label: "ChEBI full summary", value: wChebi.fullMs, display: fmtDurationMs(wChebi.fullMs) },
                { label: "1M full summary", value: w1m.fullMs, display: fmtDurationMs(w1m.fullMs) },
              ],
              "lower",
            ),
            caption: `Pre-item-735 0779d666 vs ?view=head bd3bcea4 on wally; ChEBI ${fmtRatio(wChebi.fullMs / wChebi.headMs)}, 300k ${fmtRatio(w300k.fullMs / w300k.headMs)}, 1M ${fmtRatio(w1m.fullMs / w1m.headMs)}.`,
          },
          {
            id: "ui-summary-head-rss",
            title: "Ontology summary server peak RSS · ?view=head vs full (wally)",
            subtitle: "Lower is better · log scale · 3-rep median VmHWM (MiB)",
            direction: "lower",
            scale: "log",
            headline: fmtMiB(w1m.headMiB),
            badge: `${fmtRatio(speedupRatio(w1m.headMiB, w1m.fullMiB, "lower"))} less RAM (1M)`,
            bars: sortBars(
              [
                { label: "300k ?view=head", value: w300k.headMiB, display: fmtMiB(w300k.headMiB), highlight: true },
                { label: "ChEBI ?view=head", value: wChebi.headMiB, display: fmtMiB(wChebi.headMiB), highlight: true },
                { label: "1M ?view=head", value: w1m.headMiB, display: fmtMiB(w1m.headMiB), highlight: true },
                { label: "300k full summary", value: w300k.fullMiB, display: fmtMiB(w300k.fullMiB) },
                { label: "ChEBI full summary", value: wChebi.fullMiB, display: fmtMiB(wChebi.fullMiB) },
                { label: "1M full summary", value: w1m.fullMiB, display: fmtMiB(w1m.fullMiB) },
              ],
              "lower",
            ),
          },
          {
            id: "ui-explore-nodes",
            title: "Explore graph scale · nodes explored before block (stanley)",
            subtitle: "Higher is better · 90-ary synthetic tree expansion",
            direction: "higher",
            headline: `${fmtNum(exp20kNodes.after, 0)} nodes`,
            badge: `${fmtRatio(speedupRatio(exp20kNodes.after, exp20kNodes.base!, "higher"))} more (20k case)`,
            bars: sortBars(
              [
                { label: "explore-20000 (after3)", value: exp20kNodes.after, display: `${fmtNum(exp20kNodes.after, 0)} nodes`, highlight: true },
                { label: "explore-5000 (after3)", value: exp5kNodes.after, display: `${fmtNum(exp5kNodes.after, 0)} nodes`, highlight: true },
                { label: "explore-20000 (baseline)", value: exp20kNodes.base!, display: `${fmtNum(exp20kNodes.base!, 0)} nodes` },
                { label: "explore-5000 (baseline)", value: exp5kNodes.base!, display: `${fmtNum(exp5kNodes.base!, 0)} nodes` },
                { label: "explore-1000 (after3)", value: exp1kNodes.after, display: `${fmtNum(exp1kNodes.after, 0)} nodes`, highlight: true },
                { label: "explore-1000 (baseline)", value: exp1kNodes.base!, display: `${fmtNum(exp1kNodes.base!, 0)} nodes` },
              ],
              "higher",
            ),
          },
          {
            id: "ui-explore-expand",
            title: "Explore median expansion latency (stanley, software WebGL)",
            subtitle: "Lower is better · ms per expansion step",
            direction: "lower",
            headline: fmtMs(exp1kLat.after),
            badge: `${fmtRatio(speedupRatio(exp1kLat.after, exp1kLat.base!, "lower"))} faster (1k)`,
            bars: sortBars(
              [
                { label: "explore-1000 (after3)", value: exp1kLat.after, display: fmtMs(exp1kLat.after), highlight: true },
                { label: "explore-1000 (baseline)", value: exp1kLat.base!, display: fmtMs(exp1kLat.base!) },
                { label: "explore-5000 (after3)", value: exp5kLat.after, display: fmtMs(exp5kLat.after), highlight: true },
                { label: "explore-5000 (baseline)", value: exp5kLat.base!, display: fmtMs(exp5kLat.base!) },
                { label: "explore-20000 (baseline)", value: exp20kLat.base!, display: fmtMs(exp20kLat.base!), note: "stopped at 1,543" },
                { label: "explore-20000 (after3)", value: exp20kLat.after, display: fmtMs(exp20kLat.after), note: "16,303 nodes" },
              ],
              "lower",
            ),
            caption: "Software WebGL (SwiftShader) CPU frame times on a shared laptop; explore-20000 after3 expands 10.6× more nodes before blocking.",
          },
        ],
      },
    ],
    footnote: "Browser runs compare UI builds 4ab93ecb vs a199a8ae on stanley (headless Chromium, software WebGL); ?view=head server runs ran on wally.",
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

/** Every docs page id whose HTML or Markdown export embeds chart data (deck or inline). */
export const CHART_DEPENDENT_PAGE_IDS: readonly string[] = [
  ...BENCHMARK_CHART_PAGE_IDS,
  "reference/architecture/reasoning-engine",
];

/**
 * Additional files inside `docs/` (including non-manifest records and cross-page
 * sources) that feed benchmark charts or inline replacement charts. `docsLoader`
 * watches these in dev mode so edits refresh cached charts and affected pages.
 */
export const CHART_DATA_SOURCES: readonly string[] = [
  "BENCHMARKS.md",
  "reference/architecture/reasoning-engine.md",
  "benchmarks/synthetic/RECORDS.md",
  "benchmarks/reasoning/RESULTS.md",
  "benchmarks/el-classification/RESULTS.md",
  "benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json",
  "benchmarks/el-classification/runs/2026-12-07-horn-hermit-atlas/record.json",
  "benchmarks/el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json",
  "benchmarks/el-classification/runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json",
  "benchmarks/natural-language/RESULTS.md",
  "benchmarks/web-ui-scale/runs/2026-11-04-stanley-4ab93ecb-a199a8ae/tables.md",
  "benchmarks/web-ui-scale/runs/2026-11-21-wally-0779d666-bd3bcea4/raw/runs.txt",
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
    before: parsePositivePlainDecimal(match[1]!, `${desc} before`),
    after: parsePositivePlainDecimal(match[2]!, `${desc} after`),
  };
}

/**
 * Build the OWL reasoning optimization impact chart (linear 0–100% scale)
 * directly from `docs/BENCHMARKS.md`, `docs/reference/architecture/reasoning-engine.md`,
 * `docs/benchmarks/reasoning/RESULTS.md`, and `docs/benchmarks/el-classification/RESULTS.md`.
 */
export function buildOwlReasoningImpactChart(
  docsDir?: string,
  options: { includeLinks?: boolean } = {},
): BenchmarkChart {
  const resolvedDir = docsDir ?? resolveDefaultDocsDir();
  const includeLinks = options.includeLinks ?? true;
  const benchmarksMd = readChartText(path.join(resolvedDir, "BENCHMARKS.md"));
  const optimizationsMd = readChartText(path.join(resolvedDir, "reference/architecture/reasoning-engine.md"));
  const reasoningTables = readDocTables(resolvedDir, "benchmarks/reasoning/RESULTS.md");
  const elTables = readDocTables(resolvedDir, "benchmarks/el-classification/RESULTS.md");

  // 1. RL closure operators: OWL2Bench U1 query 7 (Forge)
  const q7Table = requireTable(
    reasoningTables,
    (t) => /query-time closure operators on owl2bench/i.test(t.heading),
    "OWL2Bench query-time closure operators",
  );
  const q7Row = requireRow(q7Table, (r) => r[0] === "q7", "OWL2Bench q7");
  const q7AfterSec = parsePositivePlainDecimal(cell(q7Row, colIndex(q7Table, /^Operators$/i)), "OWL2Bench q7");
  const rlPair = parseBeforeAfterPair(
    benchmarksMd,
    /OWL2Bench Q7\]\([^)]*\)\s+on Forge \(([^\s()]+)\s*s to ([^\s()]+)\s*s\)/i,
    "RL closure operators pair in BENCHMARKS.md",
  );
  if (Math.abs(rlPair.after - q7AfterSec) > 1e-6) {
    throw new Error(`benchmark-charts: OWL2Bench Q7 mismatch (${rlPair.after} vs ${q7AfterSec})`);
  }

  // 2. EL classifier redesign: ORE 1559, 8 threads (Atlas)
  const elRedesignOpt = parseBeforeAfterPair(
    optimizationsMd,
    /ORE 1559[\s\S]{0,200}?cut classification from\s+([^\s]+)(?:\s*ms)?\s+to\s+([^\s]+)\s*ms/i,
    "ORE 1559 pair in reference/architecture/reasoning-engine.md",
  );
  const elRedesignBench = parseBeforeAfterPair(
    benchmarksMd,
    /ORE 1559\s+\(([^\s()]+)\s+to\s+([^\s()]+)\s*ms,\s*(?:8 threads|8T),\s*Atlas\)/i,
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
    /^\s*([^\s→]+)\s*→\s*([^\s]+)\s*ms\s*$/i,
    "ORE 9654 automata reduction cell",
  );

  // 4. Parallel EL processing: ChEBI lite, 8 threads (Forge)
  const elkTable = requireTable(elTables, (t) => /against elk/i.test(t.heading) && t.headers.includes("ELK"), "Against ELK");
  const chebiIdx = elkTable.rows.findIndex((r) => /ChEBI lite/i.test(r[0] ?? ""));
  const chebi8Row = chebiIdx === -1 ? undefined : elkTable.rows[chebiIdx + 1];
  if (!chebi8Row || chebi8Row[2] !== "8") {
    throw new Error("benchmark-charts: missing 8-thread ChEBI lite row in el-classification/RESULTS.md");
  }
  const chebiAfterMs = parsePositivePlainDecimal(cell(chebi8Row, colIndex(elkTable, /^Classifier$/)), "ChEBI 8T");
  const parallelElPair = parseBeforeAfterPair(
    benchmarksMd,
    /ChEBI lite\s+\(([^\s()]+)\s+to\s+([^\s()]+)\s*ms,\s*(?:8 threads|8T),\s*Forge\)/i,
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
  const linksAfterSec = parsePositivePlainDecimal(cell(links4Row, colIndex(linksTable, /saturation/i)), "ORE 8737 saturation");
  const batchedLinksPair = parseBeforeAfterPair(
    benchmarksMd,
    /ORE 8737\]\([^)]*\)\s+saturation \(([^\s()]+) to ([^\s()]+)\s*s;/i,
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
          href: "/reference/architecture/reasoning-engine/#core-execution-time-reductions",
          hrefLabel: "Reasoning engine",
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
  const section = getBenchmarkCharts(featured.page, docsDir);
  const allCharts = section?.tabs ? section.tabs.flatMap((t) => t.charts) : (section?.charts ?? []);
  const chart = allCharts.find((c) => c.id === featured.chart);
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
