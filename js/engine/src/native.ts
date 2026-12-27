import { createRequire } from 'node:module';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

// The addon's classes and functions as crates/sparkles-node exports them. Options,
// arguments and results cross as JSON text, and unsigned 64-bit numbers as decimal text.

/** A cancellation token that native calls poll. */
export interface NativeCancellation {
  cancel(): void;
  /** Register the DESCRIBE callback of this token's query, for `describe.callback`. */
  describe(callback: (resource: string | null) => string): number;
}
/**
 * A batch of a result: the terms' text and one array with a header, the term entries
 * and the cells, as `wireTerms` in the common package describes.
 */
export interface NativeBatch {
  text: string;
  data: Uint32Array;
}
/** A query result that JavaScript pulls in batches. */
export interface NativeResult {
  summary(): string;
  plan(): string | null;
  info(): string;
  close(): Promise<void>;
  stats(): Promise<string>;
  /** the next batch, or null once the result is drained */
  nextBatch(maxRows: number, maxBytes: number): Promise<NativeBatch | null>;
  /** the first batch, when the call that made the result computed it; given once */
  takeFirst(): NativeBatch | null;
}
export interface NativeTransaction {
  algorithmStats(request: string, options: string, cancel: NativeCancellation): Promise<string>;
  /**
   * Insert or remove the quads of a request that `TermCache` encoded, answering the number
   * that changed: at once when the write runs on this thread or the transaction's thread
   * answers within microseconds, else through a promise.
   */
  writeHandles(
    insert: boolean,
    s: number,
    p: number,
    o: number,
    g: number,
  ): number | Promise<number>;
  write(insert: boolean, text: string, data: Uint32Array): number | Promise<number>;
  query(text: string, options: string, cancel: NativeCancellation): Promise<NativeResult>;
  update(text: string, options: string, cancel: NativeCancellation): Promise<string>;
  matched(pattern: string, firstRows?: number, firstBytes?: number): Promise<NativeResult>;
  /** a match of a `TermCache` pattern, read before the call returns */
  matchedRequest(
    text: string,
    data: Uint32Array,
    firstRows: number,
    firstBytes: number,
  ): Promise<NativeResult>;
  /**
   * remove every quad that `matchedRequest` gives for a `TermCache` pattern; the number
   * removed, as decimal text
   */
  removeMatching(text: string, data: Uint32Array, cancel: NativeCancellation): Promise<string>;
  end(commit: boolean): Promise<string>;
}
export interface NativeByteStream {
  readonly contentType: string;
  next(): Promise<Buffer | null>;
  close(): void;
}
export interface NativeUpload {
  push(bytes: Buffer): Promise<void>;
  finish(onProgress?: NativeProgressCallback): Promise<string>;
  /** resolves once the load's worker has stopped, without ending the upload */
  stopped(): Promise<void>;
  abort(): void;
}
export type NativeProgressCallback = (fraction: number, message: string) => void;
export interface NativePreparedQuery {
  info(): string;
  execute(options: string, cancel: NativeCancellation): Promise<NativeResult>;
  close(): void;
}
export interface NativeProbes {
  containsAllTerms(text: string, data: Uint32Array): Uint32Array | Promise<Uint32Array>;
  close(): void;
}
export interface NativeDataset {
  live(
    query: string,
    after?: string,
  ): Promise<{ nextEvent(): Promise<string | null>; close(): void }>;
  identity(): string;
  contextIdentity(): string;
  close(): Promise<void>;
  path(): string | null;
  count(): Promise<string>;
  countPattern(pattern: string): Promise<string>;
  /**
   * a match of a `TermCache` pattern with its first batch, computed on this thread for a
   * dataset in memory: the batch alone when it holds every quad; null for a dataset on disk
   */
  matchedTerms(
    text: string,
    data: Uint32Array,
    firstRows: number,
    firstBytes: number,
  ): NativeBatch | NativeResult | null;
  /** whether the quad of a `TermCache` request is there, in memory; null for a dataset on disk */
  containsHandles(s: number, p: number, o: number, g: number): boolean | null;
  containsTerms(text: string, data: Uint32Array): boolean | null;
  probes(): NativeProbes;
  matched(pattern: string, firstRows?: number, firstBytes?: number): Promise<NativeResult>;
  /** a match of a `TermCache` pattern on the pool, read before the call returns */
  matchedRequest(
    text: string,
    data: Uint32Array,
    firstRows: number,
    firstBytes: number,
  ): Promise<NativeResult>;
  /**
   * the non-empty named graphs, each `I` and an IRI or `B` and a blank node label, as
   * stored, which a lenient load does not check
   */
  graphNames(): Promise<string[]>;
  /**
   * insert or remove the one quad of a `TermCache` request in a transaction of its own;
   * whether it changed
   */
  writeOneHandles(
    insert: boolean,
    s: number,
    p: number,
    o: number,
    g: number,
    cancel: NativeCancellation,
  ): Promise<boolean>;
  writeOne(
    insert: boolean,
    text: string,
    data: Uint32Array,
    cancel: NativeCancellation,
  ): Promise<boolean>;
  query(text: string, options: string, cancel: NativeCancellation): Promise<NativeResult>;
  prepare(text: string, options: string): Promise<NativePreparedQuery>;
  update(text: string, options: string, cancel: NativeCancellation): Promise<string>;
  begin(options: string, cancel: NativeCancellation): Promise<NativeTransaction>;
  waitCommit(after: string, cancel: NativeCancellation): Promise<string>;
  runQuery(
    name: string,
    params: string,
    version: string | null | undefined,
    options: string,
    cancel: NativeCancellation,
  ): Promise<NativeResult>;
  cloneMemory(
    name: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<NativeDataset>;
  clonedJobs(): string | null;
  branch(name: string): Promise<NativeDataset>;
  admin(
    op: string,
    args: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<string>;
  backups(
    repository: NativeRepository,
    op: string,
    args: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<string>;
  loadStart(
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
    held?: boolean,
  ): Promise<NativeUpload>;
  /**
   * load text or bytes held whole; a view of a `SharedArrayBuffer` is refused, and is
   * copied first
   */
  loadBuffer(
    input: string | Uint8Array,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<string>;
  loadPaths(
    paths: string[],
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<string>;
  dumpStream(options: string, cancel: NativeCancellation): NativeByteStream;
  dumpFile(path: string, options: string, cancel: NativeCancellation): Promise<string>;
  queryStream(text: string, options: string, cancel: NativeCancellation): Promise<NativeByteStream>;
}
export interface NativeReservationHandle {
  close(): void;
}
export interface NativeRepository {
  admin(op: string, args: string, cancel: NativeCancellation): Promise<string>;
  close(): void;
}
export interface NativeCatalog {
  reserve(name: string, kind: string, holder: string): Promise<NativeReservationHandle>;
  cloneDataset(
    source: string,
    name: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<NativeDataset>;
  dataset(op: string, args: string): Promise<NativeDataset | null>;
  admin(op: string, args: string): Promise<string>;
  close(): void;
  runPolicy(
    policy: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<string>;
  applyRetention(policy: string, dryRun: boolean): Promise<string>;
  repository(name: string): Promise<NativeRepository>;
  restore(
    repository: NativeRepository,
    name: string,
    target: string,
    options: string,
    cancel: NativeCancellation,
    onProgress?: NativeProgressCallback,
  ): Promise<NativeDataset>;
}
export interface NativeRdfParser {
  push(bytes: Buffer): Promise<void>;
  end(): void;
  nextQuads(): Promise<string[] | null>;
  close(): void;
}
export interface NativeRdfSerializer {
  push(quad: string[]): Promise<void>;
  end(): void;
  nextBytes(): Promise<Buffer | null>;
  close(): void;
}
/** The addon module. */
export interface NativeModule {
  Cancellation: new () => NativeCancellation;
  NativeDataset: {
    memory(options: string): NativeDataset;
    open(path: string, options: string): Promise<NativeDataset>;
  };
  NativeCatalog: {
    memory(options: string): NativeCatalog;
    open(path: string, options: string): Promise<NativeCatalog>;
    inspect(path: string): Promise<string>;
  };
  NativeRepository: {
    open(config: string, init: boolean): Promise<NativeRepository>;
  };
  NativeRdfParser: new (options: string, cancel: NativeCancellation) => NativeRdfParser;
  NativeRdfSerializer: new (options: string, cancel: NativeCancellation) => NativeRdfSerializer;
  buildInfo(): string;
  utility(op: string, args: string): Promise<string>;
  setMaxConcurrentQueries(limit: number): void;
}

const require = createRequire(import.meta.url);
const libc =
  process.platform === 'linux' &&
  !(process.report?.getReport() as { header?: { glibcVersionRuntime?: string } })?.header
    ?.glibcVersionRuntime
    ? 'musl'
    : 'gnu';
const target = `${process.platform}-${process.arch}${process.platform === 'linux' ? '-' + libc : process.platform === 'win32' ? '-msvc' : ''}`;
const override = process.env.SPARKLES_NODE_NATIVE;
const local = fileURLToPath(new URL(`../native/sparkles.${target}.node`, import.meta.url));
export const native: NativeModule = override
  ? require(override)
  : existsSync(local)
    ? require(local)
    : require(`@sparkles-rdf/engine-${target}`);
