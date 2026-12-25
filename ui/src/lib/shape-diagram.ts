// The diagram of a set of shapes: SHACL shapes from the editor's RDF graph, or ShEx shapes
// from a ShExC text (lib/shexc.ts). A shape, a property constraint and a class or datatype
// it names are nodes, so recursive and shared shapes draw as they are referenced. This
// module is pure; components/ShapeDiagram.svelte draws its answer.

import type { ShaclResult, Term } from './api';
import { displayTerm, type PrefixMap } from './rdf';
import {
  FIELDS,
  id,
  isResource,
  listKind,
  RDF,
  SH,
  type ShapeGraph,
  type ShapePath,
} from './shape-editor';
import { badges, fromShacl, type Badge, type VResult } from './validation-overlay';

export type ShapeNodeKind = 'shape' | 'property' | 'value';
export type ShapeNode = {
  id: string;
  kind: ShapeNodeKind;
  label: string;
  /** Every constraint of the node, one per line, for the list and the tooltip. */
  constraints: string[];
};
export type ShapeEdge = { id: string; source: string; target: string; label: string };
export type ShapeDiagram = { nodes: ShapeNode[]; edges: ShapeEdge[] };

/** The most nodes one drawing shows. A larger graph shows the part around the selection. */
export const MAX_SHAPE_NODES = 120;

/** `min..max` with `*` for no upper bound, or an empty text without bounds. */
export const multiplicity = (min: number | undefined, max: number | null | undefined) =>
  min == null && max == null ? '' : `${min ?? 0}..${max ?? '*'}`;

/** A SHACL property path in SPARQL's syntax. */
export function pathText(p: ShapePath, short: (iri: string) => string, nested = false): string {
  const kids = (p.children ?? []).map((c) => pathText(c, short, true));
  const group = (s: string) => (nested ? `(${s})` : s);
  switch (p.kind) {
    case 'predicate':
      return short(p.iri ?? '');
    case 'inversePath':
      return `^${kids[0]}`;
    case 'sequence':
      return group(kids.join('/'));
    case 'alternativePath':
      return group(kids.join('|'));
    case 'zeroOrMorePath':
      return `${kids[0]}*`;
    case 'oneOrMorePath':
      return `${kids[0]}+`;
    case 'zeroOrOnePath':
      return `${kids[0]}?`;
  }
}

/** The constraints that the edges and the label already say. */
const DRAWN = new Set([
  'property',
  'node',
  'not',
  'and',
  'or',
  'xone',
  'qualifiedValueShape',
  'memberShape',
  'class',
  'targetClass',
  'minCount',
  'maxCount',
]);

const intOf = (t: Term | undefined) => {
  const n = t?.type === 'literal' ? Number(t.value) : NaN;
  return Number.isSafeInteger(n) ? n : undefined;
};

