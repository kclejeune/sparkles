import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { DOC_PAGES, DOC_SECTIONS } from "../src/lib/docs-manifest.ts";
import { DOCS_DIR } from "../src/lib/docs-source.ts";

test("features/ui-tour is published with the Web UI and workbench features", () => {
  const features = DOC_SECTIONS.find((section) => section.label === "Features");
  const workbench = features?.groups?.find((group) => group.label === "Web UI and workbench");
  assert.ok(workbench, "Features should have a Web UI and workbench group");
  assert.equal(workbench.pages[0]?.id, "features/ui-tour");
  assert.equal(workbench.pages[1]?.id, "features/ui-query-and-explore");

  const entry = DOC_PAGES.find((page) => page.id === "features/ui-tour");
  assert.ok(entry, "features/ui-tour should be in DOC_PAGES");
  assert.deepEqual(entry.sources, ["features/ui-tour.md"]);
});

test("docs/features/ui-tour.md embeds valid curated PNG screenshots with alt text", () => {
  const imagesDir = path.join(DOCS_DIR, "images");
  const diskImages = new Set(
    fs.readdirSync(imagesDir).filter((name) => name.endsWith(".png")),
  );
  assert.ok(diskImages.size > 0, "docs/images/ should contain PNG screenshots");

  const tourPath = path.join(DOCS_DIR, "features", "ui-tour.md");
  const markdown = fs.readFileSync(tourPath, "utf8");

  const matches = [...markdown.matchAll(/!\[([^\]]*)\]\(\.\.\/images\/([^)]+\.png)\)/g)];
  assert.ok(matches.length >= 15, "docs/features/ui-tour.md should embed curated screenshots");
  const embedded = matches.map((m) => m[2]!).sort();
  const uniqueEmbedded = [...new Set(embedded)].sort();

  assert.equal(
    embedded.length,
    uniqueEmbedded.length,
    "docs/features/ui-tour.md should not embed duplicate screenshots",
  );
  for (const name of uniqueEmbedded) {
    assert.ok(diskImages.has(name), `screenshot ${name} should exist in docs/images/`);
  }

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
