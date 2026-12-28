/**
 * Tests of the ```mermaid fence plugin in src/lib/mermaid-fence.ts, run
 * through Sätteri, the Markdown processor Nimbus builds pages with.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { markdownToHtml } from "satteri";
import { DOC_PAGES } from "../src/lib/docs-manifest.ts";
import { docsSite } from "../src/lib/docs-source.ts";
import { mermaidFence } from "../src/lib/mermaid-fence.ts";

const render = (source: string): string => {
  const result: unknown = markdownToHtml(source, { hastPlugins: [mermaidFence()] });
  return typeof result === "string" ? result : (result as { html: string }).html;
};

describe("mermaid fences", () => {
  test("a ```mermaid fence renders as the diagram element, not a code block", () => {
    const html = render('# Page\n\n```mermaid\nflowchart TB\n  A["Query (SPARQL)"] --> B\n```\n');
    assert.match(html, /<pre class="mermaid" data-pagefind-ignore="">flowchart TB\n {2}A\["Query \(SPARQL\)"\] --&gt; B<\/pre>/);
    assert.doesNotMatch(html, /language-mermaid/);
    assert.doesNotMatch(html, /<code/);
  });

  test("other fences stay code blocks", () => {
    const html = render("```rust\nfn main() {}\n```\n\n```text\nmermaid\n```\n");
    assert.match(html, /<pre><code class="language-rust">/);
    assert.match(html, /<pre><code class="language-text">mermaid/);
    assert.doesNotMatch(html, /class="mermaid"/);
  });

  test("diagram source keeps characters Mermaid needs, escaped for HTML", () => {
    const html = render('```mermaid\nsequenceDiagram\n  A->>B: x < y & "z"\n```\n');
    assert.match(html, /A-&gt;&gt;B: x &lt; y &amp; "z"<\/pre>/);
  });
});


test("the accessible summary and original source are present before any script runs", () => {
  const html = render('```mermaid\nsequenceDiagram\n    participant R as Replica\n```\n');
  assert.match(html, /<figcaption class="mermaid-caption">A read can wait for the replica/);
  assert.match(html, /<pre class="mermaid"[^>]*>sequenceDiagram\n    participant R as Replica<\/pre>/);
});

test("every published mermaid diagram has a no-script accessible summary and preserved source", () => {
  let diagramCount = 0;
  for (const page of DOC_PAGES) {
    const prepared = docsSite.preparePage(page);
    const fences = prepared.render.match(/```mermaid\b/g);
    if (!fences) continue;
    const html = render(prepared.render);
    const figures = html.match(/<figure><figcaption class="mermaid-caption">[^<]+<\/figcaption><pre class="mermaid" data-pagefind-ignore="">/g) ?? [];
    assert.equal(figures.length, fences.length, `${page.id} has mermaid fences missing accessible captions`);
    diagramCount += fences.length;
  }
  assert.ok(diagramCount >= 10, `expected published mermaid diagrams, found ${diagramCount}`);
});

test("mobile mermaid dialog stylesheet avoids shrinking expanded SVGs and enables pan scrolling", () => {
  const cssPath = path.resolve(import.meta.dirname, "../src/styles/mermaid.css");
  const css = fs.readFileSync(cssPath, "utf8");
  const mobileBlock = /@media\s*\(max-width:\s*47\.999rem\)\s*\{[\s\S]*?\.mermaid-dialog-body\s+pre\.mermaid\[data-processed\]\s+svg\s*\{([^}]+)\}/.exec(
    css,
  );
  assert.ok(mobileBlock, "mermaid.css should define mobile expanded-SVG rules under @media (max-width: 47.999rem)");
  const svgRule = mobileBlock[1];
  assert.match(svgRule, /width:\s*max\(100%,\s*var\(--mermaid-intrinsic-width/);
  assert.match(svgRule, /max-width:\s*none/);
  assert.match(svgRule, /max-height:\s*none/);
  assert.match(
    css,
    /@media\s*\(max-width:\s*47\.999rem\)[\s\S]*?\.mermaid-dialog-body\s+pre\.mermaid\[data-processed\]\s*\{[^}]*padding:\s*0\.75rem/,
    "mobile dialog should tighten Mermaid padding instead of keeping 3rem desktop padding",
  );
  assert.match(
    css,
    /@media\s*\(max-width:\s*47\.999rem\)[\s\S]*?\.mermaid-dialog-body\s+pre\.mermaid\[data-processed\]\s*\{[^}]*overflow-x:\s*auto/,
    "mobile dialog should enable horizontal scrolling for wide expanded diagrams",
  );
});
