// Property tests for desktop/src-tauri/src/initialize.js run inside a Node vm sandbox
// with a controllable MutationObserver and deferred/reorderable fetch.
//
// `PBT_SEED` draws other sequences, `PBT_MAX_RUNS` overrides the trial count, and
// `PBT_REPLAY` replays a failing `tpbt2_` token.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';

const SOURCE = readFileSync(new URL('../src-tauri/src/initialize.js', import.meta.url), 'utf8');
const ORIGIN = 'http://127.0.0.1:1234';
const VIEW_PATH = '/_desktop/v1/view';
const SAVE_PATH = '/_desktop/v1/save';

function assertPrivate(call, token, label) {
  assert.equal(call.method, 'POST');
  assert.equal(call.init.redirect, 'error');
  assert.equal(call.init.mode, 'same-origin');
  assert.equal(call.headers.get('X-Sparkles-Capability'), 'private-' + label);
  assert.equal(call.headers.get('X-Sparkles-Window'), label);
  assert.equal(call.headers.get('X-Sparkles-Generation'), '7');
  assert.equal(call.headers.get('Authorization'), 'Bearer ' + token);
}

registerProfile('desktop-vm', { slowCaseMs: null, totalGenerationTimeoutMs: null });
const options = {
  seed: 20261227,
  failureDir: 'none',
  maxRuns: 150,
  profile: 'desktop-vm',
  timeout: 30_000,
};

const flushMicrotasks = async (rounds = 8) => {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
};

function createHarness({ origin = ORIGIN, token, label, href = origin + '/ui/', framed = false }) {
  const observerCalls = [];
  const consoleErrors = [];
  const alerts = [];
  const saveCalls = [];
  const pendingSaves = [];
  const viewCalls = [];
  const otherCalls = [];
  const pendingViews = [];
  const pendingOthers = [];
  let inFlightViews = 0;
  let maxInFlightViews = 0;
  let throwNextViewSync = false;

  const state = {
    shellPresent: true,
    dataset: '',
    theme: '',
  };

  const listeners = new Map();
  const location = new URL(href);
  const document = {
    documentElement: {
      dataset: {
        get theme() {
          return state.theme;
        },
        set theme(v) {
          state.theme = v;
        },
      },
    },
    querySelector(selector) {
      if (selector !== '[data-current-dataset]' || !state.shellPresent) return null;
      return {
        dataset: {
          get currentDataset() {
            return state.dataset;
          },
        },
      };
    },
    addEventListener(event, handler) {
      listeners.set(event, handler);
    },
  };

  function resolveUrl(input) {
    const raw = input instanceof Request ? input.url : input;
    return new URL(raw, location.href);
  }

  function makeFetch(input, init) {
    const resolved = resolveUrl(input);
    const isLocal = resolved.origin === origin;
    const path = isLocal && resolved.pathname;
    const record = {
      url: resolved.href,
      rawInput: input,
      isLocal,
      init,
      headers: new Headers(init?.headers ?? (input instanceof Request ? input.headers : null) ?? {}),
      method: init?.method ?? (input instanceof Request ? input.method : 'GET'),
      body: typeof init?.body === 'string' ? init.body : undefined,
    };

    if (path === VIEW_PATH) {
      if (throwNextViewSync) {
        throwNextViewSync = false;
        record.syncThrew = true;
        viewCalls.push(record);
        throw new Error('synthetic sync fetch failure');
      }
      inFlightViews++;
      if (inFlightViews > maxInFlightViews) maxInFlightViews = inFlightViews;
      viewCalls.push(record);
      return new Promise((resolve, reject) => {
        pendingViews.push({
          record,
          resolve: (status = 200) => {
            inFlightViews--;
            resolve(new Response('{}', { status, headers: { 'Content-Type': 'application/json' } }));
          },
          reject: (message = 'synthetic network failure') => {
            inFlightViews--;
            reject(new Error(message));
          },
        });
      });
    }

    if (path === SAVE_PATH) {
      saveCalls.push(record);
      return new Promise((resolve, reject) => {
        pendingSaves.push({
          resolve: (status = 204) => resolve(new Response(null, { status })),
          reject: () => reject(new Error('save cancelled')),
        });
      });
    }

    otherCalls.push(record);
    return new Promise((resolve, reject) => {
      pendingOthers.push({
        record,
        resolve: (status = 200) =>
          resolve(new Response('ok', { status, headers: { 'Content-Type': 'text/plain' } })),
        respond: resolve,
        reject: (message = 'synthetic other failure') => reject(new Error(message)),
      });
    });
  }

  class MockMutationObserver {
    constructor(callback) {
      this.callback = callback;
    }
    observe(target, config) {
      observerCalls.push({ target, config, callback: this.callback });
    }
    disconnect() {}
  }

  const sandbox = {
    Headers,
    Request,
    Response,
    URL,
    Blob,
    console: {
      error: (...args) => consoleErrors.push(args),
      warn: () => {},
      log: () => {},
    },
    alert: (message) => alerts.push(message),
    fetch: makeFetch,
    WebSocket: class {
      constructor(url, protocols) {
        this.url = url;
        this.protocols = protocols;
      }
    },
    XMLHttpRequest: class {
      addEventListener() {}
      open() {
        this.headers = new Headers();
      }
      setRequestHeader(name, value) {
        this.headers.set(name, value);
      }
    },
    MutationObserver: MockMutationObserver,
    location,
    document,
  };
  sandbox.window = sandbox;
  sandbox.top = framed ? {} : sandbox;

  const script = SOURCE.replace('__ORIGIN__', origin)
    .replace('__TOKEN__', token)
    .replace('__LABEL__', label)
    .replace('__CAPABILITY__', 'private-' + label)
    .replace('__GENERATION__', '7');
  vm.runInNewContext(script, sandbox);

  const fireObserver = (times = 1) => {
    for (let i = 0; i < times; i++) {
      for (const entry of observerCalls) entry.callback([]);
    }
  };

  return {
    sandbox,
    document,
    location,
    state,
    observerCalls,
    consoleErrors,
    alerts,
    saveCalls,
    pendingSaves,
    click: (event) => listeners.get('click')(event),
    viewCalls,
    otherCalls,
    pendingViews,
    pendingOthers,
    fireObserver,
    armSyncThrow() {
      throwNextViewSync = true;
    },
    get syncThrowArmed() {
      return throwNextViewSync;
    },
    get inFlightViews() {
      return inFlightViews;
    },
    get maxInFlightViews() {
      return maxInFlightViews;
    },
    snapshotBody() {
      if (!state.shellPresent) return null;
      return JSON.stringify({
        label,
        dataset: state.dataset || null,
        theme: state.theme || 'system',
      });
    },
  };
}

