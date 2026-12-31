import { enc, json, jsonBody, workspaceRead } from './client';

/** How `POST /api/v1/datasets/{ds}/graph/groups` groups a set. */
export type GroupsBy =
  | 'auto'
  | 'members'
  | { community: string }
  | { property: string; buckets?: number }
  /** The GraphRAG community hierarchy (C22): the whole dataset at `level`, 0 by default. */
  | { reports: { level?: number } };

export type GroupsRequest = {
  /** Absent only with `by: { reports }`, which groups the whole dataset. */
  within?: { class: string } | { group: string };
  by?: GroupsBy;
  limit?: number;
  at?: string;
};

/** A report's review status (C22 §4). */
export type GroupReportStatus = 'unreviewed' | 'reviewed' | 'rejected' | 'stale' | 'failed';

/** One group of an answer, with its first members. */
export type GraphGroup = {
  id: string;
  label: string;
  size: number;
  top: { iri: string; label?: string }[];
  /** A GraphRAG community group: the community, null for the members it alone holds. */
  community?: string | null;
  level?: number;
  /** The communities one level below. */
  children?: number;
  /** The community's report, null when it has none yet. */
  report?: { iri: string; title: string | null; status: GroupReportStatus | null } | null;
  /** The members that no community below holds. */
  folded?: boolean;
};

/**
 * `POST /api/v1/datasets/{ds}/graph/groups`. An edge's ends are `g:` and a group id, `c:` and a class
 * IRI, or `m:` and a member IRI.
 */
export type GroupsAnswer = {
  commit: number;
  within: {
    class?: string;
    group?: string;
    size: number;
    /**
     * A GraphRAG grouping: its reports graph, absent when the caller may not read it or the
     * server withholds it, and the level the dataset opened at.
     */
    reports?: { graph?: string; level: number };
    community?: string;
    level?: number;
    title?: string;
    folded?: boolean;
  };
  grouping: {
    kind: 'members' | 'values' | 'ranges' | 'communities' | 'reports';
    predicate: string | null;
    level?: number;
  };
  communities: boolean;
  groups: GraphGroup[];
  members?: { iri: string; label?: string; class?: string }[];
  edges: { source: string; target: string; predicate: string | null; count: number }[];
  truncated: boolean;
  note?: string;
  /** A GraphRAG grouping: false when the caller may not read the reports or none exist. */
  available?: boolean;
  unavailable?: 'access' | 'none';
  reason?: string;
  levels?: { level: number; communities: number }[];
};

export const graphGroups = (ds: string, req: GroupsRequest, signal?: AbortSignal) =>
  json<GroupsAnswer>(`/api/v1/datasets/${enc(ds)}/graph/groups`, {
    ...jsonBody(req),
    ...workspaceRead(signal),
  });
