import { CSRF_HEADER } from '../auth';
import { branchPath } from '../branches';
import { deploymentPath } from '../deployment';
import {
  confirmedUpload,
  mappingPart,
  patchType,
  tableParams,
  type UploadDestination,
  type UploadRevision,
} from '../upload';
import { ApiError, csrfFor, enc, toError } from './client';
import { receiptOf, type Receipt } from './commits';

export type UploadProgress = { loaded: number; total: number };

/** Body of a successful upload. */
export type UploadResult = {
  count?: number;
  tripleCount?: number;
  quadCount?: number;
  /** The CSV and TSV tables mapped to triples, one report each. */
  tables?: {
    file: string;
    rows: number;
    triples: number;
    warnings?: string[];
  }[];
  /** An RDF Patch that ended in `TA`, so it changed nothing. */
  aborted?: boolean;
  /** The commit the upload produced (absent on servers that predate commits). */
  receipt?: Receipt;
};

/** The multipart body of an upload. */
export function uploadForm(files: File[], graph?: string, mapping?: File | null): FormData {
  const form = new FormData();
  if (graph) form.append('graph', graph);
  if (mapping) form.append(mappingPart(mapping.name), mapping, mapping.name);
  for (const f of files) form.append('file', f, f.name);
  return form;
}

/** An RDF Patch file under its media type, which the browser does not know. */
export const patchBody = (file: File, type: string) =>
  new File([file], file.name, { type, lastModified: file.lastModified });

/** The condition that a patch applies to one head of one branch. */
export const patchExpect = (branchId: string, head: number) =>
  `expect=${enc(`urn:uuid:${branchId}#commit:${head}`)}`;

/**
 * A write on the condition that the branch is still at the reviewed head, whose receipt
 * must name that branch and the commit after it. XHR follows 307/308 before the caller can
 * inspect the response, while fetch can refuse the redirect before resending the body.
 */
async function reviewedWrite(
  ds: string,
  revision: UploadRevision,
  url: string,
  {
    requestId,
    ...init
  }: { method: 'POST' | 'PUT'; body: FormData | File; signal?: AbortSignal; requestId?: string },
): Promise<UploadResult> {
  if (!revision.supported) throw new Error('Conditional uploads are unavailable.');
  const csrf = await csrfFor(init.method);
  init.signal?.throwIfAborted();
  // a File body sends its own type as Content-Type, and a form its boundary
  const headers = new Headers({
    Accept: 'application/json',
    'If-Match': `W/"${revision.branchId}:${revision.head}:ttl"`,
  });
  if (csrf) headers.set(CSRF_HEADER, csrf);
  if (requestId) headers.set('X-Request-Id', requestId);
  const res = await fetch(deploymentPath(url), { ...init, headers, redirect: 'error' });
  // The caller handles a 401 only while it still owns this request.
  if (!res.ok) throw await toError(res);
  const body = await res.json().catch(() => null);
  if (!confirmedUpload(ds, revision, res.status, body, (key) => res.headers.get(key)))
    throw new ApiError(0, 'The upload receipt could not be verified.');
  return { ...body, receipt: receiptOf(body) };
}

/**
 * Replace every graph of a branch with one RDF file (`PUT /{ds}/data` without a graph), in
 * one commit and only while the branch is at the reviewed head.
 */
export const replaceDataset = (
  ds: string,
  file: File,
  revision: UploadRevision,
  signal?: AbortSignal,
) =>
  reviewedWrite(ds, revision, branchPath(`/${enc(ds)}/data?receipt=true`), {
    method: 'PUT',
    body: file,
    signal,
  });

/** Apply one RDF Patch file only while the branch is at the reviewed head. */
export function uploadPatch(
  ds: string,
  file: File,
  revision: UploadRevision,
  signal?: AbortSignal,
): Promise<UploadResult> {
  const type = patchType(file.name);
  if (!type) throw new Error(`${file.name} is not an RDF Patch.`);
  const expect = patchExpect(revision.branchId, revision.head);
  return reviewedWrite(ds, revision, branchPath(`/${enc(ds)}/patch?receipt=true&${expect}`), {
    method: 'POST',
    body: patchBody(file, type),
    signal,
  });
}

