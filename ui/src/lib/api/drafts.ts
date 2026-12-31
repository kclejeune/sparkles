import { enc, json } from './client';

/** One constraint of a drafted property shape, with what it would exclude. */
export type DraftConstraint = {
  component: string;
  value: number | string | string[] | boolean;
  applicable: number;
  satisfied: number;
  excluded: number;
};

export type DraftProperty = {
  path: string;
  /** The values are the subjects that point at the instance over `path`. */
  inverse?: boolean;
  /** A sequence path: the values of `then` at the values of `path`. */
  then?: string;
  instances: number;
  maxValues: number;
  constraints: DraftConstraint[];
  rejected: DraftConstraint[];
};

export type DraftShape = {
  shape: string;
  class: string;
  instances: number;
  closed: boolean;
  properties: DraftProperty[];
};

/** `GET /api/v1/datasets/{ds}/schema/shapes` (JSON): shapes drafted from the data. */
export type ShapesDraft = {
  draftFormat: number;
  dataset: string;
  snapshot: { version: number; generation: string; computedAt: string };
  selection: { graph: string; reasoning: boolean };
  options: {
    support: number;
    minInstances: number;
    maxIn: number;
    maxCount: number;
    maxInverse: number;
    closed: boolean;
    base: string;
    classes: string[];
  };
  totals: {
    shapes: number;
    propertyShapes: number;
    constraints: number;
    rejected: number;
    skippedClasses: number;
  };
  shapes: DraftShape[];
  /** The shapes graph in Turtle. */
  shacl: string;
  /** The shapes graph in the SHACL Compact Syntax. */
  shaclc: string;
  /** The ShEx schema in ShExC. */
  shex: string;
  /** The query shape map of the ShEx schema. */
  shapeMap: string;
};

export type DraftOptions = {
  support?: number;
  closed?: boolean;
  graph?: string;
  reasoning?: boolean;
  classes?: string[];
  signal?: AbortSignal;
};

/** The URL of a draft request. */
export function draftShapesPath(ds: string, opts: DraftOptions = {}): string {
  const p = new URLSearchParams();
  if (opts.support != null && opts.support !== 1) p.set('support', String(opts.support));
  if (opts.closed) p.set('closed', 'true');
  if (opts.graph && opts.graph !== 'default') p.set('graph', opts.graph);
  if (opts.reasoning) p.set('reasoning', 'true');
  for (const c of opts.classes ?? []) p.append('class', c);
  const s = p.toString();
  return `/api/v1/datasets/${enc(ds)}/schema/shapes${s ? `?${s}` : ''}`;
}

export const draftShapes = (ds: string, opts: DraftOptions = {}) =>
  json<ShapesDraft>(draftShapesPath(ds, opts), {
    signal: opts.signal,
    cache: 'no-store',
  });
