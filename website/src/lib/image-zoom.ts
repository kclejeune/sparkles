/**
 * Pure zoom-eligibility and sizing helpers shared by ImageZoom and unit tests.
 */

// Below this gain, zooming a raster image isn't worth a button (a phone
// screenshot already fills the column).
export const MIN_RASTER_ZOOM_GAIN = 1.2;

// Vector diagrams above this intrinsic dimension (in CSS px) are always
// clickable to inspect in the lightbox without pixelation; smaller inline
// badges or icons stay static.
export const MIN_SVG_ZOOM_DIMENSION = 120;

// Viewport fraction budget when fitting an enlarged SVG without scrolling.
export const SVG_ZOOM_VIEWPORT_WIDTH_RATIO = 0.92;
export const SVG_ZOOM_VIEWPORT_HEIGHT_RATIO = 0.9;

// Combined horizontal/vertical padding (2 * 1.25rem = 40px) plus border
// (2 * 1px) around `.nb-zoom-img.nb-zoom-svg` at the default 16px root size.
export const SVG_ZOOM_FRAME_INSET_PX = 42;

export interface ZoomMetrics {
  isSvg: boolean;
  intrinsicWidth: number;
  intrinsicHeight: number;
  renderedWidth: number;
  viewportWidth: number;
  viewportHeight: number;
}

export interface SvgZoomMetrics {
  intrinsicWidth: number;
  intrinsicHeight: number;
  renderedWidth: number;
  viewportWidth: number;
  viewportHeight: number;
}

export interface SvgZoomDimensions {
  /** Content width of the zoomed SVG in CSS px (>= max(renderedWidth, intrinsicWidth)). */
  width: number;
  /** Content height of the zoomed SVG in CSS px, preserving aspect ratio. */
  height: number;
  /** Minimum content width floor enforced in CSS (`max(renderedWidth, intrinsicWidth)`). */
  minWidth: number;
  /** Intrinsic width / height aspect ratio. */
  aspectRatio: number;
  /** True when the framed SVG exceeds the viewport and scrolls in the lightbox. */
  overflowsViewport: boolean;
}

/** Whether an image URL or data URI references an SVG asset. */
export function isSvgSource(src: string | null | undefined): boolean {
  if (!src) return false;
  const trimmed = src.trim();
  if (/^data:image\/svg\+xml\b/i.test(trimmed)) return true;
  const pathname = trimmed.split(/[?#]/, 1)[0] ?? "";
  return /\.svg$/i.test(pathname);
}

/**
 * Decide whether an image in docs prose should be wrapped in a zoom trigger.
 * Raster images require at least `MIN_RASTER_ZOOM_GAIN` scale-up inside 95%
 * of the viewport without exceeding 1x natural pixels. SVG diagrams scale
 * crisply as vectors, so any non-icon diagram is zoomable regardless of column
 * width.
 */
export function shouldZoomImage(metrics: ZoomMetrics): boolean {
  const {
    isSvg,
    intrinsicWidth,
    intrinsicHeight,
    renderedWidth,
    viewportWidth,
    viewportHeight,
  } = metrics;
  if (intrinsicWidth <= 0 || intrinsicHeight <= 0 || renderedWidth <= 0) return false;
  if (viewportWidth <= 0 || viewportHeight <= 0) return false;

  if (isSvg) {
    return Math.max(intrinsicWidth, intrinsicHeight) >= MIN_SVG_ZOOM_DIMENSION;
  }

  const fit = Math.min(
    (viewportWidth * 0.95) / intrinsicWidth,
    (viewportHeight * 0.95) / intrinsicHeight,
    1,
  );
  return intrinsicWidth * fit >= renderedWidth * MIN_RASTER_ZOOM_GAIN;
}

/** Positive finite width/height aspect ratio for sizing an expanded SVG. */
export function svgAspectRatio(width: number, height: number): number | null {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return null;
  }
  return width / height;
}

/**
 * Compute zoomed SVG content dimensions for the lightbox.
 * Fits the vector diagram inside 92% x 90% of the viewport when space permits,
 * but never shrinks below `max(renderedWidth, intrinsicWidth)` so tall or wide
 * SVGs stay readable inside the scrollable lightbox on constrained viewports.
 */
export function computeSvgZoomDimensions(metrics: SvgZoomMetrics): SvgZoomDimensions | null {
  const {
    intrinsicWidth,
    intrinsicHeight,
    renderedWidth,
    viewportWidth,
    viewportHeight,
  } = metrics;
  const aspectRatio = svgAspectRatio(intrinsicWidth, intrinsicHeight);
  if (
    aspectRatio === null ||
    !Number.isFinite(viewportWidth) ||
    !Number.isFinite(viewportHeight) ||
    viewportWidth <= 0 ||
    viewportHeight <= 0
  ) {
    return null;
  }

  const safeRenderedWidth =
    Number.isFinite(renderedWidth) && renderedWidth > 0 ? renderedWidth : 0;
  const minWidth = Math.max(safeRenderedWidth, intrinsicWidth);
  const availWidth = Math.max(
    0,
    viewportWidth * SVG_ZOOM_VIEWPORT_WIDTH_RATIO - SVG_ZOOM_FRAME_INSET_PX,
  );
  const availHeight = Math.max(
    0,
    viewportHeight * SVG_ZOOM_VIEWPORT_HEIGHT_RATIO - SVG_ZOOM_FRAME_INSET_PX,
  );
  const fitWidth = Math.min(availWidth, availHeight * aspectRatio);
  const width = Math.max(fitWidth, minWidth);
  const height = width / aspectRatio;
  const overflowsViewport =
    width + SVG_ZOOM_FRAME_INSET_PX > viewportWidth ||
    height + SVG_ZOOM_FRAME_INSET_PX > viewportHeight;

  return { width, height, minWidth, aspectRatio, overflowsViewport };
}
