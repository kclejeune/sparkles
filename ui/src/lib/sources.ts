// What the Sources pages say and decide, without requests or state: which controls a record
// offers, the storage figures of the bindings a caller sees, and the words for a transfer, a
// check and a refusal.

import { ApiError, errorMessage, type Task } from './api';
import { fmtBytes, fmtCount, fmtDuration, fmtInt } from './format';
import type {
  HarvestCandidate,
  HarvestDistribution,
  Resource,
  ResourceCreate,
  ResourceList,
  ResourceUpdate,
  ResourceUsage,
  ResourceVersion,
  ResourceVersionInput,
  SourceAction,
  SourceBinding,
  SourceImportLock,
  SourceRecipe,
  SourceRegistries,
  SourceRegistry,
  SourceSchedule,
  SourceScheduleInput,
  SourceTask,
} from './sources-api';

/** Whether the record offers `action` now. The tier and role names never decide this. */
export const allows = (r: Resource | null | undefined, action: SourceAction): boolean =>
  r?.access?.actions?.includes(action) ?? false;

/**
 * Whether a URL path can name `version`. A browser resolves the segments `.` and `..` away,
 * and their escapes `%2E` too, so the request would reach another route.
 */
export const addressable = (version: string): boolean => version !== '.' && version !== '..';

/**
 * Whether `action` applies to this version: a retired one refuses loads and promotions, and
 * only a load, which names its version in the body, reaches one that a path cannot name.
 */
export const allowsVersion = (
  r: Resource,
  v: ResourceVersion,
  action: Extract<SourceAction, 'retire' | 'fetch' | 'load' | 'mirror' | 'remove-version'>,
): boolean =>
  allows(r, action) &&
  (action === 'load' || addressable(v.version)) &&
  (action === 'remove-version' || !v.retired);

/** Whether any version of `r` can be promoted to a mirror. */
export const mirrorable = (r: Resource): boolean =>
  r.versions.some((v) => allowsVersion(r, v, 'mirror'));

/** The current version: the one added last that is not retired. */
export const currentVersion = (r: Resource): ResourceVersion | undefined =>
  r.versions.findLast((v) => !v.retired);

export const findVersion = (r: Resource, version: string): ResourceVersion | undefined =>
  r.versions.find((v) => v.version === version);

/** Whether one of the creation scopes (`*`, `prefix*` or an id) covers `id`. */
export const mayCreate = (scopes: readonly string[], id: string): boolean =>
  scopes.some((s) => (s.endsWith('*') ? id.startsWith(s.slice(0, -1)) : s === id));

/**
 * Whether the caller holds at least one read-write catalog grant (the prerequisite for
 * `POST /api/v1/server/catalog/sources/harvest`).
 */
export const canHarvestCatalog = (
  access: ResourceList['access'] | null | undefined,
  resources: readonly Resource[] = [],
): boolean =>
  access?.admin === true ||
  (access?.create?.length ?? 0) > 0 ||
  resources.some((r) => r.access.actions.length > 0);

/**
 * The registries to choose from: the enabled ones in the server's order, and only those that
 * need no network while the server is offline.
 */
export const browsableRegistries = (r: SourceRegistries | null): SourceRegistry[] =>
  (r?.registries ?? []).filter((x) => x.enabled && (x.offline || !r?.offline));

/** The distributions whose size an origin can be asked for. */
export const sizeUnknown = (
  files: readonly { url: string; byteSize?: number | null }[],
): string[] => files.filter((f) => f.byteSize == null && /^https?:/i.test(f.url)).map((f) => f.url);

/** Distinct registry names and ID prefixes for filtering the catalog. */
export function catalogRegistrySuggestions(
  resources: readonly Resource[],
  configured: readonly string[] = [],
): string[] {
  const seen = new Set<string>();
  for (const name of configured) if (name.trim()) seen.add(name.trim());
  for (const r of resources) {
    const prefix = r.id.split(/[._-]/)[0];
    if (prefix && prefix !== r.id) seen.add(prefix);
  }
  return [...seen].sort((a, b) => a.localeCompare(b));
}

