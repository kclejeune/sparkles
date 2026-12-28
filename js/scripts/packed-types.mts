import {
  Dataset,
  Catalog,
  Repository,
  factory,
  type ClonedJobs,
  type CommitReceipt,
  type RDF,
  type SparqlDataset,
  type UpdateOptions,
  parseQuery,
  parseUpdate,
  checkData,
  checkIri,
  checkLangtag,
  convertGeometries,
  format,
  lint,
  previewSchedule,
  type BackupPolicy,
  type PolicyRun,
  type RetentionReport,
} from '@sparkles-rdf/engine';
import { SparklesClient, type UpdatePreview } from '@sparkles-rdf/client';
const local = Dataset.memory();
const ds: SparqlDataset = local;
const term: RDF.NamedNode = factory.namedNode('urn:typed');
const emptyLiteral: RDF.Literal = factory.literal();
const missing: null = factory.fromTerm(null) ?? factory.fromQuad(undefined);
void emptyLiteral;
void missing;
const rows = await ds.select('SELECT * {?s ?p ?o}');
for await (const row of rows) {
  const value: RDF.Term | undefined = row.get('x');
  void value;
}
const result = await ds.update('INSERT DATA {}');
const receipt: CommitReceipt | undefined = result.receipt;
void receipt;
void term;
void Catalog;
void Repository;
const info = await local.info();
const count: bigint = info.quads;
void count;
const snapshot = await local.snapshots.create('typed');
const seq: bigint = snapshot.snapshot.seq;
void seq;
const algorithm = { algorithm: 'wcc', projection: { predicates: ['urn:p'] } };
await local.algorithms.stats(algorithm, { at: seq });
await local.transaction(async (tx) => {
  await tx.algorithmStats(algorithm, { maxMemoryBytes: 1024 });
  // @ts-expect-error A write transaction always reads its private snapshot.
  await tx.algorithmStats(algorithm, { at: seq });
});
await local.branches.create('draft');
const branch: Dataset = await local.branches.open('draft');
await branch.close();
await local.settings.describe.set({ mode: 'cbd' });
await local.validation.guard.get();
const head = await local.history.commit();
const commit: bigint | undefined = head?.seq;
void commit;
const client = new SparklesClient('http://localhost:3000');
const remote = client.dataset('typed');
const preview: UpdatePreview = await remote.previewUpdate('INSERT DATA {}', { changes: 1 });
const candidate: bigint = preview.commit.seq;
const candidateKind: string = preview.commit.kind;
const candidateRef: string = preview.commit.ref;
const candidateGeneration: string = preview.commit.generation;
const candidateBulk: boolean = preview.commit.bulk;
const candidateExact: boolean | undefined = preview.commit.exact;
void candidate;
void candidateKind;
void candidateRef;
void candidateGeneration;
void candidateBulk;
void candidateExact;
await remote.batch(['INSERT DATA {}', 'DELETE DATA {}'] as const);
await remote.batch((batch): void => batch.update('INSERT DATA {}'));
// @ts-expect-error Remote collectors cannot await or return promises.
await remote.batch(async (batch) => batch.update('INSERT DATA {}'));
// @ts-expect-error A collector that returns a promise on any path is asynchronous.
await remote.batch(() => (Math.random() > 0.5 ? Promise.resolve() : undefined));
await client.api.GET('/api/v1/datasets');
await client.api.POST('/api/v1/datasets', { body: { dbName: 'typed', dbType: 'mem' } });
await local.close();
const parsedQuery: string = await parseQuery('ASK {}', { prefixes: { ex: 'urn:' } });
const parsedUpdate: string = await parseUpdate('INSERT DATA {}');
const issue = await checkData('', 'ttl');
const line: bigint | null | undefined = issue?.line;
const cursor: number | null = (
  await format('ASK {}', 'sparql', { cursor: 0, directiveStyle: 'turtle' })
).cursor;
const level: 'error' | 'warning' | 'info' | 'hint' | undefined = (await lint('ASK {}', 'sparql'))
  .diagnostics[0]?.severity;