const datasetGen = gen.constantFrom('', 'wiki', 'notes', 'archive');
const themeGen = gen.constantFrom('', 'system', 'light', 'dark');
const routeGen = gen.constantFrom(
  '/ui/',
  '/ui/datasets/wiki',
  '/ui/datasets/notes/merge?source=dev&target=main',
  '/ui/workbench/query?ds=wiki',
);
const localTargetGen = gen.constantFrom(
  { kind: 'relative', url: '/api/v1/auth/me', header: 'application/json' },
  { kind: 'absolute', url: ORIGIN + '/api/v1/datasets/wiki/sparql', header: 'text/plain' },
  { kind: 'request', url: ORIGIN + '/api/v1/server', header: 'application/json' },
);
const foreignTargetGen = gen.constantFrom(
  { kind: 'string', url: 'https://example.com/resource' },
  { kind: 'string', url: 'http://127.0.0.1:4567/other' },
  { kind: 'request', url: 'https://other.example.test/api' },
);

const actionGen = gen.frequency([
  [
    6,
    gen.record({
      do: gen.constant('mutate'),
      shellPresent: gen.bool(0.85),
      dataset: datasetGen,
      theme: themeGen,
      burst: gen.int(1, 3),
    }),
  ],
  [2, gen.record({ do: gen.constant('fire') })],
  [2, gen.record({ do: gen.constant('url'), route: routeGen })],
  [4, gen.record({ do: gen.constant('resolveView'), status: gen.constantFrom(200, 200, 500, 503) })],
  [2, gen.record({ do: gen.constant('rejectView') })],
  [1, gen.record({ do: gen.constant('armSyncThrow') })],
  [3, gen.record({ do: gen.constant('localFetch'), target: localTargetGen })],
  [2, gen.record({ do: gen.constant('foreignFetch'), target: foreignTargetGen })],
  [3, gen.record({ do: gen.constant('settleOther'), back: gen.int(0, 4), ok: gen.bool(0.8) })],
  [2, gen.record({ do: gen.constant('flush') })],
]);

