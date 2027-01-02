// The server-wide switches and source registries as layered settings kinds: the `outbound`
// kind holds the offline switch, `models.enabled` holds the AI switch, and the `registries`
// kind holds the registries by name. The helpers decide whether a change is a runtime value
// or the removal of one, so that a switch that is turned back leaves nothing behind.

import {
  deepEqual,
  fieldInfo,
  getAt,
  parsePath,
  pathString,
  setAt,
  type FieldInfo,
  type JsonObject,
  type SettingsKind,
} from './settings';
import type { SourceRegistries, SourceRegistry } from './sources-api';

export const OUTBOUND_URL = '/api/v1/server/settings/outbound';
export const REGISTRIES_URL = '/api/v1/server/settings/registries';

/** The protocols that a registry can speak, with what its endpoint names. */
export const ADAPTERS: readonly {
  kind: Exclude<SourceRegistry['kind'], 'bundled'>;
  label: string;
  placeholder: string;
}[] = [
  { kind: 'ontoportal', label: 'OntoPortal', placeholder: 'https://data.ontoportal.example.org' },
  { kind: 'dataverse', label: 'Dataverse', placeholder: 'https://dataverse.example.org' },
  { kind: 'zenodo', label: 'Zenodo or InvenioRDM', placeholder: 'https://zenodo.org' },
  { kind: 'ols4', label: 'Ontology Lookup Service 4', placeholder: 'https://ols.example.org/ols4' },
  { kind: 'databus', label: 'Databus', placeholder: 'https://databus.example.org/sparql' },
  {
    kind: 'obo-foundry',
    label: 'OBO Foundry document',
    placeholder: 'https://obo.example.org/registry/ontologies.jsonld',
  },
  {
    kind: 'bioregistry',
    label: 'Bioregistry document',
    placeholder: 'https://bioregistry.example.org/registry.json',
  },
  {
    kind: 'lov',
    label: 'Linked Open Vocabularies',
    placeholder: 'https://lov.example.org/dataset/api/v2',
  },
  {
    kind: 'qleverfiles',
    label: 'Qleverfile directory',
    placeholder: 'https://api.github.com/repos/OWNER/REPO/contents/PATH',
  },
  { kind: 'hugging-face', label: 'Hugging Face Hub', placeholder: 'https://hf.example.org' },
];

export const adapterLabel = (kind: string): string =>
  kind === 'bundled'
    ? 'Part of the server'
    : (ADAPTERS.find((a) => a.kind === kind)?.label ?? kind);

/** What writes a field's value: a merge patch, or the reset of a runtime value. */
export type FieldWrite = { patch: JsonObject } | { reset: string };

/**
 * How to give the field at `path` the value `value`. When the value without the runtime
 * layer is the same, the runtime value goes instead.
 */
export function fieldWrite(
  k: SettingsKind,
  path: string,
  value: unknown,
  fallback: unknown,
): FieldWrite {
  const p = parsePath(path);
  const base = getAt(k.declared, p) ?? fallback;
  if (fieldInfo(k, path).runtime && deepEqual(base, value)) return { reset: path };
  const patch: JsonObject = {};
  setAt(patch, p, value);
  return { patch };
}

export type RegistryRow = {
  name: string;
  title: string;
  kind: string;
  builtin: boolean;
  endpoint: string;
  /** The public address of a built-in registry. */
  defaultEndpoint?: string;
  enabled: boolean;
  enabledInfo: FieldInfo;
  endpointInfo: FieldInfo;
  /** Whether a declared or built-in endpoint remains once the runtime value is gone. */
  endpointResettable: boolean;
  /** A registry that only the runtime layer has can be removed. */
  removable: boolean;
};

export const registryPath = (name: string, field?: string): string =>
  pathString(['registries', name, ...(field ? [field] : [])]);

/** The rows of the Registries section: the bundled and built-in registries, then the others. */
export function registryRows(
  k: SettingsKind | null,
  listed: SourceRegistries | null,
): RegistryRow[] {
  if (!k) return [];
  const all = (k.effective.registries as Record<string, JsonObject> | undefined) ?? {};
  const known = new Map((listed?.registries ?? []).map((r) => [r.name, r]));
  return Object.entries(all)
    .map(([name, r]) => {
      const entry = known.get(name);
      const builtin = entry?.builtin ?? false;
      const info = fieldInfo(k, registryPath(name));
      const endpointInfo = fieldInfo(k, registryPath(name, 'endpoint'));
      return {
        name,
        title: typeof r.title === 'string' ? r.title : name,
        kind: String(r.kind ?? ''),
        builtin,
        endpoint: typeof r.endpoint === 'string' ? r.endpoint : '',
        defaultEndpoint: entry?.defaultEndpoint,
        enabled: r.enabled !== false,
        enabledInfo: fieldInfo(k, registryPath(name, 'enabled')),
        endpointInfo,
        endpointResettable: entry?.defaultEndpoint !== undefined || endpointInfo.hasDeclared,
        removable:
          listed !== null && !builtin && !info.hasDeclared && !info.locked && !info.partlyLocked,
      };
    })
    .sort(
      (a, b) =>
        Number(b.kind === 'bundled') - Number(a.kind === 'bundled') ||
        Number(b.builtin) - Number(a.builtin) ||
        a.title.localeCompare(b.title),
    );
}

/** Why an endpoint cannot be used, or null. The server makes the same checks. */
export function endpointProblem(endpoint: string): string | null {
  let url: URL;
  try {
    url = new URL(endpoint.trim());
  } catch {
    return 'Enter a valid endpoint URL.';
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:')
    return 'The endpoint must be an http or https URL.';
  if (url.username || url.password || /[?#]/.test(endpoint))
    return 'The endpoint cannot hold credentials, a query or a fragment.';
  return null;
}

/** The merge patch that adds a registry from the Add form, or why it cannot. */
export function newRegistryPatch(
  existing: readonly string[],
  input: { name: string; title: string; kind: string; endpoint: string },
): { patch: JsonObject } | { error: string } {
  const name = input.name.trim();
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(name))
    return {
      error:
        'A name has 1 to 64 letters, digits, dots, hyphens or underscores and starts with a letter or digit.',
    };
  if (existing.includes(name)) return { error: `A registry named ${name} already exists.` };
  if (!ADAPTERS.some((a) => a.kind === input.kind)) return { error: 'Choose a type.' };
  const problem = endpointProblem(input.endpoint);
  if (problem) return { error: problem };
  const title = input.title.trim();
  return {
    patch: {
      registries: {
        [name]: {
          kind: input.kind,
          endpoint: input.endpoint.trim(),
          ...(title ? { title } : {}),
        },
      },
    },
  };
}
