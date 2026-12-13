import type Graph from 'graphology';
import type { Attributes } from 'graphology-types';
import type { GEdge } from '$components/GraphView.svelte';
import type { LEdge } from '$components/LargeGraphView.svelte';

export const LARGE_GRAPH_OPTIONS = { type: 'directed', multi: true, allowSelfLoops: true } as const;

export function largeEdgeType(count: number) {
  return count > 5000 ? 'line' : 'arrow';
}

/** The same projection for the result and for the path overlay on that result. */
export function queryEdge({ id, source, target, graph, label, change, paths }: GEdge): LEdge {
  return { key: id, source, target, graph, label, change, paths, size: 0.6 };
}

/** Rebuild only the edges, leaving node coordinates and the camera intact. */
export function syncLargeEdges(g: Graph, edges: readonly LEdge[]) {
  if (g.size) g.clearEdges();
  let labelled = false;
  for (const { key, source, target, size = 1, color, paths, label, graph, change } of edges) {
    if (!g.hasNode(source) || !g.hasNode(target)) continue;
    if (label == null) {
      // Explore and overview deliberately draw one line per pair. Its click
      // handler uses the first key and its path badge covers all predicates.
      if (source === target) continue;
      if (g.hasDirectedEdge(source, target)) {
        if (paths?.length) {
          const first = g.outEdges(source, target)[0];
          const had = (g.getEdgeAttribute(first, 'paths') as number[] | undefined) ?? [];
          g.setEdgeAttribute(
            first,
            'paths',
            [...new Set([...had, ...paths])].sort((a, b) => a - b),
          );
        }
        continue;
      }
    } else labelled = true;
    g.addDirectedEdgeWithKey(key, source, target, {
      size,
      weight: size,
      ...(color ? { color } : {}),
      ...(paths?.length ? { paths } : {}),
      ...(label != null ? { label, graph, change } : {}),
    });
  }
  if (labelled) {
    // Visit each pair once, even when many graphs contain the same statement.
    g.forEachNode((s) =>
      g.forEachOutNeighbor(s, (t) => {
        const keys = g.outEdges(s, t);
        const reverse = g.hasDirectedEdge(t, s);
        if (keys.length === 1 && !reverse) return;
        keys.forEach((key, index) =>
          g.mergeEdgeAttributes(key, {
            forceLabel: true,
            offset: reverse ? index + 1 : index - (keys.length - 1) / 2,
          }),
        );
      }),
    );
  }
  return labelled;
}

/** Keep the label pass but suppress Sigma's duplicate straight stroke when the
 * canvas draws a curve or the inferred-edge overlay draws the line. */
export function edgeDisplay(data: Attributes, fallback: string) {
  if (!data.offset && !data.inferred) return data;
  return { ...data, stroke: data.color ?? fallback, color: '#00000000' };
}

type Point = { key?: string; x: number; y: number; size: number };
type DisplayEdge = {
  type?: string;
  label: string | null;
  color: string;
  size: number;
  offset?: number;
  stroke?: string;
  inferred?: boolean;
  change?: LEdge['change'];
};

/** Sigma supplies viewport coordinates and radii already scaled by the camera.
 * Clip the quadratic at each node, where distance increases monotonically
 * from the endpoint to the middle of the curve. */
function clip(length: number, height: number, radius: number, opposite: number) {
  let lo = 0;
  // When the discs overlap, the opposite node can cover the endpoint too.
  const overlap = length < radius + opposite;
  const bound = overlap ? Math.max(radius, opposite) : radius;
  let hi = Math.min(0.5, bound / length, bound / (2 * Math.abs(height)));
  for (let i = 0; i < 16; i++) {
    const t = (lo + hi) / 2;
    const x = length * t;
    const y = 4 * height * t * (1 - t);
    if (
      x * x + y * y < radius * radius ||
      (overlap && (length - x) ** 2 + y * y < opposite * opposite)
    )
      lo = t;
    else hi = t;
  }
  return hi;
}