const sequenceGen = gen.array(actionGen, { minLength: 1, maxLength: 32 });

propTest(
  'initialize.js serializes /_desktop/v1/view updates, deduplicates transitions, isolates bearer tokens, and recovers from errors',
  options,
  property(
    sequenceGen,
    gen.constantFrom('synth-tok-alpha', 'synth-tok-beta', 'synth-tok-gamma'),
    gen.constantFrom('workbench-1', 'workbench-2'),
    async (actions, token, label, cx) => {
      const unhandled = [];
      const onUnhandled = (reason) => unhandled.push(reason);
      process.on('unhandledRejection', onUnhandled);
      try {
        const h = createHarness({ token, label });
        assert.equal(h.observerCalls.length, 1, 'exactly one MutationObserver registered');
        assert.equal(h.observerCalls[0].target, h.document);
        assert.equal(h.observerCalls[0].config.childList, true);
        assert.equal(h.observerCalls[0].config.subtree, true);
        assert.equal(h.observerCalls[0].config.attributes, true);
        assert.deepEqual(
          [...h.observerCalls[0].config.attributeFilter],
          ['data-theme', 'data-current-dataset'],
        );

        let expectedPrevious;
        const expectedQueue = [];
        const otherOutcomes = [];
        let sawError = false;
        let waitingForRecovery = false;
        let recoveryObserved = false;

        const checkInvariants = () => {
          assert.ok(h.maxInFlightViews <= 1, `max concurrent /_desktop/v1/view was ${h.maxInFlightViews}`);
          assert.ok(h.inFlightViews <= 1, `active /_desktop/v1/view was ${h.inFlightViews}`);
          assert.ok(
            h.viewCalls.length <= expectedQueue.length,
            `sent ${h.viewCalls.length} view updates for ${expectedQueue.length} accepted transitions`,
          );
          for (let i = 0; i < h.viewCalls.length; i++) {
            const call = h.viewCalls[i];
            assertPrivate(call, token, label);
            assert.equal(call.headers.get('Content-Type'), 'application/json');
            assert.equal(call.body, expectedQueue[i], `view update ${i} out of order or wrong body`);
            const parsed = JSON.parse(call.body);
            assert.equal(parsed.label, label);
          }
          assert.equal(h.saveCalls.length, 0, 'only downloads may start a save');
          for (const call of h.otherCalls) {
            assert.equal(call.headers.has('X-Sparkles-Capability'), false);
            if (call.isLocal) {
              assert.equal(call.headers.get('Authorization'), 'Bearer ' + token);
            } else {
              assert.equal(call.headers.has('Authorization'), false);
              assert.equal(call.init, undefined);
            }
          }
          assert.deepEqual(unhandled, [], 'unhandled promise rejections');
        };

        for (const action of actions) {
          switch (action.do) {
            case 'mutate': {
              h.state.shellPresent = action.shellPresent;
              h.state.dataset = action.dataset;
              h.state.theme = action.theme;
              if (!action.shellPresent) cx.collect('shell-absent');
              const before = expectedQueue.length;
              for (let i = 0; i < action.burst; i++) {
                h.fireObserver(1);
                const snap = h.snapshotBody();
                if (snap !== null) {
                  if (snap === expectedPrevious) {
                    cx.collect('view-deduped');
                  } else {
                    expectedPrevious = snap;
                    expectedQueue.push(snap);
                    if (waitingForRecovery) {
                      recoveryObserved = true;
                      waitingForRecovery = false;
                    }
                  }
                }
              }
              if (expectedQueue.length > before) cx.collect('view-sent');
              break;
            }
            case 'fire': {
              h.fireObserver(1);
              const snap = h.snapshotBody();
              if (snap !== null && snap === expectedPrevious) cx.collect('view-deduped');
              else if (snap !== null) {
                expectedPrevious = snap;
                expectedQueue.push(snap);
              }
              break;
            }
            case 'url': {
              h.location.href = ORIGIN + action.route;
              break;
            }
            case 'resolveView': {
              const next = h.pendingViews.shift();
              if (next) next.resolve(action.status);
              break;
            }
            case 'rejectView': {
              const next = h.pendingViews.shift();
              if (next) {
                sawError = true;
                waitingForRecovery = true;
                next.reject('synthetic view failure');
              }
              break;
            }
            case 'armSyncThrow': {
              h.armSyncThrow();
              cx.collect('sync-throw');
              sawError = true;
              waitingForRecovery = true;
              break;
            }
            case 'localFetch': {
              cx.collect('local-fetch');
              const { target } = action;
              const p =
                target.kind === 'request'
                  ? h.sandbox.fetch(new Request(target.url, { headers: { Accept: target.header } }))
                  : h.sandbox.fetch(target.url, { headers: { Accept: target.header } });
              otherOutcomes.push(p.then(() => 'ok', () => 'err'));
              const latest = h.otherCalls.at(-1);
              assert.equal(latest.headers.get('Accept'), target.header);
              break;
            }
            case 'foreignFetch': {
              cx.collect('foreign-fetch');
              const { target } = action;
              const p =
                target.kind === 'request'
                  ? h.sandbox.fetch(new Request(target.url))
                  : h.sandbox.fetch(target.url);
              otherOutcomes.push(p.then(() => 'ok', () => 'err'));
              break;
            }
            case 'settleOther': {
              if (h.pendingOthers.length > 0) {
                const idx = h.pendingOthers.length - 1 - (action.back % h.pendingOthers.length);
                const [entry] = h.pendingOthers.splice(idx, 1);
                if (action.ok) entry.resolve(200);
                else entry.reject('synthetic other failure');
              }
              break;
            }
            case 'flush':
              break;
          }
          await flushMicrotasks();
          checkInvariants();
        }

        // Drain all queued view requests and confirm error recovery by mutating to a new state.
        let guard = 0;
        while (h.pendingViews.length > 0 && guard++ < 200) {
          h.pendingViews.shift().resolve(200);
          await flushMicrotasks();
        }
        assert.equal(h.pendingViews.length, 0, 'pending view requests drained');
        assert.equal(
          h.viewCalls.length,
          expectedQueue.length,
          'every accepted transition was sent exactly once after draining',
        );

        // If a sync throw is still armed, trigger it on a probe transition first so
        // the recovery check below proves the queue stays usable afterwards.
        if (h.syncThrowArmed) {
          h.state.shellPresent = true;
          h.state.dataset = 'probe-' + expectedQueue.length;
          h.state.theme = 'light';
          const probeBody = h.snapshotBody();
          if (probeBody !== expectedPrevious) {
            expectedPrevious = probeBody;
            expectedQueue.push(probeBody);
            h.fireObserver(1);
            await flushMicrotasks();
            assert.equal(h.viewCalls.at(-1)?.syncThrew, true, 'armed sync throw fired');
          }
        }

        // Force one final distinct transition to verify the serialized chain stays alive
        // even if an earlier view update rejected or threw synchronously.
        h.state.shellPresent = true;
        h.state.dataset = 'final-' + expectedQueue.length;
        h.state.theme = 'dark';
        const finalBody = h.snapshotBody();
        if (finalBody !== expectedPrevious) {
          expectedPrevious = finalBody;
          expectedQueue.push(finalBody);
          h.fireObserver(1);
          await flushMicrotasks();
          assert.equal(h.pendingViews.length, 1, 'final transition dispatched after queue drain');
          h.pendingViews.shift().resolve(200);
          await flushMicrotasks();
          if (sawError || recoveryObserved) cx.collect('view-error-recovered');
        }

        while (h.pendingOthers.length > 0) h.pendingOthers.shift().resolve(200);
        await Promise.all(otherOutcomes);
        await flushMicrotasks();
        await new Promise((r) => setImmediate(r));
        checkInvariants();
      } finally {
        process.off('unhandledRejection', onUnhandled);
      }
    },
  )
    .cover('view-sent', 1)
    .cover('view-deduped', 1)
    .cover('view-error-recovered', 1)
    .cover('shell-absent', 1)
    .cover('local-fetch', 1)
    .cover('foreign-fetch', 1)
    .cover('sync-throw', 1),
);

