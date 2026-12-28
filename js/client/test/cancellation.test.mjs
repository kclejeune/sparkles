import assert from 'node:assert/strict';
import test from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { CancelledError, QueryTimeoutError, SparklesClient } from '../dist/index.js';

setFlagsFromString('--expose-gc');
const collectGarbage = runInNewContext('gc');
const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
/** A JSON response whose body never ends. */
const stalled = () =>
  new Response(new ReadableStream({ pull: () => new Promise(() => {}) }), {
    headers: { 'content-type': 'application/json' },
  });

test(
  'an abort and a deadline hold after the requests behind them are collected',
  { timeout: 20_000 },
  async (t) => {
    // the timer of a deadline does not keep the process alive, as a socket would
    const alive = setInterval(() => {}, 1000);
    t.after(() => clearInterval(alive));
    for (const fetch of [() => new Promise(() => {}), async () => stalled()]) {
      const client = new SparklesClient('http://example.test', { fetch });
      const ds = client.dataset('wiki');
      const calls = {
        update: (o) => ds.update(UPDATE, o),
        explain: (o) => ds.explain('ASK {}', o),
        commits: (o) => ds.commits(o),
        ask: (o) => ds.ask('ASK {}', o),
        api: ({ signal }) => client.api.GET('/api/v1/server/live', { signal, parseAs: 'text' }),
      };
      for (const [name, call] of Object.entries(calls)) {
        const controller = new AbortController();
        const pending = [assert.rejects(call({ signal: controller.signal }), CancelledError, name)];
        if (name !== 'api')
          pending.push(assert.rejects(call({ timeout: 200 }), QueryTimeoutError, name));
        await sleep(10);
        collectGarbage();
        await sleep(10);
        collectGarbage();
        controller.abort();
        await Promise.all(pending);
      }
    }
  },
);

test('an abort right after a write sends nothing and leaves no doubt about it', async () => {
  let calls = 0;
  const fetch = async () => {
    calls++;
    return new Response(null, { status: 204 });
  };
  const ds = new SparklesClient('http://example.test', { fetch }).dataset('wiki');
  const controller = new AbortController();
  const update = ds.update(UPDATE, { signal: controller.signal });
  controller.abort();
  await assert.rejects(update, (error) => {
    assert(error instanceof CancelledError);
    assert.equal(error.details.writeOutcome, undefined);
    return true;
  });
  assert.equal(calls, 0);
});

test('the transfer idle clock bounds the read of the CSRF token', { timeout: 5_000 }, async () => {
  const paths = [];
  const fetch = async (request) => {
    paths.push(new URL(request.url).pathname);
    return stalled();
  };
  const options = { fetch, credentials: 'include', transferIdleTimeout: 20 };
  const ds = new SparklesClient('http://example.test', options).dataset('wiki');
  await assert.rejects(ds.update(UPDATE), (error) => {
    assert(error instanceof QueryTimeoutError);
    assert.equal(error.details.writeOutcome, undefined);
    return true;
  });
  assert.deepEqual(paths, ['/api/v1/auth/me']);
});

test('a retry sends the request that was made, not what became of its options', async () => {
  const sent = [];
  const fetch = async (request) => {
    sent.push([request.method, request.headers.get('x-test'), await request.text()]);
    return new Response('pong', {
      status: sent.length === 1 ? 503 : 200,
      headers: { 'retry-after': '0' },
    });
  };
  const client = new SparklesClient('http://example.test', { fetch });
  const init = { method: 'POST', headers: { 'x-test': 'a' }, body: 'a' };
  const pending = client.request('/api/v1/server/live', init, true);
  init.headers['x-test'] = 'b';
  Object.assign(init, { body: 'b', method: 'PUT', signal: AbortSignal.abort() });
  assert.equal(await (await pending).text(), 'pong');
  assert.deepEqual(sent, [
    ['POST', 'a', 'a'],
    ['POST', 'a', 'a'],
  ]);
});