/** Distinct licence expressions present across visible resources and their versions. */
export function catalogLicenseSuggestions(resources: readonly Resource[]): string[] {
  const seen = new Set<string>();
  for (const r of resources) {
    if (r.license?.trim()) seen.add(r.license.trim());
    for (const v of r.versions) if (v.license?.trim()) seen.add(v.license.trim());
  }
  return [...seen].sort((a, b) => a.localeCompare(b));
}

const FORMAT_EXTS: Record<string, string> = {
  owl: 'OWL',
  obo: 'OBO',
  ttl: 'Turtle',
  nt: 'N-Triples',
  nq: 'N-Quads',
  trig: 'TriG',
  rdf: 'RDF/XML',
  xml: 'RDF/XML',
  jsonld: 'JSON-LD',
  json: 'JSON',
  hdt: 'HDT',
  csv: 'CSV',
  tsv: 'TSV',
};
const COMPRESSION_EXTS = new Set(['gz', 'bz2', 'xz', 'zst', 'br', 'lz4', 'zip']);
/** Compression suffixes stripped by the backend `Codec::strip_extension`. */
const RDF_COMPRESSION_EXTS = new Set(['gz', 'bz2', 'xz', 'zst', 'br', 'lz4']);

const RDF_SYNTAX_BY_MEDIA_TYPE: Record<string, string> = {
  'text/turtle': 'text/turtle',
  'application/x-turtle': 'text/turtle',
  'text/rdf+n3': 'text/turtle',
  'text/n3': 'text/turtle',
  'application/n3': 'text/turtle',
  turtle: 'text/turtle',
  ttl: 'text/turtle',
  n3: 'text/turtle',
  'application/n-triples': 'application/n-triples',
  'text/plain': 'application/n-triples',
  'n-triples': 'application/n-triples',
  ntriples: 'application/n-triples',
  'n-triple': 'application/n-triples',
  nt: 'application/n-triples',
  'application/n-quads': 'application/n-quads',
  'text/x-nquads': 'application/n-quads',
  'n-quads': 'application/n-quads',
  nquads: 'application/n-quads',
  'n-quad': 'application/n-quads',
  nq: 'application/n-quads',
  'application/trig': 'application/trig',
  trig: 'application/trig',
  'application/rdf+xml': 'application/rdf+xml',
  'application/xml': 'application/rdf+xml',
  'text/xml': 'application/rdf+xml',
  'rdf/xml': 'application/rdf+xml',
  rdfxml: 'application/rdf+xml',
  'rdf-xml': 'application/rdf+xml',
  rdf: 'application/rdf+xml',
  xml: 'application/rdf+xml',
  owl: 'application/rdf+xml',
  'application/ld+json': 'application/ld+json',
  'application/json': 'application/ld+json',
  'json-ld': 'application/ld+json',
  jsonld: 'application/ld+json',
  'json-ld-streaming': 'application/ld+json',
  'jsonld-streaming': 'application/ld+json',
};

const RDF_SYNTAX_BY_EXT: Record<string, string> = {
  ttl: 'text/turtle',
  turtle: 'text/turtle',
  n3: 'text/turtle',
  nt: 'application/n-triples',
  ntriples: 'application/n-triples',
  nq: 'application/n-quads',
  nquads: 'application/n-quads',
  trig: 'application/trig',
  rdf: 'application/rdf+xml',
  owl: 'application/rdf+xml',
  xml: 'application/rdf+xml',
  rdfxml: 'application/rdf+xml',
  jsonld: 'application/ld+json',
  json: 'application/ld+json',
};

/**
 * Normalize an RDF syntax name or media type (or infer it from a distribution URL when the
 * media type is absent or unrecognized, such as `application/octet-stream`) to the canonical
 * media type reported by the server's load planner in `rdfFormat`.
 */
