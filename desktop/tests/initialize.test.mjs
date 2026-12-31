import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const origin = 'http://127.0.0.1:1234';
const init = readFileSync(new URL('../src-tauri/src/initialize.js', import.meta.url), 'utf8')
  .replace('__ORIGIN__', origin)
  .replace('__TOKEN__', 'sample')
  .replace('__LABEL__', 'workbench-1')
  .replace('__CAPABILITY__', 'private')
  .replace('__GENERATION__', '1');

function webview(href = origin + '/ui/', framed = false, response) {
  const calls = [];
  const window = {
    Headers, Request, URL,
    fetch(input, init) { calls.push([input, init]); return response; },
    WebSocket: class {
      constructor(url, protocols) { this.protocols = protocols; }
    },
    XMLHttpRequest: class {
      open() { this.headers = new Headers(); }
      addEventListener(name, handle) { this[name] = handle; }
      getResponseHeader(name) { return response.headers.get(name); }
      setRequestHeader(name, value) { this.headers.set(name, value); }
    },
    MutationObserver: class { observe() {} },
    location: new URL(href),
    document: {
      addEventListener(event, handler) { this[event] = handler; },
    },
  };
  window.window = window;
  window.top = framed ? {} : window;
  vm.runInNewContext(init, window);
  return { window, calls };
}

test('workbench fetch preserves headers and authenticates only the runtime origin', () => {
  const { window, calls } = webview();
  window.fetch(new Request(origin + '/api/v1/auth/me', { headers: { Accept: 'application/json' } }));
  window.fetch('/main/data', { method: 'POST', body: 'rdf' });
  window.fetch('http://127.0.0.1:1235/other');
  window.fetch('https://example.com/');
  assert.equal(calls[0][1].headers.get('Accept'), 'application/json');
  for (const [, init] of calls.slice(0, 2)) assert.equal(init.headers.get('Authorization'), 'Bearer sample');
  assert.equal(calls[1][1].body, 'rdf');
  assert.equal(calls[2][1], undefined);
  assert.equal(calls[3][1], undefined);
  window.fetch('/_desktop/v1/save', { method: 'POST' });
  assert.equal(calls[4][1].headers.has('X-Sparkles-Capability'), false);
  window.document.baseURI = 'https://example.com/';
  window.fetch('/main/data');
  assert.equal(calls[5][1], undefined);
});

test('XHR and live queries keep the token on the same port', () => {
  const { window } = webview();
  const xhr = new window.XMLHttpRequest();
  xhr.open('POST', '/main/upload');
  assert.equal(xhr.headers.get('Authorization'), 'Bearer sample');
  xhr.open('POST', '//127.0.0.1:4567/main/upload');
  assert.equal(xhr.headers.has('Authorization'), false);
  const ws = new window.WebSocket('ws://127.0.0.1:1234/api/v1/datasets/main/live/ws');
  assert.deepEqual([...ws.protocols], ['sparkles', 'sample']);
  assert.equal(new window.WebSocket('ws://127.0.0.1:4567/').protocols, undefined);
});

test('stale logins explain how to refresh once without replaying writes', async () => {
  for (const xhrFirst of [true, false]) {
    const response = new Response(null, { status: 409, headers: { 'X-Sparkles-Desktop-Error': 'login-changed' } });
    const { window, calls } = webview(undefined, false, response);
    const alerts = [];
    window.alert = message => alerts.push(message);
    const upload = () => {
      const xhr = new window.XMLHttpRequest();
      xhr.open('POST', '/main/upload');
      xhr.status = 409;
      xhr.load();
    };
    if (xhrFirst) upload();
    assert.equal(await window.fetch('/main/update', { method: 'POST' }), response);
    if (!xhrFirst) upload();
    assert.equal(alerts.length, 1);
    assert.match(alerts[0], /New Window/);
    assert.equal(calls.length, 1);
  }
});

test('foreign pages, API documents and subframes receive no credentials', () => {
  for (const { window, calls } of [webview('https://example.com/ui/'), webview(origin + '/main/data'), webview(undefined, true)]) {
    window.fetch(origin + '/api/v1/auth/me');
    assert.equal(calls[0][1], undefined);
  }
});

