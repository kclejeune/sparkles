import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { DOCS_DIR } from "../src/lib/docs-source.ts";
import {
  computeSvgZoomDimensions,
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

  test("computeSvgZoomDimensions never shrinks tall or wide SVGs below inline or intrinsic size on constrained viewports", () => {
    // Tall SVG (640x784 access-ask-ingestion-flow.svg) on a 1366x768 laptop:
    // viewport-fit width would shrink to ~530px, so zoom holds at least 640x784
    // inside the scrollable lightbox instead of shrinking.
    const tallAt1366 = computeSvgZoomDimensions({
      intrinsicWidth: 640,
      intrinsicHeight: 784,
      renderedWidth: 640,
      viewportWidth: 1366,
      viewportHeight: 768,
    });
    assert.ok(tallAt1366);
    assert.equal(tallAt1366.minWidth, 640);
    assert.ok(tallAt1366.width >= 640, `expected width >= 640, got ${tallAt1366.width}`);
    assert.ok(tallAt1366.height >= 784, `expected height >= 784, got ${tallAt1366.height}`);
    assert.equal(tallAt1366.overflowsViewport, true);

    // If the inline SVG is rendered narrower than intrinsic, zooming enlarges it
    // to at least intrinsic dimensions.
    const tallNarrowInline = computeSvgZoomDimensions({
      intrinsicWidth: 640,
      intrinsicHeight: 784,
      renderedWidth: 500,
      viewportWidth: 1366,
      viewportHeight: 768,
    });
    assert.ok(tallNarrowInline);
    assert.equal(tallNarrowInline.minWidth, 640);
    assert.equal(tallNarrowInline.width, 640);
    assert.equal(tallNarrowInline.height, 784);

    // If the inline SVG is rendered wider than intrinsic, zooming preserves at
    // least the inline width on constrained viewports.
    const tallStretchedInline = computeSvgZoomDimensions({
      intrinsicWidth: 640,
      intrinsicHeight: 784,
      renderedWidth: 700,
      viewportWidth: 1366,
      viewportHeight: 768,
    });
    assert.ok(tallStretchedInline);
    assert.equal(tallStretchedInline.minWidth, 700);
    assert.equal(tallStretchedInline.width, 700);
    assert.ok(tallStretchedInline.height > 784);

    // On a roomy 1920x1080 desktop, the tall SVG enlarges past 640x784 while
    // fitting cleanly without scrolling.
    const tallAt1920 = computeSvgZoomDimensions({
      intrinsicWidth: 640,
      intrinsicHeight: 784,
      renderedWidth: 640,
      viewportWidth: 1920,
      viewportHeight: 1080,
    });
    assert.ok(tallAt1920);
    assert.ok(tallAt1920.width > 640, `expected enlargement > 640, got ${tallAt1920.width}`);
    assert.ok(tallAt1920.height > 784, `expected enlargement > 784, got ${tallAt1920.height}`);
    assert.equal(tallAt1920.overflowsViewport, false);

    // Wide SVG on a narrow mobile viewport scrolls at full intrinsic width.
    const wideOnMobile = computeSvgZoomDimensions({
      intrinsicWidth: 920,
      intrinsicHeight: 532,
      renderedWidth: 358,
      viewportWidth: 390,
      viewportHeight: 844,
    });
    assert.ok(wideOnMobile);
    assert.equal(wideOnMobile.width, 920);
    assert.equal(wideOnMobile.height, 532);
    assert.equal(wideOnMobile.overflowsViewport, true);

    assert.equal(
      computeSvgZoomDimensions({
        intrinsicWidth: 0,
        intrinsicHeight: 784,
        renderedWidth: 640,
        viewportWidth: 1366,
        viewportHeight: 768,
      }),
      null,
    );
    assert.equal(
      computeSvgZoomDimensions({
        intrinsicWidth: 640,
        intrinsicHeight: 784,
        renderedWidth: 640,
        viewportWidth: 0,
        viewportHeight: 768,
      }),
      null,
    );
  });

  test("every architecture SVG in docs/images/ qualifies for lightbox zoom and ImageZoom styles SVG modal contrast and scrolling", () => {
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
      const renderedWidth = Math.min(width, 740);
      assert.equal(
        shouldZoomImage({
          isSvg: true,
          intrinsicWidth: width,
          intrinsicHeight: height,
          renderedWidth,
          viewportWidth: 1440,
          viewportHeight: 900,
        }),
        true,
        `${name} (${width}x${height}) should qualify for zoom`,
      );
      const zoomedAt1366 = computeSvgZoomDimensions({
        intrinsicWidth: width,
        intrinsicHeight: height,
        renderedWidth,
        viewportWidth: 1366,
        viewportHeight: 768,
      });
      assert.ok(zoomedAt1366, `${name} should compute valid zoomed dimensions`);
      assert.ok(
        zoomedAt1366.width >= Math.max(renderedWidth, width),
        `${name} must not shrink below max(inline, intrinsic) width at 1366x768`,
      );
    }

    const astroPath = path.resolve(
      import.meta.dirname,
      "../src/components/ui/image-zoom/ImageZoom.astro",
    );
    const astroSource = fs.readFileSync(astroPath, "utf8");
    const svgRuleMatch = /\.nb-zoom-img\.nb-zoom-svg\s*\{([^}]+)\}/.exec(astroSource);
    assert.ok(svgRuleMatch, "ImageZoom.astro should define .nb-zoom-img.nb-zoom-svg");
    const svgRule = svgRuleMatch[1];
    assert.match(svgRule, /--nb-zoom-ratio/);
    assert.match(svgRule, /--nb-zoom-min-width/);
    assert.match(svgRule, /max-width:\s*none/);
    assert.match(svgRule, /max-height:\s*none/);
    assert.match(svgRule, /background:\s*var\(--nb-card\)/);
    assert.match(astroSource, /\.nb-zoom\s*\{[^}]*overflow:\s*auto/);
    assert.doesNotMatch(
      astroSource,
      /@media\s*\(prefers-color-scheme:/,
      "SVG lightbox surface should track var(--nb-card) rather than an OS-only prefers-color-scheme override",
    );
  });
});
