/**
 * Tests for mobile math overflow containment: the `mathScroll()` HAST plugin
 * in src/lib/docs-markdown.ts, the `.nb-math` / `.sp-math-scroll` CSS rules in
 * src/styles/prose.css, and the `<main>` flex-shrink boundary in
 * src/layouts/DocsLayout.astro.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { math, tableScroll } from "@cloudflare/nimbus-docs/markdown";
import { markdownToHtml } from "satteri";
import { mathScroll } from "../src/lib/docs-markdown.ts";
import { DOC_PAGES } from "../src/lib/docs-manifest.ts";
import { docsSite } from "../src/lib/docs-source.ts";

async function renderMath(source: string, minChars?: number): Promise<string> {
  const result = await Promise.resolve<unknown>(
    markdownToHtml(source, {
      features: { math: true },
      hastPlugins: [math(), mathScroll(minChars ? { minChars } : {}), tableScroll()],
    } as never),
  );
  return typeof result === "string" ? result : (result as { html: string }).html;
}

const INLINE_SCROLL_OPEN =
  '<span class="sp-math-scroll" tabindex="0" role="group" aria-label="Scrollable math formula">';
const DISPLAY_SCROLL_OPEN =
  '<div class="nb-math" tabindex="0" role="group" aria-label="Scrollable math formula">';

describe("mathScroll HAST plugin", () => {
  test("wraps wide inline formulas with keyboard scroll accessibility while leaving short inline formulas untouched", async () => {
    const html = await renderMath(
      "Short $C \\sqsubseteq D$ and wide $\\text{Drug} \\sqcap \\exists \\text{affects}.\\text{ClinicalPathway} \\sqsubseteq \\text{OncologyCandidate}$.\n",
    );
    assert.match(
      html,
      /Short <math><semantics><mrow><mi>C<\/mi><mo>⊑<\/mo><mi>D<\/mi><\/mrow>/,
      "short inline math should remain raw native MathML without a scroll wrapper",
    );
    assert.ok(
      html.includes(`and wide ${INLINE_SCROLL_OPEN}<math><semantics><mrow><mtext>Drug</mtext>`),
      "wide inline math should be wrapped in a keyboard-accessible .sp-math-scroll",
    );
    assert.equal(html.match(/sp-math-scroll/g)?.length, 1);
  });

  test("wraps inline mtable formulas even when visible character count is short", async () => {
    const html = await renderMath("Inline matrix $\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}$ in prose.\n");
    assert.ok(html.includes(`${INLINE_SCROLL_OPEN}<math>`));
  });

  test("wraps inline formulas widened by explicit <mspace> widths while skipping short spaces", async () => {
    const wideEm = await renderMath("Wide space $A\\hspace{30em}B$ in prose.\n");
    assert.ok(
      wideEm.includes(`${INLINE_SCROLL_OPEN}<math>`),
      "30em <mspace> should trigger .sp-math-scroll wrapping",
    );
    assert.match(wideEm, /<mspace width="30em"><\/mspace>/);

    const widePx = await renderMath("Wide px $A\\hspace{192px}B$ in prose.\n");
    assert.ok(widePx.includes(`${INLINE_SCROLL_OPEN}<math>`), "192px <mspace> should trigger wrapping");

    const wideMu = await renderMath("Wide mu $A\\mkern 220mu B$ in prose.\n");
    assert.ok(wideMu.includes(`${INLINE_SCROLL_OPEN}<math>`), "220mu <mspace> should trigger wrapping");

    const injectMspace = (width: string) => ({
      name: "test:inject-mspace",
      element: {
        filter: ["code"],
        visit() {
          return {
            type: "element",
            tagName: "math",
            properties: {},
            children: [
              {
                type: "element",
                tagName: "mrow",
                properties: {},
                children: [
                  { type: "element", tagName: "mi", properties: {}, children: [{ type: "text", value: "A" }] },
                  { type: "element", tagName: "mspace", properties: { width }, children: [] },
                  { type: "element", tagName: "mi", properties: {}, children: [{ type: "text", value: "B" }] },
                ],
              },
            ],
          } as never;
        },
      },
    });

    for (const width of ["12rem", "20ch", "24ex", "216mu"]) {
      const result = await Promise.resolve<unknown>(
        markdownToHtml("Raw `placeholder`.\n", {
          hastPlugins: [injectMspace(width), mathScroll()],
        } as never),
      );
      const rawHtml = typeof result === "string" ? result : (result as { html: string }).html;
      assert.ok(
        rawHtml.includes(`${INLINE_SCROLL_OPEN}<math>`),
        `HAST <mspace width="${width}"> should trigger wrapping`,
      );
    }

    for (const width of ["-30em", "2ex", "4ch", "12px", "invalid", "30.em", "30 em", "1constructor"]) {
      const result = await Promise.resolve<unknown>(
        markdownToHtml("Raw `placeholder`.\n", {
          hastPlugins: [injectMspace(width), mathScroll()],
        } as never),
      );
      const rawHtml = typeof result === "string" ? result : (result as { html: string }).html;
      assert.doesNotMatch(rawHtml, /sp-math-scroll/, `HAST <mspace width="${width}"> should not trigger wrapping`);
    }

    const shortQuad = await renderMath("Short spaces $A\\quad B$ and $A\\qquad B$ stay raw.\n");
    assert.doesNotMatch(shortQuad, /sp-math-scroll/, "1em and 2em spaces should not trigger wrapping");
  });

  test("adds keyboard accessibility to display math (.nb-math) and leaves table-cell math (.nb-table-scroll) unwrapped", async () => {
    const md = [
      "$$",
      "\\mathcal{K} \\models \\alpha \\quad \\text{and} \\quad \\mathcal{K} \\subseteq \\mathcal{K}' \\implies \\mathcal{K}' \\models \\alpha",
      "$$",
      "",
      "| Construct | Formula |",
      "|---|---|",
      "| Rule | $\\text{Drug} \\sqcap \\exists \\text{affects}.\\text{ClinicalPathway} \\sqsubseteq \\text{OncologyCandidate}$ |",
      "",
    ].join("\n");
    const html = await renderMath(md);
    assert.ok(
      html.includes(`${DISPLAY_SCROLL_OPEN}<math display="block" class="tml-display"`),
      "display math .nb-math should receive tabindex, role, and aria-label",
    );
    assert.match(html, /<div class="nb-table-scroll"[^>]*><table>/);
    assert.doesNotMatch(html, /sp-math-scroll/);
  });

  test("wraps wide inline formulas inside list items and disclosures", async () => {
    const md = [
      "- **Rule:** $\\text{NonOncologyAgent} \\sqcap \\text{OncologyCandidate} \\sqsubseteq \\bot$",
      "",
      "<details>",
      "<summary>Answer</summary>",
      "",
      "Because $\\text{stat5-pathway}^{\\mathcal{I}} \\in \\text{OncogenicPathway}^{\\mathcal{I}} \\subseteq \\text{ClinicalPathway}^{\\mathcal{I}}$.",
      "",
      "</details>",
      "",
    ].join("\n");
    const html = await renderMath(md);
    assert.equal(html.split(`${INLINE_SCROLL_OPEN}<math>`).length - 1, 2);
  });

  test("wraps wide inline formulas on published math docs while keeping Markdown exports clean", async () => {
    for (const id of [
      "learn/logic-foundations",
      "learn/reasoning-and-proofs",
      "learn/vocabularies-and-ontologies",
      "reference/api-spec",
    ]) {
      const page = DOC_PAGES.find((p) => p.id === id);
      assert.ok(page, `missing page ${id} in docs manifest`);
      const prepared = docsSite.preparePage(page);
      assert.doesNotMatch(prepared.export, /sp-math-scroll/, `${id} Markdown export must stay free of wrapper HTML`);
      const html = await renderMath(prepared.render);
      assert.ok(html.includes(`${INLINE_SCROLL_OPEN}<math>`), `${id} should wrap wide inline formulas`);
    }
  });
});

describe("mobile math overflow CSS and layout invariants", () => {
  test("prose.css bounds display math (.nb-math) with centering and safe scroll containment", () => {
    const cssPath = path.resolve(import.meta.dirname, "../src/styles/prose.css");
    const css = fs.readFileSync(cssPath, "utf8");

    const displayBlock = /\.docs-content\s+:where\(\.nb-math\)\s*\{([^}]+)\}/.exec(css);
    assert.ok(displayBlock, "prose.css should style .docs-content :where(.nb-math)");
    const displayRules = displayBlock[1];
    assert.match(displayRules, /max-width:\s*100%/);
    assert.match(displayRules, /overflow-x:\s*auto/);
    assert.match(displayRules, /overflow-y:\s*hidden/);
    assert.match(displayRules, /-webkit-overflow-scrolling:\s*touch/);
    assert.match(displayRules, /padding-block:\s*0\.25rem/);

    assert.match(
      css,
      /\.docs-content\s+\.nb-math\s*>\s*math\.tml-display\s*\{[^}]*width:\s*max-content[^}]*min-width:\s*100%/,
      "display math should size to max-content with min-width 100% so wide blocks scroll from left edge 0",
    );
    assert.match(
      css,
      /\.docs-content\s+\.nb-math\s*>\s*math\.tml-display:not\(:has\(\.tml-eqn,\s*\.tml-tageqn\)\)\s*>\s*semantics\s*\{[^}]*width:\s*fit-content[^}]*margin-inline:\s*auto/,
      "unnumbered display math should center short equations across engines without shrinking numbered equations",
    );
  });

  test("prose.css bounds wide inline math (.sp-math-scroll) with baseline alignment and focus-visible rings", () => {
    const cssPath = path.resolve(import.meta.dirname, "../src/styles/prose.css");
    const css = fs.readFileSync(cssPath, "utf8");

    const inlineBlock = /\.docs-content\s+:where\(\.sp-math-scroll\)\s*\{([^}]+)\}/.exec(css);
    assert.ok(inlineBlock, "prose.css should style .docs-content :where(.sp-math-scroll)");
    const inlineRules = inlineBlock[1];
    assert.match(inlineRules, /display:\s*inline-flex/);
    assert.match(inlineRules, /align-items:\s*baseline/);
    assert.match(inlineRules, /max-width:\s*100%/);
    assert.match(inlineRules, /overflow-x:\s*auto/);
    assert.match(inlineRules, /overflow-y:\s*hidden/);
    assert.match(inlineRules, /-webkit-overflow-scrolling:\s*touch/);
    assert.match(inlineRules, /vertical-align:\s*baseline/);
    assert.match(inlineRules, /padding-block:\s*0\.375rem/);
    assert.match(inlineRules, /margin-block:\s*-0\.375rem/);

    assert.match(
      css,
      /\.docs-content\s+:where\(\.sp-math-scroll\s*>\s*math\)\s*\{[^}]*flex-shrink:\s*0/,
      "wrapped inline math must not shrink inside its flex scroll container",
    );

    const focusBlock = /\.docs-content\s+:where\(\.nb-math,\s*\.sp-math-scroll\):focus-visible\s*\{([^}]+)\}/.exec(css);
    assert.ok(focusBlock, "prose.css should define a :focus-visible ring for .nb-math and .sp-math-scroll");
    assert.match(focusBlock[1], /outline:\s*2px\s+solid\s+var\(--nb-ring\)/);
    assert.match(focusBlock[1], /outline-offset:\s*2px/);
  });

  test("DocsLayout.astro keeps min-w-0 on the docs main flex column", () => {
    const layoutPath = path.resolve(import.meta.dirname, "../src/layouts/DocsLayout.astro");
    const layout = fs.readFileSync(layoutPath, "utf8");
    assert.match(layout, /<main\s+id="main-content"[^>]*class="[^"]*\bmin-w-0\b[^"]*"/);
  });

  test("astro.config.ts registers mathScroll() after math()", () => {
    const configPath = path.resolve(import.meta.dirname, "../astro.config.ts");
    const config = fs.readFileSync(configPath, "utf8");
    const match = /hastPlugins:\s*\[([^\]]+)\]/.exec(config);
    assert.ok(match, "astro.config.ts should declare hastPlugins");
    const mathIdx = match[1].indexOf("math()");
    const mathScrollIdx = match[1].indexOf("mathScroll()");
    assert.ok(mathIdx >= 0 && mathScrollIdx > mathIdx, "mathScroll() must run after math()");
  });
});
