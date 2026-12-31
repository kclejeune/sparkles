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

describe("mathScroll HAST plugin", () => {
  test("wraps wide inline formulas while leaving short inline formulas untouched", async () => {
    const html = await renderMath(
      "Short $C \\sqsubseteq D$ and wide $\\text{Drug} \\sqcap \\exists \\text{affects}.\\text{ClinicalPathway} \\sqsubseteq \\text{OncologyCandidate}$.\n",
    );
    assert.match(
      html,
      /Short <math><semantics><mrow><mi>C<\/mi><mo>⊑<\/mo><mi>D<\/mi><\/mrow>/,
      "short inline math should remain raw native MathML without a scroll wrapper",
    );
    assert.match(
      html,
      /and wide <span class="sp-math-scroll"><math><semantics><mrow><mtext>Drug<\/mtext>/,
      "wide inline math should be wrapped in .sp-math-scroll",
    );
    assert.equal(html.match(/sp-math-scroll/g)?.length, 1);
  });

  test("wraps inline mtable formulas even when visible character count is short", async () => {
    const html = await renderMath("Inline matrix $\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}$ in prose.\n");
    assert.match(html, /<span class="sp-math-scroll"><math>/);
  });

  test("leaves display math (.nb-math) and table-cell math (.nb-table-scroll) unwrapped", async () => {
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
    assert.match(html, /<div class="nb-math"><math display="block" class="tml-display"/);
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
    assert.equal(html.match(/<span class="sp-math-scroll"><math>/g)?.length, 2);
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
      assert.match(html, /<span class="sp-math-scroll"><math>/, `${id} should wrap wide inline formulas`);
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

  test("prose.css bounds wide inline math (.sp-math-scroll) without clipping or baseline shift", () => {
    const cssPath = path.resolve(import.meta.dirname, "../src/styles/prose.css");
    const css = fs.readFileSync(cssPath, "utf8");

    const inlineBlock = /\.docs-content\s+:where\(\.sp-math-scroll\)\s*\{([^}]+)\}/.exec(css);
    assert.ok(inlineBlock, "prose.css should style .docs-content :where(.sp-math-scroll)");
    const inlineRules = inlineBlock[1];
    assert.match(inlineRules, /display:\s*inline-flex/);
    assert.match(inlineRules, /max-width:\s*100%/);
    assert.match(inlineRules, /overflow-x:\s*auto/);
    assert.match(inlineRules, /overflow-y:\s*hidden/);
    assert.match(inlineRules, /-webkit-overflow-scrolling:\s*touch/);
    assert.match(inlineRules, /vertical-align:\s*text-bottom/);
    assert.match(inlineRules, /padding-block:\s*0\.375rem/);
    assert.match(inlineRules, /margin-block:\s*-0\.375rem/);

    assert.match(
      css,
      /\.docs-content\s+:where\(\.sp-math-scroll\s*>\s*math\)\s*\{[^}]*flex-shrink:\s*0/,
      "wrapped inline math must not shrink inside its flex scroll container",
    );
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
