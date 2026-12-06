/**
 * A Sätteri HTML plugin that turns a ```mermaid fence into the
 * `<pre class="mermaid">` element that src/scripts/mermaid.ts renders as a
 * diagram in the browser.
 *
 * The plugin runs on the HTML of a page only. The `docs/` sources keep their
 * standard ```mermaid fences, so GitHub renders them, and the Markdown
 * versions, `llms.txt` and `llms-full.txt` carry the same fences as written.
 * The diagram source stays the element's text, which keeps the page readable
 * without JavaScript and lets the search index skip it (`data-pagefind-ignore`).
 *
 * Astro's highlighter runs before this plugin and replaces each code block it
 * highlights, so astro.config.ts excludes `mermaid` from syntax highlighting
 * and the fence reaches the plugin as `<pre><code class="language-mermaid">`.
 */
import type { HastPluginDefinition } from "@cloudflare/nimbus-docs/markdown";

type HastNode = {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
};

function classNames(node: HastNode): string[] {
  const cn = node.properties?.className;
  if (Array.isArray(cn)) return cn.map(String);
  if (typeof cn === "string") return cn.split(/\s+/).filter(Boolean);
  return [];
}

function textOf(node: HastNode): string {
  if (node.type === "text") return String(node.value ?? "");
  return (node.children ?? []).map(textOf).join("");
}

export function mermaidFence(): HastPluginDefinition {
  return {
    name: "sparkles:mermaid-fence",
    element: {
      filter: ["pre"],
      visit(node) {
        const pre = node as HastNode;
        const code = pre.children?.find((child) => child.type === "element" && child.tagName === "code");
        if (!code || !classNames(code).includes("language-mermaid")) return;
        return {
          type: "element",
          tagName: "pre",
          properties: { className: ["mermaid"], dataPagefindIgnore: "" },
          children: [{ type: "text", value: textOf(code).trimEnd() }],
        } as never;
      },
    },
  };
}
