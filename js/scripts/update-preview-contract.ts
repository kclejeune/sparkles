import type { components, operations } from '../client/src/openapi.js';

type Update = operations['update'];
type Request = Update['requestBody']['content'];
type JsonResponse<Status extends 412 | 422 | 507> =
  Update['responses'][Status]['content']['application/json'];
type Report = components['schemas']['DryRunReport'];

const previewMedia = 'application/vnd.sparkles.update-preview+json';

export const request: Request[typeof previewMedia] = { previewUpdate: 'INSERT DATA {}' };
const applyMedia = 'application/vnd.sparkles.update-apply+json';
export const apply: Request[typeof applyMedia] = {
  applyUpdate: request.previewUpdate,
  datasetId: 'd54c0187-1552-40b5-9e22-519784ea6350',
};
export const condition: NonNullable<Update['parameters']['header']> = {
  'If-Match': 'W/"2b4ea4ec-0243-4064-95a0-030a131fa004:0:ttl"',
};
export const advertised: Update['responses'][200]['headers']['Accept-Post'] = applyMedia;
export const uploadAdvertised: components['schemas']['BranchList']['uploadBranchIfMatch'] = true;

// @ts-expect-error Apply requires the owner UUID
export const missingOwner: Request[typeof applyMedia] = { applyUpdate: request.previewUpdate };
// @ts-expect-error a preview body cannot be submitted as Apply
export const wrongBody: Request[typeof applyMedia] = request;
// @ts-expect-error only a literal true advertises the upload condition
export const invalidCapability: components['schemas']['BranchList']['uploadBranchIfMatch'] = false;

type ReceiptMedia = 'application/x-sparkles+json';
type ApplyReceipt = Update['responses'][200]['content'][ReceiptMedia];
type UploadReceipt = operations['upload']['responses'][200]['content'][ReceiptMedia];

export const initialApplyParent: ApplyReceipt['commit']['parent'] = null;
export const initialUploadParent: UploadReceipt['commit']['parent'] = null;

export function reviewedReceipt(receipt: ApplyReceipt | UploadReceipt) {
  const dataset: string = receipt.dataset;
  const datasetId: string = receipt.datasetId;
  const committed: boolean = receipt.committed;
  const seq: number = receipt.commit.seq;
  const parent: number | null = receipt.commit.parent;
  return { dataset, datasetId, committed, seq, parent };
}

export function ordinaryResults(apply: ApplyReceipt, upload: UploadReceipt) {
  const operations: number | undefined = apply.operations;
  const count: number | undefined = upload.count;
  return { operations, count };
}

// @ts-expect-error ordinary statistics alone do not constitute a receipt
export const missingApplyReceipt: ApplyReceipt = { operations: 1 };
// @ts-expect-error the upload count alone does not constitute a receipt
export const missingUploadReceipt: UploadReceipt = { count: 0 };

export const legacyRaw: Request['application/sparql-update'] = 'INSERT DATA {}';
export const legacyForm: Request['application/x-www-form-urlencoded'] = {
  update: 'INSERT DATA {}',
};
export const rootAcceptsPreview: typeof previewMedia extends keyof NonNullable<
  operations['datasetPost']['requestBody']
>['content']
  ? true
  : false = false;

export const rootAcceptsApply: typeof applyMedia extends keyof NonNullable<
  operations['datasetPost']['requestBody']
>['content']
  ? true
  : false = false;

export function refusalResponses(report: Report) {
  const error = 'write refused';
  const precondition: JsonResponse<412> = { ...report, error, outcome: 'precondition-failed' };
  const validation: JsonResponse<422> = { ...report, error, outcome: 'rejected' };
  const storage: JsonResponse<507> = { ...report, error, outcome: 'storage-refused' };
  const ordinaryBudget: JsonResponse<507> = { error, budget: 'result-bytes' };
  const ordinaryStorageFull: JsonResponse<507> = { error, code: 'storage-full' };

  // @ts-expect-error a marked 507 report must carry the storage-refused outcome
  const wrongOutcome: JsonResponse<507> = { ...report, error, outcome: 'rejected' };
  // @ts-expect-error a marked refusal must have an error string
  const missingError: JsonResponse<422> = { ...report, outcome: 'rejected' };
  // @ts-expect-error an unmarked 507 requires a budget or the storage-full code
  const missingReason: JsonResponse<507> = { error };
  return {
    precondition,
    validation,
    storage,
    ordinaryBudget,
    ordinaryStorageFull,
    wrongOutcome,
    missingError,
    missingReason,
  };
}
