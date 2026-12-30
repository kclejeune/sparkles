import { execFile } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { startServer, stopServer } from '../../../../ui/scripts/server-process.mjs';

function killChild(child) {
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    try {
      child.kill('SIGKILL');
    } catch {
      // Child already exited between the liveness check and kill().
    }
  }
}

// Each example, including every shrink attempt, gets a new config, catalog and server.
// In particular no proxy, credentials, Sparkles settings or logging flags are inherited.
export async function withCli(binary, trial, { signal, serverArgs } = {}) {
  signal?.throwIfAborted();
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
  const activeChildren = new Map();
  let serverChild;
  const killAll = () => {
    for (const child of activeChildren.keys()) killChild(child);
  };
  const track = (child) => {
    if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
    // An error (including cancellation) can precede the actual process exit.
    const closed = new Promise((resolve) => child.once('close', resolve));
    activeChildren.set(child, closed);
    closed.then(() => activeChildren.delete(child));
  };
  process.once('exit', killAll);
  signal?.addEventListener('abort', killAll, { once: true });
  try {
    signal?.throwIfAborted();
    const { child, url } = await startServer(
      bin,
      serverArgs ?? [
        'serve',
        '--host',
        '127.0.0.1',
        '--port',
        '0',
        '--data-dir',
        join(cwd, 'server'),
      ],
      join(cwd, 'server.log'),
      { cwd, env, timeout: 15_000, signal },
    );
    serverChild = child;
    track(serverChild);
    signal?.throwIfAborted();
    const options = {
      cwd,
      env: { ...env, SPARKLES_SERVER: url },
      timeout: 15_000,
      killSignal: 'SIGKILL',
    };
    const run = (args, expected = 0) => {
      signal?.throwIfAborted();
      return new Promise((accept, reject) => {
        const child = execFile(bin, args, options, (error, stdout, stderr) => {
          if (signal?.aborted) {
            reject(signal.reason ?? error);
            return;
          }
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
        });
        track(child);
        child.stdin?.end();
      });
    };
    const json = async (args) => JSON.parse((await run([...args, '--format', 'json'])).stdout);
    return await trial({ cwd, url, run, json, signal });
  } finally {
    if (signal?.aborted) killAll();
    const serverStop = serverChild
      ? stopServer(serverChild, signal?.aborted ? 0 : 10_000)
      : Promise.resolve();
    await Promise.allSettled([serverStop, ...activeChildren.values()]);
    signal?.removeEventListener('abort', killAll);
    process.off('exit', killAll);
    await rm(cwd, { recursive: true, force: true });
  }
}
