import createOpenApiClient from 'openapi-fetch';
import type { paths, components } from './openapi.js';
import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  factory,
  InvalidInputError,
  UnsupportedError,
  NotFoundError,
  PermissionDeniedError,
  ConflictError,
  BusyError,
  CancelledError,
  BudgetExceededError,
  SparqlSyntaxError,
  RdfSyntaxError,
  QueryTimeoutError,
  SparklesError,
  WriteRejectedError,
  receiptOf,
  unsigned,
  type QueryOptions,
  type QueryDefaults,
  type QueryAdministration,
  type QuerySetting,
  type DescribeOptions,
  type OperationOptions,
  describeOptions,
  aggregateSetting,
  snapshotDefaults,
  resolveQueryOptions,
  supportedOptions,
  updateKeys,
  type UpdateOptions,
  type BindingsResult,
  type QuadsResult,
  type QueryResult,
  type UpdateResult,
  type CommitReceipt,
  type SparqlDataset,
} from '@sparkles-rdf/common';
import { jsonRows, parseNQuad } from './parsers.js';
import { batchText, validPrefix } from './batch.js';
import {
  advertisesPreview,
  previewMediaType,
  previewOutcome,
  readUpdatePreview,
  type UpdatePreview,
  type UpdatePreviewOptions,
} from './preview.js';
import {
  BodyReader,
  checkSignal,
  controlled,
  delay,
  fetchControlled,
  operationSignal,
} from './transport.js';
export * from '@sparkles-rdf/common';
export type { paths, components };
export type InferencePolicy = components['schemas']['QueryReasoningSetting'];
/** What a read answered from (spec C35). No route returns it yet. */
export type ReadReceiptV1 = components['schemas']['ReadReceiptV1'];
export type { UpdatePreview, UpdatePreviewOptions };

export interface BatchOptions extends UpdateOptions {
  /** Refuse the complete request locally if its UTF-8 body exceeds this many bytes. */
  maxRequestBytes?: number;
}

type BatchCollector = { update(text: string): void };

export interface RemoteCommit {
  seq: bigint;
  parent?: bigint | null;
  inserted?: bigint;
  deleted?: bigint;
  quads?: bigint;
  [key: string]: unknown;
}
export interface RemoteCommitPage {
  dataset: string;
  datasetId: string;
  head: bigint;
  firstRetained: bigint;
  complete: boolean;
  oldestReconstructable?: bigint | null;
  commits: RemoteCommit[];
  next: string | null;
  [key: string]: unknown;
}

export interface ClientOptions {
  queryDefaults?: QueryDefaults;
  token?: string;
  basic?: { username: string; password: string };
  credentials?: RequestCredentials;
  fetch?: typeof fetch;
  csrfToken?: string | (() => string | undefined | Promise<string | undefined>);
  maxRetries?: number;
  /** Maximum milliseconds waiting for each response chunk, separate from the operation timeout. */
  transferIdleTimeout?: number;
}
// Stop reading at the byte boundary even when the server never closes the body.
// A prefix is never a trusted error document, even if it happens to be valid JSON.
async function diagnosticText(response: Response): Promise<string | undefined> {
  if (!response.body) return '';
  const reader = response.body.getReader();
  const decoder = new TextDecoder('utf-8');
  let remaining = 64 * 1024;
  let text = '';
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value.byteLength > remaining) {
        void reader.cancel().catch(() => {});
        return undefined;
      }
      remaining -= value.byteLength;
      text += decoder.decode(value, { stream: true });
    }
    return text + decoder.decode();
  } catch (cause) {
    if (cause instanceof SparklesError) throw cause;
    void reader.cancel().catch(() => {});
    return undefined;
  } finally {
    reader.releaseLock();
  }
}

async function diagnostic(response: Response): Promise<Record<string, unknown>> {
  const text = await diagnosticText(response);
  if (text === undefined) return { truncated: true };
  try {
    const body: unknown = JSON.parse(text, (key, value, context?: { source?: string }) => {
      // Preserve the original integer spelling before a large u64 loses bits in Number.
      if (
        (key === 'limit' || key === 'requested') &&
        typeof value === 'number' &&
        !Number.isSafeInteger(value) &&
        context?.source
      )
        return context.source;
      return value;
    });
    if (body && typeof body === 'object' && !Array.isArray(body))
      return body as Record<string, unknown>;
    return {};
  } catch {
    const message = text.trim();
    return message ? { error: message.slice(0, 500) } : {};
  }
}

