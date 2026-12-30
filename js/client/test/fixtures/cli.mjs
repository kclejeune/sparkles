import { execFile } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { startServer, stopServer } from '../../../../ui/scripts/server-process.mjs';

// Each example, including every shrink attempt, gets a new config, catalog and server.
// In particular no proxy, credentials, Sparkles settings or logging flags are inherited.
export async function withCli(binary, trial) {
  const bin = resolve(binary);
  const cwd = await mkdtemp(join(tmpdir(), 'sparkles-cli-'));
  const env = {
    HOME: cwd,
    XDG_CONFIG_HOME: join(cwd, 'config'),
    XDG_DATA_HOME: join(cwd, 'data'),
    XDG_CACHE_HOME: join(cwd, 'cache'),
    TMPDIR: cwd,
    NO_COLOR: '1',
    RAYON_NUM_THREADS: '2',
    TOKIO_WORKER_THREADS: '2',
  };
  try {
    const { child, url } = await startServer(
      bin,
      ['serve', '--host', '127.0.0.1', '--port', '0', '--data-dir', join(cwd, 'server')],
      join(cwd, 'server.log'),
      { cwd, env, timeout: 15_000 },
    );
    const options = {
      cwd,
      env: { ...env, SPARKLES_SERVER: url },
      timeout: 15_000,
      killSignal: 'SIGKILL',
    };
    const run = (args, expected = 0) =>
      new Promise((accept, reject) => {
        execFile(bin, args, options, (error, stdout, stderr) => {
          const code = error ? error.code : 0;
          if (code !== expected) {
            reject(
              new Error(
                `sparkles ${args.join(' ')} expected exit ${expected}, got ${code}\n${stdout}\n${stderr}`,
                { cause: error },
              ),
            );
          } else {
            accept({ stdout, stderr });
          }
        }).stdin.end();
      });
    const json = async (args) => JSON.parse((await run([...args, '--format', 'json'])).stdout);
    try {
      return await trial({ cwd, url, run, json });
    } finally {
      await stopServer(child);
    }
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
}