propTest(
  'downloads and view updates keep window credentials private across cancellation',
  options,
  property(
    gen.constantFrom('workbench-1', 'workbench-2'),
    gen.constantFrom('subject.ttl', 'graph.nt', 'entity.jsonld'),
    gen.constantFrom('saved', 'prevented', 'cancel-fetch', 'cancel-save', 'stale'),
    gen.bool(),
    async (label, filename, outcome, cancelView, cx) => {
      const token = 'synth-tok-' + label;
      const h = createHarness({ token, label });
      h.fireObserver();
      await flushMicrotasks();
      assertPrivate(h.viewCalls[0], token, label);
      const view = h.pendingViews.shift();

      const href = ORIGIN + '/api/v1/datasets/main/ontology/term?iri=urn%3As';
      let prevented = false;
      const done = h.click({
        target: { closest: () => ({ href }) },
        defaultPrevented: outcome === 'prevented',
        preventDefault() { prevented = true; },
      });
      assert.equal(prevented, outcome !== 'prevented');
      assert.equal(h.otherCalls.length, prevented ? 1 : 0);
      if (prevented) {
        const [download] = h.otherCalls;
        assert.equal(download.url, href);
        assert.equal(download.init.redirect, 'error');
        assert.equal(download.headers.get('Authorization'), 'Bearer ' + token);
        for (const header of ['Capability', 'Window', 'Generation']) {
          assert.equal(download.headers.has('X-Sparkles-' + header), false);
        }
        const entity = h.pendingOthers.shift();
        if (outcome === 'cancel-fetch') {
          entity.reject('download cancelled');
        } else {
          const bytes = new TextEncoder().encode('<urn:s> <urn:p> "' + label + '" .');
          entity.respond(new Response(bytes, {
            headers: { 'Content-Disposition': 'attachment; filename="' + filename + '"' },
          }));
          await new Promise((resolve) => setImmediate(resolve));
          assert.equal(h.saveCalls.length, 1);
          const [save] = h.saveCalls;
          assertPrivate(save, token, label);
          assert.equal(save.headers.get('X-Sparkles-Filename'), filename);
          assert.deepEqual(new Uint8Array(await save.init.body.arrayBuffer()), bytes);
          const pending = h.pendingSaves.shift();
          if (outcome === 'cancel-save') pending.reject();
          else pending.resolve(outcome === 'stale' ? 409 : 204);
        }
      }
      if (cancelView) view.reject('view cancelled');
      else view.resolve();
      await done;
      await flushMicrotasks();
      assert.equal(h.consoleErrors.length, cancelView ? 1 : 0);
      assert.equal(h.alerts.length, ['saved', 'prevented'].includes(outcome) ? 0 : 1);
      if (!prevented || outcome === 'cancel-fetch') assert.equal(h.saveCalls.length, 0);
      cx.collect(outcome);
      if (cancelView) cx.collect('cancel-view');
    },
  )
    .cover('saved', 1)
    .cover('prevented', 1)
    .cover('cancel-fetch', 1)
    .cover('cancel-save', 1)
    .cover('cancel-view', 1)
    .cover('stale', 1),
);

