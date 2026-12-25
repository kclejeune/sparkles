/**
 * Tests of the themedScreenshots() Sätteri HAST plugin, paired light/dark asset
 * boundary checks, Astro Sätteri image registration, dev-watcher reload, and
 * client DOM helpers.
 */
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { describe, test } from "node:test";
import { markdownToHtml } from "satteri";
import { docsLoader } from "../src/lib/docs-loader.ts";
import { themedScreenshots } from "../src/lib/docs-markdown.ts";
import { createDocsSite, DOCS_DIR, docsSite, PublicationBoundaryError } from "../src/lib/docs-source.ts";
import {
  activeThemedImage,
  themedImageAlt,
  type ThemedElementLike,
} from "../src/lib/themed-shot-client.ts";

function makeFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "sparkles-themed-shots-"));
  const docsDir = path.join(root, "docs");
  fs.mkdirSync(path.join(docsDir, "images", "light"), { recursive: true });
  fs.mkdirSync(path.join(docsDir, "images", "sub", "light"), { recursive: true });
  fs.mkdirSync(path.join(docsDir, "guides"), { recursive: true });
  fs.mkdirSync(path.join(docsDir, "plans", "light"), { recursive: true });

  fs.writeFileSync(path.join(docsDir, "images", "paired.png"), "dark-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "light", "paired.png"), "light-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "dark-only.png"), "dark-only-bytes");
  fs.writeFileSync(path.join(docsDir, "images", "diagram.svg"), "<svg/>");
  fs.writeFileSync(path.join(docsDir, "images", "light", "diagram.svg"), "<svg/>");
  fs.writeFileSync(path.join(docsDir, "images", "sub", "target.png"), "sub-dark");
  fs.writeFileSync(path.join(docsDir, "images", "sub", "light", "target.png"), "sub-light");
  fs.writeFileSync(path.join(docsDir, "images", "light", "alias.png"), "decoy-light");
  fs.symlinkSync(
    path.join(docsDir, "images", "sub", "target.png"),
    path.join(docsDir, "images", "alias.png"),
  );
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

async function loadAstroSatteri() {
  const websiteDir = path.resolve(import.meta.dirname, "..");
  const realNimbus = fs.realpathSync(
    path.join(websiteDir, "node_modules/@cloudflare/nimbus-docs/dist/index.js"),
  );
  const req = createRequire(realNimbus);
  const modPath = req.resolve("@astrojs/markdown-satteri");
  return (await import(pathToFileURL(modPath).href)) as {
    createSatteriMarkdownProcessor: (opts: Record<string, unknown>) => Promise<{
      render: (
        content: string,
        opts: { fileURL: URL },
      ) => Promise<{ code: string; metadata: { localImagePaths: string[] } }>;
    }>;
  };
}

async function loadAstroImageImportResolver() {
  const websiteDir = path.resolve(import.meta.dirname, "..");
  const modPath = path.join(websiteDir, "node_modules/astro/dist/assets/utils/resolveImports.js");
  return (await import(pathToFileURL(modPath).href)) as {
    imageSrcToImportId: (imageSrc: string, filePath: string) => string | undefined;
  };
}

