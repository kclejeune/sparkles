/**
 * Tests that custom Shiki language aliases in astro.config.ts highlight
 * published fenced code blocks without falling back to plaintext and survive
 * merging with Nimbus's built-in aliases.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { describe, test } from "node:test";
import { pathToFileURL } from "node:url";
import { fromMarkdown } from "mdast-util-from-markdown";
import { visit } from "unist-util-visit";
import astroConfig from "../astro.config.ts";
import { DOC_PAGES } from "../src/lib/docs-manifest.ts";
import { docsSite } from "../src/lib/docs-source.ts";

interface ShikiLanguageInfo {
  id: string;
  aliases?: string[];
}

interface ShikiHighlighter {
  codeToHtml(
    code: string,
    options: {
      lang: string;
      themes: { light: string; dark: string };
      defaultColor: false;
    },
  ): string;
  dispose(): void;
}

interface ShikiModule {
  bundledLanguagesInfo: ShikiLanguageInfo[];
  createHighlighter(options: {
    themes: string[];
    langs: string[];
    langAlias: Record<string, string>;
  }): Promise<ShikiHighlighter>;
}

interface AstroMergeModule {
  mergeConfig<T extends Record<string, unknown>>(defaults: T, overrides: Record<string, unknown>): T;
}

const websiteDir = path.resolve(import.meta.dirname, "..");

async function loadShiki(): Promise<ShikiModule> {
  const nimbusReal = fs.realpathSync(path.join(websiteDir, "node_modules/@cloudflare/nimbus-docs"));
  const req = createRequire(path.join(nimbusReal, "dist/index.js"));
  return (await import(pathToFileURL(req.resolve("shiki")).href)) as ShikiModule;
}

async function loadAstroMergeConfig(): Promise<AstroMergeModule["mergeConfig"]> {
  const astroReal = fs.realpathSync(path.join(websiteDir, "node_modules/astro"));
  const mod = (await import(pathToFileURL(path.join(astroReal, "dist/core/config/merge.js")).href)) as AstroMergeModule;
  return mod.mergeConfig;
}

describe("shiki language aliases", () => {
  test("astro.config.ts aliases trig to turtle while keeping mermaid excluded", () => {
    const syntax = astroConfig.markdown?.syntaxHighlight;
    assert.ok(syntax && typeof syntax === "object");
    assert.equal(syntax.type, "shiki");
    assert.ok(syntax.excludeLangs?.includes("mermaid"));
    assert.equal(astroConfig.markdown?.shikiConfig?.langAlias?.trig, "turtle");
  });

  test("merging Nimbus defaults preserves trig alongside built-in aliases", async () => {
    const mergeConfig = await loadAstroMergeConfig();
    const merged = mergeConfig(
      { markdown: { shikiConfig: astroConfig.markdown?.shikiConfig ?? {} } },
      {
        markdown: {
          shikiConfig: {
            langAlias: {
              curl: "bash",
              console: "bash",
              shellsession: "shellscript",
            },
          },
        },
      },
    ) as { markdown: { shikiConfig: { langAlias: Record<string, string> } } };

    assert.deepEqual(merged.markdown.shikiConfig.langAlias, {
      trig: "turtle",
      curl: "bash",
      console: "bash",
      shellsession: "shellscript",
    });
  });

  test("published trig fences highlight with Shiki token spans and no warnings", async () => {
    const shiki = await loadShiki();
    const langAlias = astroConfig.markdown?.shikiConfig?.langAlias ?? {};
    const knownLangs = new Set(
      shiki.bundledLanguagesInfo.flatMap((info) => [info.id, ...(info.aliases ?? [])]),
    );
    for (const [alias, target] of Object.entries(langAlias)) {
      assert.ok(knownLangs.has(target), `alias "${alias}" targets unknown Shiki grammar "${target}"`);
    }

    const trigBlocks: Array<{ pageId: string; code: string }> = [];
    for (const page of DOC_PAGES) {
      const prepared = docsSite.preparePage(page);
      visit(fromMarkdown(prepared.render), "code", (node) => {
        if (node.lang?.toLowerCase() === "trig") {
          trigBlocks.push({ pageId: page.id, code: node.value });
        }
      });
    }
    assert.ok(trigBlocks.length >= 3, `expected at least 3 published trig fences, found ${trigBlocks.length}`);

    const warnings: string[] = [];
    const originalWarn = console.warn;
    console.warn = (...args: unknown[]) => {
      warnings.push(args.map(String).join(" "));
    };

    const highlighter = await shiki.createHighlighter({
      themes: ["github-light", "github-dark"],
      langs: [...new Set(Object.values(langAlias))],
      langAlias,
    });
    try {
      for (const block of trigBlocks) {
        const html = highlighter.codeToHtml(block.code, {
          lang: "trig",
          themes: { light: "github-light", dark: "github-dark" },
          defaultColor: false,
        });
        const colors = new Set([...html.matchAll(/--shiki-dark:(#[0-9a-fA-F]{3,8})/g)].map((m) => m[1]));
        assert.ok(
          colors.size >= 3,
          `${block.pageId}: expected highlighted trig tokens (>=3 colors), found ${colors.size}`,
        );
      }
    } finally {
      highlighter.dispose();
      console.warn = originalWarn;
    }

    assert.deepEqual(
      warnings.filter((line) => /\[Shiki\]/.test(line)),
      [],
      `unexpected Shiki warnings: ${warnings.join("\n")}`,
    );
  });
});