test('entity anchors save the authenticated RDF bytes with the server filename', async () => {
  const rdf = '<urn:s> <urn:p> <urn:o> .';
  const response = new Response(rdf, { headers: {
    'Content-Type': 'text/turtle',
    'Content-Disposition': 'attachment; filename="subject.ttl"',
  } });
  const { window, calls } = webview(undefined, false, response);
  const href = origin + '/api/v1/datasets/main/ontology/term?iri=urn%3As&format=ttl';
  let prevented = false;
  await window.document.click({
    target: { closest: () => ({ href, dataset: { format: 'ttl' } }) },
    preventDefault() { prevented = true; },
  });
  assert.ok(prevented);
  assert.equal(calls.length, 2);
  assert.equal(calls[0][0], href);
  assert.equal(calls[0][1].headers.get('Authorization'), 'Bearer sample');
  const [url, init] = calls[1];
  assert.equal(url, origin + '/_desktop/v1/save');
  assert.equal(init.mode, 'same-origin');
  assert.equal(init.method, 'POST');
  assert.equal(init.redirect, 'error');
  assert.equal(init.headers.get('X-Sparkles-Window'), 'workbench-1');
  assert.equal(init.headers.get('X-Sparkles-Capability'), 'private');
  assert.equal(init.headers.get('X-Sparkles-Generation'), '1');
  assert.equal(calls[0][1].headers.has('X-Sparkles-Capability'), false);
  assert.equal(init.headers.get('Authorization'), 'Bearer sample');
  assert.equal(init.headers.get('X-Sparkles-Filename'), 'subject.ttl');
  assert.equal(await init.body.text(), rdf);
});

test('native close checks Browse forms, Mappings runs and the shared page guard', () => {
  const script = readFileSync(new URL('../src-tauri/src/close-guard.js', import.meta.url), 'utf8');
  const inspect = (...markers) => vm.runInNewContext(script, {
    document: {
      querySelector(selector) {
        return selector.split(', ').some(part => markers.includes(part));
      },
    },
  });
  assert.equal(inspect(), 'clean');
  assert.equal(inspect('[data-edit-form][data-dirty="true"]'), 'edits');
  assert.equal(inspect('[data-confirm-leave="true"]'), 'edits');
  assert.equal(inspect('[data-confirm-leave="true"]', '[data-mapping-run="true"]'), 'run');
  assert.equal(inspect('[data-confirm-leave="false"]', '[data-mapping-run="false"]'), 'clean');
});

test('only the typed switcher authenticates the private list and selection', async () => {
  const { window, calls } = webview();
  window.sparklesDesktop.instances();
  window.sparklesDesktop.connect('qa');
  assert.equal(calls[0][0], origin + '/_desktop/v1/instances');
  assert.equal(calls[0][1].method, 'GET');
  assert.equal(calls[1][0], origin + '/_desktop/v1/connect');
  assert.equal(calls[1][1].body, '{"id":"qa"}');
  for (const [, init] of calls) {
    assert.equal(init.headers.get('X-Sparkles-Capability'), 'private');
    assert.equal(init.redirect, 'error');
  }
  assert.equal(webview('https://example.com/ui/').window.sparklesDesktop, undefined);
});

test('recovery sends only the selected action and opaque id on the private bridge', () => {
  const { window, calls } = webview();
  window.sparklesDesktop.resetPreview('wipe', '/ignored');
  window.sparklesDesktop.resetCommit('once', '/ignored');
  for (const [index, suffix, body] of [[0, 'preview', { action: 'wipe' }], [1, 'commit', { id: 'once' }]]) {
    const [url, init] = calls[index];
    assert.equal(url, origin + '/_desktop/v1/reset/' + suffix);
    assert.equal(init.method, 'POST');
    assert.equal(init.redirect, 'error');
    assert.equal(init.headers.get('X-Sparkles-Capability'), 'private');
    assert.equal(init.headers.get('X-Sparkles-Generation'), '1');
    assert.deepEqual(JSON.parse(init.body), body);
  }
});

test('the isolated confirmation window focuses Cancel and requires exact case and whitespace', () => {
  const script = readFileSync(new URL('../src-tauri/src/reset/confirm.js', import.meta.url), 'utf8')
    .replace('__PHRASE__', '"WIPE DATA desktop"').replace('__ACTION__', '"Wipe Data"');
  let focus;
  let children;
  const signals = [];
  const document = {
    body: { style: {}, replaceChildren(...nodes) { children = nodes; } },
    createElement: () => ({ style: {}, append(child) { this.child = child; }, focus() { focus = this; } }),
  };
  vm.runInNewContext(script, { document, location: { replace(url) { signals.push(url); } } });
  const [label, cancel, submit] = children;
  assert.equal(focus, cancel);
  assert.equal(submit.disabled, true);
  for (const value of ['wipe data desktop', 'WIPE DATA desktop ', 'WIPE DATA desk', 'RESET CONFIG desktop']) {
    label.child.value = value;
    label.child.oninput();
    assert.equal(submit.disabled, true);
    submit.onclick();
  }
  assert.deepEqual(signals, []);
  cancel.onclick();
  assert.deepEqual(signals, ['https://cancel.invalid/']);
  label.child.value = 'WIPE DATA desktop';
  label.child.oninput();
  assert.equal(submit.disabled, false);
  submit.onclick();
  assert.equal(signals.at(-1), 'https://confirm.invalid/');
});
