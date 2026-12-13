import Graph from 'graphology';
import { describe, expect, it, vi } from 'vitest';
import { triplesToGraph, type Triple } from './graph';
import {
  drawStatement,
  edgeDisplay,
  LARGE_GRAPH_OPTIONS,
  largeEdgeType,
  queryEdge,
  syncLargeEdges,
} from './large-edges';
import { seed } from './overview';
import { iri } from './rdf';

type Point = { x: number; y: number; size: number };

function paint(
  offset: number,
  a: Point,
  b: Point,
  defaultEdgeType: string,
  inferred = false,
  type?: string,
) {
  const ctx = {
    save: vi.fn(),
    restore: vi.fn(),
    translate: vi.fn(),
    rotate: vi.fn(),
    beginPath: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    quadraticCurveTo: vi.fn(),
    arc: vi.fn(
      (_x: number, _y: number, radius: number, _start: number, _end: number, _ccw: boolean) => {
        if (radius < 0) throw new RangeError('negative radius');
      },
    ),
    closePath: vi.fn(),
    stroke: vi.fn(),
    fill: vi.fn(),
    setLineDash: vi.fn(),
    strokeText: vi.fn(),
    fillText: vi.fn(),
  };
  const edge = {
    type,
    offset,
    label: 'p · g',
    size: 2,
    color: '#00000000',
    stroke: '#080',
    change: 'added' as const,
    inferred,
  };
  drawStatement(
    ctx as unknown as CanvasRenderingContext2D,
    edge,
    a,
    b,
    { labelFont: 'sans-serif', defaultEdgeType },
    {
      text: '#000',
      surface: '#fff',
    },
  );
  return ctx;
}

function checkArrow(ctx: ReturnType<typeof paint>, x: number, y: number, dx: number, dy: number) {
  expect(ctx.fill).toHaveBeenCalledOnce();
  const [tx, ty] = ctx.moveTo.mock.calls.at(-1)!;
  expect(tx).toBeCloseTo(x);
  expect(ty).toBeCloseTo(y);
  const [[ax, ay], [bx, by]] = ctx.lineTo.mock.calls;
  const ux = tx - (ax + bx) / 2;
  const uy = ty - (ay + by) / 2;
  expect(ux * dx + uy * dy).toBeGreaterThan(0);
  expect(ux * dy - uy * dx).toBeCloseTo(0);
  expect(Math.hypot(ax - bx, ay - by)).toBeGreaterThan(0);
}