/** A solid head on the tangent at the clipped target, even for a dashed shaft. */
function arrow(ctx: CanvasRenderingContext2D, x: number, y: number, dx: number, dy: number) {
  const scale = Math.max(6, ctx.lineWidth * 3) / Math.hypot(dx, dy);
  const u = dx * scale;
  const v = dy * scale;
  ctx.fillStyle = ctx.strokeStyle;
  ctx.beginPath();
  ctx.moveTo(x, y);
  ctx.lineTo(x - u - v / 2, y - v + u / 2);
  ctx.lineTo(x - u + v / 2, y - v - u / 2);
  ctx.closePath();
  ctx.fill();
}

/** Draw in the frame whose x axis runs from source to target. Return the
 * label's y coordinate on the curve before clipping. */
function curve(
  ctx: CanvasRenderingContext2D,
  length: number,
  offset: number,
  a: Point,
  b: Point,
  directed: boolean,
) {
  const source = a.size + ctx.lineWidth / 2;
  const target = b.size + ctx.lineWidth / 2;
  const outer = Math.max(source, target);
  ctx.beginPath();
  if (length === 0) {
    // Distinct nodes can share a position. Mirror negative offsets and keep
    // reciprocal edges apart even when there is no axis to rotate around.
    const side = Math.sign(offset) * (a.key && b.key && a.key > b.key ? -1 : 1);
    const radius = (outer + Math.abs(offset)) / 2;
    const cy = -side * radius;
    const cut = 2 * Math.asin(outer / (2 * radius));
    const start = side * (Math.PI / 2 + cut);
    const end = side * ((5 * Math.PI) / 2 - cut);
    ctx.arc(0, cy, radius, start, end, side < 0);
    ctx.stroke();
    if (directed) {
      const x = Math.cos(end);
      const y = Math.sin(end);
      arrow(ctx, radius * x, cy + radius * y, -side * y, side * x);
    }
    return 2 * cy;
  }

  // Lift the midpoint clear of both discs when zoom makes the nodes overlap.
  const half = length / 2;
  const lift = Math.sqrt(Math.max(0, outer * outer - half * half));
  const h = offset + Math.sign(offset) * lift;
  const start = clip(length, h, source, target);
  const end = 1 - clip(length, h, target, source);
  const x = length * (start - 0.5);
  const y = -4 * h * start * (1 - start);
  const tx = length * (end - 0.5);
  const ty = -4 * h * end * (1 - end);
  // Restrict the original quadratic to [start, end] using its derivative.
  const cx = (x + tx) / 2;
  const cy = y - 2 * h * (1 - 2 * start) * (end - start);
  ctx.moveTo(x, y);
  ctx.quadraticCurveTo(cx, cy, tx, ty);
  ctx.stroke();
  if (directed) arrow(ctx, tx, ty, tx - cx, ty - cy);
  return -h;
}

/** Sigma's straight edge labels coincide for parallel statements. Separate
 * their strokes and labels in screen space, keeping the signs legible at any zoom. */
export function drawStatement(
  ctx: CanvasRenderingContext2D,
  edge: DisplayEdge,
  a: Point,
  b: Point,
  settings: { labelFont: string; defaultEdgeType: string },
  colors: { text: string; surface: string },
) {
  if (!edge.label) return;
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const length = Math.hypot(dx, dy);
  const sign = edge.change === 'added' ? '+ ' : edge.change === 'removed' ? '− ' : '';
  const label = sign + (edge.inferred ? 'ⓘ ' : '') + edge.label;
  const ink = edge.stroke ?? edge.color;
  const offset = (edge.offset ?? 0) * 18;
  ctx.save();
  ctx.translate((a.x + b.x) / 2, (a.y + b.y) / 2);
  ctx.rotate(Math.atan2(dy, dx));
  let labelY = 0;
  if (offset) {
    ctx.strokeStyle = ink;
    if (edge.inferred) ctx.setLineDash([6, 4]);
    ctx.lineWidth = Math.max(1, edge.size);
    const directed = (edge.type ?? settings.defaultEdgeType) === 'arrow';
    labelY = curve(ctx, length, offset, a, b, directed);
  }
  ctx.translate(0, labelY);
  if (dx < 0) ctx.rotate(Math.PI);
  ctx.font = `500 11px ${settings.labelFont}`;
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  ctx.lineWidth = 3;
  ctx.strokeStyle = colors.surface;
  ctx.strokeText(label, 0, 0);
  ctx.fillStyle = sign ? ink : colors.text;
  ctx.fillText(label, 0, 0);
  ctx.restore();
}
