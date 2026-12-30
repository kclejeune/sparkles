import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fetchLocal, startServer, stopServer } from '../../../../ui/scripts/server-process.mjs';
import { SparklesClient } from '../../dist/index.js';

export const binary = process.env.SPARKLES_CLIENT_TEST_SERVER_BIN;

// A property group shares a process. Replays and shrink attempts get fresh datasets too.
export async function withLiveServer(signal, run, extraArgs = []) {
  const directory = await mkdtemp(join(tmpdir(), 'sparkles-property-'));
  let server;
  let cleanupPromise;
  let rejectAbort;
  const aborted = new Promise((_, reject) => {
    rejectAbort = reject;
  });
  aborted.catch(() => {});

  const killChild = () => {
    if (server?.child.exitCode === null && server.child.signalCode === null) {
      server.child.kill('SIGKILL');
    }
  };
  const onAbort = () => {
    killChild();
    cleanup().then(
      () => rejectAbort(signal.reason),
      (error) => rejectAbort(error),
    );
  };
  const cleanup = () => {
    cleanupPromise ??= (async () => {
      signal.removeEventListener('abort', onAbort);
      try {
        if (server) await stopServer(server.child);
      } finally {
        process.off('exit', killChild);
        await rm(directory, { recursive: true, force: true });
      }
    })();
    return cleanupPromise;
  };

  try {
    signal.throwIfAborted();
    server = await startServer(
      binary,
      [
        'serve',
        '--data-dir',
        directory,
        '--host',
        '127.0.0.1',
        '--port',
        '0',
        '--cache-mb',
        '16',
        '--result-cache-mb',
        '0',
        '--history-cache-mb',
        '16',
        '--service-cache-mb',
        '0',
        ...extraArgs,
      ],
      join(directory, 'server.log'),
      { timeout: 15_000, readyPath: '/api/v1/server/ready', signal },
    );
    // startServer removes its exit handler once ready. Keep one registered for
    // the rest of the server's lifetime, and tear down both the process and
    // temp directory on abort even when the callback never settles.
    process.once('exit', killChild);
    signal.throwIfAborted();
    signal.addEventListener('abort', onAbort, { once: true });

    const base = server.url;
    const client = new SparklesClient(base, { fetch: fetchLocal });
    let serial = 0;
    const freshDataset = async (dbType = 'mem') => {
      signal.throwIfAborted();
      const name = `trial${++serial}`;
      const created = await client.api.POST('/api/v1/datasets', {
        body: { dbName: name, dbType },
      });
      assert.equal(created.response.status, 201, JSON.stringify(created.error));
      return { name, path: `/api/v1/datasets/${name}`, main: client.dataset(name) };
    };
    const deleteDataset = async (name) => {
      if (signal.aborted) return;
      try {
        const deleted = await client.api.DELETE('/api/v1/datasets/{ds}', {
          params: { path: { ds: name } },
        });
        assert.equal(deleted.response.status, 200, JSON.stringify(deleted.error));
      } catch (error) {
        if (!signal.aborted) throw error;
      }
    };
    const withDataset = async (fn, dbType = 'mem') => {
      const dataset = await freshDataset(dbType);
      try {
        return await fn(dataset);
      } finally {
        await deleteDataset(dataset.name);
      }
    };

    const runPromise = (async () =>
      run({ base, client, freshDataset, deleteDataset, withDataset }))();
    runPromise.catch(() => {});
    return await Promise.race([runPromise, aborted]);
  } finally {
    await cleanup();
  }
}
