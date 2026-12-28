import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { DOCS_DIR } from "../src/lib/docs-source.ts";
import {
  isSvgSource,
  MIN_SVG_ZOOM_DIMENSION,
  shouldZoomImage,
  svgAspectRatio,
} from "../src/lib/image-zoom.ts";

describe("image-zoom SVG and raster eligibility", () => {
  test("isSvgSource identifies built, relative, query-suffixed, and inline SVG sources", () => {
    for (const src of [
      "/_astro/architecture-layered.Ab12Cd34.svg",
      "../../images/storage-write-path.svg",
      "/docs-assets/images/crate-boundaries.svg?v=1#top",
      "data:image/svg+xml;utf8,<svg/>",
      "DATA:IMAGE/SVG+XML;base64,PHN2Zy8+",
    ]) {
      assert.equal(isSvgSource(src), true, `expected ${src} to be detected as SVG`);
    }
    for (const src of [
      "/_astro/query.Ab12Cd34.png",
      "../images/light/ontology-diff.png",
      "https://example.org/photo.webp",
      "",
      null,
      undefined,
    ]) {
      assert.equal(isSvgSource(src), false, `expected ${String(src)} not to be detected as SVG`);
    }
  });

  test("enables click-to-zoom for SVG architecture diagrams even when shown at 1:1 column width", () => {
    // Representative architecture diagrams whose intrinsic dimensions would fail
    // the 1.2x raster gain rule on a standard 1440x900 laptop viewport.
    const diagrams = [
      { name: "architecture-layered.svg", width: 920, height: 532, rendered: 740 },
      { name: "crate-boundaries.svg", width: 680, height: 656, rendered: 680 },
      { name: "storage-write-path.svg", width: 680, height: 756, rendered: 680 },
      { name: "access-ask-ingestion-flow.svg", width: 640, height: 784, rendered: 640 },
      { name: "generations-branches-backups.svg", width: 700, height: 476, rendered: 700 },
      { name: "query-execution-pipeline.svg", width: 680, height: 680, rendered: 680 },
    ];
    for (const d of diagrams) {
      assert.equal(
        shouldZoomImage({
          isSvg: true,
          intrinsicWidth: d.width,
          intrinsicHeight: d.height,
          renderedWidth: d.rendered,
          viewportWidth: 1440,
          viewportHeight: 900,
        }),
        true,
        `${d.name} should be zoomable in the lightbox`,
      );
    }
  });

  test("skips tiny SVG icons and preserves the 1.2x gain threshold for raster images", () => {
    assert.equal(
      shouldZoomImage({
        isSvg: true,
        intrinsicWidth: MIN_SVG_ZOOM_DIMENSION - 1,
        intrinsicHeight: 24,
        renderedWidth: 24,
        viewportWidth: 1440,
        viewportHeight: 900,
      }),
      false,
    );

    // Raster image already rendered near its natural width does not zoom.
    assert.equal(
      shouldZoomImage({
        isSvg: false,
        intrinsicWidth: 740,
        intrinsicHeight: 500,
        renderedWidth: 700,
        viewportWidth: 1440,
        viewportHeight: 900,
      }),
      false,
    );

    // High-resolution raster screenshot scaled down in the column zooms.
    assert.equal(
      shouldZoomImage({
        isSvg: false,
        intrinsicWidth: 2880,
        intrinsicHeight: 1800,
        renderedWidth: 740,
        viewportWidth: 1440,
        viewportHeight: 900,
      }),
      true,
    );
  });

  test("svgAspectRatio returns positive finite ratios and null for invalid dimensions", () => {
    assert.equal(svgAspectRatio(920, 532), 920 / 532);
    assert.equal(svgAspectRatio(0, 532), null);
    assert.equal(svgAspectRatio(920, -10), null);
    assert.equal(svgAspectRatio(Number.NaN, 100), null);
  });

  test("every architecture SVG in docs/images/ qualifies for lightbox zoom and ImageZoom styles SVG modal contrast", () => {
    const imagesDir = path.join(DOCS_DIR, "images");
    const svgs = fs.readdirSync(imagesDir).filter((name) => name.endsWith(".svg")).sort();
    assert.ok(svgs.length >= 7, "docs/images/ should contain architecture SVGs");

    for (const name of svgs) {
      const text = fs.readFileSync(path.join(imagesDir, name), "utf8");
      const widthMatch = /\bwidth="(\d+(?:\.\d+)?)"/.exec(text);
      const heightMatch = /\bheight="(\d+(?:\.\d+)?)"/.exec(text);
      assert.ok(widthMatch && heightMatch, `${name} should declare width and height`);
      const width = Number(widthMatch[1]);
      const height = Number(heightMatch[1]);
      assert.equal(
        shouldZoomImage({
          isSvg: true,
          intrinsicWidth: width,
          intrinsicHeight: height,
          renderedWidth: Math.min(width, 740),
          viewportWidth: 1440,
          viewportHeight: 900,
        }),
        true,
        `${name} (${width}x${height}) should qualify for zoom`,
      );
    }

    const astroPath = path.resolve(
      import.meta.dirname,
      "../src/components/ui/image-zoom/ImageZoom.astro",
    );
    const astroSource = fs.readFileSync(astroPath, "utf8");
    assert.match(astroSource, /\.nb-zoom-img\.nb-zoom-svg\b/);
    assert.match(astroSource, /--nb-zoom-ratio/);
    assert.match(astroSource, /prefers-color-scheme:\s*dark/);
  });
});