export function normalizeRdfFormat(format?: string | null, url?: string): string {
  const raw = format?.trim();
  const base = raw ? raw.split(';')[0].trim().toLowerCase() : '';
  if (base) {
    const known = RDF_SYNTAX_BY_MEDIA_TYPE[base];
    if (known) return known;
  }
  if (url) {
    let path = url;
    try {
      path = new URL(url).pathname;
    } catch {
      // keep raw path fallback
    }
    const baseName = path.split('/').pop()?.toLowerCase() ?? '';
    const parts = baseName.split('.').filter(Boolean);
    if (parts.length >= 2) {
      let ext = parts[parts.length - 1];
      if (RDF_COMPRESSION_EXTS.has(ext) && parts.length >= 3) {
        ext = parts[parts.length - 2];
      }
      const byExt = RDF_SYNTAX_BY_EXT[ext];
      if (byExt) return byExt;
      if (!base) return ext;
    }
  }
  return base;
}

/** Concise media type or inferred RDF/file format label for a distribution. */
export function distributionFormatLabel(d: Pick<HarvestDistribution, 'url' | 'mediaType'>): string {
  if (d.mediaType?.trim()) return d.mediaType.trim();
  let path = d.url;
  try {
    path = new URL(d.url).pathname;
  } catch {
    // keep raw path fallback
  }
  const base = path.split('/').pop()?.toLowerCase() ?? '';
  const parts = base.split('.').filter(Boolean);
  if (parts.length < 2) return 'Unknown format';
  let compressed = '';
  let ext = parts[parts.length - 1];
  if (COMPRESSION_EXTS.has(ext) && parts.length >= 3) {
    compressed = ` (.${ext})`;
    ext = parts[parts.length - 2];
  }
  const label = FORMAT_EXTS[ext];
  return label ? `${label}${compressed}` : compressed ? compressed.trim() : 'Unknown format';
}

/** Why an entry with more files than one version takes cannot be registered. */
export const tooManyFilesText = (files: number): string =>
  `This registry entry lists ${fmtInt(files)} files, more than the 256 that one version takes, so it cannot be fetched or installed here. Register the files you need as versions of your own.`;

/** Sum known byte sizes across a harvest candidate's distributions. */
export function candidateTotalBytes(c: Pick<HarvestCandidate, 'distributions'>): {
  bytes: number;
  known: number;
  total: number;
} {
  let bytes = 0;
  let known = 0;
  for (const d of c.distributions) {
    if (d.byteSize != null) {
      bytes += d.byteSize;
      known++;
    }
  }
  return { bytes, known, total: c.distributions.length };
}

/** Suggested catalog resource kind for a harvested candidate. */
export function candidateDefaultKind(c: HarvestCandidate): Resource['kind'] {
  if (c.namespace) return 'vocabulary';
  if (c.distributions.some((d) => /\.(owl|obo)(?:\.(gz|bz2|xz|zst|br|lz4))?$/i.test(d.url)))
    return 'vocabulary';
  return 'source';
}

/** Suggested target named graph IRI for loading a harvested candidate. */
export function candidateDefaultGraph(c: HarvestCandidate): string {
  if (c.namespace && graphProblem(c.namespace) === null) return c.namespace;
  const firstUrl = c.distributions[0]?.url;
  if (firstUrl && graphProblem(firstUrl) === null) return firstUrl;
  return '';
}

const slug = (s: string): string =>
  s
    .replace(/[^A-Za-z0-9._-]+/g, '-')
    .replace(/^[^A-Za-z0-9]+|[-._]+$/g, '')
    .slice(0, 64);

/**
 * The resource ID to suggest for a candidate. A registry can name its entries by an address, a
 * DOI or `owner/name`, which a resource ID cannot hold.
 */