describe('LargeGraphView edges', () => {
  it('renders the same statement in two graphs with separate strokes, labels and change marks', () => {
    const triple: Triple = [iri('urn:s'), iri('urn:p'), iri('urn:o')];
    const { nodes, edges } = triplesToGraph(
      [
        [...triple, iri('urn:a')],
        [...triple, iri('urn:b')],
      ],
      {},
      { marks: ['added', 'removed'] },
    );
    const g = new Graph(LARGE_GRAPH_OPTIONS);
    for (const node of nodes) g.addNode(node.id);
    const statements = edges.map(queryEdge);
    expect(syncLargeEdges(g, statements)).toBe(true);
    expect(g.outEdges('<urn:s>', '<urn:o>')).toHaveLength(2);
    const ctx = {
      save: vi.fn(),
      restore: vi.fn(),
      translate: vi.fn(),
      rotate: vi.fn(),
      beginPath: vi.fn(),
      moveTo: vi.fn(),
      quadraticCurveTo: vi.fn(),
      stroke: vi.fn(),
      strokeText: vi.fn(),
      fillText: vi.fn(),
    };
    for (const [i, e] of statements.entries()) {
      const data = g.getEdgeAttributes(e.key);
      expect(data).toMatchObject({
        graph: i ? '<urn:b>' : '<urn:a>',
        label: edges[i].label,
        change: i ? 'removed' : 'added',
        forceLabel: true,
      });
      const display = edgeDisplay(data, '#999');
      expect(display.color).toBe('#00000000');
      expect(display.stroke).toBe('#999');
      drawStatement(
        ctx as unknown as CanvasRenderingContext2D,
        { ...display, type: 'line', label: data.label, size: data.size, color: display.color },
        { x: 0, y: 0, size: 3 },
        { x: 100, y: 0, size: 3 },
        { labelFont: 'sans-serif', defaultEdgeType: 'line' },
        { text: '#000', surface: '#fff' },
      );
    }
    expect(ctx.fillText.mock.calls.map(([label]) => label)).toEqual([
      '+ urn:p · urn:a',
      '− urn:p · urn:b',
    ]);
    const controls = ctx.quadraticCurveTo.mock.calls.map(([, y]) => y);
    expect(new Set(controls).size).toBe(2);

    // A path overlay refresh and then a graph filter keep keys and remove stale metadata.
    syncLargeEdges(g, [{ ...statements[0], paths: [2] }, statements[1]]);
    expect(g.getEdgeAttribute(statements[0].key, 'paths')).toEqual([2]);
    expect(g.size).toBe(2);
    syncLargeEdges(g, [statements[0]]);
    expect(g.edges()).toEqual([statements[0].key]);
    expect(g.getEdgeAttribute(statements[0].key, 'offset')).toBeUndefined();
    expect(g.getEdgeAttribute(statements[0].key, 'paths')).toBeUndefined();
  });

  it('retains a default and named self-loop and separates opposite directions', () => {
    const g = new Graph(LARGE_GRAPH_OPTIONS);
    g.addNode('a');
    g.addNode('b');
    syncLargeEdges(g, [
      { key: 'default', source: 'a', target: 'a', label: 'p', graph: null },
      { key: 'named', source: 'a', target: 'a', label: 'p · g', graph: '<urn:g>' },
      { key: 'ab', source: 'a', target: 'b', label: 'p' },
      { key: 'ba', source: 'b', target: 'a', label: 'p' },
    ]);
    expect(g.size).toBe(4);
    expect(g.getEdgeAttribute('default', 'graph')).toBeNull();
    expect(g.getEdgeAttribute('named', 'graph')).toBe('<urn:g>');
    expect(g.getEdgeAttribute('default', 'offset')).not.toEqual(
      g.getEdgeAttribute('named', 'offset'),
    );
    // Positive offsets fall on opposite sides when the endpoints are reversed.
    expect(g.getEdgeAttribute('ab', 'offset')).toBeGreaterThan(0);
    expect(g.getEdgeAttribute('ba', 'offset')).toBeGreaterThan(0);
  });

  it('uses the same arrow threshold as Sigma when a path changes the edge count', () => {
    const a = { x: 0, y: 0, size: 3 };
    const b = { x: 100, y: 0, size: 3 };
    expect(paint(1, a, b, largeEdgeType(5000)).fill).toHaveBeenCalledOnce();
    expect(paint(1, a, b, largeEdgeType(5001)).fill).not.toHaveBeenCalled();
    expect(paint(1, a, b, 'line', false, 'arrow').fill).toHaveBeenCalledOnce();
    expect(paint(1, a, b, 'arrow', false, 'line').fill).not.toHaveBeenCalled();
  });

  it('clips both ends and draws the target tangent after a path adds a reverse edge', () => {
    const g = new Graph(LARGE_GRAPH_OPTIONS);
    g.addNode('a');
    g.addNode('b');
    const ab = { key: 'ab', source: 'a', target: 'b', label: 'p · g' };
    syncLargeEdges(g, [ab]);
    expect(g.getEdgeAttribute('ab', 'offset')).toBeUndefined();
    syncLargeEdges(g, [ab, { key: 'ba', source: 'b', target: 'a', label: 'q', paths: [1] }]);
    const a = { x: 0, y: 20, size: 13 };
    const b = { x: 48, y: 84, size: 26 };
    for (const [key, from, to] of [
      ['ab', a, b],
      ['ba', b, a],
    ] as const) {
      const ctx = paint(g.getEdgeAttribute(key, 'offset'), from, to, 'arrow', key === 'ba');
      // The painter rotates the local x axis from source to target.
      expect(ctx.rotate.mock.calls[0][0]).toBeCloseTo(Math.atan2(to.y - from.y, to.x - from.x));
      const [x, y] = ctx.moveTo.mock.calls[0];
      const [cx, cy, tx, ty] = ctx.quadraticCurveTo.mock.calls[0];
      expect(Math.hypot(x + 40, y)).toBeCloseTo(from.size + 1, 2);
      expect(Math.hypot(tx - 40, ty)).toBeCloseTo(to.size + 1, 2);
      checkArrow(ctx, tx, ty, tx - cx, ty - cy);
      if (key === 'ba') expect(ctx.setLineDash).toHaveBeenCalledWith([6, 4]);
    }
  });

  it('keeps zoomed parallel curves outside the nodes and omits arrows in line mode', () => {
    for (const offset of [-0.5, 0.5]) {
      const ctx = paint(offset, { x: 0, y: 0, size: 18 }, { x: 40, y: 0, size: 21 }, 'line');
      const [x, y] = ctx.moveTo.mock.calls[0];
      const [cx, cy, tx, ty] = ctx.quadraticCurveTo.mock.calls[0];
      expect(Math.hypot(x + 20, y)).toBeCloseTo(19, 2);
      expect(Math.hypot(tx - 20, ty)).toBeCloseTo(22, 2);
      expect(Math.sign(cy)).toBe(-Math.sign(offset));
      expect(Math.abs((y + 2 * cy + ty) / 4)).toBeGreaterThan(9);
      expect(cx).toBeGreaterThan(x);
      expect(cx).toBeLessThan(tx);
      expect(ctx.fill).not.toHaveBeenCalled();
      expect(ctx.stroke).toHaveBeenCalledOnce();
    }
  });

  it('keeps the arrow visible when a zoomed node covers its neighbour', () => {
    const a = { x: 0, y: 0, size: 26 };
    const b = { x: 10, y: 0, size: 5 };
    const ctx = paint(-0.5, a, b, 'arrow');
    const [cx, cy, x, y] = ctx.quadraticCurveTo.mock.calls[0];
    expect(Math.hypot(x + 5, y)).toBeCloseTo(27, 2);
    expect(Math.hypot(x - 5, y)).toBeGreaterThan(6);
    checkArrow(ctx, x, y, x - cx, y - cy);
  });

  it('separates reciprocal coincident edges and keeps line-mode loops plain', () => {
    const a = { key: 'a', x: 8, y: 8, size: 4 };
    const b = { ...a, key: 'b', size: 10 };
    const ab = paint(1, a, b, 'line');
    const ba = paint(1, b, a, 'line');
    expect(ab.arc.mock.calls[0][1]).toBe(-ba.arc.mock.calls[0][1]);
    for (const ctx of [ab, ba]) {
      expect(ctx.fill).not.toHaveBeenCalled();
      expect(ctx.stroke).toHaveBeenCalledOnce();
    }
  });

  it('clips nested self-loops and points their arrows along the end of the arc', () => {
    const a = { x: 5, y: 7, size: 25 };
    for (const offset of [1, 2]) {
      const ctx = paint(offset, a, a, 'arrow');
      const [cx, cy, r, start, end, ccw] = ctx.arc.mock.calls[0];
      expect(r).toBeGreaterThan(0);
      expect(cy - r).toBeCloseTo(-26 - offset * 18);
      expect(Math.hypot(cx + r * Math.cos(start), cy + r * Math.sin(start))).toBeCloseTo(26);
      const tx = cx + r * Math.cos(end);
      const ty = cy + r * Math.sin(end);
      expect(Math.hypot(tx, ty)).toBeCloseTo(26);
      const dir = ccw ? -1 : 1;
      checkArrow(ctx, tx, ty, -dir * Math.sin(end), dir * Math.cos(end));
    }
  });

  it('draws signed offsets on opposite sides of coincident nodes without negative radii', () => {
    const a = { ...seed('<urn:x522789>'), size: 3.5 };
    const b = { ...seed('<urn:x739192>'), size: 3.5 };
    expect(a).toEqual(b);
    for (const offset of [-0.5, 0.5]) {
      const ctx = paint(offset, a, b, 'arrow');
      const [cx, cy, r, , end, ccw] = ctx.arc.mock.calls[0];
      expect(Math.sign(cy)).toBe(-Math.sign(offset));
      expect(r).toBeGreaterThan(0);
      const dir = ccw ? -1 : 1;
      checkArrow(
        ctx,
        cx + r * Math.cos(end),
        cy + r * Math.sin(end),
        -dir * Math.sin(end),
        dir * Math.cos(end),
      );
      expect(ctx.restore).toHaveBeenCalledOnce();
      expect(ctx.fillText).toHaveBeenCalledWith('+ p · g', 0, 0);
    }
  });

  it('keeps the first aggregate edge and combines its path numbers in explore', () => {
    const g = new Graph(LARGE_GRAPH_OPTIONS);
    g.addNode('a');
    g.addNode('b');
    expect(
      syncLargeEdges(g, [
        { key: 'p', source: 'a', target: 'b', paths: [3] },
        { key: 'q', source: 'a', target: 'b', paths: [2, 3] },
      ]),
    ).toBe(false);
    expect(g.edges()).toEqual(['p']);
    expect(g.getEdgeAttribute('p', 'paths')).toEqual([2, 3]);
  });
});