async function error(response: Response, safe: boolean): Promise<SparklesError> {
  const body = await diagnostic(response);
  const code = typeof body.code === 'string' ? body.code : undefined;
  const message =
    typeof body.detail === 'string'
      ? body.detail
      : typeof body.error === 'string'
        ? body.error
        : `${response.status} ${response.statusText}`;
  const details = {
    ...body,
    status: response.status,
    requestId:
      typeof body.requestId === 'string' ? body.requestId : response.headers.get('x-request-id'),
    retryable:
      safe &&
      body.retryable !== false &&
      code !== 'cancelled' &&
      code !== 'timeout' &&
      code !== 'query-timeout' &&
      body.writeOutcome !== 'unknown' &&
      body.writeOutcome !== 'committed' &&
      [429, 502, 503, 504].includes(response.status),
  };
  if (code === 'cancelled') return new CancelledError(message, details);
  if (code === 'timeout' || code === 'query-timeout')
    return new QueryTimeoutError(message, details);
  if (code === 'writer-busy' || code === 'busy') return new BusyError(message, details);
  if (code === 'budget-exceeded' || code === 'reasoning-budget' || typeof body.budget === 'string')
    return new BudgetExceededError(message, details);
  const classes: Record<
    number,
    new (message: string, details?: Record<string, unknown>) => SparklesError
  > = {
    401: PermissionDeniedError,
    403: PermissionDeniedError,
    404: NotFoundError,
    409: ConflictError,
    412: ConflictError,
    422: WriteRejectedError,
    408: QueryTimeoutError,
    504: QueryTimeoutError,
    507: BudgetExceededError,
  };
  if (response.status === 400)
    return body.line !== undefined
      ? new SparqlSyntaxError(message, details)
      : new InvalidInputError(message, details);
  return classes[response.status]
    ? new classes[response.status](message, details)
    : new SparklesError(message, code ?? 'ERR_SPARKLES_HTTP', details);
}
async function writeResult(response: Response): Promise<UpdateResult> {
  const requestId = response.headers.get('x-request-id');
  try {
    const text = await response.text();
    if (!text.trim())
      return { inserted: 0n, deleted: 0n, countsReported: false, ...(requestId && { requestId }) };
    const body = JSON.parse(text);
    if (!body || typeof body !== 'object' || Array.isArray(body))
      throw new TypeError('Expected a write response object');
    for (const key of ['inserted', 'deleted']) {
      if (
        key in body &&
        typeof body[key] !== 'number' &&
        !(typeof body[key] === 'string' && /^\d+$/.test(body[key]))
      )
        throw new TypeError('Malformed write count');
    }
    const receipt = receiptOf(body);
    if (
      ('receipt' in body || 'commit' in body || 'committed' in body) &&
      (!receipt || typeof receipt.committed !== 'boolean')
    )
      throw new TypeError('Malformed receipt');
    return {
      ...body,
      ...(requestId && { requestId }),
      inserted: BigInt(unsigned(body.inserted ?? receipt?.commit.inserted ?? 0, 'Remote inserted')),
      deleted: BigInt(unsigned(body.deleted ?? receipt?.commit.deleted ?? 0, 'Remote deleted')),
      receipt,
    };
  } catch (cause) {
    if (cause instanceof SparklesError) {
      cause.details = { ...cause.details, requestId, writeOutcome: 'unknown', retryable: false };
      throw cause;
    }
    const failure = new SparklesError('Cannot verify write receipt', 'ERR_SPARKLES_RECEIPT', {
      requestId,
      writeOutcome: 'unknown',
      retryable: false,
    });
    failure.cause = cause;
    throw failure;
  }
}