export function candidateResourceId(c: Pick<HarvestCandidate, 'id' | 'version'>): string {
  if (RESOURCE_ID.test(c.id)) return c.id;
  let id = c.id.replace(/^https?:\/\/[^/]+\//i, '');
  if (c.version && id.endsWith(`/${c.version}`)) id = id.slice(0, -c.version.length - 1);
  return slug(id);
}

/** The version to suggest for a candidate, in the characters a version can have. */
export function candidateVersion(c: Pick<HarvestCandidate, 'version'>): string {
  if (!c.version) return 'latest';
  if (VERSION_ID.test(c.version)) return c.version;
  return slug(c.version) || 'latest';
}

/** Optional metadata fields that extended registry responses may carry on a candidate. */
export function candidateOptionalMeta(c: HarvestCandidate): {
  license?: string;
  description?: string;
} {
  return {
    license: c.license?.trim() || undefined,
    description: c.description?.trim() || undefined,
  };
}

export const RESOURCE_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
/** A path segment `.` or `..` would change the address of the version. */
export const VERSION_ID = /^(?!\.{1,2}$)[A-Za-z0-9._+-]{1,64}$/;
const SHA256 = /^[0-9a-f]{64}$/i;

/** Whether `value` is a valid 64-character hexadecimal SHA-256 digest. */
export const isValidSha256 = (value: string | null | undefined): boolean =>
  typeof value === 'string' && SHA256.test(value.trim());

/** Whether every distribution in `distributions` carries a valid SHA-256 digest. */
export const distributionsPinned = (
  distributions: readonly Pick<HarvestDistribution, 'sha256'>[],
): boolean => distributions.length > 0 && distributions.every((d) => isValidSha256(d.sha256));

export type DistributionDraft = {
  url: string;
  sha256: string;
  mediaType: string;
  byteSize: string;
};
export type VersionDraft = {
  version: string;
  issued: string;
  notes: string;
  distributions: DistributionDraft[];
};

export const emptyDistribution = (): DistributionDraft => ({
  url: '',
  sha256: '',
  mediaType: '',
  byteSize: '',
});
export const emptyVersion = (): VersionDraft => ({
  version: '',
  issued: '',
  notes: '',
  distributions: [emptyDistribution()],
});

/** A draft of a version that a document or an origin proposes. */
export const versionDraft = (v: {
  version?: string | null;
  issued?: string;
  notes?: string;
  distributions?: ResourceVersionInput['distributions'];
}): VersionDraft => ({
  version: v.version ?? '',
  issued: v.issued ?? '',
  notes: v.notes ?? '',
  distributions: v.distributions?.length
    ? v.distributions.map((d) => ({
        url: d.url,
        sha256: d.sha256 ?? '',
        mediaType: d.mediaType ?? '',
        byteSize: d.byteSize == null ? '' : String(d.byteSize),
      }))
    : [emptyDistribution()],
});

/**
 * Why the caller may not register `url`, or null. Only server administrators register a
 * source that the server reads with its own authority. The server decides again, and also
 * knows which URLs have a credential.
 */
export function urlProblem(url: string, admin: boolean): string | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return 'Enter an absolute URL.';
  }
  if (parsed.username || parsed.password)
    return 'Remove the credentials from the URL. The server operator configures credentials.';
  if (parsed.protocol === 'http:' || parsed.protocol === 'https:') return null;
  if (parsed.protocol !== 's3:' && parsed.protocol !== 'file:')
    return 'Use an HTTP, HTTPS, S3 or file URL.';
  return admin ? null : 'Only server administrators register S3 and file URLs.';
}

/** The first problem of a version draft, or null when it can be sent. */
export function versionProblem(draft: VersionDraft, admin: boolean): string | null {
  if (!VERSION_ID.test(draft.version))
    return 'A version has 1 to 64 letters, digits, dots, plus signs, hyphens or underscores.';
  for (const d of draft.distributions) {
    if (!d.url && !d.sha256 && !d.mediaType && !d.byteSize) continue;
    const problem = urlProblem(d.url, admin);
    if (problem) return problem;
    if (d.sha256 && !SHA256.test(d.sha256)) return 'A SHA-256 digest has 64 hexadecimal digits.';
    if (d.byteSize && !/^\d{1,15}$/.test(d.byteSize)) return 'A file size is a number of bytes.';
  }
  return null;
}

