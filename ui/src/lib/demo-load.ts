// Loading a demo preset (demo-presets.ts): who may do it and where, and the requests of one
// load. A load creates a dataset when asked, reads the head it is about to write to, and
// writes on the condition that the head has not moved. Every way it can end is an outcome
// with its own words, so a page never takes a lost response for a success.

import * as api from './api';
import { can, graphRestricted, type Whoami } from './auth';
import { demoFile, type DemoPreset } from './demo-presets';
import { isAbort } from './supersede';
import { uploadRevision, type UploadRevision } from './upload';

export type DemoAccess = {
  /** Why nothing can be loaded, in a sentence, or null when something can. */
  reason: string | null;
  /** The caller may create a dataset. */
  create: boolean;
  /** The datasets the caller may write all of. */
  writable: string[];
  /** Nothing can be loaded because the server's mode could not be read, which may pass. */
  retry?: true;
};

/** Where the caller may load a preset. Neither an unknown caller nor a server whose mode is
 * not known may load anything. */
export function demoAccess(o: {
  who: Whoami | null | undefined;
  error?: string | null;
  /** Whether the server refuses writes; null until it has said so. */
  readOnly: boolean | null;
  /** Why `readOnly` could not be read. */
  serverError?: string | null;
  datasets: string[];
}): DemoAccess {
  const none = (reason: string): DemoAccess => ({ reason, create: false, writable: [] });
  const { who } = o;
  if (o.error) return none(`Your permissions could not be loaded: ${o.error}`);
  if (!who) return none('Checking your permissions…');
  const create = !who.authEnabled || who.server.includes('server-admin');
  // a preset writes several graphs, which a grant limited to some graphs would refuse
  const writable = o.datasets.filter((d) => can(who, d, 'write') && !graphRestricted(who, d));
  if (!create && !writable.length)
    return none(
      who.principal.kind === 'anonymous'
        ? 'Sign in to load demo data. It needs server administrator access or write access to a dataset.'
        : 'Loading demo data needs server administrator access or write access to a whole dataset, and your account has neither.',
    );
  if (o.serverError)
    return {
      ...none(`Could not check whether this server accepts writes. ${o.serverError}`),
      retry: true,
    };
  if (o.readOnly === null) return none('Checking whether this server accepts writes…');
  if (o.readOnly) return none('This server is read-only, so demo data cannot be loaded.');
  return { reason: null, create, writable };
}

/** A dataset name the server accepts. `/ui` is this console. */
export const validDatasetName = (name: string) =>
  /^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}$/.test(name) && name !== 'ui';

/** `base`, or `base-2`, `base-3`, … when a dataset has the name already. */
export function freeDatasetName(base: string, taken: Iterable<string>): string {
  const names = new Set(taken);
  if (!names.has(base)) return base;
  let n = 2;
  while (names.has(`${base}-${n}`)) n++;
  return `${base}-${n}`;
}

export type DemoTarget =
  | { kind: 'new'; name: string; type: api.DatasetType }
  | {
      kind: 'existing';
      name: string;
      mode: 'append' | 'replace';
      /** The head the person was shown. */
      revision: UploadRevision;
    };

/** `create` a dataset, `check` its head, then `write` the data. */
export type DemoStep = 'create' | 'check' | 'write';

export type DemoOutcome =
  | {
      kind: 'loaded';
      dataset: string;
      created: boolean;
      /** What the dataset held before is gone. */
      replaced: boolean;
      /** False when the dataset held every quad already. */
      changed: boolean;
      commit: number;
      inserted: number;
    }
  | {
      kind: 'failed' | 'stopped';
      step: DemoStep;
      /** The dataset was created, whatever came after. */
      created: boolean;
      /** The request of `step` may still have taken effect. */
      unknown: boolean;
      status: number;
      message: string;
      requestId?: string;
    };

/** Whether an error leaves open that the server did what was asked. 501 is a refusal. */
const uncertain = (status: number) =>
  status < 400 || status === 408 || (status >= 500 && status !== 501);

/** Create the dataset, without the text index when the server is built without the feature. */
async function create(
  preset: DemoPreset,
  name: string,
  type: api.DatasetType,
  signal: AbortSignal,
): Promise<api.DatasetInfo> {
  try {
    return await api.createDataset(name, type, preset.text ? { text: preset.text } : {}, {
      signal,
    });
  } catch (e) {
    if (!preset.text || !(e instanceof api.ApiError && e.status === 501)) throw e;
    return await api.createDataset(name, type, {}, { signal });
  }
}

/** The head of a dataset's main branch. Throws when it cannot be written conditionally. */
export async function demoRevision(name: string, signal?: AbortSignal): Promise<UploadRevision> {
  const revision = uploadRevision(name, await api.branches(name, signal));
  if (!revision?.supported)
    throw new Error('The server did not report a head commit that a load can be checked against.');
  return revision;
}

