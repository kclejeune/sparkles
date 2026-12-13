import type { BranchList } from './api';
import { MAIN, splitTarget } from './branches';

/** Only a serving branch and its owner identify the head being reviewed. */
export type Revision = { datasetId: string; branchId: string; commit: number };

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
export const changed =
  'The validation target changed or could not be verified. Refresh Explore before continuing.';

function revision(branch: string, datasetId: string, branchId: string, commit: number): Revision {
  if (
    typeof datasetId !== 'string' ||
    !uuid.test(datasetId) ||
    typeof branchId !== 'string' ||
    !uuid.test(branchId) ||
    (branch === MAIN) !== (branchId === datasetId) ||
    !Number.isSafeInteger(commit) ||
    commit < 0
  )
    throw new Error(changed);
  return { datasetId, branchId, commit };
}

export function servingRevision(target: string, headers: Headers): Revision {
  const { branch } = splitTarget(target);
  const main = branch === MAIN;
  if (headers.get('Sparkles-Branch') !== (main ? null : branch))
    throw new Error(`The server did not confirm the selected branch ${branch}.`);
  const owner = headers.get('Sparkles-Dataset-Id') ?? '';
  const id = headers.get('Sparkles-Branch-Id');
  const seq = headers.get('Sparkles-Commit') ?? '';
  if ((main && id !== null) || !/^(0|[1-9]\d*)$/.test(seq)) throw new Error(changed);
  return revision(branch, owner, id ?? owner, Number(seq));
}

export function listedRevision(target: string, list: BranchList | null): Revision {
  const { name, branch } = splitTarget(target);
  if (list?.dataset !== name || !Array.isArray(list.branches)) throw new Error(changed);
  const rows = list.branches.filter((b) => b?.name === branch);
  const row = rows[0];
  if (rows.length !== 1 || (row.broken !== undefined && row.broken !== false))
    throw new Error(changed);
  return revision(branch, list.datasetId, row.id, row.head);
}

export function sameTarget(a: Revision, b: Revision) {
  return a.datasetId === b.datasetId && a.branchId === b.branchId;
}

export function sameRevision(a: Revision, b: Revision) {
  return sameTarget(a, b) && a.commit === b.commit;
}

/** A refusal or a legacy count cannot also contain a write receipt. */
export function hasReceiptFields(body: object) {
  return 'commit' in body || 'committed' in body || 'receipt' in body;
}

export function revisionTag({ branchId, commit }: Revision) {
  return `W/"${branchId}:${commit}:ttl"`;
}
