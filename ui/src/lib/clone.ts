// Cloning a dataset (`POST /$/datasets/{ds}/clone`): the request the Clone dialog sends
// and how a finished clone task says the copy was made.

import type { DatasetOrigin, Task } from './api';
import { MAIN } from './branches';
import { fmtCount } from './format';

/** The graph reasoning writes its inferences to. */
export const INFERRED_GRAPH = 'urn:x-sparkles:inferred';

export type CloneType = 'persistent' | 'mem';
export type CloneMode = 'auto' | 'link' | 'rebuild';
export type CloneMethod = 'link' | 'reflink' | 'copy' | 'rebuild';

export type CloneOptions = {
  /** `persistent` (the default) or an in-memory dataset. */
  type?: CloneType;
  /** Copy the inferred graph and the reasoning status (the default). */
  inferences?: 'copy' | 'drop';
  /** How a persistent clone gets its index files; `auto` by default. */
  mode?: CloneMode;
  /** Only these graphs: `default`, graph IRIs or IRI patterns with `*`. All when empty. */
  graphs?: string[];
  /** Copy the job records, with their unfinished work paused. Only for administrators of the
   *  source, and only with every graph of the head of the main branch. */
  jobs?: boolean;
};

/** What a clone took of its source's job records. */
export type ClonedJobs = {
  /** Every run copied, and those of them that had not ended. */
  runs: number;
  paused: number;
  deliveries: number;
  /** Recurring jobs. */
  schedules: number;
  /** Runs of maintained analyses, which are not copied. */
  skipped: number;
};

/** A finished clone task's `detail`. */
export type CloneDetail = {
  method: CloneMethod;
  rebuildReason: string | null;
  type: CloneType;
  quads: number;
  graphs: number;
  bytes: number;
  millis: number;
  /** Present when the job records were asked for. */
  jobs?: ClonedJobs;
};

/** The JSON body of a clone request. Defaults are left out, and `mode` is sent only for a
 *  persistent clone, which is the only kind that can share the source's index files. */
export function cloneBody(name: string, opts: CloneOptions = {}): Record<string, unknown> {
  const body: Record<string, unknown> = { name, inferences: opts.inferences ?? 'copy' };
  const type = opts.type ?? 'persistent';
  if (type !== 'persistent') body.type = type;
  if (type === 'persistent' && opts.mode && opts.mode !== 'auto') body.mode = opts.mode;
  if (opts.graphs?.length) body.graphs = opts.graphs;
  if (opts.jobs) body.jobs = 'copy';
  return body;
}

/** Whether the dialog offers to copy the job records. They hold the payloads and principals
 *  of every submitter, so only an administrator of the source may, and only main has them. */
export function offersJobs(admin: boolean, branch?: string | null): boolean {
  return admin && (!branch || branch === MAIN);
}

/** The choices of the Clone dialog. */
export type CloneForm = {
  type: CloneType;
  mode: CloneMode;
  /** The dialog shows the inferences choice, and it is on. */
  hasInferences: boolean;
  inferences: boolean;
  partial: boolean;
  chosen: string[];
  typed: string;
  /** The dialog shows the job records choice, and it is on. */
  jobsOffered: boolean;
  jobs: boolean;
};

/** Whether the form copies every graph, which the job records need to match the data. */
export function copiesEverything(
  f: Pick<CloneForm, 'hasInferences' | 'inferences' | 'partial'>,
): boolean {
  return !f.partial && (!f.hasInferences || f.inferences);
}

/**
 * What a choice to copy the job records stands for: this caller and source, on main and with
 * everything copied. It is null when the choice cannot be made.
 */
export function jobsScope(o: {
  caller: string | null;
  offered: boolean;
  everything: boolean;
  source: string;
}): string | null {
  return o.caller !== null && o.offered && o.everything
    ? JSON.stringify([o.caller, o.source])
    : null;
}

/** The choice that is left once the scope is `scope`: a choice for another one is dropped. */
export function keptConsent(consent: string | null, scope: string | null): string | null {
  return consent === scope ? consent : null;
}

/** The options that the dialog's choices ask for. */
export function formOptions(f: CloneForm): CloneOptions {
  return {
    type: f.type,
    inferences: f.hasInferences && !f.inferences ? 'drop' : 'copy',
    mode: f.mode,
    graphs: f.partial ? selectedGraphs(f.chosen, f.typed, f.hasInferences && f.inferences) : [],
    jobs: f.jobsOffered && f.jobs && copiesEverything(f),
  };
}

/** Graph names typed one per line or separated by spaces, without blanks and repeats. */
export function parseGraphs(text: string): string[] {
  return [...new Set(text.split(/\s+/).filter(Boolean))];
}

/** The graphs a partial clone names: the chosen and typed ones, and the inferred graph
 *  when inferences are copied (a partial clone keeps them only when it names that graph). */
export function selectedGraphs(chosen: string[], typed: string, inferences: boolean): string[] {
  const all = [...chosen, ...parseGraphs(typed)];
  if (inferences && all.length) all.push(INFERRED_GRAPH);
  return [...new Set(all)];
}

/** A clone task's detail, when the server sent one. */
export function cloneDetail(t: Pick<Task, 'kind' | 'detail'>): CloneDetail | null {
  if (t.kind !== 'clone') return null;
  const d = t.detail as Partial<CloneDetail> | null | undefined;
  return d && typeof d === 'object' && typeof d.method === 'string' ? (d as CloneDetail) : null;
}

/** The end of a clone's "cloned from … at commit …" line: what it left out and how its
 *  index was made (`origin.json`). */
export function originSummary(o: Pick<DatasetOrigin, 'inferences' | 'graphs' | 'method'>): string {
  const parts: string[] = [];
  if (o.inferences === 'drop') parts.push('without inferences');
  if (o.graphs?.length) parts.push(`only ${o.graphs.join(', ')}`);
  if (o.method) parts.push(o.method === 'rebuild' ? 'index rebuilt' : `index by ${o.method}`);
  return parts.map((p) => `, ${p}`).join('');
}

/** How the copy was made, in a few words. */
export function cloneMethodText(d: Pick<CloneDetail, 'method' | 'rebuildReason'>): string {
  switch (d.method) {
    case 'link':
      return 'hard-linked the source’s index files';
    case 'reflink':
      return 'shared the source’s index files by reflink';
    case 'copy':
      return 'copied the source’s index files';
    default:
      return d.rebuildReason ? `rebuilt the index: ${d.rebuildReason}` : 'rebuilt the index';
  }
}

/** The job records a clone copied, in a few words. */
export function clonedJobsText(j: ClonedJobs): string {
  const runs =
    fmtCount(j.runs, 'job run') + (j.paused ? ` (${fmtCount(j.paused, 'paused', 'paused')})` : '');
  const text = `copied ${runs}, ${fmtCount(j.deliveries, 'delivery', 'deliveries')} and ${fmtCount(j.schedules, 'recurring job')}`;
  return j.skipped ? `${text}, and left out ${fmtCount(j.skipped, 'analysis run')}` : text;
}

/** What a finished clone did: how the copy was made, and the job records it took. */
export function cloneResultText(d: Pick<CloneDetail, 'method' | 'rebuildReason' | 'jobs'>): string {
  const how = cloneMethodText(d);
  return d.jobs ? `${how}; ${clonedJobsText(d.jobs)}` : how;
}
