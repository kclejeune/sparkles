// Previews of the upload panel's writes (docs/specs/C15-write-previews.md): the dry run of a
// file upload or of one RDF Patch, against the branch and head the panel reviewed.
import { patchBody, patchExpect, request, uploadForm } from './api';
import type { WriteOpts } from './ontology';
import { revisionTag, type Revision } from './reviewed-revision';
import { batchProblem, patchType, tableParams, type UploadRevision } from './upload';
import { acceptPreview, previewAnswer, type WritePreview } from './validation-overlay';

/** The changes a first preview lists. The drawer asks for more. */
export const PREVIEW_LIST = 200;

export type PreviewExtra = Pick<WriteOpts, 'changes' | 'entailments' | 'profile' | 'signal'>;

export type UploadBatch = {
  files: File[];
  graph?: string;
  tables?: { base?: string; key?: string; mapping?: File | null };
};

const reviewed = (r: UploadRevision): Revision => ({
  datasetId: r.datasetId,
  branchId: r.branchId,
  commit: r.head,
});

/** Run the batch up to its commit. A server that does not confirm conditional uploads gets
 * nothing, since it could take the dry run for the write. Neither does a batch that Commit
 * would not send, such as an RDF Patch beside another file. */
export async function previewUpload(
  target: string,
  { files, graph, tables }: UploadBatch,
  revision: UploadRevision,
  { changes = PREVIEW_LIST, entailments, profile, signal }: PreviewExtra = {},
): Promise<WritePreview> {
  if (!revision.supported) throw new Error('This server does not support upload previews.');
  const problem = batchProblem({ files, graph, tables }, revision);
  if (problem) throw new Error(problem);
  const ds = `/${encodeURIComponent(target)}`;
  const p = new URLSearchParams({ dryRun: 'true', changes: String(changes) });
  if (entailments) p.set('entailments', 'true');
  if (entailments && profile) p.set('profile', profile);
  const expected = reviewed(revision);
  const headers = {
    Accept: 'application/json',
    'Sparkles-Dry-Run': 'true',
    'If-Match': revisionTag(expected),
  };
  const patch = patchType(files[0].name);
  const options = tables ? tableParams(tables) : '';
  const answer = await previewAnswer(() =>
    patch
      ? request(`${ds}/patch?${p}&${patchExpect(revision.branchId, revision.head)}`, {
          method: 'POST',
          redirect: 'error',
          headers,
          body: patchBody(files[0], patch),
          signal,
        })
      : request(`${ds}/upload?${p}${options && `&${options}`}`, {
          method: 'POST',
          redirect: 'error',
          headers,
          body: uploadForm(files, graph, tables?.mapping),
          signal,
        }),
  );
  // older servers answer the dry run of a patch that ends in `TA` with an ordinary receipt
  if (patch && (answer.body as { aborted?: unknown } | null)?.aborted === true)
    throw new Error('The patch ends with TA, so it aborts itself and would change nothing.');
  return acceptPreview(target, expected, answer, changes, false);
}
