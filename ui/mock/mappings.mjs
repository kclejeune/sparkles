// Mock of stored mappings (F19 §8, docs/API.md "Stored mappings"): the routes under
// `/$/mappings/{ds}` and `POST /{ds}/mappings/{name}/run`, with versions, preconditions and
// the last run. The check finds the file names in the text with a pattern. A run maps each
// row of a CSV file to one `rdfs:label` triple instead of evaluating the mapping, which is
// enough for the page's preview, counts and history.

const LABEL = 'http://www.w3.org/2000/01/rdf-schema#label';
const KINDS = {
  'text/turtle': 'rml',
  'application/yaml': 'yarrrml',
  'application/csvm+json': 'csvw',
  'application/sparql-query': 'template',
};

/** Per dataset, per name: the versions with their text, oldest first, and the last run. */
const stores = {};

const summary = (d) => ({
  kind: d.kind,
  triplesMaps: (d.text.match(/TriplesMap|sources:/g) ?? []).length,
  files:
    d.kind === 'template'
      ? []
      : [...new Set([...d.text.matchAll(/["']([\w./-]+\.(?:csv|tsv|json))/g)].map((m) => m[1]))],
  connections: [],
  graphs: /graphMap[^;.]*template/.test(d.text) ? null : [],
  warnings: [],
});

const view = (name, m, d, text) => ({
  name,
  kind: d.kind,
  ...(d.description ? { description: d.description } : {}),
  version: d.version,
  ...(text ? { text: d.text } : {}),
  summary: summary(d),
  ...(m.lastRun ? { lastRun: m.lastRun } : {}),
});

/** Answers a mapping route, or returns false for another path. */
export async function handleMappings(req, res, url, seg, h) {
  const { send, fail, readBody, datasets, isAdmin } = h;
  if (
    seg[0] !== 'api' ||
    seg[1] !== 'v1' ||
    seg[2] !== 'datasets' ||
    !seg[3] ||
    seg[4] !== 'mappings'
  )
    return false;
  const dsName = seg[3];
  const name = seg[5];
  const sub = seg[6];
  if (sub !== 'run') {
    const ds = datasets.get(dsName);
    if (!ds) return (fail(res, 404, `No such dataset: ${dsName}`), true);
    const store = (stores[dsName] ??= new Map());
    if (!name) {
      const mappings = [...store].map(([n, m]) => view(n, m, m.versions.at(-1), false));
      return (send(res, 200, { dataset: ds.name, mappings }), true);
    }
    const m = store.get(name);
    const head = m?.versions.at(-1);
    if (req.method !== 'GET' && !isAdmin(req))
      return (fail(res, 403, `admin access to /${ds.name} needed`), true);
    const tag = req.headers['if-match'];
    if (req.method !== 'GET' && tag && tag !== `"v${head?.version.version}"`)
      return (fail(res, 412, 'the stored mapping is at another version'), true);
    if (req.method === 'PUT') {
      if (head && req.headers['if-none-match'] === '*')
        return (fail(res, 412, `the stored mapping '${name}' exists`), true);
      const media = String(req.headers['content-type'] ?? '').split(';')[0];
      const kind = url.searchParams.get('kind') ?? KINDS[media];
      if (!kind) return (fail(res, 415, `not a mapping: ${media}`), true);
      const text = (await readBody(req)).toString('utf8');
      const description = url.searchParams.get('description') ?? undefined;
      const changed = !head || head.text !== text || head.description !== description;
      const next = m ?? { versions: [] };
      if (changed)
        next.versions.push({
          kind,
          text,
          description,
          version: {
            version: (head?.version.version ?? 0) + 1,
            created: new Date().toISOString(),
            message: req.headers['sparkles-commit-message'],
            digest: '0'.repeat(64),
          },
        });
      store.set(name, next);
      const body = { ...view(name, next, next.versions.at(-1), false), changed };
      return (send(res, head ? 200 : 201, body), true);
    }
    if (!m) return (fail(res, 404, `no stored mapping '${name}' in /${ds.name}`), true);
    if (req.method === 'DELETE') {
      store.delete(name);
      return (send(res, 204, ''), true);
    }
    if (sub === 'versions') {
      const versions = m.versions.map((d) => d.version);
      return (send(res, 200, { dataset: ds.name, name, versions }), true);
    }
    const asked = url.searchParams.get('version');
    const d = asked ? m.versions.find((x) => String(x.version.version) === asked) : head;
    if (!d) return (fail(res, 404, `no version ${asked} of '${name}'`), true);
    return (send(res, 200, view(name, m, d, true)), true);
  }

  if (sub !== 'run' || req.method !== 'POST') return false;
  const ds = datasets.get(dsName);
  // a branch shares the mappings of its dataset, which `dsName` names
  const m = ds && stores[dsName]?.get(name);
  if (!m) return (fail(res, 404, `no stored mapping '${name}'`), true);
  if (ds.protected)
    return (
      fail(res, 403, `branch ${ds.branchName} is protected`, { code: 'branch-protected' }), true
    );
  const stale = h.ifMatchFails(req, ds);
  if (stale) return (fail(res, 412, stale, { code: 'precondition-failed' }), true);
  const p = url.searchParams;
  const asked = p.get('version');
  const d = asked ? m.versions.find((x) => String(x.version.version) === asked) : m.versions.at(-1);
  if (!d) return (fail(res, 404, `no version ${asked} of '${name}'`), true);
  const type = String(req.headers['content-type'] ?? '');
  const parts = type.startsWith('multipart/')
    ? h.parseMultipart(await readBody(req), type).filter((x) => x.filename)
    : [];
  for (const f of summary(d).files)
    if (!parts.some((x) => x.filename === f.split('/').pop()))
      return (fail(res, 400, `the run needs ${f}`, { code: 'mapping-source-missing' }), true);
  const { ox } = h;
  const graph = p.get('graph') ? ox.namedNode(p.get('graph')) : ox.defaultGraph();
  const rows = parts
    .filter((x) => /\.csv$/i.test(x.filename))
    .flatMap((x) => x.data.toString('utf8').trim().split(/\r?\n/).slice(1));
  const before = h.quadSet(ds);
  const saved = ds.store.match();
  if (p.get('mode') === 'replace')
    for (const q of ds.store.match(null, null, null, graph)) ds.store.delete(q);
  for (const row of rows) {
    const [id, ...rest] = row.split(',');
    const s = ox.namedNode(`http://example.org/row/${encodeURIComponent(id)}`);
    ds.store.add(ox.quad(s, ox.namedNode(LABEL), ox.literal(rest.join(',') || id), graph));
  }
  if (h.asksDryRun(req, p)) {
    const after = h.quadSet(ds);
    const quads = [
      ...saved.filter((q) => !after.has(String(q))).map((q) => change('-', q)),
      ...ds.store
        .match()
        .filter((q) => !before.has(String(q)))
        .map((q) => change('+', q)),
    ];
    for (const q of ds.store.match()) ds.store.delete(q);
    for (const q of saved) ds.store.add(q);
    const head = h.headCommit(ds).seq;
    const limit = Number(p.get('changes') ?? 0);
    const inserted = quads.filter((q) => q.op === '+').length;
    const body = {
      dryRun: true,
      dataset: ds.name,
      datasetId: ds.id,
      committed: false,
      wouldCommit: quads.length > 0,
      outcome: quads.length ? 'commit' : 'no-change',
      head,
      commit: { seq: head + (quads.length ? 1 : 0), inserted, deleted: quads.length - inserted },
      changes: {
        total: quads.length,
        limit,
        truncated: quads.length > limit,
        quads: quads.slice(0, limit),
      },
    };
    return (send(res, 200, body, 'application/json', h.commitHeaders(ds, head)), true);
  }
  const version = d.version.version;
  const receipt = h.commitWrite(ds, 'load', before, {
    message: req.headers['sparkles-commit-message'] ?? `mapping ${name} (version ${version})`,
  });
  const mode = p.get('mode') ?? 'add';
  const counts = { rows: rows.length, quads: rows.length };
  m.lastRun = {
    time: new Date().toISOString(),
    version,
    mode,
    ...(receipt.committed ? { commit: receipt.commit.seq } : {}),
    ...counts,
  };
  const count = receipt.committed ? receipt.commit.inserted : 0;
  const body = { mapping: name, version, mode, ...counts, count, warnings: [] };
  return (send(res, 200, body, 'application/json', h.commitHeaders(ds, receipt.commit.seq)), true);
}

const change = (op, q) => ({
  op,
  subject: q.subject.toString(),
  predicate: q.predicate.toString(),
  object: q.object.toString(),
  graph: q.graph.termType === 'DefaultGraph' ? null : q.graph.toString(),
});
