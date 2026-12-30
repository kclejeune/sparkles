import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import test from 'node:test';
import { binary, withLiveServer } from './fixtures/live-server.mjs';

const fixtureUrl = new URL('./fixtures/live-server.mjs', import.meta.url).href;

function isAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if (error.code === 'ESRCH') return false;
    throw error;
  }
}

async function waitForExit(pid, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (isAlive(pid) && Date.now() < deadline) await delay(50);
  return !isAlive(pid);
}

async function makePidWrapper(dir, pidFile) {
  const wrapper = join(dir, 'sparkles-wrapper.sh');
  const shellQuote = (value) => `'${value.replaceAll("'", "'\\''")}'`;
  await writeFile(
    wrapper,
    `#!/bin/sh\nprintf '%s\\n' "$$" > ${shellQuote(pidFile)}\nexec ${shellQuote(binary)} "$@"\n`,
    { mode: 0o755 },
  );
  return wrapper;
}

test(
  'cancellation after readiness stops the server and removes its temp directory even when the callback blocks',
  {
    skip: !binary
      ? 'requires SPARKLES_CLIENT_TEST_SERVER_BIN'
      : process.platform === 'win32'
        ? 'wrapper uses a POSIX shell script'
        : false,
    timeout: 20_000,
  },
  async () => {
    const scratch = await mkdtemp(join(tmpdir(), 'sparkles-live-cancel-'));
    const pidFile = join(scratch, 'server.pid');
    const dataRoot = join(scratch, 'tmp');
    await mkdir(dataRoot);
    let childPid;
    try {
      const wrapper = await makePidWrapper(scratch, pidFile);
      const helper = `
        import { withLiveServer } from ${JSON.stringify(fixtureUrl)};
        const controller = new AbortController();
        try {
          await withLiveServer(controller.signal, async () => {
            console.log('ready');
            setTimeout(() => controller.abort(new Error('cancelled after ready')), 50);
            await new Promise(() => {});
          });
          console.log('unexpected-resolve');
          process.exit(2);
        } catch (error) {
          console.log('rejected:' + (error instanceof Error ? error.message : String(error)));
        }
      `;
      const proc = spawn(process.execPath, ['--input-type=module', '-e', helper], {
        env: { ...process.env, SPARKLES_CLIENT_TEST_SERVER_BIN: wrapper, TMPDIR: dataRoot },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      let stdout = '';
      let stderr = '';
      proc.stdout.on('data', (chunk) => (stdout += chunk));
      proc.stderr.on('data', (chunk) => (stderr += chunk));
      const [code, signal] = await once(proc, 'close');
      assert.equal(code, 0, stderr || stdout);
      assert.equal(signal, null, stderr || stdout);
      assert.match(stdout, /^ready\nrejected:cancelled after ready\n$/);

      childPid = Number((await readFile(pidFile, 'utf8')).trim());
      assert.ok(Number.isInteger(childPid) && childPid > 0, `unexpected pid ${childPid}`);
      assert.equal(isAlive(childPid), false, `server pid ${childPid} should have exited`);
      assert.deepEqual(await readdir(dataRoot), []);
    } finally {
      if (childPid && isAlive(childPid)) {
        try {
          process.kill(childPid, 'SIGKILL');
        } catch {}
      }
      await rm(scratch, { recursive: true, force: true });
    }
  },
);

test(
  'process exit after readiness kills the live server child',
  {
    skip: !binary
      ? 'requires SPARKLES_CLIENT_TEST_SERVER_BIN'
      : process.platform === 'win32'
        ? 'wrapper uses a POSIX shell script'
        : false,
    timeout: 20_000,
  },
  async () => {
    const scratch = await mkdtemp(join(tmpdir(), 'sparkles-live-exit-'));
    const pidFile = join(scratch, 'server.pid');
    const dataRoot = join(scratch, 'tmp');
    await mkdir(dataRoot);
    let childPid;
    try {
      const wrapper = await makePidWrapper(scratch, pidFile);
      const helper = `
        import { withLiveServer } from ${JSON.stringify(fixtureUrl)};
        const controller = new AbortController();
        await withLiveServer(controller.signal, async () => {
          console.log('ready');
          process.exit(0);
        });
      `;
      const proc = spawn(process.execPath, ['--input-type=module', '-e', helper], {
        env: { ...process.env, SPARKLES_CLIENT_TEST_SERVER_BIN: wrapper, TMPDIR: dataRoot },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      let stdout = '';
      let stderr = '';
      proc.stdout.on('data', (chunk) => (stdout += chunk));
      proc.stderr.on('data', (chunk) => (stderr += chunk));
      const [code, signal] = await once(proc, 'close');
      assert.equal(code, 0, stderr || stdout);
      assert.equal(signal, null, stderr || stdout);
      assert.equal(stdout, 'ready\n');

      childPid = Number((await readFile(pidFile, 'utf8')).trim());
      assert.ok(Number.isInteger(childPid) && childPid > 0, `unexpected pid ${childPid}`);
      assert.equal(
        await waitForExit(childPid),
        true,
        `server pid ${childPid} should have been killed on parent exit`,
      );
    } finally {
      if (childPid && isAlive(childPid)) {
        try {
          process.kill(childPid, 'SIGKILL');
        } catch {}
      }
      await rm(scratch, { recursive: true, force: true });
    }
  },
);

test(
  'withDataset deletes its dataset after both success and failure',
  { skip: !binary, timeout: 20_000 },
  async (t) => {
    await withLiveServer(t.signal, async ({ client, withDataset }) => {
      let okName;
      const result = await withDataset(async ({ name }) => {
        okName = name;
        const found = await client.api.GET('/api/v1/datasets/{ds}', {
          params: { path: { ds: name } },
        });
        assert.equal(found.response.status, 200);
        return 'done';
      });
      assert.equal(result, 'done');
      const goneAfterOk = await client.api.GET('/api/v1/datasets/{ds}', {
        params: { path: { ds: okName } },
      });
      assert.equal(goneAfterOk.response.status, 404);

      let failName;
      await assert.rejects(
        withDataset(async ({ name }) => {
          failName = name;
          throw new Error('boom');
        }),
        /boom/,
      );
      const goneAfterFail = await client.api.GET('/api/v1/datasets/{ds}', {
        params: { path: { ds: failName } },
      });
      assert.equal(goneAfterFail.response.status, 404);
    });
  },
);
