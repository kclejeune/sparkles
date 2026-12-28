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

export interface ZoomMetrics {
  isSvg: boolean;
  intrinsicWidth: number;
  intrinsicHeight: number;
  renderedWidth: number;
  viewportWidth: number;
  viewportHeight: number;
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
