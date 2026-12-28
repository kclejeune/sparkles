import test from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import * as http from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fetchLocal, startServer, stopServer } from '../../../ui/scripts/server-process.mjs';
import { SparklesClient, factory, BudgetExceededError, ConflictError } from '../dist/index.js';

const binary = process.env.SPARKLES_CLIENT_TEST_SERVER_BIN;
test(
  'real Sparkles server: memory branch isolation, streaming queries, snapshots, GSP ETags, history and typed administration',
  { skip: !binary, timeout: 30_000 },
  async (t) => {
    const directory = await mkdtemp(join(tmpdir(), 'sparkles-client-server-'));
    const proxyRequests = [];
    const proxy = http.createServer((request, response) => {
      proxyRequests.push(request.url);
      response.writeHead(502).end();
    });
    proxy.on('connect', (request, socket) => {
      proxyRequests.push(request.url);
      socket.end('HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n');
    });
    proxy.listen(0, '127.0.0.1');
    await once(proxy, 'listening');
    const restoreProxy = http.setGlobalProxyFromEnv?.({
      http_proxy: `http://127.0.0.1:${proxy.address().port}`,
      no_proxy: 'localhost',
    });
    let server;
    try {
      const { child, url: base } = await startServer(
        binary,
        [
          'serve',
          '--data-dir',
          directory,
          '--host',
          '127.0.0.1',
          '--port',
          '0',
          '--mem',
          'wiki',
          '--cache-mb',
          '16',
          '--result-cache-mb',
          '0',
          '--history-cache-mb',
          '16',
          '--service-cache-mb',
          '0',
        ],
        join(directory, 'server.log'),
        { timeout: 15_000, readyPath: '/api/v1/server/ready' },
      );
      server = child;
      const client = new SparklesClient(base, { fetch: fetchLocal }),
        main = client.dataset('wiki');
      for (const empty of [false, true]) {
        const result = await main.select(
          `SELECT ?未 ?s ?x WHERE { VALUES (?x ?s) { (1 UNDEF) (UNDEF 2) } ${empty ? 'FILTER(false)' : ''} }`,
        );
        const projection = result.variables;
        assert.deepEqual(
          projection.map((v) => v.value),
          ['未', 's', 'x'],
        );
        const rows = await result.toArray();
        assert.deepEqual(
          rows.map((row) => projection.map((v) => row.get(v)?.value)),
          empty
            ? []
            : [
                [undefined, undefined, '1'],
                [undefined, '2', undefined],
              ],
        );
        assert.equal(result.variables, projection);
      }
      const inserted = await main.update('INSERT DATA { ex:s ex:p "héllo"@fr }', {
        prefixes: { ex: 'urn:' },
        message: 'first',
      });
      assert.equal(inserted.inserted, 1n);
      assert.equal(inserted.receipt.commit.seq, 1n);
      assert.equal((await main.settings.describe.set({ mode: 'scbd' })).mode, 'scbd');
      assert.equal((await main.settings.describe.get()).mode, 'scbd');
      const description = await main.describe('DESCRIBE <urn:s>', { describe: 'cbd' });
      assert.equal((await description.toArray())[0].object.value, 'héllo');
      assert.equal((await main.settings.describe.reset()).mode, 'cbd');
      assert.equal((await main.settings.aggregateErrors.set({ mode: 'spec' })).mode, 'spec');
      await main.settings.aggregateErrors.reset();
      const create = await client.api.POST('/api/v1/datasets/{ds}/branches', {
        params: { path: { ds: 'wiki' } },
        body: { name: 'work' },
      });
      assert.equal(create.response.status, 201);
      const branch = client.dataset('wiki', 'work');
      await branch.update('INSERT DATA { <urn:t> <urn:p> 2 }', { message: 'branch-only' });
      assert(await branch.ask('ASK { <urn:t> <urn:p> 2 }'));
      assert.equal(await main.ask('ASK { <urn:t> <urn:p> 2 }'), false);
      const rows = await (
        await branch.select('SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?s')
      ).toArray();
      assert.equal(rows.length, 2);
      assert.equal(rows[0].get('o').language, 'fr');
      const old = await branch.ask('ASK { <urn:t> <urn:p> 2 }', { at: 1n });
      assert.equal(old, false);
      const page = await branch.commits({ limit: 1 });
      assert.equal(page.commits[0].message, 'branch-only');
      assert.equal(page.commits[0].seq, 2n);
      assert.equal(page.head, 2n);
      const next = await branch.commits({ limit: 1, before: 2n });
      assert.equal(next.commits[0].seq, 1n);
      const preview = await branch.previewUpdate('INSERT DATA { <urn:preview> <urn:p> 1 }', {
        changes: 1,
      });
      assert.equal(preview.outcome, 'commit');
      assert.equal(preview.committed, false);
      assert.equal(preview.head, 2n);
      assert.equal(preview.changes.total, 1n);
      assert.equal(await branch.ask('ASK { <urn:preview> <urn:p> 1 }'), false);
      assert.equal((await branch.commits({ limit: 1 })).head, 2n);
      await assert.rejects(
        branch.batch([
          'INSERT DATA { <urn:partial> <urn:p> 1 } # keep the separator outside the comment',
          'LOAD <urn:unsupported-scheme>',
          'INSERT DATA { <urn:partial> <urn:p> 2 }',
        ]),
        /LOAD/,
      );
      assert.equal(await branch.ask('ASK { <urn:partial> <urn:p> ?o }'), false);
      assert.equal((await branch.commits({ limit: 1 })).head, 2n);
      const graph = factory.namedNode('urn:g');
      await branch.graphs.put(graph, '<urn:g-s> <urn:p> "graph" .', {
        contentType: 'application/n-triples',
        message: 'graph',
      });
      const response = await branch.graphs.get(graph);
      const etag = response.headers.get('etag');
      assert(etag);
      assert((await response.text()).includes('graph'));
      await branch.graphs.put(graph, '<urn:g-s> <urn:p> "updated" .', {
        contentType: 'application/n-triples',
        ifMatch: etag,
      });
      await assert.rejects(
        branch.graphs.put(graph, '<urn:g-s> <urn:p> "stale" .', {
          contentType: 'application/n-triples',
          ifMatch: etag,
        }),
        ConflictError,
      );
      assert.equal(
        (await (await branch.construct('CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }')).toArray())
          .length,
        2,
      );
      await assert.rejects(
        async () => (await branch.select('SELECT ?s WHERE { ?s ?p ?o }', { maxRows: 1 })).toArray(),
        BudgetExceededError,
      );
      const batch = await branch.batch([
        'PREFIX ex: <urn:> INSERT DATA { ex:batch ex:p "first; part" };',
        'INSERT DATA { ex:batch ex:p "second part" }',
      ]);
      assert.equal(batch.inserted, 2n);
      assert.equal(batch.receipt.commit.seq, (await branch.commits({ limit: 1 })).head);
      const administrative = await client.api.GET('/api/v1/datasets/{ds}', {
        params: { path: { ds: 'wiki' } },
      });
      assert.equal(administrative.data.name, 'wiki');
      const renamed = await client.api.PATCH('/api/v1/datasets/{ds}/branches/{name}', {
        params: { path: { ds: 'wiki', name: 'work' } },
        body: { name: 'renamed' },
      });
      assert.equal(renamed.response.status, 200);
      assert(await client.dataset('wiki', 'renamed').ask('ASK { <urn:t> <urn:p> 2 }'));

      await t.test('preview preserves combined WAL guard and quota refusals', async () => {
        const ds = 'guarded';
        const created = await client.api.POST('/api/v1/datasets', {
          body: { dbName: ds, dbType: 'persistent' },
        });
        assert.equal(created.response.status, 201, JSON.stringify(created.error));
        const params = (kind) => ({ path: { ds, kind } });
        const guard = await client.api.PUT('/api/v1/datasets/{ds}/settings/{kind}', {
          params: params('validation'),
          body: {
            mode: 'reject',
            shapes: {
              format: 'text/turtle',
              inline: `@prefix sh: <http://www.w3.org/ns/shacl#> .
<urn:shape> a sh:NodeShape ; sh:targetClass <urn:Person> ;
  sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .`,
            },
          },
        });
        assert.equal(guard.response.status, 200, JSON.stringify(guard.error));
        const quota = await client.api.GET('/api/v1/datasets/{ds}/settings/{kind}', {
          params: params('quota'),
        });
        assert.equal(quota.response.status, 200, JSON.stringify(quota.error));
        const limit = quota.data.usedBytes + 10;
        const limited = await client.api.PUT('/api/v1/datasets/{ds}/settings/{kind}', {
          params: params('quota'),
          body: { maxBytes: limit },
        });
        assert.equal(limited.response.status, 200, JSON.stringify(limited.error));

        const dataset = client.dataset(ds);
        const { head } = await dataset.commits({ limit: 1 });
        const preview = await dataset.previewUpdate(
          `INSERT DATA { <urn:alice> a <urn:Person> ; <urn:padding> "${'x'.repeat(1024)}" }`,
        );
        assert.equal(preview.outcome, 'rejected');
        assert.equal(preview.committed, false);
        assert.equal(preview.wouldCommit, true);
        assert.equal(preview.head, head);
        assert.equal(preview.commit.seq, head + 1n);
        assert.equal(preview.commit.bulk, false);
        assert.equal(preview.validation?.status, 'rejected');
        assert.equal(preview.storage.status, 'refused');
        assert.equal(preview.storage.limit, limit);
        assert(preview.storage.projected > limit);
        assert.equal((await dataset.commits({ limit: 1 })).head, head);
        assert.equal(await dataset.ask('ASK { <urn:alice> a <urn:Person> }'), false);
      });
    } finally {
      if (server) await stopServer(server);
      restoreProxy?.();
      proxy.close();
      await rm(directory, { recursive: true, force: true });
      assert.deepEqual(proxyRequests, []);
    }
  },
);
