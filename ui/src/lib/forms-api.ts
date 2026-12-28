// The routes of editing forms (docs/specs/U02-shape-driven-forms.md §3): the form model
// of a resource, the check of a form's changes and their save.

import { ApiError, json, request, workspaceRead } from './api';
import { onBranch } from './branches';
import type { FieldChange, FieldResult, FormModel, NodeChange } from './forms';
import type { Term, Receipt } from './api';
import type { WritePreview } from './validation-overlay';

const enc = encodeURIComponent;

export type FormOptions = {
  graph?: string;
  ifMatch?: string;
  /** The branch to open the form on (main when absent). */
  branch?: string | null;
  /** A past state (the form is then read-only). */
  at?: string;
  /** The language labels prefer. */
  lang?: string;
  /** Where the shapes come from, overriding the dataset's setting. */
  shapes?: 'guard' | 'graphs' | 'drafted' | 'skos';
  /** The form of a new instance of this class instead of a resource's. */
  class?: string;
  /** Also read the blank-node children and the templates of new ones (`nested=true`). */
  nested?: boolean;
  signal?: AbortSignal;
};

/**
 * `GET /api/v1/datasets/{ds}/forms?focus=`: the form model of a resource, or with `class` and an empty
 * `focus` the form of a new instance.
 */
export async function getForm(
  ds: string,
  focus: string,
  opts: FormOptions = {},
): Promise<FormModel> {
  const p = new URLSearchParams(opts.class ? { class: opts.class } : { focus });
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.at) p.set('at', opts.at);
  if (opts.lang) p.set('lang', opts.lang);
  if (opts.shapes) p.set('shapes', opts.shapes);
  if (opts.nested) p.set('nested', 'true');
  const response = await request(`/api/v1/datasets/${enc(onBranch(ds, opts.branch))}/forms?${p}`, {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
  const model = (await response.json()) as FormModel;
  if (
    opts.graph &&
    (model.dataGraph !== opts.graph ||
      model.branch !== (opts.branch || 'main') ||
      (model.graph ?? 'default') !== opts.graph ||
      (opts.ifMatch && response.headers.get('ETag') !== opts.ifMatch))
  )
    throw new Error(
      'The server did not confirm the selected graph and revision. Refresh the page.',
    );
  const tag = response.headers.get('ETag');
  if (tag) model.etag = tag;
  for (const node of [model, ...(model.nestedNodes ?? []), ...(model.templates ?? [])]) {
    for (const field of node.fields) {
      if (node.graph?.startsWith('_:')) field.editable = false;
      for (const v of field.values) {
        if (v.graph?.startsWith('_:')) v.readOnly = true;
        if (v.items && (v.readOnly || v.items.some((item) => item.graph?.startsWith('_:'))))
          field.editable = false;
      }
    }
  }
  return model;
}

/** The body of a check or a save. */
export type FormChangeBody = {
  graph?: string;
  ifMatch?: string;
  /** The resource; a new instance names its `class` instead. */
  focus?: string;
  class?: string;
  branch?: string;
  shapes?: 'guard' | 'graphs' | 'drafted' | 'skos';
  changes: FieldChange[];
  expect: Record<string, Term[]>;
  /** Changes to nested children, committed with `changes`. */
  nested?: NodeChange[];
  message?: string;
};

export type FormCheckAnswer = {
  branch: string;
  preview: WritePreview;
  update: string;
  /** The changed fields another commit changed since the form loaded them. */
  conflicts?: FieldConflict[];
  validation: {
    checked: boolean;
    withheld: boolean;
    timedOut: boolean;
    conforms: boolean | null;
    results: FieldResult[] | null;
  };
};

export type FormSaveAnswer = Receipt & {
  /** The resource saved: for a new instance, the IRI the server minted. */
  focus?: string;
  branch: string;
  branchCreated: boolean;
};

/** The current values of the fields another commit changed since the form loaded them. */
export type FieldConflict = { id: string; now: Term[]; node?: Term };

const post = ({ ifMatch, ...body }: FormChangeBody, signal?: AbortSignal): RequestInit => ({
  method: 'POST',
  redirect: 'error',
  headers: { 'Content-Type': 'application/json', ...(ifMatch ? { 'If-Match': ifMatch } : {}) },
  body: JSON.stringify(body),
  signal,
});

/** `POST /api/v1/datasets/{ds}/forms/check`: a dry run of the change and its validation. */
export function checkForm(
  ds: string,
  body: FormChangeBody,
  signal?: AbortSignal,
): Promise<FormCheckAnswer> {
  return json<FormCheckAnswer>(`/api/v1/datasets/${enc(ds)}/forms/check`, post(body, signal));
}

/**
 * `POST /api/v1/datasets/{ds}/forms/save`: the commit of the change, or the fields another commit
 * changed meanwhile (`409 form-conflict`).
 */
export async function saveForm(
  ds: string,
  body: FormChangeBody,
  signal?: AbortSignal,
): Promise<{ saved: FormSaveAnswer } | { conflict: FieldConflict[]; branch: string }> {
  try {
    return {
      saved: await json<FormSaveAnswer>(
        `/api/v1/datasets/${enc(ds)}/forms/save`,
        post(body, signal),
      ),
    };
  } catch (e) {
    if (e instanceof ApiError && e.status === 409 && e.code === 'form-conflict') {
      const b = (e.body ?? {}) as { fields?: FieldConflict[]; branch?: string };
      return { conflict: b.fields ?? [], branch: b.branch ?? body.branch ?? 'main' };
    }
    throw e;
  }
}
