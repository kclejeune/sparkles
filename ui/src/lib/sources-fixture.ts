// Catalog records for the unit tests and the browser tests of the Sources pages.
import type {
  Resource,
  ResourceList,
  ResourceUsage,
  SourceAction,
  SourceSchedule,
  SourceTask,
} from './sources-api';

export const READER: SourceAction[] = [];
export const WRITER: SourceAction[] = [
  'edit',
  'delete',
  'add-version',
  'schedule',
  'check',
  'remove-version',
  'retire',
  'fetch',
  'load',
  'mirror',
];
const by = { at: '2026-12-01T08:00:00Z', by: 'user:ana' };
export const digest = (c: string) => c.repeat(64);

export function resource(id: string, over: Partial<Resource> = {}): Resource {
  return {
    id,
    kind: 'source',
    title: `Title of ${id}`,
    license: 'CC-BY-4.0',
    licenseClass: 'attribution',
    ownership: 'owned',
    created: by,
    modified: by,
    versions: ['1', '2'].map((version) => ({
      version,
      added: by,
      distributions: [
        { url: `https://example.org/${id}-${version}.nt`, sha256: digest(version), byteSize: 4096 },
      ],
    })),
    access: { tier: 'read-write', actions: [...WRITER] },
    ...over,
  };
}

export const readOnly = (r: Resource): Resource => ({
  ...r,
  access: { tier: 'read-only', actions: [] },
});

export const list = (resources: Resource[], create: string[] = ['*']): ResourceList => ({
  access: { admin: create.includes('*'), create },
  resources,
});

export function usage(
  r: Resource,
  bindings: { dataset: string; graph: string; version?: string; mirror?: boolean }[] = [],
): ResourceUsage {
  const bound = bindings.map((b) => ({
    commit: 7,
    version: '1',
    mirror: false,
    logicalBytes: 4096,
    ...b,
    sha256: digest(b.version ?? '1'),
  }));
  return {
    resource: r.id,
    versions: r.versions.map((v) => ({
      version: v.version,
      files: (v.distributions ?? []).map((d) => ({
        url: d.url,
        sha256: d.sha256,
        logicalBytes: d.byteSize ?? null,
        storedBytes: v.version === '1' ? 1024 : null,
        pinned: false,
      })),
    })),
    bindings: bound,
    complete: true,
    logicalBytes: 4096 * bound.length,
    storedBytes: 1024,
  };
}

export const schedule = (id: string, over: Partial<SourceSchedule> = {}): SourceSchedule => ({
  resource: id,
  creator: 'user:ana',
  intervalSeconds: 86_400,
  promote: false,
  watch: null,
  lastCheck: { at: by.at, result: 'unchanged' },
  nextCheck: null,
  proposal: null,
  failures: 0,
  retryAt: null,
  fetchedToday: 0,
  dailyLimit: 1024 ** 3,
  ...over,
});

type Progress = NonNullable<SourceTask['detail']>['progress'];
export function sourceTask(
  over: Partial<Omit<SourceTask, 'detail' | 'progress' | 'error' | 'result'>> & {
    progress?: Partial<Progress>;
    error?: Record<string, unknown>;
    result?: Record<string, unknown>;
  } = {},
): SourceTask {
  const { progress, error, result, ...task } = over;
  return {
    id: '1',
    kind: 'source-load',
    dataset: 'org',
    state: 'running',
    startedAt: '2026-12-01T08:00:00Z',
    cancellable: true,
    phase: 'transferring',
    detail: {
      progress: {
        phase: 'transferring',
        resource: 'obo-go',
        version: '2',
        source: 1,
        sources: 1,
        receivedBytes: 1024,
        totalBytes: 4096,
        resumedFrom: null,
        reused: false,
        ...progress,
      },
      ...(error ? { error } : {}),
      ...(result ? { result } : {}),
    },
    ...task,
  };
}