export function versionInput(draft: VersionDraft): ResourceVersionInput {
  const distributions = draft.distributions
    .filter((d) => d.url)
    .map((d) => ({
      url: d.url,
      ...(d.sha256 ? { sha256: d.sha256.toLowerCase() } : {}),
      ...(d.mediaType ? { mediaType: d.mediaType } : {}),
      ...(d.byteSize ? { byteSize: Number(d.byteSize) } : {}),
    }));
  return {
    version: draft.version,
    ...(draft.issued ? { issued: draft.issued } : {}),
    ...(draft.notes ? { notes: draft.notes } : {}),
    ...(distributions.length ? { distributions } : {}),
  };
}

/** The descriptive members that the edit form changes. */
export type ResourceDraft = {
  title: string;
  description: string;
  homepage: string;
  license: string;
  licenseClass: '' | NonNullable<Resource['licenseClass']>;
  licenseUrl: string;
  attribution: string;
};
const DESCRIPTIVE = [
  'description',
  'homepage',
  'license',
  'licenseClass',
  'licenseUrl',
  'attribution',
] as const;

export const resourceDraft = (r?: Partial<Resource>): ResourceDraft => ({
  title: r?.title ?? '',
  description: r?.description ?? '',
  homepage: r?.homepage ?? '',
  license: r?.license ?? '',
  licenseClass: r?.licenseClass ?? '',
  licenseUrl: r?.licenseUrl ?? '',
  attribution: r?.attribution ?? '',
});

function described<T extends object>(base: T, draft: ResourceDraft): T & { title: string } {
  const out: Record<string, unknown> = { ...base, title: draft.title };
  for (const key of DESCRIPTIVE) {
    if (draft[key]) out[key] = draft[key];
    else delete out[key];
  }
  return out as T & { title: string };
}

export const resourceCreate = (
  id: string,
  kind: Resource['kind'],
  draft: ResourceDraft,
  version: VersionDraft | null,
): ResourceCreate => ({
  ...described({ id, kind }, draft),
  ...(version ? { versions: [versionInput(version)] } : {}),
});

/** The replacement body of an edit. A `PUT` drops what it leaves out, so the rest is kept. */
export function resourceUpdate(r: Resource, draft: ResourceDraft): ResourceUpdate {
  const { versions: _v, access: _a, created: _c, modified: _m, acceptance: _t, ...rest } = r;
  return described(rest, draft);
}

// --- storage ---------------------------------------------------------------------------

export type StorageFigures = {
  /** Raw bytes, counted for each binding of a graph. */
  logical: number;
  /** Stored bytes of each distinct digest, in full whatever it shares with another. */
  stored: number;
  /** What binding one stored file more than once and compressing it saves. */
  saved: number;
  /** Bindings whose raw size is unknown, which `logical` leaves out. */
  unsized: number;
  bindings: number;
};

/**
 * The figures of the bindings that `keep` accepts, over the usage of every resource read. A
 * digest that two resources or two graphs share is stored once. The chunks that different
 * digests share are only in the store totals, which need server administration.
 */
export function storageFigures(
  usages: readonly ResourceUsage[],
  keep: (b: SourceBinding) => boolean = () => true,
): StorageFigures {
  const sizes = new Map<string, number>();
  for (const u of usages)
    for (const v of u.versions)
      for (const f of v.files)
        if (f.sha256 && f.storedBytes != null) sizes.set(f.sha256.toLowerCase(), f.storedBytes);
  const out: StorageFigures = { logical: 0, stored: 0, saved: 0, unsized: 0, bindings: 0 };
  const counted = new Set<string>();
  let known = 0;
  for (const u of usages)
    for (const b of u.bindings) {
      if (!keep(b)) continue;
      out.bindings++;
      if (b.logicalBytes == null) out.unsized++;
      else out.logical += b.logicalBytes;
      const digest = b.sha256.toLowerCase();
      const size = sizes.get(digest);
      if (size === undefined) continue;
      // a saving compares only files whose raw and stored sizes are both known
      known += b.logicalBytes ?? 0;
      if (counted.has(digest)) continue;
      counted.add(digest);
      out.stored += size;
      if (b.logicalBytes == null) known += size;
    }
  out.saved = Math.max(0, known - out.stored);
  return out;
}

export type DatasetUsage = StorageFigures & { dataset: string; resources: string[] };

