// Mock of the server-wide `outbound` and `registries` settings kinds and of the list of
// source registries, for UI development and the mock UI tests:
// `/api/v1/server/settings/{outbound,registries}` and `/api/v1/server/catalog/registries`, in
// the shapes of docs/openapi.json (`ServerSettingsKind`, `SourceRegistries`). The server's
// configuration points the Bioregistry at a mirror and locks that endpoint. Writes change a
// runtime layer kept in memory, and a `DELETE` of a kind without a field clears it.

import {
  at,
  buildSettingsKind,
  clone,
  effectiveLayer,
  isObj,
  merge,
  parse,
  prune,
  readBody,
  removeAt,
} from './settings-layer.mjs';

const REGISTRIES = {
  core: { kind: 'bundled', title: 'W3C and core vocabularies' },
  'obo-foundry': {
    kind: 'obo-foundry',
    title: 'OBO Foundry',
    endpoint: 'https://obofoundry.org/registry/ontologies.jsonld',
  },
  bioregistry: {
    kind: 'bioregistry',
    title: 'Bioregistry',
    endpoint:
      'https://raw.githubusercontent.com/biopragmatics/bioregistry/main/exports/registry/registry.json',
  },
  lov: {
    kind: 'lov',
    title: 'Linked Open Vocabularies',
    endpoint: 'https://lov.linkeddata.es/dataset/api/v2',
  },
  databus: {
    kind: 'databus',
    title: 'DBpedia Databus',
    endpoint: 'https://databus.dbpedia.org/sparql',
  },
  zenodo: { kind: 'zenodo', title: 'Zenodo', endpoint: 'https://zenodo.org' },
  bioportal: {
    kind: 'ontoportal',
    title: 'BioPortal',
    endpoint: 'https://data.bioontology.org',
  },
};

const KINDS = {
  outbound: {
    defaults: { disabled: false },
    declared: {},
    locked: [],
    runtime: {},
    version: 1,
  },
  registries: {
    defaults: {
      registries: Object.fromEntries(
        Object.entries(REGISTRIES).map(([name, r]) => [name, { ...r, enabled: true }]),
      ),
    },
    declared: {
      registries: { bioregistry: { endpoint: 'https://mirror.example.org/bioregistry.json' } },
    },
    locked: ['registries.bioregistry.endpoint'],
    runtime: {},
    version: 1,
  },
};

const effectiveOf = (k) =>
  effectiveLayer({
    base: merge(k.defaults, k.declared),
    declared: k.declared,
    locked: k.locked,
    runtime: k.runtime,
  });

const view = (kind) =>
  buildSettingsKind({
    kind,
    effective: effectiveOf(KINDS[kind]),
    declared: KINDS[kind].declared,
    runtime: KINDS[kind].runtime,
    locked: KINDS[kind].locked,
    version: KINDS[kind].version,
    check: () => {},
  });

/** `GET /api/v1/server/catalog/registries`. */
const list = () => ({
  offline: effectiveOf(KINDS.outbound).disabled === true,
  registries: Object.entries(effectiveOf(KINDS.registries).registries).map(([name, r]) => ({
    name,
    title: r.title ?? name,
    kind: r.kind,
    enabled: r.enabled !== false,
    builtin: name in REGISTRIES,
    offline: r.kind === 'bundled',
    ...(r.endpoint ? { endpoint: r.endpoint } : {}),
    ...(REGISTRIES[name]?.endpoint ? { defaultEndpoint: REGISTRIES[name].endpoint } : {}),
  })),
});

/** Handles the routes above; false when the request is not one of them. */
export function handleNetwork(req, res, seg, { send, fail }) {
  const path = seg.join('/');
  if (path === 'api/v1/server/catalog/registries') {
    if (req.method === 'GET') send(res, 200, list());
    else fail(res, 405, 'method not allowed');
    return true;
  }
  const kind = /^api\/v1\/server\/settings\/(outbound|registries)$/.exec(path)?.[1];
  if (!kind) return false;
  const k = KINDS[kind];
  if (req.method === 'GET') {
    send(res, 200, view(kind));
    return true;
  }
  const ifMatch = req.headers['if-match'];
  if (ifMatch && ifMatch !== `"mock-${kind}-${k.version}"`) {
    fail(res, 412, `the ${kind} settings of the server changed; read them again`);
    return true;
  }
  /** Stores a runtime layer, unless it changes a locked field. */
  const commit = (next) => {
    for (const l of k.locked) {
      const p = parse(l);
      const v = at(next, p);
      if (v !== undefined && v !== at(k.declared, p))
        return send(res, 409, {
          error: `the settings file locks ${l} of ${kind} for the server`,
          code: 'locked-by-config',
          fields: [l],
        });
      removeAt(next, p);
    }
    k.runtime = prune(next);
    k.version++;
    send(res, 200, view(kind));
  };
  if (req.method === 'DELETE') {
    const field = new URL(req.url, 'http://mock').searchParams.get('field');
    const next = field ? clone(k.runtime) : {};
    if (field) removeAt(next, parse(field));
    commit(next);
  } else if (req.method === 'PATCH') {
    void readBody(req).then((text) => {
      let body;
      try {
        body = JSON.parse(text);
      } catch {
        // refused below
      }
      if (isObj(body)) commit(merge(k.runtime, body));
      else send(res, 400, { error: 'the body is not a JSON object', code: 'bad-settings' });
    });
  } else fail(res, 405, 'method not allowed');
  return true;
}
