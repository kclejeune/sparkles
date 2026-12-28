// Stored mappings (docs/API.md "Stored mappings", F19 §8): the requests of the
// Mappings page and what it derives from their answers, such as the files a run needs, the
// text of a preview and the runs a branch's commits record.

import {
  ApiError,
  commits,
  json,
  request,
  type Commit,
  type DiffQuad,
  type GuardReport,
  type Task,
} from './api';
import { fmtInt } from './format';
import { commitMessageHeader } from './ontology';
import { revisionTag, servingRevision, type Revision } from './reviewed-revision';

export type MappingKind = 'rml' | 'yarrrml' | 'csvw' | 'template';

/** The kinds in the order the page offers them, with the media type a save sends. */
export const KINDS: Record<
  MappingKind,
  { label: string; media: string; syntax: 'turtle' | 'yaml'; starter: string }
> = {
  rml: {
    label: 'R2RML or RML (Turtle)',
    media: 'text/turtle',
    syntax: 'turtle',
    starter: `@prefix rr: <http://www.w3.org/ns/r2rml#> .
@prefix rml: <http://semweb.mmlab.be/ns/rml#> .
@prefix ql: <http://semweb.mmlab.be/ns/ql#> .
@prefix ex: <http://example.org/> .

<#People> a rr:TriplesMap ;
  rml:logicalSource [ rml:source "people.csv" ; rml:referenceFormulation ql:CSV ] ;
  rr:subjectMap [ rr:template "http://example.org/person/{id}" ; rr:class ex:Person ] ;
  rr:predicateObjectMap [ rr:predicate ex:name ; rr:objectMap [ rml:reference "name" ] ] .
`,
  },
  yarrrml: {
    label: 'YARRRML (YAML)',
    media: 'application/yaml',
    syntax: 'yaml',
    starter: `prefixes:
  ex: http://example.org/
mappings:
  person:
    sources:
      - ['people.csv~csv']
    s: ex:person/$(id)
    po:
      - [a, ex:Person]
      - [ex:name, $(name)]
`,
  },
  csvw: {
    label: 'CSVW metadata (JSON)',
    media: 'application/csvm+json',
    syntax: 'yaml',
    starter: `{
  "@context": "http://www.w3.org/ns/csvw",
  "url": "people.csv",
  "tableSchema": {
    "aboutUrl": "http://example.org/person/{id}",
    "columns": [
      { "name": "id", "suppressOutput": true },
      { "name": "name", "propertyUrl": "http://example.org/name" }
    ]
  }
}
`,
  },
  template: {
    label: 'CONSTRUCT template (SPARQL)',
    media: 'application/sparql-query',
    syntax: 'turtle',
    starter: `PREFIX ex: <http://example.org/>
CONSTRUCT { ?person a ex:Person ; ex:name ?name }
WHERE { BIND(IRI(CONCAT("http://example.org/person/", ?id)) AS ?person) }
`,
  },
};

export const KIND_NAMES = Object.keys(KINDS) as MappingKind[];

export const kindLabel = (kind: string) => KINDS[kind as MappingKind]?.label ?? kind;

export type MappingVersion = {
  version: number;
  parent?: number;
  created: string;
  author?: string;
  message?: string;
  datasetCommit?: number;
  digest: string;
};

/** What the server's check found in a mapping. */
export type MappingSummary = {
  kind: string;
  vocabulary?: string;
  triplesMaps: number;
  files: string[];
  connections: string[];
  /** The graphs the graph maps name; null when a template graph map computes them. */
  graphs: string[] | null;
  warnings: string[];
};

export type LastRun = {
  time: string;
  version: number;
  mode: 'add' | 'replace';
  commit?: number | null;
  quads: number;
  rows: number;
  author?: string;
  warnings?: string[];
};

