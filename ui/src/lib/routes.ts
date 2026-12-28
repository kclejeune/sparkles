// Every address of the pages whose tabs are routes or parameters (ROADMAP item 633): the
// Admin pages, Similar's Search and Map, the Browse reader and the Workbench editors. The
// rail, the palette, in-app links and the tests build these addresses here, so moving a
// page or splitting a merged one changes this module rather than its callers.

import { base } from '$lib/base';

export type Params = Record<string, string | null | undefined>;

const q = (params: Params) => {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v) p.set(k, v);
  const s = p.toString();
  return s ? `?${s}` : '';
};

/** The Workbench's editors. */
export type Editor = 'ontology' | 'thesaurus' | 'shapes';

/**
 * The Ontology editor's tabs: the tree (no `tab`), DL Query, the header, the history, the
 * discussions, bulk edits, pattern generation and the imports.
 * The tree's entity kind is `kind` (no `kind`: classes).
 */
export const ONTOLOGY_TABS = [
  'tree',
  'axioms',
  'dlquery',
  'header',
  'history',
  'discussions',
  'bulk',
  'patterns',
  'imports',
] as const;
export type OntologyTab = (typeof ONTOLOGY_TABS)[number];
/** The Thesaurus editor's tabs: the tree (no `tab`), the history and the validation report. */
export const THESAURUS_TABS = ['tree', 'history', 'validation'] as const;
export type ThesaurusTab = (typeof THESAURUS_TABS)[number];

/** The reader's page of `iri` in `ds`, or the dataset's landing page without one. */
export function browsePath(b: string, ds: string, params: Params = {}): string {
  return `${b}/browse${q({ ds, ...params })}`;
}

/** An editor of the Workbench, on the tab `params.tab` (the tree when absent). */
export function workbenchPath(b: string, editor: Editor, ds: string, params: Params = {}): string {
  const { tab, ...rest } = params;
  return `${b}/workbench/${editor}${q({ ds, tab: tab === 'tree' ? null : tab, ...rest })}`;
}

/** The editor of an entity with these kinds: the thesaurus for SKOS, the ontology otherwise. */
export function editorOf(kinds: readonly string[]): Editor {
  return kinds.some((k) => k === 'concept' || k === 'conceptScheme' || k === 'collection')
    ? 'thesaurus'
    : 'ontology';
}

/**
 * A version as a path segment. A browser resolves `.` and `..` away even when they are
 * escaped, so they get a `~`, which no version contains.
 */
const segment = (version: string) =>
  version === '.' || version === '..' ? `~${version}` : encodeURIComponent(version);
/** The version that a segment of {@link routes.sourceVersion} names. */
export const versionOfSegment = (value: string) => value.replace(/^~/, '');

export const routes = {
  /** The app's base path, such as `/ui`. */
  get base() {
    return base;
  },
  adminServer: () => `${base}/admin/server`,
  adminBackups: (params: Params = {}) => `${base}/admin/backups${q(params)}`,
  /** The resource catalog, on `view` of its resources, datasets or tasks. */
  sources: (params: Params = {}) => `${base}/sources${q(params)}`,
  source: (id: string) => `${base}/sources/${encodeURIComponent(id)}`,
  sourceVersion: (id: string, version: string) =>
    `${base}/sources/${encodeURIComponent(id)}/versions/${segment(version)}`,
  /** A dataset's own page, such as its Sources tab. */
  dataset: (name: string, params: Params = {}) =>
    `${base}/datasets/${encodeURIComponent(name)}${q(params)}`,
  adminTokens: () => `${base}/admin/tokens`,
  /** The caller's watches on entities. */
  watches: (params: Params = {}) => `${base}/watches${q(params)}`,
  /** Similar's Search page. */
  similar: (ds: string | null, params: Params = {}) => `${base}/similar${q({ ds, ...params })}`,
  /** Similar's Map page: the embedding map of a vector index. */
  similarMap: (ds: string | null, params: Params = {}) =>
    `${base}/similar/map${q({ ds, ...params })}`,
  /** The GraphQL page: the playground, or `tab` of `schema` and `config`. */
  graphql: (ds: string, params: Params = {}) => `${base}/graphql${q({ ds, ...params })}`,
  /** The Browse reader. */
  browse: (ds: string, params: Params = {}) => browsePath(base, ds, params),
  /** The Workbench's Ontology editor. */
  ontology: (ds: string, params: Params = {}) => workbenchPath(base, 'ontology', ds, params),
  /** The Workbench's Thesaurus editor. */
  thesaurus: (ds: string, params: Params = {}) => workbenchPath(base, 'thesaurus', ds, params),
  shapes: (ds: string, params: Params = {}) => workbenchPath(base, 'shapes', ds, params),
  changeRequests: (ds: string, params: Params = {}) =>
    `${base}/workbench/change-requests${q({ ds, ...params })}`,
  /** The stored mappings of a dataset; `name` opens one and `new` starts one. */
  mappings: (ds: string, params: Params = {}) =>
    `${base}/workbench/mappings${q({ ds, ...params })}`,
  workbench: (editor: Editor, ds: string, params: Params = {}) =>
    workbenchPath(base, editor, ds, params),
};