describe("themedScreenshots HAST plugin", () => {
  test("wraps paired local images with one accessible role=img label for both themes", () => {
    const fx = makeFixture();
    try {
      const localImagePaths = new Set(["../images/paired.png"]);
      const html = render(
        "![Ontology workbench](../images/paired.png)",
        path.join(fx.docsDir, "guides", "page.md"),
        fx.site,
        localImagePaths,
      );

      assert.match(
        html,
        /<span class="sp-themed-shot" role="img" aria-label="Ontology workbench">/,
      );
      assert.match(
        html,
        /<img src="\.\.\/images\/light\/paired\.png" alt="" aria-hidden="true" class="sp-shot-light">/,
      );
      assert.match(
        html,
        /<img src="\.\.\/images\/paired\.png" alt="" aria-hidden="true" class="sp-shot-dark">/,
      );
      assert.equal(localImagePaths.has("../images/light/paired.png"), true);

      // Decorative image with empty alt omits role="img" and aria-label.
      const emptyAltHtml = render(
        "![](../images/paired.png)",
        path.join(fx.docsDir, "guides", "page.md"),
        fx.site,
      );
      assert.match(emptyAltHtml, /<span class="sp-themed-shot">/);
      assert.doesNotMatch(emptyAltHtml, /role="img"|aria-label=/);
    } finally {
      fx.cleanup();
    }
  });

  test("derives emitted light URL from the validated canonical file when the primary is a symlink", () => {
    const fx = makeFixture();
    try {
      const localImagePaths = new Set(["../images/alias.png"]);
      const html = render(
        "![Aliased screenshot](../images/alias.png)",
        path.join(fx.docsDir, "guides", "page.md"),
        fx.site,
        localImagePaths,
      );

      // Must emit ../images/sub/light/target.png and ../images/sub/target.png
      // (the validated canonical assets), never ../images/light/alias.png.
      assert.match(html, /src="\.\.\/images\/sub\/light\/target\.png"/);
      assert.match(html, /src="\.\.\/images\/sub\/target\.png"/);
      assert.doesNotMatch(html, /images\/light\/alias\.png/);
      assert.equal(localImagePaths.has("../images/sub/light/target.png"), true);
      assert.equal(localImagePaths.has("../images/sub/target.png"), true);
    } finally {
      fx.cleanup();
    }
  });

  test("registers canonical dark and light paths through Astro Sätteri and asset import resolution for suffixed links", async () => {
    const fx = makeFixture();
    try {
      const { createSatteriMarkdownProcessor } = await loadAstroSatteri();
      const { imageSrcToImportId } = await loadAstroImageImportResolver();
      const processor = await createSatteriMarkdownProcessor({
        syntaxHighlight: false,
        hastPlugins: [themedScreenshots({ site: fx.site })],
      });

      const rootFile = path.join(fx.docsDir, "root-page.md");
      const rendered = await processor.render(
        "![Root shot](images/paired.png?v=1#top)",
        { fileURL: pathToFileURL(rootFile) },
      );

      assert.deepEqual(
        [...rendered.metadata.localImagePaths].sort(),
        ["images/light/paired.png", "images/paired.png"],
        "both dark and light paths should be normalized without query/fragment suffixes",
      );
      assert.doesNotMatch(
        rendered.code,
        /\ssrc="images\//,
        "Astro's image-marker plugin should mark both dark and light <img> elements with __ASTRO_IMAGE_",
      );
      const markers = [...rendered.code.matchAll(/__ASTRO_IMAGE_="([^"]+)"/g)].map((m) =>
        JSON.parse(m[1]!.replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&")) as {
          src: string;
        },
      );
      assert.deepEqual(
        markers.map((m) => m.src),
        ["images/light/paired.png", "images/paired.png"],
      );
      for (const { src } of markers) {
        const importId = imageSrcToImportId(src, "docs/root-page.md");
        assert.ok(
          importId && importId.startsWith(`${src}?`),
          `Astro imageSrcToImportId should accept normalized path ${src}`,
        );
      }
    } finally {
      fx.cleanup();
    }
  });

  test("leaves dark-only PNGs, SVGs (even with matching light/ SVGs), remote URLs, and light/ paths untouched", () => {
    const fx = makeFixture();
    try {
      const file = path.join(fx.docsDir, "guides", "page.md");
      assert.equal(
        fx.site.lightCounterpart(path.join(fx.docsDir, "images", "diagram.svg")),
        undefined,
        "non-PNG assets must never pair even when a matching file exists under light/",
      );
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

      // A .png symlink in docs/images/light/ resolving to a non-.png asset (e.g. SVG) is rejected.
      fs.writeFileSync(path.join(fx.docsDir, "images", "sneaky.png"), "dark-bytes");
      fs.symlinkSync(
        path.join(fx.docsDir, "images", "diagram.svg"),
        path.join(fx.docsDir, "images", "light", "sneaky.png"),
      );
      assert.throws(
        () => render("![Sneaky](../images/sneaky.png)", file, fx.site),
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
      assert.match(html, /class="sp-themed-shot" role="img" aria-label="Ontology editor"/);
      assert.match(html, /src="\.\.\/images\/light\/ontology-editor\.png"/);
    }
  });
});

describe("themed-shot client DOM helpers", () => {
  function fakeNode(
    tagName: string,
    opts: {
      classes?: string[];
      attrs?: Record<string, string>;
      alt?: string;
      children?: ThemedElementLike[];
    } = {},
  ): ThemedElementLike {
    const classes = new Set(opts.classes ?? []);
    const attrs = opts.attrs ?? {};
    const children = opts.children ?? [];

    const matchesSelector = (node: ThemedElementLike, selector: string): boolean => {
      const m = /^([a-z]*)((?:\.[a-z0-9_-]+)*)$/i.exec(selector.trim());
      if (!m) return false;
      const [, tag, clsStr] = m;
      if (tag && node.tagName.toUpperCase() !== tag.toUpperCase()) return false;
      const required = clsStr ? clsStr.slice(1).split(".") : [];
      const nodeClasses = (node.getAttribute("class") ?? "").split(/\s+/).filter(Boolean);
      return required.every((c) => nodeClasses.includes(c));
    };

    const walk = (nodes: ThemedElementLike[], selector: string): ThemedElementLike[] => {
      const out: ThemedElementLike[] = [];
      for (const child of nodes) {
        if (matchesSelector(child, selector)) out.push(child);
        out.push(...child.querySelectorAll(selector));
      }
      return out;
    };

    const node: ThemedElementLike = {
      tagName,
      ...(opts.alt !== undefined ? { alt: opts.alt } : {}),
      matches: (selector) => matchesSelector(node, selector),
      getAttribute: (name) => {
        if (name === "class") return [...classes].join(" ") || null;
        return name in attrs ? attrs[name]! : null;
      },
      querySelector: <T = ThemedElementLike>(selector: string) =>
        (walk(children, selector)[0] as T | undefined) ?? null,
      querySelectorAll: <T = ThemedElementLike>(selector: string) =>
        walk(children, selector) as unknown as Iterable<T>,
    };
    return node;
  }

  test("preserves captions and accessible alt text for standalone bare <img> elements", () => {
    const bareImg = fakeNode("IMG", { alt: "Query editor running SPARQL with RDFS reasoning" });
    assert.equal(themedImageAlt(bareImg), "Query editor running SPARQL with RDFS reasoning");
    assert.equal(activeThemedImage(bareImg, false), bareImg);
    assert.equal(activeThemedImage(bareImg, true), bareImg);

    const picture = fakeNode("PICTURE", { children: [bareImg] });
    assert.equal(themedImageAlt(picture), "Query editor running SPARQL with RDFS reasoning");
    assert.equal(activeThemedImage(picture, false), bareImg);
  });

  test("reads aria-label and selects light/dark variant for .sp-themed-shot wrappers and card buttons", () => {
    const lightImg = fakeNode("IMG", {
      classes: ["sp-shot-light"],
      alt: "",
      attrs: { "aria-hidden": "true" },
    });
    const darkImg = fakeNode("IMG", {
      classes: ["sp-shot-dark"],
      alt: "",
      attrs: { "aria-hidden": "true" },
    });
    const wrapper = fakeNode("SPAN", {
      classes: ["sp-themed-shot"],
      attrs: { role: "img", "aria-label": "Ontology workbench frame" },
      children: [lightImg, darkImg],
    });
    const button = fakeNode("BUTTON", { children: [wrapper] });

    assert.equal(themedImageAlt(wrapper), "Ontology workbench frame");
    assert.equal(themedImageAlt(button), "Ontology workbench frame");
    assert.equal(activeThemedImage(button, false), lightImg);
    assert.equal(activeThemedImage(button, true), darkImg);
  });
});

