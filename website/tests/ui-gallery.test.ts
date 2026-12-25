import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { DOC_PAGES, DOC_SECTIONS } from "../src/lib/docs-manifest.ts";
import { DOCS_DIR } from "../src/lib/docs-source.ts";

test("visualization/ui-tour is published with the workbench guides", () => {
  const guides = DOC_SECTIONS.find((section) => section.label === "Guides");
  const workbench = guides?.groups?.find((group) => group.label === "Workbench and console");
  assert.ok(workbench, "Guides should have a Workbench and console group");
  assert.equal(workbench.pages[0]?.id, "visualization/ui-tour");
  assert.equal(workbench.pages[1]?.id, "guides/workbench");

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

test("every light screenshot in docs/images/light/ pairs with a primary PNG in docs/images/", () => {
  const imagesDir = path.join(DOCS_DIR, "images");
  const lightDir = path.join(imagesDir, "light");
  assert.ok(fs.existsSync(lightDir), "docs/images/light/ should exist");

  const primarySet = new Set(
    fs.readdirSync(imagesDir).filter((name) => name.endsWith(".png")),
  );
  const lightImages = fs
    .readdirSync(lightDir)
    .filter((name) => name.endsWith(".png"))
    .sort();
  assert.ok(lightImages.length > 0, "docs/images/light/ should contain paired light PNGs");

  const orphans = lightImages.filter((name) => !primarySet.has(name));
  assert.deepEqual(
    orphans,
    [],
    "every light PNG in docs/images/light/ must have a matching dark PNG in docs/images/",
  );
});