/**
 * Reviewed uploads refuse redirects and report indeterminate progress. Other uploads
 * use XHR for byte progress. All request a receipt. `tables` maps the CSV and TSV
 * files: `base` and `key` go in the query string, and a mapping or template file in the
 * part the server reads it from.
 */
export async function upload(
  ds: string,
  files: File[],
  opts: {
    graph?: string;
    tables?: { base?: string; key?: string; mapping?: File | null };
    revision?: UploadDestination;
    onProgress?: (p: UploadProgress) => void;
    /** The browser has finished sending the body. The server may still be processing it. */
    onUploadComplete?: () => void;
    /** Names the request, so that `followLoad` finds the task of its load. */
    requestId?: string;
    signal?: AbortSignal;
    /** check and count without writing (`?dryRun=true`) */
    dryRun?: boolean;
  } = {},
): Promise<UploadResult | string> {
  const csrf = await csrfFor('POST');
  opts.signal?.throwIfAborted();
  const form = uploadForm(files, opts.graph, opts.tables?.mapping);
  let params = opts.tables ? tableParams(opts.tables) : '';
  if (opts.dryRun) params = params ? `${params}&dryRun=true` : 'dryRun=true';
  const url = branchPath(`/${enc(ds)}/upload?receipt=true${params ? `&${params}` : ''}`);
  const revision = opts.revision;
  if (revision && revision !== 'unreviewed')
    return reviewedWrite(ds, revision, url, {
      method: 'POST',
      body: form,
      signal: opts.signal,
      requestId: opts.requestId,
    });
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', deploymentPath(url));
    xhr.setRequestHeader('Accept', 'application/json');
    if (csrf) xhr.setRequestHeader(CSRF_HEADER, csrf);
    if (opts.requestId) xhr.setRequestHeader('X-Request-Id', opts.requestId);
    xhr.upload.onprogress = (e) =>
      opts.onProgress?.({
        loaded: e.loaded,
        total: e.lengthComputable ? e.total : 0,
      });
    xhr.upload.onload = () => opts.onUploadComplete?.();
    xhr.onerror = () => reject(new ApiError(0, 'Upload failed: network error'));
    xhr.onabort = () => reject(new DOMException('Upload cancelled', 'AbortError'));
    xhr.onload = () => {
      let body: unknown = xhr.responseText;
      try {
        body = JSON.parse(xhr.responseText);
      } catch {
        /* text body */
      }
      if (xhr.status >= 200 && xhr.status < 300) {
        if (
          revision &&
          !confirmedUpload(ds, revision, xhr.status, body, (key) => xhr.getResponseHeader(key))
        )
          return reject(new ApiError(0, 'The upload receipt could not be verified.'));
        if (!body || typeof body !== 'object') return resolve(String(body ?? ''));
        const receipt = receiptOf(body as Record<string, unknown>);
        return resolve({ ...(body as UploadResult), receipt });
      }
      const b = body as {
        code?: string;
        error?: string;
        detail?: string;
        line?: number;
        column?: number;
      };
      reject(
        new ApiError(xhr.status, b?.error ?? `Upload failed (${xhr.status})`, {
          detail: b?.detail,
          line: b?.line,
          column: b?.column,
          code: b?.code,
          body: body && typeof body === 'object' ? (body as Record<string, unknown>) : undefined,
          requestId: xhr.getResponseHeader('X-Request-Id') ?? undefined,
        }),
      );
    };
    opts.signal?.addEventListener('abort', () => xhr.abort(), { once: true });
    xhr.send(form);
  });
}

export function errorMessage(e: unknown): string {
  if (e instanceof ApiError)
    return e.detail && e.detail !== e.message ? `${e.message}: ${e.detail}` : e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
