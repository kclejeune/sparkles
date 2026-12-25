// The link between a plan's operators and the text of the query (U04 §11). The overlay of
// `plan-pattern.ts` says which operators read each triple, filter and block. This module
// gives those elements their ranges in the text, so that an operator chosen in the plan
// marks its patterns in the editor, and a place in the editor names its operator.

import type { CursorPlan, PlanNode } from './api';
import { drawing, type Drawing, type PatternOk, type Range, type Triple } from './pattern';
import { filterKeys, lockedBlocks } from './pattern-edits';
import { overlay, under, type Op, type Overlay } from './plan-pattern';

/** One element of the query's text that operators of the plan evaluate. */
export type LinkedSpan = {
  kind: 'triple' | 'filter' | 'block';
  /** what is marked: a triple of a `;` or `,` list is marked in pieces */
  ranges: Range[];
  /** the piece that is this element's alone, for finding it from a place in the text */
  own: Range;
  /** the operators that evaluate it, the one nearest the root first */
  ops: string[];
};

export type PlanLink = {
  executed: boolean;
  ops: Op[];
  byId: Map<string, Op>;
  spans: LinkedSpan[];
  overlay: Overlay;
};

/**
 * The pieces of a triple. The first triple of a statement is one piece. A later one shares
 * its subject, and after a `,` its predicate too, with the triples before it.
 */
function pieces(t: Triple): { ranges: Range[]; own: Range } {
  const from = t.object > 0 ? t.oRange.from : t.entry > 0 ? t.pRange.from : t.sRange.from;
  const own = from < t.oRange.to ? { from, to: t.oRange.to } : t.oRange;
  const shared = [t.sRange, t.pRange].filter((r) => r.to <= own.from || r.from >= own.to);
  return { ranges: merged([...shared, own]), own };
}

/** Ranges in text order, without empty ones, with those that touch or overlap joined. */
export function merged(ranges: Range[]): Range[] {
  const out: Range[] = [];
  const sorted = ranges.filter((r) => r.from < r.to).sort((a, b) => a.from - b.from || a.to - b.to);
  for (const r of sorted) {
    const last = out[out.length - 1];
    if (last && r.from <= last.to) last.to = Math.max(last.to, r.to);
    else out.push({ from: r.from, to: r.to });
  }
  return out;
}

/**
 * A text as the editor holds it, where every line ends in one `\n`. CodeMirror reads `\r\n`
 * and a lone `\r` as line ends too.
 */
export const editorText = (text: string): string =>
  text.includes('\r') ? text.replace(/\r\n?/g, '\n') : text;

/** Whether two texts are the same in the editor, whichever line ends they have. */
export const sameText = (a: string, b: string): boolean =>
  a === b || editorText(a) === editorText(b);

/** An offset of the text in the editor's document, which drops the `\r` of each `\r\n`. */
export function toEditor(text: string, offset: number): number {
  if (!text.includes('\r')) return offset;
  let dropped = 0;
  for (let i = text.indexOf('\r\n'); i >= 0 && i < offset; i = text.indexOf('\r\n', i + 2))
    dropped++;
  return offset - dropped;
}

/** An offset of the editor's document in the text, the inverse of `toEditor`. */
export function fromEditor(text: string, offset: number): number {
  if (!text.includes('\r')) return offset;
  let at = offset;
  for (let i = text.indexOf('\r\n'); i >= 0 && i < at; i = text.indexOf('\r\n', i + 2)) at++;
  return at;
}

/** Match a plan with the pattern of the text it is of. Throws for an unknown plan format. */
export function linkPlan(
  answer: PatternOk,
  plan: PlanNode | CursorPlan,
  executed: boolean,
  drawn: Drawing = drawing(answer),
): PlanLink {
  const o = overlay(answer, drawn, plan, executed);
  const spans: LinkedSpan[] = o.triples.map(({ triple, ops }) => ({
    kind: 'triple',
    ...pieces(triple),
    ops: ops.map((x) => x.id),
  }));
  for (const { key, filter } of filterKeys(answer)) {
    const f = o.filters.get(key);
    if (f)
      spans.push({ kind: 'filter', ranges: [filter.range], own: filter.range, ops: [f.op.id] });
  }
  for (const { key, block } of lockedBlocks(answer)) {
    const n = o.locked.get(key);
    if (!n) continue;
    // a block's range can run over a comment that follows its last token
    const range = { from: block.range.from, to: block.end ?? block.range.to };
    spans.push({ kind: 'block', ranges: [range], own: range, ops: [n.op.id] });
  }
  spans.sort((a, b) => a.own.from - b.own.from || a.own.to - b.own.to);
  return { executed, ops: o.ops, byId: new Map(o.ops.map((x) => [x.id, x])), spans, overlay: o };
}

/** The elements an operator and those below it evaluate, as the Pattern pane lights them. */
export const spansUnder = (link: PlanLink, id: string): LinkedSpan[] =>
  link.spans.filter((s) => s.ops.some((op) => under(op, id)));

/** What to mark in the text for an operator, in text order without overlaps. */
export const rangesUnder = (link: PlanLink, id: string): Range[] =>
  merged(spansUnder(link, id).flatMap((s) => s.ranges));

/**
 * The operator of the innermost element at a place in the text, or null. A place at the
 * end of an element counts, since the caret rests there after typing it.
 */
export function operatorAt(link: PlanLink, offset: number): string | null {
  let best: LinkedSpan | null = null;
  const size = (s: LinkedSpan) => s.own.to - s.own.from;
  for (const s of link.spans)
    if (s.own.from <= offset && offset <= s.own.to && (!best || size(s) < size(best))) best = s;
  return best?.ops[0] ?? null;
}

/** Patterns an operator reads itself that match nothing in the text's own groups. */
export const unmatchedOf = (link: PlanLink, id: string): number =>
  link.overlay.unmatched.filter((u) => u.op.id === id).length;