function auth(options: ClientOptions): Headers {
  const headers = new Headers();
  if (options.token) headers.set('authorization', 'Bearer ' + options.token);
  if (options.basic) {
    const bytes = new TextEncoder().encode(`${options.basic.username}:${options.basic.password}`);
    let text = '';
    for (const byte of bytes) text += String.fromCharCode(byte);
    headers.set('authorization', 'Basic ' + btoa(text));
  }
  return headers;
}
function httpUrl(value: string): URL {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new InvalidInputError('Expected an absolute HTTP URL');
  }
  if (!['http:', 'https:'].includes(url.protocol) || url.hash || url.username || url.password)
    throw new InvalidInputError('Expected an HTTP URL without credentials or a fragment');
  return url;
}
function absoluteIri(value: string): string {
  if (
    typeof value !== 'string' ||
    !/^[A-Za-z][A-Za-z0-9+.-]*:/.test(value) ||
    /[\u0000-\u0020<>"{}|\\^`]/u.test(value) ||
    /%(?![\da-f]{2})/i.test(value)
  )
    throw new InvalidInputError('Expected an absolute IRI');
  for (const c of value) {
    const n = c.codePointAt(0)!;
    if (n >= 0xd800 && n <= 0xdfff)
      throw new InvalidInputError('IRI contains an invalid Unicode scalar');
  }
  return value;
}
function withParams(path: string, params: URLSearchParams): string {
  const absolute = /^https?:\/\//.test(path);
  const url = new URL(path, 'http://sparkles.invalid');
  for (const key of new Set(params.keys())) url.searchParams.delete(key);
  for (const [key, value] of params) url.searchParams.append(key, value);
  return absolute ? url.href : url.pathname + url.search;
}
function prologue(text: string, options: QueryOptions | UpdateOptions): string {
  if (typeof text !== 'string') throw new InvalidInputError('SPARQL text must be a string');
  const lines: string[] = [];
  if (options.baseIri !== undefined) lines.push(`BASE <${absoluteIri(options.baseIri)}>`);
  for (const [prefix, iri] of Object.entries(options.prefixes ?? {})) {
    // SPARQL PN_PREFIX. Its final character cannot be a dot.
    if (!validPrefix(prefix)) throw new InvalidInputError('Invalid SPARQL prefix name');
    lines.push(`PREFIX ${prefix}: <${absoluteIri(iri)}>`);
  }
  return lines.length ? lines.join('\n') + '\n' + text : text;
}
function positive(value: number, name: string): string {
  if (!Number.isSafeInteger(value) || value <= 0)
    throw new InvalidInputError(`${name} must be a positive safe integer`);
  return unsigned(value, name);
}
function params(options: QueryOptions | UpdateOptions, sparkles: boolean): URLSearchParams {
  const p = new URLSearchParams();
  if (options.timeout !== undefined && sparkles && options.timeout > 0)
    p.set('timeout', String(options.timeout / 1000));
  for (const key of [
    'at',
    'includeInferred',
    'inference',
    'maxRows',
    'maxMemoryBytes',
    'maxRowsProduced',
    'describe',
    'aggregateErrors',
    'noCache',
  ] as const) {
    if (key in options && (options as QueryOptions)[key] !== undefined && !sparkles)
      throw new UnsupportedError(`Plain SPARQL endpoints do not support ${key}`);
  }
  const q = options as QueryOptions;
  if (q.execution !== undefined) {
    if (!sparkles) throw new UnsupportedError('Plain endpoints do not support execution');
    p.set('execution', q.execution);
  }
  if (q.unionDefaultGraph !== undefined)
    throw new UnsupportedError('Remote queries cannot override the union default graph setting');
  if (q.noCache !== undefined) {
    if (typeof q.noCache !== 'boolean') throw new InvalidInputError('noCache must be boolean');
    p.set('nocache', String(q.noCache));
  }
  if (q.at !== undefined) {
    const at =
      q.at instanceof Date
        ? 'time:' + q.at.toISOString()
        : typeof q.at === 'string'
          ? q.at
          : 'commit:' + unsigned(q.at);
    p.set('at', at);
  }
  if (q.includeInferred !== undefined) {
    if (typeof q.includeInferred !== 'boolean')
      throw new InvalidInputError('includeInferred must be boolean');
    p.set('reasoning', String(q.includeInferred));
  }
  if (q.inference !== undefined) {
    const { mode, profile, maxDerived } = q.inference;
    if (mode !== undefined) p.set('reasoning', mode === 'off' ? 'false' : mode);
    if (profile !== undefined) p.set('reasoningProfile', profile);
    if (maxDerived !== undefined) p.set('maxDerived', positive(maxDerived, 'maxDerived'));
  }
  if (q.maxRows !== undefined) p.set('max-rows', positive(q.maxRows, 'maxRows'));
  if (q.maxRowsProduced !== undefined)
    p.set('max-rows-produced', positive(q.maxRowsProduced, 'maxRowsProduced'));
  if (q.maxMemoryBytes !== undefined) {
    positive(q.maxMemoryBytes, 'maxMemoryBytes');
    if (q.maxMemoryBytes % (1 << 20))
      throw new UnsupportedError('Remote memory budgets must be a whole number of MiB');
    p.set('memory-mb', String(q.maxMemoryBytes / (1 << 20)));
  }
  if (q.describe !== undefined) {
    const parameters = {
      mode: 'describe',
      labels: 'describe-labels',
      reifiers: 'describe-reifiers',
      maxTriples: 'describe-max-triples',
      maxDepth: 'describe-max-depth',
    };
    for (const [key, value] of Object.entries(q.describe))
      if (value !== undefined) p.set(parameters[key as keyof typeof parameters], String(value));
  }
  if (q.aggregateErrors !== undefined) {
    if (!['jena', 'sparkles', 'spec'].includes(q.aggregateErrors))
      throw new InvalidInputError('aggregateErrors must be jena, sparkles or spec');
    p.set('aggregate-errors', q.aggregateErrors);
  }
  if (q.batchSize !== undefined || q.batchBytes !== undefined)
    throw new UnsupportedError('Remote results do not use native transfer batches');
  return p;
}
function writeHeaders(options: UpdateOptions, sparkles: boolean): Headers {
  if (options.dryRun) throw new UnsupportedError('Remote writes do not support dryRun');
  if (options.noWait !== undefined && typeof options.noWait !== 'boolean')
    throw new InvalidInputError('noWait must be boolean');
  if (options.noWait === true) throw new UnsupportedError('Remote writes do not support noWait');
  if (options.ifHead !== undefined)
    throw new UnsupportedError('Remote ifHead is unsupported; use graphs.put with an ETag');
  const h = new Headers();
  if (options.message !== undefined) {
    if (!sparkles)
      throw new UnsupportedError('Plain SPARQL endpoints do not support commit messages');
    if (typeof options.message !== 'string')
      throw new InvalidInputError('message must be a string');
    try {
      h.set('Sparkles-Commit-Message', "UTF-8''" + encodeURIComponent(options.message));
    } catch {
      throw new InvalidInputError('message contains an invalid Unicode scalar');
    }
  }
  return h;
}

// `fetch` reads these by name, so an object may also inherit them.
const INIT_KEYS = [
  ...[
    'method',
    'headers',
    'body',
    'signal',
    'redirect',
    'credentials',
    'cache',
    'mode',
    'referrer',
  ],
  ...['referrerPolicy', 'integrity', 'keepalive', 'duplex', 'priority', 'window', 'dispatcher'],
];
/** A copy of what `fetch` reads of `init`, whose body can be sent again when `replay` is set. */
function snapshotInit(init: RequestInit, replay: boolean): RequestInit {
  // each field is read once, since a getter may give another value the next time
  const copy: Record<string, unknown> = {};
  for (const key of INIT_KEYS) {
    const value = (init as Record<string, unknown>)[key];
    if (value !== undefined) copy[key] = value;
  }
  copy.headers = new Headers(copy.headers as HeadersInit | undefined);
  const { body } = copy;
  // the first request copies the body at once, so only a retry reads it again
  if (!replay) return copy;
  if (body instanceof ArrayBuffer) copy.body = body.slice(0);
  else if (ArrayBuffer.isView(body))
    copy.body = new Uint8Array(body.buffer, body.byteOffset, body.byteLength).slice();
  else if (body instanceof URLSearchParams) copy.body = new URLSearchParams(body);
  else if (body instanceof FormData) {
    const form = new FormData();
    for (const [name, value] of body)
      if (typeof value === 'string') form.append(name, value);
      else form.append(name, value, value.name);
    copy.body = form;
  }
  return copy;
}

/** The caller's signal of each typed administration request, which the request holds weakly. */
const requestSignals = new WeakMap<Request, AbortSignal>();
class ApiRequest extends Request {
  constructor(input: RequestInfo | URL, init?: RequestInit) {
    super(input, init);
    if (init?.signal) requestSignals.set(this, init.signal);
  }
}

export class SparklesClient {
  readonly api;
  private readonly defaults: QueryDefaults;
  /** @internal */
  queryOptions(options: QueryOptions) {
    const q = resolveQueryOptions(this.defaults, options);
    for (const key of [
      'allowMaterialization',
      'noWait',
      'bindings',
      'batchSize',
      'batchBytes',
      'unionDefaultGraph',
    ] as const)
      if (q[key] !== undefined) throw new UnsupportedError(`Remote queries do not support ${key}`);
    if (typeof q.describe === 'object' && q.describe.handler !== undefined)
      throw new UnsupportedError('Remote queries do not support a DESCRIBE callback');
    return q;
  }
  private transport: (
    input: RequestInfo | URL,
    init?: RequestInit,
    safe?: boolean,
  ) => Promise<Response>;
  readonly baseUrl: string;
  /** The origins that receive the configured credentials: the server's and the endpoint URLs'. */
  private trusted = new Set<string>();
  constructor(
    baseUrl: string,
    private options: ClientOptions = {},
  ) {
    this.defaults = snapshotDefaults(options.queryDefaults);
    this.options = options = { ...options, basic: options.basic && { ...options.basic } };
    const base = httpUrl(baseUrl);
    if (base.search)
      throw new InvalidInputError(
        'The server base URL cannot contain query parameters; use endpoint() for a plain SPARQL URL',
      );
    if (options.basic && options.token)
      throw new InvalidInputError('Choose bearer or basic authentication');
    if (
      options.maxRetries !== undefined &&
      (!Number.isSafeInteger(options.maxRetries) ||
        options.maxRetries < 0 ||
        options.maxRetries > 10)
    )
      throw new InvalidInputError('maxRetries must be between 0 and 10');
    if (
      options.transferIdleTimeout !== undefined &&
      (!Number.isSafeInteger(options.transferIdleTimeout) ||
        options.transferIdleTimeout <= 0 ||
        options.transferIdleTimeout > 0x7fffffff)
    )
      throw new InvalidInputError(
        'transferIdleTimeout must be an integer between 1 and 2147483647',
      );
    this.baseUrl = base.href.replace(/\/$/, '');
    this.trusted.add(base.origin);
    const fetcher = options.fetch ?? globalThis.fetch;
    this.transport = async (input, init, safe = false) => {
      const requestInit: (RequestInit & { duplex?: 'half' }) | undefined =
        init?.body instanceof ReadableStream ? { ...init, duplex: 'half' } : init;
      const request = new Request(input, requestInit);
      const signal =
        init?.signal ??
        (input instanceof Request ? requestSignals.get(input) : undefined) ??
        request.signal;
      checkSignal(signal);
      const mutatingMethod = !['GET', 'HEAD', 'OPTIONS'].includes(request.method);
      const write = !safe && mutatingMethod;
      const headers = new Headers(request.headers);
      // Credentials go only to configured origins, never to an absolute URL that a server
      // response (such as a page's next link) or a caller supplied for another host.
      const trusted = this.trusted.has(new URL(request.url).origin);
      if (trusted) auth(options).forEach((v, k) => headers.set(k, v));
      if (trusted && options.credentials === 'include' && mutatingMethod) {
        const provider = options.csrfToken;
        const supplied =
          typeof provider === 'function'
            ? await controlled(Promise.resolve().then(provider), signal)
            : provider;
        // Re-fetch rather than caching a session-bound token across login/logout.
        let token = supplied;
        if (token === undefined && new URL(request.url).origin === new URL(this.baseUrl).origin) {
          const who = await fetchControlled(
            fetcher,
            new Request(this.baseUrl + '/api/v1/auth/me', {
              credentials: 'include',
              headers: auth(options),
              signal,
            }),
            signal,
            options.transferIdleTimeout,
          );
          if (who.ok) token = ((await who.json()) as { csrfToken?: string }).csrfToken;
          else await who.body?.cancel();
        }
        if (token) headers.set('X-Sparkles-CSRF', token);
      }
      const outgoing = new Request(request, {
        headers,
        credentials: options.credentials ?? request.credentials,
        // Fetch can replay a buffered request before the caller sees a 307/308.
        // Preserve the stricter redirect mode on batch and preview requests.
        redirect: write && request.redirect === 'follow' ? 'manual' : request.redirect,
      });
      let sent = false;
      const send: typeof fetch = (input) => {
        sent = true;
        return fetcher(input);
      };
      try {
        const response = await fetchControlled(send, outgoing, signal, options.transferIdleTimeout);
        if (
          write &&
          (response.type === 'opaqueredirect' ||
            [301, 302, 303, 307, 308].includes(response.status))
        ) {
          void response.body?.cancel().catch(() => {});
          throw new SparklesError('Refusing to redirect a write', 'ERR_SPARKLES_HTTP', {
            status: response.status,
            requestId: response.headers.get('x-request-id'),
          });
        }
        return response;
      } catch (cause) {
        // A lost write response cannot establish whether the server committed.
        if (!write || !sent) throw cause;
        const failure =
          cause instanceof SparklesError
            ? cause
            : new SparklesError(
                cause instanceof Error ? cause.message : 'Write response lost',
                'ERR_SPARKLES_TRANSFER',
              );
        if (failure !== cause) failure.cause = cause;
        failure.details = { ...failure.details, writeOutcome: 'unknown', retryable: false };
        throw failure;
      }
    };
    this.api = createOpenApiClient<paths>({
      baseUrl: this.baseUrl,
      Request: ApiRequest,
      fetch: async (request) => {
        const response = await this.transport(request);
        if (response.ok || !response.body) return response;
        // openapi-fetch otherwise buffers the entire error with response.text().
        const text = await diagnosticText(response);
        const headers = new Headers(response.headers);
        headers.delete('content-length');
        headers.delete('content-encoding');
        return new Response(text ?? '{"truncated":true}', {
          status: response.status,
          statusText: response.statusText,
          headers,
        });
      },
    });
  }
  dataset(name: string, branch?: string): RemoteDataset {
    if (!name || /[\u0000-\u001f]/.test(name))
      throw new InvalidInputError('Dataset name is required');
    // A dot segment would normalize the request onto another path of the server.
    if (name === '.' || name === '..') throw new InvalidInputError('Invalid dataset name');
    if (branch !== undefined && !branch) throw new InvalidInputError('Branch name is required');
    return new RemoteDataset(this, name, branch);
  }
  static endpoint(
    url: string,
    options: ClientOptions & { updateUrl?: string; graphStoreUrl?: string } = {},
  ): RemoteDataset {
    const endpoint = httpUrl(url);
    const client = new SparklesClient(endpoint.origin, options);
    if (options.updateUrl) client.trusted.add(httpUrl(options.updateUrl).origin);
    if (options.graphStoreUrl) client.trusted.add(httpUrl(options.graphStoreUrl).origin);
    return new RemoteDataset(
      client,
      undefined,
      undefined,
      endpoint.href,
      options.updateUrl,
      options.graphStoreUrl,
    );
  }
  async request(
    path: string,
    init: RequestInit = {},
    safe = false,
    acceptError?: (response: Response) => boolean,
  ): Promise<Response> {
    const url = /^https?:\/\//.test(path) ? path : this.baseUrl + path;
    // A retry must send what the caller asked for, whatever becomes of its object meanwhile.
    const retries = safe ? (this.options.maxRetries ?? 3) : 0;
    init = snapshotInit(init, retries > 0);
    for (let attempt = 0; ; attempt++) {
      checkSignal(init.signal);
      const response = await this.transport(url, init, safe);
      if (safe && [429, 502, 503, 504].includes(response.status) && attempt < retries) {
        const after = response.headers.get('retry-after');
        const wait = after
          ? /^\d+$/.test(after)
            ? Number(after) * 1000
            : Math.max(0, Date.parse(after) - Date.now())
          : Math.random() * (250 * 2 ** attempt);
        if (!Number.isFinite(wait) || wait > 60_000) {
          const failure = await error(response, safe);
          checkSignal(init.signal);
          throw failure;
        }
        if (
          response.headers.get('content-type')?.split(';')[0].trim().toLowerCase().endsWith('json')
        ) {
          const failure = await error(response, safe);
          checkSignal(init.signal);
          if (!failure.details.retryable) throw failure;
        } else {
          void response.body?.cancel().catch(() => {});
        }
        await delay(wait, init.signal);
        continue;
      }
      if (!response.ok && response.status !== 304 && !acceptError?.(response)) {
        const failure = await error(response, safe);
        checkSignal(init.signal);
        throw failure;
      }
      return response;
    }
  }
}

class RemoteResult<T> implements AsyncIterable<T>, AsyncIterator<T> {
  readonly #variables: readonly RDF.Variable[];
  private stopped = false;
  private queue: Promise<unknown> = Promise.resolve();
  private closing?: Promise<void>;
  constructor(
    readonly type: 'bindings' | 'quads',
    private iterator: AsyncIterator<T>,
    private reader: BodyReader,
    variables: readonly RDF.Variable[] = [],
  ) {
    this.#variables = variables;
  }
  get variables(): readonly RDF.Variable[] {
    return this.#variables;
  }
  [Symbol.asyncIterator]() {
    return this;
  }
  next(): Promise<IteratorResult<T>> {
    const next = this.queue.then(async () => {
      if (this.stopped) return { done: true, value: undefined } as IteratorResult<T>;
      try {
        const result = await this.iterator.next();
        if (this.stopped || result.done) {
          await this.close();
          return { done: true, value: undefined } as IteratorResult<T>;
        }
        return result;
      } catch (e) {
        const closed = this.stopped;
        await this.close();
        if (closed) return { done: true, value: undefined } as IteratorResult<T>;
        throw e;
      }
    });
    this.queue = next.catch(() => {});
    return next;
  }
  async return(): Promise<IteratorResult<T>> {
    await this.close();
    return { done: true, value: undefined };
  }
  close(): Promise<void> {
    if (this.closing) return this.closing;
    this.stopped = true;
    return (this.closing = (async () => {
      await this.reader.cancel();
      try {
        await this.iterator.return?.();
      } finally {
        this.reader.release();
      }
    })());
  }
  async toArray() {
    const rows: T[] = [];
    for await (const row of this) rows.push(row);
    return rows;
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}

export class RemoteDataset implements SparqlDataset, QueryAdministration {
  readonly settings = {
    describe: this.setting<DescribeOptions>('describe', describeOptions, (value) => {
      const { source: _source, modes: _modes, maxDepth, maxTriples, ...rest } = value;
      if (!rest.mode || typeof rest.labels !== 'boolean' || typeof rest.reifiers !== 'boolean')
        throw new InvalidInputError('Malformed DESCRIBE settings');
      return describeOptions({
        ...rest,
        ...(maxDepth == null ? {} : { maxDepth }),
        ...(maxTriples == null ? {} : { maxTriples }),
      });
    }),
    aggregateErrors: this.setting('aggregate-errors', aggregateSetting, aggregateSetting),
  };

  private setting<T>(
    kind: string,
    encode: (value: T) => T,
    decode: (value: any) => T,
  ): QuerySetting<T> {
    const call = async (
      method: 'GET' | 'PUT' | 'DELETE',
      options: OperationOptions = {},
      value?: T,
    ) => {
      if (this.name === undefined || this.branch !== undefined)
        throw new UnsupportedError('Query settings require an unbranched Sparkles dataset');
      supportedOptions(kind, options, ['timeout', 'signal']);
      const body = method === 'PUT' ? JSON.stringify(encode(value!)) : undefined;
      const response = await this.client.request(
        `/api/v1/datasets/${encodeURIComponent(this.name)}/settings/${kind}`,
        {
          method,
          signal: operationSignal(options),
          body,
          headers: body ? { 'content-type': 'application/json' } : undefined,
        },
        method === 'GET',
      );
      const result = await response.json().catch((cause) => {
        if (!(cause instanceof SyntaxError)) throw cause;
        throw new InvalidInputError(`Malformed ${kind} response`);
      });
      if (!result || typeof result !== 'object' || Array.isArray(result))
        throw new InvalidInputError(`Malformed ${kind} response`);
      return decode(result);
    };
    return {
      get: (o) => call('GET', o),
      set: (v, o) => call('PUT', o, v),
      reset: (o) => call('DELETE', o),
    };
  }

  readonly graphs;
  constructor(
    private client: SparklesClient,
    readonly name?: string,
    readonly branch?: string,
    private queryUrl?: string,
    private updateUrl?: string,
    private gspUrl?: string,
  ) {
    this.graphs = {
      get: (graph?: RDF.Term, options: QueryOptions = {}) =>
        this.graph('GET', graph, undefined, {}, options),
      put: (
        graph: RDF.Term | undefined,
        data: BodyInit,
        options: UpdateOptions & { contentType?: string; ifMatch?: string } = {},
      ) => this.graph('PUT', graph, data, options, options),
      post: (
        graph: RDF.Term | undefined,
        data: BodyInit,
        options: UpdateOptions & { contentType?: string } = {},
      ) => this.graph('POST', graph, data, options, options),
      delete: (graph?: RDF.Term, options: UpdateOptions = {}) =>
        this.graph('DELETE', graph, undefined, {}, options),
    };
  }
  private path(endpoint: string): string {
    if (this.name === undefined) {
      const url =
        endpoint === 'sparql'
          ? this.queryUrl
          : endpoint === 'update'
            ? this.updateUrl
            : this.gspUrl;
      if (!url) throw new UnsupportedError(`Plain endpoint has no ${endpoint} URL`);
      return url;
    }
    const dataset = encodeURIComponent(this.name);
    const path =
      endpoint === 'explain'
        ? `/api/v1/datasets/${dataset}/sparql/plan`
        : `/${dataset}/${endpoint}`;
    return `${path}${this.branch ? '?branch=' + encodeURIComponent(this.branch) : ''}`;
  }
  /** Explain the query with the same sparse overrides as a read. */
  async explain(
    text: string,
    options: QueryOptions = {},
  ): Promise<components['schemas']['Explain']> {
    if (this.name === undefined)
      throw new UnsupportedError('Plain endpoints do not support Explain');
    supportedOptions('Explain', options, [
      'signal',
      'timeout',
      'baseIri',
      'prefixes',
      'at',
      'includeInferred',
      'inference',
      'aggregateErrors',
      'noCache',
    ]);
    options = resolveQueryOptions({}, options);
    const response = await this.client.request(
      withParams(this.path('explain'), params(options, true)),
      {
        method: 'POST',
        signal: operationSignal(options),
        headers: { 'content-type': 'application/sparql-query', accept: 'application/json' },
        body: prologue(text, options),
      },
      true,
    );
    const result = await response.json().catch((cause) => {
      if (!(cause instanceof SyntaxError)) throw cause;
      const failure = new InvalidInputError('Malformed Explain response', {
        requestId: response.headers.get('x-request-id'),
      });
      failure.cause = cause;
      throw failure;
    });
    if (
      typeof result?.algebra !== 'string' ||
      !result.plan ||
      typeof result.plan !== 'object' ||
      Array.isArray(result.plan)
    )
      throw new InvalidInputError('Malformed Explain response', {
        requestId: response.headers.get('x-request-id'),
      });
    return result;
  }
  async query(text: string, options: QueryOptions = {}): Promise<QueryResult> {
    options = this.client.queryOptions(options);
    const signal = operationSignal(options),
      p = params(options, this.name !== undefined);
    for (const graph of options.defaultGraph ?? [])
      p.append('default-graph-uri', absoluteIri(graph));
    for (const graph of options.namedGraphs ?? []) p.append('named-graph-uri', absoluteIri(graph));
    const response = await this.client.request(
      withParams(this.path('sparql'), p),
      {
        signal,
        method: 'POST',
        headers: {
          'content-type': 'application/sparql-query',
          accept: 'application/sparql-results+json, application/n-quads;q=0.9',
        },
        body: prologue(text, options),
      },
      true,
    );
    const contentType = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
    if (!response.body) throw new RdfSyntaxError('Empty SPARQL response');
    if (contentType === 'application/sparql-results+json' || contentType === 'application/json') {
      const reader = new BodyReader(response.body, signal);
      const metadata: { variables?: readonly RDF.Variable[] } = {};
      const iterator = jsonRows(reader, metadata, options.factory ?? factory);
      try {
        // Prime through the head to one row. ASK is fully validated before return.
        const first = await iterator.next();
        if (first.done && typeof first.value === 'boolean') {
          await reader.cancel();
          reader.release();
          return { type: 'boolean', value: first.value };
        }
        const feed = (async function* () {
          if (!first.done) yield first.value;
          yield* iterator;
        })();
        return new RemoteResult<Bindings>(
          'bindings',
          feed,
          reader,
          metadata.variables,
        ) as BindingsResult;
      } catch (e) {
        await reader.cancel();
        reader.release();
        throw e;
      }
    }
    if (contentType !== 'application/n-quads' && contentType !== 'application/n-triples') {
      await response.body.cancel();
      throw new UnsupportedError(
        `Expected SPARQL JSON or N-Quads, received ${contentType ?? 'no content type'}`,
      );
    }
    return this.rdfResult(response, options, signal);
  }
  private rdfResult(response: Response, options: QueryOptions, signal?: AbortSignal): QuadsResult {
    const reader = new BodyReader(response.body!, signal),
      f = options.factory ?? factory;
    const iterator = (async function* () {
      const decoder = new TextDecoder('utf-8', { fatal: true });
      let text = '';
      while (true) {
        const r = await reader.read();
        try {
          text += decoder.decode(r.value, { stream: !r.done });
        } catch {
          throw new RdfSyntaxError('Invalid UTF-8 in N-Quads');
        }
        let newline: number;
        while ((newline = text.indexOf('\n')) >= 0) {
          if (newline > 64 << 20) throw new BudgetExceededError('N-Quads line exceeds 64 MiB');
          const line = text.slice(0, newline);
          text = text.slice(newline + 1);
          const quad = parseNQuad(line, f);
          if (quad) yield quad;
        }
        if (text.length > 64 << 20) throw new BudgetExceededError('N-Quads line exceeds 64 MiB');
        if (r.done) {
          const quad = parseNQuad(text, f);
          if (quad) yield quad;
          break;
        }
      }
    })();
    return new RemoteResult<RDF.Quad>('quads', iterator, reader) as QuadsResult;
  }
  async select(text: string, options: QueryOptions = {}) {
    const r = await this.query(text, options);
    if (r.type !== 'bindings') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected SELECT result');
    }
    return r;
  }
  async ask(text: string, options: QueryOptions = {}) {
    const r = await this.query(text, options);
    if (r.type !== 'boolean') {
      await r.close();
      throw new InvalidInputError('Expected ASK result');
    }
    return r.value;
  }
  describe(text: string, options: QueryOptions = {}) {
    return this.construct(text, options);
  }
  async construct(text: string, options: QueryOptions = {}) {
    const r = await this.query(text, options);
    if (r.type !== 'quads') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected graph result');
    }
    return r;
  }
  /** Submit one SPARQL Update request, which Sparkles executes atomically. */
  update(text: string, options: UpdateOptions = {}): Promise<UpdateResult> {
    return this.submitUpdate(text, options);
  }
  private async submitUpdate(
    text: string,
    options: BatchOptions,
    statements?: number,
  ): Promise<UpdateResult> {
    supportedOptions(
      'Update',
      options,
      statements === undefined ? updateKeys : [...updateKeys, 'maxRequestBytes'],
    );
    const signal = operationSignal(options),
      p = params(options, this.name !== undefined),
      headers = writeHeaders(options, this.name !== undefined);
    if (this.name !== undefined) p.set('receipt', 'true');
    headers.set('content-type', 'application/sparql-update');
    headers.set('accept', 'application/json');
    const bodyText = prologue(text, options);
    if (statements !== undefined && options.maxRequestBytes !== undefined) {
      const limit = options.maxRequestBytes;
      positive(limit, 'maxRequestBytes');
      const requestBytes = new TextEncoder().encode(bodyText).byteLength;
      if (requestBytes > limit)
        throw new BudgetExceededError(
          `Batch of ${statements} statements needs ${requestBytes} UTF-8 bytes, limit ${limit}`,
          { statements, requestBytes, limit },
        );
    }
    let response: Response;
    try {
      response = await this.client.request(withParams(this.path('update'), p), {
        signal,
        method: 'POST',
        redirect: statements === undefined ? undefined : 'error',
        headers,
        body: bodyText,
      });
    } catch (e) {
      if (statements === undefined || !(e instanceof SparklesError) || e.details.status !== 413)
        throw e;
      const requestBytes = new TextEncoder().encode(bodyText).byteLength;
      throw new BudgetExceededError(
        `Server refused a batch of ${statements} statements and ${requestBytes} UTF-8 bytes`,
        { ...e.details, statements, requestBytes },
      );
    }
    return writeResult(response);
  }
  /** Evaluate a Sparkles update and report its effects without committing. */
  async previewUpdate(text: string, options: UpdatePreviewOptions = {}): Promise<UpdatePreview> {
    if (this.name === undefined)
      throw new UnsupportedError('Plain SPARQL endpoints do not support Sparkles update previews');
    supportedOptions('Update preview', options, [...updateKeys, 'changes']);
    const signal = operationSignal(options);
    const body = prologue(text, options);
    const p = params(options, true);
    const headers = writeHeaders(options, true);
    if (options.changes !== undefined) {
      if (!Number.isInteger(options.changes) || options.changes < 0 || options.changes > 10_000)
        throw new InvalidInputError('changes must be an integer between 0 and 10000');
      p.set('changes', String(options.changes));
    }
    const discovery = await this.client.request(
      '/api/v1/openapi.json',
      { signal, headers: { accept: 'application/json' }, redirect: 'error', cache: 'no-store' },
      false,
      (reply) => reply.status === 404 || reply.status === 405,
    );
    let advertised = false;
    if (discovery.ok) {
      try {
        advertised = advertisesPreview(await discovery.json());
      } catch (error) {
        if (!(error instanceof SyntaxError)) throw error;
      }
    } else await discovery.body?.cancel();
    if (!advertised)
      throw new UnsupportedError('The server does not advertise Sparkles update previews');
    headers.set('content-type', previewMediaType);
    headers.set('accept', 'application/json');
    // Keep form delimiters out of the envelope even if a component mislabels its media type.
    const envelope = JSON.stringify({ previewUpdate: body }).replaceAll('&', '\\u0026');
    let response: Response;
    try {
      response = await this.client.request(
        withParams(this.path('update'), p),
        { signal, method: 'POST', headers, body: envelope, redirect: 'error' },
        false,
        (reply) => previewOutcome(reply) !== undefined,
      );
    } catch (error) {
      if (
        error instanceof SparklesError &&
        (error.details.status === 415 ||
          (error instanceof InvalidInputError &&
            error.details.status === 400 &&
            error.details.error === "missing 'update' parameter"))
      )
        throw new UnsupportedError(
          'The server does not support Sparkles update previews',
          error.details,
        );
      throw error;
    }
    return readUpdatePreview(response);
  }
  /** Assemble one SPARQL Update request from individual statements. */
  batch(updates: readonly string[], options?: BatchOptions): Promise<UpdateResult>;
  /** Collect statements synchronously, then submit one SPARQL Update request. */
  batch<T>(
    callback: (
      batch: BatchCollector,
    ) => T & (Extract<T, PromiseLike<unknown>> extends never ? unknown : never),
    options?: BatchOptions,
  ): Promise<UpdateResult>;
  async batch(
    input: readonly string[] | ((batch: BatchCollector) => unknown),
    options: BatchOptions = {},
  ): Promise<UpdateResult> {
    supportedOptions('Batch', options, [...updateKeys, 'maxRequestBytes']);
    writeHeaders(options, this.name !== undefined);
    let updates: readonly string[];
    if (typeof input === 'function') {
      const collected: string[] = [];
      const result = input({
        update(text) {
          collected.push(text);
        },
      });
      if (result && typeof (result as PromiseLike<unknown>).then === 'function') {
        void Promise.resolve(result).catch(() => {});
        throw new UnsupportedError('Remote batch callbacks must be synchronous');
      }
      updates = collected;
    } else {
      if (!Array.isArray(input)) throw new InvalidInputError('Expected an array of updates');
      updates = input;
    }
    const text = batchText(updates, this.name !== undefined);
    return this.submitUpdate(text, options, updates.length);
  }
  private graph(
    method: 'GET',
    graph: RDF.Term | undefined,
    body: undefined,
    metadata: {},
    options: QueryOptions,
  ): Promise<Response>;
  private graph(
    method: 'PUT' | 'POST' | 'DELETE',
    graph: RDF.Term | undefined,
    body: BodyInit | undefined,
    metadata: { contentType?: string; ifMatch?: string },
    options: UpdateOptions,
  ): Promise<CommitReceipt | undefined>;
  private async graph(
    method: string,
    graph: RDF.Term | undefined,
    body: BodyInit | undefined,
    metadata: { contentType?: string; ifMatch?: string },
    options: QueryOptions | UpdateOptions,
  ) {
    supportedOptions(
      'Graph Store',
      options,
      method === 'GET'
        ? ['signal', 'timeout', 'at']
        : [
            'signal',
            'timeout',
            'message',
            'ifHead',
            'dryRun',
            'noWait',
            ...(method === 'PUT'
              ? ['contentType', 'ifMatch']
              : method === 'POST'
                ? ['contentType']
                : []),
          ],
    );
    const signal = operationSignal(options),
      p = params(options, this.name !== undefined);
    if (!graph || graph.termType === 'DefaultGraph') p.set('default', '');
    else {
      if (graph.termType !== 'NamedNode')
        throw new InvalidInputError('A graph must be a NamedNode or DefaultGraph');
      p.set('graph', absoluteIri(graph.value));
    }
    const headers =
      method === 'GET'
        ? new Headers()
        : writeHeaders(options as UpdateOptions, this.name !== undefined);
    if (method !== 'GET' && this.name !== undefined) p.set('receipt', 'true');
    if (metadata.contentType) headers.set('content-type', metadata.contentType);
    if (metadata.ifMatch) headers.set('if-match', metadata.ifMatch);
    if (method === 'GET') headers.set('accept', 'application/n-quads, application/n-triples;q=0.9');
    const response = await this.client.request(
      withParams(this.path('data'), p),
      { signal, method, body, headers },
      method === 'GET',
    );
    if (method === 'GET') return response;
    return (await writeResult(response)).receipt;
  }
  async commits(
    options: {
      limit?: number;
      before?: number | bigint;
      after?: number | bigint;
      timeout?: number;
      signal?: AbortSignal;
    } = {},
  ) {
    supportedOptions('Commits', options, ['signal', 'timeout', 'before', 'after', 'limit']);
    if (this.name === undefined) throw new UnsupportedError('Plain endpoint has no history');
    if (options.before !== undefined && options.after !== undefined)
      throw new InvalidInputError('Choose before or after');
    const p = new URLSearchParams({ limit: positive(options.limit ?? 100, 'limit') });
    if (options.limit !== undefined && options.limit > 1000)
      throw new InvalidInputError('Commit page limit must not exceed 1000');
    if (this.branch !== undefined) p.set('branch', this.branch);
    if (options.before !== undefined) p.set('before', unsigned(options.before));
    if (options.after !== undefined) p.set('after', unsigned(options.after));
    const body = (await (
      await this.client.request(
        withParams(`/api/v1/datasets/${encodeURIComponent(this.name)}/commits`, p),
        { signal: operationSignal(options) },
        true,
      )
    ).json()) as Record<string, any>;
    const integerFields = (value: Record<string, any>, fields: string[]) => {
      const out = { ...value };
      for (const field of fields)
        if (out[field] != null) out[field] = BigInt(unsigned(out[field], `Remote ${field}`));
      return out;
    };
    const page = integerFields(body, ['head', 'firstRetained', 'oldestReconstructable']);
    if (!Array.isArray(body.commits)) throw new RdfSyntaxError('Invalid commit page');
    page.commits = body.commits.map((commit: Record<string, any>) => {
      const value = integerFields(commit, ['seq', 'parent', 'inserted', 'deleted', 'quads']);
      for (const field of ['mergedFrom', 'replayedFrom'])
        if (value[field]) value[field] = integerFields(value[field], ['seq']);
      if (Array.isArray(value.parents))
        value.parents = value.parents.map((parent: Record<string, any>) =>
          integerFields(parent, ['seq']),
        );
      return value;
    });
    if (this.branch !== undefined && typeof page.next === 'string')
      page.next = withParams(page.next, new URLSearchParams({ branch: this.branch }));
    return page as RemoteCommitPage;
  }
}
