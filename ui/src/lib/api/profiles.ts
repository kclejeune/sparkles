import { enc, json, workspaceRead } from './client';
import type { SchemaSnapshot } from './schema';

/** One predicate the instances of a class use. */
export type ProfileProperty = {
  predicate: string;
  /** Instances with at least one value. */
  instances: number;
  triples: number;
  minPerInstance: number;
  maxPerInstance: number;
  objects: {
    iri?: number;
    blank?: number;
    tripleTerm?: number;
    literals?: { datatype: string; triples: number }[];
  };
  /** The classes of the IRI and blank-node values, most triples first. */
  objectClasses: { class: string; triples: number }[];
};

/** The profile of one class: the predicates its instances use, and those that point at them. */
export type ClassProfile = {
  class: string;
  builtin: boolean;
  instances: number;
  properties: ProfileProperty[];
  incoming: { predicate: string; triples: number; instances: number }[];
};

/** `GET /api/v1/datasets/{ds}/schema/profiles`. */
export type ClassProfiles = {
  profileFormat: number;
  snapshot: SchemaSnapshot;
  selection: { graph: string; reasoning: boolean };
  classes: ClassProfile[];
};

export type ProfileOptions = {
  graph?: string;
  reasoning?: boolean;
  classes?: string[];
  /** Read the state at a commit, time or snapshot. */
  at?: string;
  signal?: AbortSignal;
};

/** The URL of a profiles request. */
export function schemaProfilesPath(ds: string, opts: ProfileOptions = {}): string {
  const p = new URLSearchParams();
  if (opts.at) p.set('at', opts.at);
  if (opts.graph && opts.graph !== 'default') p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  for (const c of opts.classes ?? []) p.append('class', c);
  const s = p.toString();
  return `/api/v1/datasets/${enc(ds)}/schema/profiles${s ? `?${s}` : ''}`;
}

export const schemaProfiles = (ds: string, opts: ProfileOptions = {}) =>
  json<ClassProfiles>(schemaProfilesPath(ds, opts), {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