describe("docsLoader light-image dev watcher", () => {
  test("reloads referencing pages when a paired light screenshot is added, changed, or unlinked", async () => {
    const fx = makeFixture();
    try {
      const watched: string[] = [];
      const watcher = Object.assign(new EventEmitter(), {
        add(target: string) {
          watched.push(target);
        },
      });
      const entries = new Map<string, { digest?: string; filePath?: string; assetImports?: string[] }>();
      const renderCalls: string[] = [];

      const loader = docsLoader(fx.site);
      await loader.load({
        config: { root: pathToFileURL(fx.root) },
        store: {
          get: (id: string) => entries.get(id),
          set: (entry: { id: string; digest?: string; filePath?: string; assetImports?: string[] }) => {
            entries.set(entry.id, entry);
          },
          delete: (id: string) => entries.delete(id),
          keys: () => entries.keys(),
          addAssetImports: () => {},
        },
        parseData: async ({ data }: { data: Record<string, unknown> }) => data,
        generateDigest: (s: string) => s,
        entryTypes: new Map([
          [
            ".md",
            {
              getEntryInfo: ({ contents }: { contents: string }) => ({ body: contents, data: {} }),
              getRenderFunction: async () => async ({ id }: { id: string }) => {
                renderCalls.push(id);
                return { html: `<p>${id}</p>`, metadata: { imagePaths: [] } };
              },
            },
          ],
        ]),
        watcher,
        logger: { info() {}, error(msg: string) { throw new Error(msg); } },
      } as never);

      const lightDir = path.join(fs.realpathSync(fx.docsDir), "images", "light");
      assert.ok(watched.includes(lightDir), "watcher should watch docs/images/light/");

      const initialDigest = entries.get("guides/page")?.digest;
      assert.deepEqual(renderCalls, ["guides/page", "root-page"]);

      const emitAndAwait = async (event: string, targetPath: string) => {
        const listeners = watcher.listeners(event) as Array<(value: string) => unknown>;
        assert.ok(listeners.length > 0, `expected listener registered for ${event}`);
        const results = listeners.map((fn) => fn(targetPath));
        assert.ok(
          results.some((r) => r instanceof Promise),
          `watcher ${event} listener should return an awaitable Promise`,
        );
        await Promise.all(results);
      };

      const addedLight = path.join(lightDir, "dark-only.png");
      fs.writeFileSync(addedLight, "new-light-bytes");
      await emitAndAwait("add", addedLight);

      assert.deepEqual(renderCalls, ["guides/page", "root-page", "guides/page"]);
      const afterAddDigest = entries.get("guides/page")?.digest;
      assert.notEqual(afterAddDigest, initialDigest, "adding a light image should change page digest");

      fs.writeFileSync(addedLight, "updated-light-bytes");
      await emitAndAwait("change", addedLight);
      assert.deepEqual(renderCalls, ["guides/page", "root-page", "guides/page", "guides/page"]);

      fs.unlinkSync(addedLight);
      await emitAndAwait("unlink", addedLight);
      assert.deepEqual(renderCalls, [
        "guides/page",
        "root-page",
        "guides/page",
        "guides/page",
        "guides/page",
      ]);
      assert.equal(
        entries.get("guides/page")?.digest,
        initialDigest,
        "unlinking the light image should restore the original digest",
      );
    } finally {
      fx.cleanup();
    }
  });
});