/** The figures of every dataset that has a graph from a catalog resource. */
export function usageByDataset(usages: readonly ResourceUsage[]): DatasetUsage[] {
  const resources = new Map<string, Set<string>>();
  for (const u of usages)
    for (const b of u.bindings) {
      const of = resources.get(b.dataset) ?? new Set<string>();
      resources.set(b.dataset, of.add(u.resource));
    }
  return [...resources]
    .map(([dataset, ids]) => ({
      dataset,
      resources: [...ids].sort(),
      ...storageFigures(usages, (b) => b.dataset === dataset),
    }))
    .sort((a, b) => b.logical - a.logical || a.dataset.localeCompare(b.dataset));
}

export type BoundGraph = SourceBinding & { resource: string };

/** The graphs of `dataset` with the source version that each was last loaded from. */
export const graphsOf = (usages: readonly ResourceUsage[], dataset: string): BoundGraph[] =>
  usages
    .flatMap((u) => u.bindings.map((b) => ({ ...b, resource: u.resource })))
    .filter((b) => b.dataset === dataset)
    .sort((a, b) => a.graph.localeCompare(b.graph) || a.resource.localeCompare(b.resource));

/** `38%` of `whole`, or null when there is nothing to compare. */
export const share = (part: number, whole: number): string | null =>
  whole > 0 ? `${Math.round((100 * part) / whole)}%` : null;

/** The catalog records that pin `version` of `id`, as an import or as a graph's source. */
export function pinnedBy(
  resources: readonly Resource[],
  id: string,
  version: string,
): { resource: string; version: string }[] {
  const pins = (v: ResourceVersion) => [
    ...(v.imports ?? []),
    ...(v.graphs ?? []).flatMap((g) => g.sources ?? []),
  ];
  return resources.flatMap((r) =>
    r.versions
      .filter((v) => pins(v).some((p) => p.resource === id && p.version === version))
      .map((v) => ({ resource: r.id, version: v.version })),
  );
}

/** The resources that installing a bundle loads: its own and those of every pinned import. */
export const lockResources = (lock: SourceImportLock): string[] => [
  ...new Set([lock.root, ...lock.imports].map((l) => l.pin.resource)),
];

// --- loads -----------------------------------------------------------------------------

export type LoadInput = { resource: string; version: string; graph: string; files: string };

export const loadRecipeOf = (inputs: readonly LoadInput[]): SourceRecipe => ({
  kind: 'recipe',
  format: 1,
  inputs: inputs.map((i) => ({
    source: { resource: i.resource, version: i.version },
    graph: i.graph,
    ...(i.files ? { files: i.files } : {}),
  })),
});