const errors: string[] = (await checkIri('urn:typed')).errors;
const tag: string | null = (await checkLangtag('en-us')).canonical;
const geometry = (
  await convertGeometries([
    { value: 'POINT(1 2)', datatype: 'http://www.opengis.net/ont/geosparql#wktLiteral' },
  ])
)[0];
const future: string[] = await previewSchedule('every 6h', { count: 1, after: new Date() });
async function clones(ds: Dataset, cat: Catalog, options: { jobs?: boolean }) {
  const plain: Promise<void> = ds.cloneTo('plain');
  const counts: ClonedJobs = await ds.cloneTo('copy', { jobs: true });
  const either: ClonedJobs | null = await ds.cloneTo('either', options);
  // Uses of the signature that the jobs option widened keep their types.
  const update: UpdateOptions = { timeout: 1000 };
  const optional: Promise<void> = ds.cloneTo('update', update);
  const off: Promise<void> = ds.cloneTo('off', { jobs: false });
  const result: ReturnType<Dataset['cloneTo']> = Promise.resolve();
  const args: Parameters<Dataset['cloneTo']> = ['args', update];
  const called: Promise<void> = ds.cloneTo.call(ds, 'call', update);
  const applied: Promise<void> = ds.cloneTo.apply(ds, args);
  const bound: (path: string, options?: UpdateOptions) => Promise<void> = ds.cloneTo.bind(ds);
  // @ts-expect-error The job records need a boolean.
  void ds.cloneTo('bad', { jobs: 'copy' });
  // @ts-expect-error A catalog clones a whole dataset.
  void cat.clone('a', 'b', { jobs: true, graphs: ['urn:g'] });
  void [optional, off, result, called, applied, bound];
  const memory: ClonedJobs | null = (await ds.cloneToMemory('memory', { jobs: true })).clonedJobs;
  const paused: number | undefined = (await cat.clone('a', 'b', { jobs: true })).clonedJobs?.paused;
  void [plain, counts, either, memory, paused];
}
void clones;
async function catalogHelpers(cat: Catalog, policy: BackupPolicy) {
  const run: PolicyRun = await cat.runPolicy(policy, { timeout: 1000 });
  const report: RetentionReport = await cat.applyRetention(policy);
  const bytes: bigint | undefined = run.datasets[0]?.addedBytes;
  const logical: bigint | undefined = report.keep[0]?.logicalBytes;
  const files: { name: string; path: string }[] = await cat.backupFiles();
  const claim = await cat.reserve('new', 'clone', 'typed');
  claim.close();
  await cat.repositories.withFixed([{ name: 'archive', type: 'fs', path: './backups' }]);
  void bytes;
  void logical;
  void files;
}
void parsedQuery;
void parsedUpdate;
void line;
void cursor;
void level;
void errors;
void tag;
void geometry;
void future;
void catalogHelpers;

// New bounded diagnostics and additive legacy provenance are public consumer types.
import type {
  ClassificationExcluded,
  OntologyFrameClassification,
  OntologyClassification,
  KeptClassification,
} from '@sparkles-rdf/engine';
declare const frameClassification: OntologyFrameClassification;
const excluded: ClassificationExcluded = frameClassification.frame.excluded.items[0]!;
if (excluded.gap.kind === 'omitted') {
  const rule: string = excluded.gap.rule;
  void rule;
} else {
  const reason: string = excluded.gap.reason;
  void reason;
}
declare const legacyClassification: OntologyClassification;
const sourceCommit: bigint = legacyClassification.classificationSource.commit;
const resultId: string = legacyClassification.resultId;
declare const keptClassification: KeptClassification;
for (const row of keptClassification.page?.items ?? []) {
  if ('gap' in row) {
    const kind: 'omitted' | 'partiallyUsed' = row.gap.kind;
    void kind;
  }
}
void sourceCommit;
void resultId;