export type StoredMapping = {
  name: string;
  kind: MappingKind;
  description?: string;
  /** Left out of a listing. */
  text?: string;
  version: MappingVersion;
  summary?: MappingSummary;
  lastRun?: LastRun;
};

export type MappingList = { mappings: StoredMapping[]; warning?: string };

const enc = encodeURIComponent;
const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

/** Whether the server takes `name` for a mapping: letters, digits, `_` and `-`, at most 64. */
export const validMappingName = (name: string) => NAME_RE.test(name);

const byName = (a: StoredMapping, b: StoredMapping) => a.name.localeCompare(b.name);

/** The dataset's mappings by name. Every branch of a dataset shares them. */
export async function listMappings(ds: string, signal?: AbortSignal): Promise<MappingList> {
  const body = await json<MappingList>(`/api/v1/datasets/${enc(ds)}/mappings`, {
    signal,
    cache: 'no-store',
  });
  return { mappings: (body?.mappings ?? []).sort(byName), warning: body?.warning };
}

export const getMapping = (
  ds: string,
  name: string,
  opts: { version?: number; signal?: AbortSignal } = {},
) =>
  json<StoredMapping>(
    `/api/v1/datasets/${enc(ds)}/mappings/${enc(name)}${opts.version == null ? '' : `?version=${opts.version}`}`,
    { signal: opts.signal, cache: 'no-store' },
  );

/** The versions the server keeps, newest first. */
export async function mappingVersions(
  ds: string,
  name: string,
  signal?: AbortSignal,
): Promise<MappingVersion[]> {
  const body = await json<{ versions: MappingVersion[] }>(
    `/api/v1/datasets/${enc(ds)}/mappings/${enc(name)}/versions`,
    { signal, cache: 'no-store' },
  );
  return [...(body?.versions ?? [])].sort((a, b) => b.version - a.version);
}

export type MappingDraft = {
  name: string;
  kind: MappingKind;
  text: string;
  description: string;
  message: string;
};

/**
 * Store a mapping. `base` is the version the edit started from, or null for a new mapping,
 * so a save never replaces a version its author did not see.
 */
export function putMapping(
  ds: string,
  d: MappingDraft,
  base: number | null,
): Promise<StoredMapping & { changed: boolean }> {
  const q = new URLSearchParams({ kind: d.kind });
  if (d.description.trim()) q.set('description', d.description.trim());
  const headers: Record<string, string> = { 'Content-Type': KINDS[d.kind].media };
  if (base == null) headers['If-None-Match'] = '*';
  else headers['If-Match'] = `"v${base}"`;
  if (d.message.trim()) headers['Sparkles-Commit-Message'] = commitMessageHeader(d.message.trim());
  return json(`/api/v1/datasets/${enc(ds)}/mappings/${enc(d.name)}?${q}`, {
    method: 'PUT',
    headers,
    body: d.text,
  });
}