/**
 * The head of a dataset this page has just created. Throws unless it is still the dataset of
 * the creation response, at the empty commit it started with: the name may have been deleted
 * and created again, or written to, since.
 */
async function createdRevision(
  name: string,
  made: api.DatasetInfo,
  signal: AbortSignal,
): Promise<UploadRevision> {
  if (made?.name !== name || !made.id || made.head !== 0 || made.quads !== 0)
    throw new Error('The server did not describe the new dataset as an empty one.');
  const revision = await demoRevision(name, signal);
  if (revision.datasetId !== made.id)
    throw new Error('Another dataset has taken the name since it was created.');
  if (revision.head !== made.head)
    throw new Error('Something else wrote to the dataset after it was created.');
  return revision;
}

/** What an existing dataset holds, and the head that holds it. */
export type DemoContents = { revision: UploadRevision; quads: number };

/**
 * Read the contents a load would add to or replace. The head and the count come from two
 * requests, so this throws unless both describe one commit of one dataset.
 */
export async function demoContents(name: string, signal?: AbortSignal): Promise<DemoContents> {
  const [revision, info] = await Promise.all([
    demoRevision(name, signal),
    api.getDataset(name, { signal }),
  ]);
  if (info?.name !== name || info.id !== revision.datasetId || info.head !== revision.head)
    throw new Error('The dataset changed while it was being read.');
  if (!Number.isSafeInteger(info.quads) || info.quads < 0)
    throw new Error('The server did not report how many quads the dataset holds.');
  return { revision, quads: info.quads };
}

/** Run one load. It never throws. `signal` stops the wait, not work the server has begun. */
export async function loadDemo(
  preset: DemoPreset,
  target: DemoTarget,
  signal: AbortSignal,
  onStep: (step: DemoStep) => void = () => {},
): Promise<DemoOutcome> {
  const file = demoFile(preset);
  let step = (target.kind === 'new' ? 'create' : 'write') as DemoStep;
  let created = false;
  const enter = (next: DemoStep) => {
    signal.throwIfAborted();
    step = next;
    onStep(next);
  };
  try {
    let revision: UploadRevision;
    if (target.kind === 'new') {
      enter('create');
      const info = await create(preset, target.name, target.type, signal);
      created = true;
      enter('check');
      revision = await createdRevision(target.name, info, signal);
    } else revision = target.revision;
    enter('write');
    const result =
      target.kind === 'existing' && target.mode === 'replace'
        ? await api.replaceDataset(target.name, file, revision, signal)
        : await api.upload(target.name, [file], { revision, signal });
    // a reviewed write resolves only with a receipt it has checked
    const receipt = typeof result === 'string' ? undefined : result.receipt;
    if (!receipt) throw new api.ApiError(0, 'The server sent no receipt for the load.');
    return {
      kind: 'loaded',
      dataset: target.name,
      created,
      replaced: target.kind === 'existing' && target.mode === 'replace',
      changed: receipt.committed,
      commit: receipt.commit.seq,
      // the server leaves the count out for a caller limited to some graphs
      inserted: receipt.committed ? (receipt.commit.inserted ?? preset.quads) : 0,
    };
  } catch (e) {
    const failure = e instanceof api.ApiError ? e : null;
    const stopped = isAbort(e) || signal.aborted;
    const status = failure?.status ?? 0;
    return {
      kind: stopped ? 'stopped' : 'failed',
      step,
      created,
      unknown: step !== 'check' && (stopped || uncertain(status)),
      status,
      message: stopped ? 'The browser stopped waiting for the server.' : api.errorMessage(e),
      requestId: failure?.requestId,
    };
  }
}

/** A failed or stopped load in words: what happened, and what to do about it. */
export function demoProblem(
  o: Extract<DemoOutcome, { kind: 'failed' | 'stopped' }>,
  dataset: string,
): { title: string; next: string } {
  if (o.step === 'create')
    return o.unknown
      ? {
          title: `It is not known whether ${dataset} was created.`,
          next: 'Look for the name in the dataset list before trying again.',
        }
      : {
          title: `Could not create ${dataset}.`,
          next: o.status === 409 ? 'Choose another name.' : '',
        };
  const made = o.created ? `${dataset} was created. ` : '';
  if (o.unknown)
    return {
      title: `It is not known whether the data was loaded into ${dataset}.`,
      next: `${made}Check its quad count before trying again.`,
    };
  const changed = o.created
    ? 'It changed before the data was loaded. Check what it holds now.'
    : 'The dataset changed after its contents were shown here. Check them again.';
  return {
    title: `No data was loaded into ${dataset}.`,
    next: `${made}${o.status === 412 ? changed : ''}`.trim(),
  };
}
