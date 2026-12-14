import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { DOC_PAGES, DOC_SECTIONS } from "../src/lib/docs-manifest.ts";
import { DOCS_DIR } from "../src/lib/docs-source.ts";

test("visualization/ui-tour is published under Overview after visualization/explore-and-query", () => {
  const overview = DOC_SECTIONS.find((section) => section.label === "Overview");
  assert.ok(overview, "Overview section should exist");
  const ids = overview.pages.map((page) => page.id);
  const exploreIdx = ids.indexOf("visualization/explore-and-query");
  const tourIdx = ids.indexOf("visualization/ui-tour");
  assert.ok(exploreIdx >= 0, "visualization/explore-and-query should be in Overview");
  assert.equal(tourIdx, exploreIdx + 1, "visualization/ui-tour should immediately follow visualization/explore-and-query");

  const entry = DOC_PAGES.find((page) => page.id === "visualization/ui-tour");
  assert.ok(entry, "visualization/ui-tour should be in DOC_PAGES");
  assert.deepEqual(entry.sources, ["visualization/ui-tour.md"]);
});

test("docs/visualization/ui-tour.md embeds every screenshot in docs/images/", () => {
  const imagesDir = path.join(DOCS_DIR, "images");
  const diskImages = fs
    .readdirSync(imagesDir)
    .filter((name) => name.endsWith(".png"))
    .sort();
  assert.ok(diskImages.length > 0, "docs/images/ should contain PNG screenshots");

  const tourPath = path.join(DOCS_DIR, "visualization", "ui-tour.md");
  const markdown = fs.readFileSync(tourPath, "utf8");

  const matches = [...markdown.matchAll(/!\[([^\]]*)\]\(\.\.\/images\/([^)]+\.png)\)/g)];
  const embedded = matches.map((m) => m[2]!).sort();
  const uniqueEmbedded = [...new Set(embedded)].sort();

  assert.equal(
    embedded.length,
    uniqueEmbedded.length,
    "docs/visualization/ui-tour.md should not embed duplicate screenshots",
  );
  assert.deepEqual(
    uniqueEmbedded,
    diskImages,
    "docs/visualization/ui-tour.md should embed every PNG in docs/images/",
  );

  for (const match of matches) {
    assert.ok(match[1]!.trim().length > 0, `screenshot ${match[2]} should have non-empty alt text`);
  }
});
