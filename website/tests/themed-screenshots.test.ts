/**
 * Tests of the themedScreenshots() Sätteri HAST plugin and paired light/dark
 * asset boundary checks in src/lib/docs-markdown.ts and src/lib/docs-source.ts.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { describe, test } from "node:test";
import { markdownToHtml } from "satteri";
import { themedScreenshots } from "../src/lib/docs-markdown.ts";
import { createDocsSite, DOCS_DIR, docsSite, PublicationBoundaryError } from "../src/lib/docs-source.ts";

function makeFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-themed-shots-"));
  const docsDir = path.join(root, "docs");
  fs.mkdirSync(path.join(docsDir, "images", "light"), { recursive: true });
  fs.mkdirSync(path.join(docsDir, "guides"), { recursive: true });
  fs.mkdirSync(path.join(docsDir, "plans", "light"), { recursive: true });

  fs.writeFileSync(path.join(docsDir, "images", "paired.png"), "dark-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "light", "paired.png"), "light-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "dark-only.png"), "dark-only-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "diagram.svg"), "<svg/>");
  fs.writeFileSync(path.join(docsDir, "plans", "secret.png"), "secret-dark");
  fs.writeFileSync(path.join(docsDir, "plans", "light", "secret.png"), "secret-light");
  fs.writeFileSync(
    path.join(docsDir, "guides", "page.md"),
    "# Guide\n\n![Paired shot](../images/paired.png)\n\n![Dark only](../images/dark-only.png)\n",
  );
  fs.writeFileSync(
    path.join(docsDir, "root-page.md"),
    "# Root\n\n![Root paired](images/paired.png)\n",
  );

  const site = createDocsSite({
    repoRoot: root,
    docsDir,
    pages: [
      { id: "guides/page", label: "Guide", sources: ["guides/page.md"] },
      { id: "root-page", label: "Root", sources: ["root-page.md"] },
    ],
  });

  return {
    root,
    docsDir,
    site,
    cleanup() {
      fs.rmSync(root, { recursive: true, force: true });
    },
  };
}

function render(
  markdown: string,
  filePath: string,
  site: ReturnType<typeof createDocsSite>,
  localImagePaths?: Set<string>,
): string {
  const data = localImagePaths
    ? { astro: { localImagePaths, remoteImagePaths: new Set<string>() } }
    : {};
  const result: unknown = markdownToHtml(markdown, {
    fileURL: pathToFileURL(filePath),
    hastPlugins: [themedScreenshots({ site })],
    data,
  } as never);
  return typeof result === "string" ? result : (result as { html: string }).html;
}

describe("themedScreenshots HAST plugin", () => {
  test("wraps paired local images in .sp-themed-shot with alt on primary and aria-hidden on duplicate", () => {
    const fx = makeFixture();
    try {
      const localImagePaths = new Set(["../images/paired.png"]);
      const html = render(
        "![Ontology workbench](../images/paired.png)",
        path.join(fx.docsDir, "guides", "page.md"),
        fx.site,
        localImagePaths,
      );

      assert.match(html, /<span class="sp-themed-shot">/);
      assert.match(
        html,
        /<img src="\.\.\/images\/light\/paired\.png" alt="" aria-hidden="true" class="sp-shot-light">/,
      );
      assert.match(
        html,
        /<img src="\.\.\/images\/paired\.png" alt="Ontology workbench" class="sp-shot-dark">/,
      );
      assert.equal(localImagePaths.has("../images/light/paired.png"), true);
    } finally {
      fx.cleanup();
    }
  });

  test("pairs images referenced from root docs/ without leading ../", () => {
    const fx = makeFixture();
    try {
      const localImagePaths = new Set(["images/paired.png"]);
      const html = render(
        "![Root shot](images/paired.png?v=1#top)",
        path.join(fx.docsDir, "root-page.md"),
        fx.site,
        localImagePaths,
      );
      assert.match(html, /src="images\/light\/paired\.png\?v=1#top"/);
      assert.match(html, /src="images\/paired\.png\?v=1#top"/);
      assert.equal(localImagePaths.has("images/light/paired.png"), true);
    } finally {
      fx.cleanup();
    }
  });

  test("leaves dark-only PNGs, SVGs, remote URLs, and already-light paths untouched", () => {
    const fx = makeFixture();
    try {
      const file = path.join(fx.docsDir, "guides", "page.md");
      for (const md of [
        "![Dark only](../images/dark-only.png)",
        "![Diagram](../images/diagram.svg)",
        "![Remote](https://example.org/shot.png)",
        "![Direct light](../images/light/paired.png)",
      ]) {
        const html = render(md, file, fx.site);
        assert.doesNotMatch(html, /sp-themed-shot/, `should leave ${md} unwrapped`);
        assert.doesNotMatch(html, /sp-shot-light/, `should leave ${md} unwrapped`);
      }
    } finally {
      fx.cleanup();
    }
  });

  test("keeps Markdown export mode pure without wrapper HTML or light sibling URLs", () => {
    const fx = makeFixture();
    try {
      const page = fx.site.pages.find((p) => p.id === "guides/page")!;
      const prepared = fx.site.preparePage(page);
      assert.doesNotMatch(prepared.export, /sp-themed-shot|sp-shot-light|sp-shot-dark|<span/);
      assert.doesNotMatch(prepared.export, /images\/light\//);
      assert.match(
        prepared.export,
        /!\[Paired shot\]\(https:\/\/sparkles\.kclj\.io\/docs-assets\/images\/paired\.png\)/,
      );

      const tourPage = docsSite.pages.find((p) => p.id === "visualization/ui-tour")!;
      const tourPrepared = docsSite.preparePage(tourPage);
      assert.doesNotMatch(tourPrepared.export, /sp-themed-shot|sp-shot-light|sp-shot-dark|<span/);
      assert.doesNotMatch(tourPrepared.export, /images\/light\//);
    } finally {
      fx.cleanup();
    }
  });

  test("refuses to pair assets outside PUBLIC_ASSET_DIRS and rejects symlinks escaping the boundary", () => {
    const fx = makeFixture();
    try {
      const file = path.join(fx.docsDir, "guides", "page.md");

      // Private directory outside PUBLIC_ASSET_DIRS is never paired.
      const privateHtml = render("![Private](../plans/secret.png)", file, fx.site);
      assert.doesNotMatch(privateHtml, /sp-themed-shot/);

      // Symlink in docs/images/light/ pointing outside docs/images/ throws PublicationBoundaryError.
      fs.writeFileSync(path.join(fx.docsDir, "images", "escape.png"), "dark-bytes");
      fs.symlinkSync(
        path.join(fx.docsDir, "plans", "secret.png"),
        path.join(fx.docsDir, "images", "light", "escape.png"),
      );
      assert.throws(
        () => render("![Escape](../images/escape.png)", file, fx.site),
        PublicationBoundaryError,
      );

      // Broken symlink in docs/images/light/ also fails closed.
      fs.writeFileSync(path.join(fx.docsDir, "images", "broken.png"), "dark-bytes");
      fs.symlinkSync(
        path.join(fx.docsDir, "plans", "missing.png"),
        path.join(fx.docsDir, "images", "light", "broken.png"),
      );
      assert.throws(
        () => render("![Broken](../images/broken.png)", file, fx.site),
        PublicationBoundaryError,
      );
    } finally {
      fx.cleanup();
    }
  });

  test("pairs real docs/visualization/ui-tour.md screenshots when light counterparts exist", () => {
    const tourPath = path.join(DOCS_DIR, "visualization", "ui-tour.md");
    const html = render("![Ontology editor](../images/ontology-editor.png)", tourPath, docsSite);
    const hasLight = fs.existsSync(path.join(DOCS_DIR, "images", "light", "ontology-editor.png"));
    if (hasLight) {
      assert.match(html, /class="sp-themed-shot"/);
      assert.match(html, /src="\.\.\/images\/light\/ontology-editor\.png"/);
    }
  });
});