/** Why `iri` cannot be a target graph, or null. */
export function graphProblem(iri: string): string | null {
  if (!/^[A-Za-z][A-Za-z0-9+.-]*:[^\s<>"{}|\\^`]+$/.test(iri))
    return 'Enter an absolute IRI for the target graph.';
  if (/^urn:x-sparkles:/i.test(iri)) return 'Sparkles reserves the namespace urn:x-sparkles:.';
  return null;
}

// --- tasks -----------------------------------------------------------------------------

export const isSourceTask = (t: Pick<Task, 'kind'>): t is SourceTask =>
  t.kind.startsWith('source-');

const TASK_LABELS: Record<string, string> = {
  'source-load': 'Load',
  'source-check': 'Update check',
  'source-fetch': 'Fetch',
  'source-mirror': 'Mirror promotion',
  'source-pin': 'Fetch and pin',
};
export const sourceTaskLabel = (t: Pick<Task, 'kind'>): string => TASK_LABELS[t.kind] ?? t.kind;

const PHASES: Record<string, string> = {
  connecting: 'Connecting to the origin',
  transferring: 'Transferring',
  verifying: 'Verifying the digest',
  installing: 'Installing into the source store',
  publishing: 'Publishing the commit',
};

/** The step of a running task in words. */
export const phaseText = (t: SourceTask): string =>
  PHASES[t.phase ?? t.detail?.progress?.phase ?? ''] ??
  (t.state === 'queued' ? 'Waiting for a task slot' : 'Starting');

/** `3 MiB of 12 MiB received`, or null before the first byte. */
export function transferText(t: SourceTask): string | null {
  const p = t.detail?.progress;
  if (!p) return null;
  if (p.reused) return 'The source store already held the file';
  if (!p.receivedBytes) return p.totalBytes == null ? null : `${fmtBytes(p.totalBytes)} to receive`;
  return p.totalBytes == null
    ? `${fmtBytes(p.receivedBytes)} received, total unknown`
    : `${fmtBytes(p.receivedBytes)} of ${fmtBytes(p.totalBytes)} received`;
}

export const resumedText = (t: SourceTask): string | null => {
  const from = t.detail?.progress?.resumedFrom;
  return from ? `Resumed at ${fmtBytes(from)}` : null;
};

/** The share of the current file that has arrived, from 0 to 100, or null when unknown. */
export function transferPercent(t: SourceTask): number | null {
  const p = t.detail?.progress;
  if (!p || !p.totalBytes) return null;
  return Math.min(100, Math.floor((100 * p.receivedBytes) / p.totalBytes));
}

/** Whether `t` works on the resource `id`, as far as its progress says. */
export const taskOf = (t: SourceTask, id: string): boolean => t.detail?.progress?.resource === id;

// --- checks ----------------------------------------------------------------------------

type CheckResult = NonNullable<SourceSchedule['lastCheck']>['result'];

export const CHECK_RESULTS: Record<CheckResult, { label: string; tone: string }> = {
  unchanged: { label: 'Unchanged', tone: 'ok' },
  known: { label: 'Serves an earlier version', tone: '' },
  proposed: { label: 'New version proposed', tone: 'info' },
  promoted: { label: 'New version added', tone: 'ok' },
  failed: { label: 'Failed', tone: 'danger' },
  skipped: { label: 'Skipped', tone: 'warn' },
};

export const INTERVALS: { label: string; seconds: number | null }[] = [
  { label: 'Only on request', seconds: null },
  { label: 'Every 15 minutes', seconds: 900 },
  { label: 'Every hour', seconds: 3600 },
  { label: 'Every 6 hours', seconds: 21_600 },
  { label: 'Every day', seconds: 86_400 },
  { label: 'Every week', seconds: 604_800 },
];

export const intervalText = (seconds: number | null | undefined): string =>
  INTERVALS.find((i) => i.seconds === (seconds ?? null))?.label ??
  `Every ${fmtDuration(seconds ?? 0)}`;

export type ScheduleDraft = {
  interval: number | null;
  watch: 'version' | 'file' | 'registry';
  url: string;
  kind: NonNullable<NonNullable<SourceSchedule['watch']>['kind']>;
  entry: string;
  promote: boolean;
};

export const scheduleDraft = (s: SourceSchedule | null): ScheduleDraft => ({
  interval: s?.intervalSeconds ?? null,
  watch: !s?.watch ? 'version' : s.watch.kind ? 'registry' : 'file',
  url: s?.watch?.url ?? '',
  kind: s?.watch?.kind ?? 'obo-foundry',
  entry: s?.watch?.entry ?? '',
  promote: s?.promote ?? false,
});

export function scheduleInput(d: ScheduleDraft): SourceScheduleInput {
  return {
    intervalSeconds: d.interval,
    promote: d.promote,
    watch:
      d.watch === 'version'
        ? null
        : d.watch === 'file'
          ? { url: d.url }
          : { url: d.url, kind: d.kind, ...(d.entry ? { entry: d.entry } : {}) },
  };
}

// --- refusals --------------------------------------------------------------------------

const REFUSALS: Record<string, string> = {
  'hidden-dependency': 'The version depends on a resource outside your catalog grants.',
  'license-unaccepted': 'A server administrator has to accept the terms of this source first.',
  'mirror-exists': 'The dataset already mirrors another resource or graph.',
  'mirror-graph-in-use': 'The graph holds other data. Choose an empty graph.',
  'mirror-superseded': 'A newer promotion replaced this one.',
  'outbound-disabled': 'The server is offline and makes no outbound requests.',
  'profile-managed-graph': 'The graph is a mirror, and only a promotion writes it.',
  'registry-answer-too-large':
    'The answers of the registry are too large together. Show fewer entries per page.',
  'registry-busy': 'The registry limits how often it can be read.',
  'registry-credential-required': 'The registry needs a key, which the server operator configures.',
  'registry-disabled': 'The registry is turned off in the server settings.',
  'resource-exists': 'A resource with this ID already exists.',
  'resource-in-use': 'Another resource or graph still references it.',
  'source-check-budget': 'The source used up its daily transfer limit for checks.',
  'source-check-running': 'A check of this source is already running.',
  'source-check-superseded': 'The source or its schedule changed during the check.',
  'source-credential-required':
    'The origin needs a credential, which the server operator configures.',
  'source-insecure':
    'A file without a checksum is accepted only over HTTPS, because there is nothing to compare it with.',
  'source-plan-changed': 'The source changed while the operation ran. Review it and try again.',
  'source-quota': 'The source store is full. A server administrator can raise its limit.',
  'source-retry-later': 'The origin asked the server to wait before the next check.',
  'source-size-mismatch': 'The file does not have the size that the version declares.',
  'version-exists': 'The resource already has this version.',
  'version-retired': 'The version is retired and cannot be loaded, fetched or promoted.',
};

/**
 * What a refused or failed source request means, with the server's own words after it.
 * Pass `{ registry: true }` only for external registry harvest requests so 408/502/503
 * responses from ordinary catalog requests do not blame an external registry.
 */
export function sourceError(e: unknown, options?: { registry?: boolean }): string {
  if (!(e instanceof ApiError)) return errorMessage(e);
  const registry = options?.registry === true;
  const known =
    (e.code && REFUSALS[e.code]) ||
    (e.status === 412
      ? 'It changed since you opened it. Review the current state and try again.'
      : registry && e.status === 408
        ? 'The external registry timed out. Try again.'
        : registry && (e.status === 502 || e.status === 503)
          ? 'The external registry could not be reached.'
          : e.status === 507
            ? 'The server has no room for the files.'
            : e.status === 403
              ? 'Your access does not allow this.'
              : '');
  return known ? `${known} ${errorMessage(e)}` : errorMessage(e);
}

/** The outcome of a finished task in words. */
export function taskOutcome(t: SourceTask): string | null {
  if (t.state === 'cancelled')
    return t.kind === 'source-load' || t.kind === 'source-mirror'
      ? 'Cancelled without a commit. A retry continues the saved transfer.'
      : 'Cancelled. A retry continues the saved transfer.';
  if (t.state === 'failed') {
    const error = t.detail?.error as { code?: string; error?: string } | undefined;
    const known = error?.code ? REFUSALS[error.code] : undefined;
    const said = error?.error ?? t.message ?? 'The source operation failed.';
    return known ? `${known} ${said}` : said;
  }
  if (t.state !== 'done') return null;
  const result = (t.detail?.result ?? {}) as Record<string, unknown>;
  if (t.kind === 'source-check') {
    const said = CHECK_RESULTS[result.result as CheckResult]?.label;
    return said ? `${said}.` : 'Done.';
  }
  if (t.kind === 'source-mirror' && typeof result.commit === 'number')
    return result.changed === false
      ? 'The mirror already held this version.'
      : `Published in commit ${result.commit}.`;
  if (t.kind === 'source-fetch' && Array.isArray(result.files))
    return `The source store holds ${fmtCount(result.files.length, 'file')}.`;
  if (t.kind === 'source-pin' && Array.isArray(result.files))
    return result.files.length
      ? `Pinned ${fmtCount(result.files.length, 'checksum')}. Later loads are verified against ${result.files.length === 1 ? 'it' : 'them'}.`
      : 'Every file already had a checksum.';
  const receipt = result.receipt as { commit?: { seq?: number } } | undefined;
  return receipt?.commit?.seq != null ? `Loaded in commit ${receipt.commit.seq}.` : 'Done.';
}