/** The diagram of every shape in a SHACL shapes graph. */
export function shaclDiagram(model: ShapeGraph, prefixes: PrefixMap): ShapeDiagram {
  const nodes = new Map<string, ShapeNode>();
  const edges: ShapeEdge[] = [];
  const show = (t: Term) => displayTerm(t, prefixes);
  const short = (iri: string) => show({ type: 'uri', value: iri });
  const link = (source: string, target: string, label: string) =>
    edges.push({ id: `e${edges.length}`, source, target, label });
  /** A class is one node even when it is also a shape, which SHACL allows. */
  const value = (t: Term) => {
    const key = id(t);
    if (!nodes.has(key))
      nodes.set(key, { id: key, kind: 'value', label: show(t), constraints: [] });
    return key;
  };

  const shapes = model.shapes();
  for (const shape of shapes) {
    const property = model.property(shape);
    const constraints: string[] = [];
    let title = show(shape);
    const named = model.values(shape, SH + 'name').find((t) => t.type === 'literal');
    if (named?.type === 'literal') title = named.value;
    if (property) {
      const paths = model.values(shape, SH + 'path');
      let path = 'no path';
      if (paths.length === 1) {
        try {
          path = pathText(model.path(paths[0]), short);
        } catch {
          path = 'unreadable path';
        }
      } else if (paths.length) path = 'several paths';
      const bounds = multiplicity(
        intOf(model.values(shape, SH + 'minCount')[0]),
        intOf(model.values(shape, SH + 'maxCount')[0]),
      );
      title = bounds ? `${path} ${bounds}` : path;
      if (bounds) constraints.push(`count ${bounds}`);
    }
    for (const f of FIELDS) {
      if (DRAWN.has(f.name) || f.group === 'Description') continue;
      for (const v of model.values(shape, SH + f.name)) {
        let text = show(v);
        if (listKind(f.kind)) {
          try {
            text = `(${model.list(v).map(show).join(' ')})`;
          } catch {
            text = 'unreadable list';
          }
        }
        constraints.push(`${f.name} ${text}`);
      }
    }
    if (model.values(shape, SH + 'deactivated').some((t) => String(t.value) === 'true')) {
      constraints.push('deactivated');
      title += ' (deactivated)';
    }
    const datatype = model.values(shape, SH + 'datatype')[0];
    nodes.set(id(shape), {
      id: id(shape),
      kind: property ? 'property' : 'shape',
      label: datatype ? `${title}\n${show(datatype)}` : title,
      constraints,
    });
  }
  for (const shape of shapes) {
    const from = id(shape);
    for (const l of model.links(shape)) {
      const to = id(l.term);
      if (!nodes.has(to)) value(l.term);
      const counts =
        l.property === 'qualifiedValueShape'
          ? multiplicity(
              intOf(model.values(shape, SH + 'qualifiedMinCount')[0]),
              intOf(model.values(shape, SH + 'qualifiedMaxCount')[0]),
            )
          : '';
      link(from, to, counts ? `${l.property} ${counts}` : l.property);
    }
    for (const c of model.values(shape, SH + 'class'))
      if (isResource(c)) link(from, value(c), 'class');
    for (const c of model.values(shape, SH + 'targetClass'))
      if (isResource(c)) link(from, value(c), 'targets');
    // an implicit class target: the shape is a class itself
    if (
      model
        .values(shape, RDF + 'type')
        .some((t) => /(?:rdf-schema|owl)#Class$/.test(String(t.value)))
    )
      nodes.get(from)!.constraints.push('targets its own instances');
  }
  return { nodes: [...nodes.values()], edges };
}

/**
 * The part of a diagram a drawing shows: all of it when it fits, or else the nodes nearest
 * to `focus`, breadth first. `omitted` counts the nodes left out.
 */
export function around(
  d: ShapeDiagram,
  focus: string | null,
  max = MAX_SHAPE_NODES,
): ShapeDiagram & { omitted: number } {
  if (d.nodes.length <= max) return { ...d, omitted: 0 };
  const next = new Map<string, string[]>();
  const add = (a: string, b: string) => {
    const l = next.get(a);
    if (l) l.push(b);
    else next.set(a, [b]);
  };
  for (const e of d.edges) {
    add(e.source, e.target);
    add(e.target, e.source);
  }
  const start = d.nodes.find((n) => n.id === focus)?.id ?? d.nodes[0].id;
  const keep = new Set([start]);
  const queue = [start];
  for (let i = 0; i < queue.length && keep.size < max; i++)
    for (const n of next.get(queue[i]) ?? []) {
      if (keep.size >= max) break;
      if (!keep.has(n)) {
        keep.add(n);
        queue.push(n);
      }
    }
  return {
    nodes: d.nodes.filter((n) => keep.has(n.id)),
    edges: d.edges.filter((e) => keep.has(e.source) && keep.has(e.target)),
    omitted: d.nodes.length - keep.size,
  };
}

/**
 * Validation results as badges on the shapes that raised them. A blank node shape has no
 * label that a report and the editor share, so its results count as `unplaced`.
 */
export function shapeBadges(
  results: readonly ShaclResult[],
  d: ShapeDiagram,
): { badges: Map<string, Badge>; unplaced: number } {
  const drawn = new Set(d.nodes.map((n) => n.id));
  const by = new Map<string, VResult[]>();
  let unplaced = 0;
  for (const r of results) {
    const key = r.sourceShape.type === 'uri' ? id(r.sourceShape) : '';
    if (!drawn.has(key)) {
      unplaced++;
      continue;
    }
    by.set(key, [...(by.get(key) ?? []), fromShacl(r)]);
  }
  return { badges: badges(by), unplaced };
}
