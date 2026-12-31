import { cloneBody, type CloneMethod, type CloneOptions } from '../clone';
import { enc, json, jsonBody } from './client';
import type { Task } from './tasks';

export type DatasetOrigin = {
  originFormat: 1;
  clonedAt: string;
  source: {
    name: string;
    path?: string;
    version: number;
    generation: string;
    quads: number;
  };
  forkedFrom: { id: string; seq: number };
  inferences: 'copy' | 'drop';
  /** A partial clone's selection. */
  graphs?: string[];
  /** How the index was made; absent on servers that predate it. */
  method?: CloneMethod;
};

/** Copy one snapshot of `ds` into the new dataset `name` (a task); see `cloneBody`. */
export const cloneDataset = (ds: string, name: string, opts: CloneOptions = {}) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/clone`, jsonBody(cloneBody(name, opts)));