test('a retry sends the bytes of the call when the caller reuses its body', async () => {
  const bodies = {
    bytes: () => [Buffer.from('first'), (body) => body.fill(120)],
    'a view': () => {
      const { buffer } = new TextEncoder().encode('.first.');
      return [new DataView(buffer, 1, 5), () => new Uint8Array(buffer).fill(120)];
    },
    'a buffer': () => {
      const { buffer } = new TextEncoder().encode('first');
      return [buffer, () => new Uint8Array(buffer).fill(120)];
    },
    parameters: () => [new URLSearchParams('first=1'), (body) => body.set('first', '2')],
    'a form': () => {
      const form = new FormData();
      form.set('first', '1');
      return [form, () => form.set('first', '2')];
    },
  };
  for (const [name, make] of Object.entries(bodies)) {
    const [body, change] = make();
    const sent = [];
    const fetch = async (request) => {
      const type = request.headers.get('content-type');
      sent.push(
        type?.startsWith('multipart') ? [...(await request.formData())] : await request.text(),
      );
      return new Response('', {
        status: sent.length === 1 ? 503 : 200,
        headers: { 'retry-after': '0' },
      });
    };
    const client = new SparklesClient('http://example.test', { fetch });
    const pending = client.request('/api/v1/server/live', { method: 'POST', body }, true);
    change(body);
    await pending;
    assert.equal(sent.length, 2, name);
    assert.deepEqual(sent[1], sent[0], name);
    assert.match(JSON.stringify(sent[0]), /first/, name);
  }
});

test('a request keeps the fields that its init inherits or hides', async () => {
  const signal = new AbortController().signal;
  const fields = {
    method: 'POST',
    headers: { 'x-test': 'a' },
    body: 'a',
    redirect: 'error',
    cache: 'no-store',
  };
  const hidden = Object.entries({ ...fields, signal }).map(([key, value]) => [key, { value }]);
  for (const init of [
    Object.create({ ...fields, signal }),
    Object.defineProperties({}, Object.fromEntries(hidden)),
  ]) {
    const sent = [];
    const fetch = async (request) => {
      const { method, redirect, cache, headers } = request;
      sent.push([method, redirect, cache, headers.get('x-test'), await request.text()]);
      return new Response('');
    };
    await new SparklesClient('http://example.test', { fetch }).request(
      '/api/v1/server/live',
      init,
      true,
    );
    assert.deepEqual(sent, [['POST', 'error', 'no-store', 'a', 'a']]);
  }
  const init = Object.create({ signal: AbortSignal.abort() });
  const fetch = async () => assert.fail('an aborted request was sent');
  const client = new SparklesClient('http://example.test', { fetch });
  await assert.rejects(client.request('/api/v1/server/live', init), CancelledError);
});

test('a request reads each field of its init once', async () => {
  const fields = {
    method: ['POST', 'PUT'],
    headers: [{ 'x-test': 'a' }, { 'x-test': 'b' }],
    body: [Buffer.from('a'), Buffer.from('b')],
    signal: [new AbortController().signal, AbortSignal.abort()],
  };
  for (const enumerable of [true, false]) {
    const reads = {};
    const init = {};
    for (const [key, values] of Object.entries(fields))
      Object.defineProperty(init, key, {
        enumerable,
        get() {
          reads[key] = (reads[key] ?? 0) + 1;
          return values[Math.min(reads[key], 2) - 1];
        },
      });
    const sent = [];
    const fetch = async (request) => {
      sent.push([request.method, request.headers.get('x-test'), await request.text()]);
      return new Response('', {
        status: sent.length === 1 ? 503 : 200,
        headers: { 'retry-after': '0' },
      });
    };
    await new SparklesClient('http://example.test', { fetch }).request(
      '/api/v1/server/live',
      init,
      true,
    );
    assert.deepEqual(reads, { method: 1, headers: 1, body: 1, signal: 1 });
    assert.deepEqual(sent, [
      ['POST', 'a', 'a'],
      ['POST', 'a', 'a'],
    ]);
  }
});

test('a query stops at a signal that its options inherit or hide', async () => {
  const fetch = async () => assert.fail('an aborted request was sent');
  const ds = new SparklesClient('http://example.test', { fetch }).dataset('wiki');
  const signal = AbortSignal.abort();
  for (const options of [
    Object.create({ signal }),
    Object.defineProperty({}, 'signal', { value: signal }),
  ])
    for (const method of ['query', 'ask', 'explain'])
      await assert.rejects(ds[method]('ASK {}', options), CancelledError);
});