propTest(
  'initialize.js stays inert on foreign origins, non-/ui/ paths, and subframes',
  { ...options, maxRuns: 30 },
  property(
    gen.constantFrom(
      { href: 'https://example.com/ui/', framed: false },
      { href: ORIGIN + '/api/v1/auth/me', framed: false },
      { href: ORIGIN + '/main/data', framed: false },
      { href: ORIGIN + VIEW_PATH, framed: false },
      { href: ORIGIN + SAVE_PATH, framed: false },
      { href: ORIGIN + '/ui/%2Fmain', framed: false },
      { href: 'http://user@127.0.0.1:1234/ui/', framed: false },
      { href: ORIGIN + '/ui/', framed: true },
    ),
    gen.constantFrom('synth-tok-isolated-1', 'synth-tok-isolated-2'),
    async (env, token) => {
      const h = createHarness({ href: env.href, framed: env.framed, token, label: 'workbench-x' });
      assert.equal(h.observerCalls.length, 0, 'no MutationObserver outside workbench top frame');
      const p = h.sandbox.fetch(ORIGIN + '/api/v1/auth/me');
      assert.equal(h.otherCalls.length, 1);
      assert.equal(h.otherCalls[0].headers.has('Authorization'), false);
      assert.equal(h.otherCalls[0].init, undefined);
      h.pendingOthers.shift().resolve(200);
      await p;
    },
  ),
);