export async function deleteMapping(ds: string, name: string, version: number): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/mappings/${enc(name)}`, {
    method: 'DELETE',
    headers: { 'If-Match': `"v${version}"` },
  });
}

// --- runs --------------------------------------------------------------------------

export type RunOptions = {
  mode: 'add' | 'replace';
  /** Every triple goes to this graph, when given. */
  graph: string;
  base: string;
  /** Let a CONSTRUCT template read the dataset. */
  lookup: boolean;
  /** What the commit message adds to the mapping's name and version. */
  note: string;
};

export const RUN_DEFAULTS: RunOptions = {
  mode: 'add',
  graph: '',
  base: '',
  lookup: false,
  note: '',
};

/** What a run made (`MappingRun` in docs/openapi.json). */
export type MappingRun = {
  mapping: string;
  version: number;
  mode: 'add' | 'replace';
  rows: number;
  quads: number;
  count?: number;
  warnings: string[];
};

/** The preview document of a dry run (docs/specs/C15-write-previews.md). */
export type MappingPreview = {
  dryRun: true;
  wouldCommit: boolean;
  outcome: string;
  head: number;
  commit?: { inserted?: number; deleted?: number };
  changes?: { total: number; limit: number; truncated: boolean; quads: DiffQuad[] };
  validation?: GuardReport;
  error?: string;
};

/** The file name a run sends: the server matches the last component of a source's path. */
export const baseName = (path: string) => path.split(/[\\/]/).pop() || path;

/** The files the mapping's sources name, once each, as a run must send them. */
export const requiredFiles = (s: MappingSummary | undefined) => [
  ...new Set((s?.files ?? []).map(baseName)),
];

/** The parts of a run: the chosen files under the names the mapping gives them. */
export function runParts(
  required: readonly string[],
  chosen: Readonly<Record<string, File | undefined>>,
  extra: readonly File[],
): { parts: { name: string; file: File }[]; missing: string[] } {
  const parts: { name: string; file: File }[] = [];
  const missing: string[] = [];
  for (const name of required) {
    const file = chosen[name];
    if (file) parts.push({ name, file });
    else missing.push(name);
  }
  for (const file of extra) parts.push({ name: file.name, file });
  return { parts, missing };
}

/**
 * Whether `mode=replace` can run: the graphs it clears must be known before the run, from
 * the mapping's constant graph maps or from the one graph the run writes to.
 */
export const canReplace = (s: MappingSummary | undefined, graph: string) =>
  !!graph.trim() || !s || s.graphs !== null;

/** The commit message of a run, which `runsOf` reads back from the branch's commits. */
export const runMessage = (name: string, version: number, note: string) =>
  `mapping ${name} (version ${version})${note.trim() ? `: ${note.trim()}` : ''}`;

function runRequest(
  target: string,
  m: Pick<StoredMapping, 'name' | 'version'>,
  o: RunOptions,
  parts: readonly { name: string; file: File }[],
  extra: Record<string, string>,
): { path: string; body: FormData | undefined } {
  const q = new URLSearchParams({
    mode: o.mode,
    // the version on the screen, even when another one is stored meanwhile
    version: String(m.version.version),
    ...extra,
  });
  if (o.graph.trim()) q.set('graph', o.graph.trim());
  if (o.base.trim()) q.set('base', o.base.trim());
  if (o.lookup) q.set('lookup', 'true');
  let body: FormData | undefined;
  if (parts.length) {
    body = new FormData();
    for (const p of parts) body.append('file', p.file, p.name);
  }
  return { path: `/api/v1/datasets/${enc(target)}/mappings/${enc(m.name)}/run?${q}`, body };
}

/** The most changes a preview lists. */
export const PREVIEW_CHANGES = 50;

/**
 * Run a mapping without committing. A preview that would be refused is an answer too. The
 * revision is the head the preview read. It is null when the server's headers do not name the
 * selected branch at that head, and nothing can then be run on the preview.
 */
export async function previewMapping(
  target: string,
  m: Pick<StoredMapping, 'name' | 'version'>,
  o: RunOptions,
  parts: readonly { name: string; file: File }[],
  signal?: AbortSignal,
): Promise<{ preview: MappingPreview; revision: Revision | null }> {
  const { path, body } = runRequest(target, m, o, parts, {
    dryRun: 'true',
    changes: String(PREVIEW_CHANGES),
  });
  let headers: Headers | undefined;
  let answer: unknown;
  try {
    const res = await request(path, {
      method: 'POST',
      headers: { Accept: 'application/json' },
      body,
      signal,
    });
    headers = res.headers;
    answer = await res.json();
  } catch (e) {
    if (!(e instanceof ApiError) || e.body?.dryRun !== true) throw e;
    headers = e.headers;
    answer = e.body;
  }
  const preview = answer as MappingPreview;
  // a server that ignored `dryRun` has written, which must not read as a preview
  if (preview?.dryRun !== true)
    throw new Error('The server did not answer with a preview, and may have run the mapping.');
  let revision: Revision | null = null;
  try {
    const serving = headers && servingRevision(target, headers);
    if (serving && serving.commit === preview.head) revision = serving;
  } catch {
    revision = null;
  }
  return { preview, revision };
}

/**
 * Run a mapping and commit once, on the revision its preview read. A branch that moved since
 * refuses the run. A run of more than ten seconds answers with its task.
 */
export async function runMapping(
  target: string,
  m: Pick<StoredMapping, 'name' | 'version'>,
  o: RunOptions,
  parts: readonly { name: string; file: File }[],
  revision: Revision,
): Promise<{ run: MappingRun } | { task: Task }> {
  const { path, body } = runRequest(target, m, o, parts, {});
  const headers: Record<string, string> = {
    Accept: 'application/json',
    'If-Match': revisionTag(revision),
    'Sparkles-Commit-Message': commitMessageHeader(runMessage(m.name, m.version.version, o.note)),
  };
  const res = await request(path, { method: 'POST', headers, body });
  const answer = await res.json();
  return res.status === 202 ? { task: answer as Task } : { run: answer as MappingRun };
}

const count = (n: number, word: string) => `${fmtInt(n)} ${word}${n === 1 ? '' : 's'}`;

/** What a preview says would happen, in one sentence. */
export function previewText(p: MappingPreview): string {
  if (p.outcome === 'rejected') return 'The write-time validation would refuse this run.';
  if (p.outcome === 'precondition-failed') return 'The branch moved while the preview ran.';
  if (p.outcome === 'storage-refused')
    return 'The server does not have the disk space for this run.';
  if (!p.wouldCommit) return 'The run would change nothing.';
  const { inserted, deleted } = p.commit ?? {};
  if (inserted == null) return 'The run would commit changes.';
  return `The run would add ${count(inserted, 'quad')} and remove ${count(deleted ?? 0, 'quad')}.`;
}

/** What a finished run did, in one sentence. */
export const runText = (r: Pick<MappingRun, 'rows' | 'quads' | 'count'>) =>
  `Read ${count(r.rows, 'row')} and made ${count(r.quads, 'quad')}${
    r.count == null ? '' : `, of which ${fmtInt(r.count)} ${r.count === 1 ? 'was' : 'were'} new`
  }.`;

/** The result a finished task of a mapping run records, or null for another task. */
export function runOfTask(t: Task): MappingRun | null {
  const d = t.detail as Partial<MappingRun> | undefined;
  if (!d || typeof d.mapping !== 'string' || typeof d.rows !== 'number') return null;
  return { warnings: [], ...d } as MappingRun;
}

/** One run of a mapping that a branch's commits record. */
export type RecordedRun = { version: number; note: string; commit: Commit };

/** The runs of `name` among some commits, by the message a run commits with. */
export function runsOf(name: string, list: readonly Commit[]): RecordedRun[] {
  const head = `mapping ${name} (version `;
  const out: RecordedRun[] = [];
  for (const commit of list) {
    const message = commit.message;
    if (!message?.startsWith(head)) continue;
    const m = /^(\d+)\)(?:: ([\s\S]*))?$/.exec(message.slice(head.length));
    if (m) out.push({ version: Number(m[1]), note: m[2] ?? '', commit });
  }
  return out;
}

/** How many commits one page of the run history scans. */
export const HISTORY_PAGE = 200;

/** One page of a branch's commits, with the runs of `name` in it, newest first. */
export async function runHistory(
  target: string,
  name: string,
  before?: number,
  signal?: AbortSignal,
): Promise<{ runs: RecordedRun[]; scanned: number; before: number | null }> {
  const page = await commits(target, { before, limit: HISTORY_PAGE, signal });
  const last = page.commits.at(-1);
  return {
    runs: runsOf(name, page.commits),
    scanned: page.commits.length,
    before: page.next && last ? last.seq : null,
  };
}
