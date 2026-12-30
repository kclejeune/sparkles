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
  const abort = () => server.child.kill('SIGKILL');
  try {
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
    // A node:test timeout can leave the property blocked on a response.
    // Close the server even when the callback cannot reach its finally.
    signal.throwIfAborted();
    signal.addEventListener('abort', abort, { once: true });
    const base = server.url;
    const client = new SparklesClient(base, { fetch: fetchLocal });
    let serial = 0;
    return await run({
      base,
      client,
      async freshDataset(dbType = 'mem') {
        signal.throwIfAborted();
        const name = `trial${++serial}`;
        const created = await client.api.POST('/api/v1/datasets', {
          body: { dbName: name, dbType },
        });
        assert.equal(created.response.status, 201, JSON.stringify(created.error));
        return { name, path: `/api/v1/datasets/${name}`, main: client.dataset(name) };
      },
    });
  } finally {
    signal.removeEventListener('abort', abort);
    try {
      if (server) await stopServer(server.child);
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  }
}
