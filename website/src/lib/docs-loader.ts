/**
 * The docs collection's loader: Astro's `glob()` over the repository's `docs/`
 * folder, limited to the public pages that src/lib/docs-source.ts names.
 *
 * The Markdown files stay plain GitHub Markdown. Each one carries a
 * `description` in its frontmatter and its title as the leading `# Heading`,
 * which this loader reads into the entry's `title` when the frontmatter has
 * none. The body handed on to Nimbus, which writes each page's Markdown version
 * and `llms-full.txt` from it, has its links rewritten to site routes and its
 * leading heading removed, matching the HTML.
 */
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { Loader, LoaderContext } from "astro/loaders";
import { glob } from "astro/loaders";
import { titleFromFile } from "@cloudflare/nimbus-docs/content";
import { DOCS_BASE, DOCS_PATTERN, docEntryId, prepareDocSource } from "./docs-source";

type DataStore = LoaderContext["store"];
type StoreEntry = Parameters<DataStore["set"]>[0];

export function docsLoader(): Loader {
  const inner = glob({
    base: DOCS_BASE,
    pattern: DOCS_PATTERN,
    generateId: ({ entry }) => docEntryId(entry),
  });
  return {
    name: "sparkles-docs",
    load(context) {
      const root = fileURLToPath(context.config.root);
      const absolute = (filePath: string) => path.resolve(root, filePath);
      const store = new Proxy(context.store, {
        get(target, key, receiver) {
          if (key === "set") {
            return (entry: StoreEntry) =>
              target.set(
                entry.body !== undefined && entry.filePath
                  ? { ...entry, body: prepareDocSource(entry.body, absolute(entry.filePath)) }
                  : entry,
              );
          }
          const value = Reflect.get(target, key, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        },
      });
      const parseData: LoaderContext["parseData"] = (props) =>
        context.parseData({
          ...props,
          data:
            props.data.title === undefined && props.filePath
              ? { ...props.data, title: titleFromFile(absolute(props.filePath), props.id) }
              : props.data,
        });
      return inner.load({ ...context, store, parseData });
    },
  };
}
