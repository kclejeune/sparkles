// The plan the query page shows, matched with the text it is of. The page gives the plan
// and the editor's text, and reads back what to mark and which state the numbers are in.

import type { CursorPlan, PlanNode } from './api';
import { patternLocal, patternNow } from './fmt-wasm';
import { MAX_TEXT, type PatternAnswer, type PatternOk, type Range } from './pattern';
import { flatten, type Op } from './plan-pattern';
import {
  fromEditor,
  linkPlan,
  operatorAt,
  rangesUnder,
  sameText,
  spansUnder,
  toEditor,
  unmatchedOf,
} from './plan-pattern-link';
import { profileStatus, type ProfileStatus } from './plan-pattern-profile';

export type TraceSource = {
  plan: PlanNode | CursorPlan;
  /** the text the plan is of, or null when the page does not have it (a saved query) */
  text: string | null;
  executed: boolean;
  /** the query still runs, so the plan's numbers change */
  running?: boolean;
};

type Parsed = { text: string; answer: PatternOk | null; problem: string | null };

const NO_TEXT = 'This saved query ran from the server, so its patterns are not highlighted.';
const NO_MODULE = "The formatter's browser module did not load, so the query is not highlighted.";

function parsedOf(text: string, a: PatternAnswer): Parsed {
  return a.ok
    ? { text, answer: a, problem: null }
    : { text, answer: null, problem: 'The query of this plan has no pattern to highlight.' };
}

export class PlanTrace {
  #parsed = $state.raw<Parsed | null>(null);
  #source: () => TraceSource | null;
  #current: () => string;

  /** Call while a component initialises: the parse follows the source in an effect. */
  constructor(source: () => TraceSource | null, current: () => string) {
    this.#source = source;
    this.#current = current;
    $effect(() => {
      const text = this.#text;
      if (text == null) return;
      if (text.length > MAX_TEXT) {
        this.#parsed = {
          text,
          answer: null,
          problem: 'The query is too long to highlight its patterns.',
        };
        return;
      }
      const now = patternNow(text);
      if (now) {
        this.#parsed = parsedOf(text, now);
        return;
      }
      let live = true;
      patternLocal(text).then(
        (a) => {
          if (live) this.#parsed = parsedOf(text, a);
        },
        () => {
          if (live) this.#parsed = { text, answer: null, problem: NO_MODULE };
        },
      );
      return () => (live = false);
    });
  }

  #text = $derived.by(() => this.#source()?.text ?? null);
  #ops = $derived.by<Op[]>(() => {
    const s = this.#source();
    if (!s) return [];
    try {
      return flatten(s.plan);
    } catch {
      return []; // a plan in a format this client does not know
    }
  });
  #byId = $derived(new Map(this.#ops.map((o) => [o.id, o])));
  #link = $derived.by(() => {
    const s = this.#source();
    const p = this.#parsed;
    if (!s || !p?.answer || p.text !== s.text) return null;
    try {
      return linkPlan(p.answer, s.plan, s.executed);
    } catch {
      return null;
    }
  });

  /** The editor holds another text than the plan's. */
  stale = $derived.by(() => this.#text != null && !sameText(this.#text, this.#current()));

  status = $derived.by<ProfileStatus>(() => {
    const s = this.#source();
    return profileStatus(s?.plan, this.#ops, {
      executed: !!s?.executed,
      stale: this.stale,
      running: s?.running,
    });
  });

  /** Why no pattern can be highlighted at all, or null. */
  problem = $derived.by(() => {
    if (this.#source() && this.#text == null) return NO_TEXT;
    return this.#parsed?.text === this.#text ? (this.#parsed?.problem ?? null) : null;
  });

  op(id: string | null): Op | null {
    return id == null ? null : (this.#byId.get(id) ?? null);
  }

  /** What to mark in the editor: nothing once its text differs from the plan's. */
  marks(id: string | null): Range[] {
    const text = this.#text;
    if (id == null || text == null || !this.#link || this.stale) return [];
    // the parser's offsets are of the text that ran, which can have other line ends
    return rangesUnder(this.#link, id).map((r) => ({
      from: toEditor(text, r.from),
      to: toEditor(text, r.to),
    }));
  }

  /** How many elements of the query the operator evaluates, or null when it is not known. */
  matched(id: string): number | null {
    return this.#link ? spansUnder(this.#link, id).length : null;
  }

  /** Patterns of the operator that sit in a block this client does not look into. */
  unmatched(id: string): number {
    return this.#link ? unmatchedOf(this.#link, id) : 0;
  }

  /** The operator of the element at a place in the editor, or null. */
  at(offset: number): string | null {
    const text = this.#text;
    if (text == null || !this.#link || this.stale) return null;
    return operatorAt(this.#link, fromEditor(text, offset));
  }
}
