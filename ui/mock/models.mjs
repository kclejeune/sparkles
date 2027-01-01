// Mock of the model configuration of a server run with `--model-config`, for UI
// development and the mock UI tests: `GET /$/models`, `/$/server/secrets` and
// `/$/server/settings/models`, in the shapes of docs/openapi.json (`ModelProviders`,
// `SecretList`, `ServerSettingsKind`). The declared configuration has three providers and
// locks claude's endpoint. Writes change a runtime layer kept in memory, merged as RFC
// 7396 says, and are checked as the server checks the main rules: a refused write is a
// 400 with `bad-settings` and the `field` it names. `DELETE /$/server/settings/models`
// clears the runtime layer, which the tests use to start from the declared state.

import { readFileSync } from 'node:fs';
import { channelSecretUsers } from './notifications.mjs';
import {
  Refused,
  at,
  buildSettingsKind,
  clone,
  covers,
  effectiveLayer,
  keepRemovedDeclared,
  merge,
  parse,
  pathOf,
  prune,
  readBody,
  removeAt,
} from './settings-layer.mjs';

const DECLARED = {
  providers: {
    local: {
      kind: 'ollama',
      endpoint: 'http://127.0.0.1:11434',
      keepAlive: '10m',
      models: { 'qwen3:14b': { contextTokens: 32768 } },
    },
    claude: {
      kind: 'anthropic',
      endpoint: 'https://api.anthropic.com',
      apiKey: { secret: 'anthropic' },
      budget: { tokensPerDay: 2000000 },
      allowedModels: ['claude-haiku-5-5', 'claude-sonnet-5-5'],
      models: {
        'claude-haiku-5-5': { pricing: { inputPerMTok: 0.1, outputPerMTok: 0.5 } },
      },
    },
    gateway: {
      kind: 'openai',
      endpoint: 'https://llm.internal.example/v1',
      apiKey: { secret: 'gateway' },
      structuredOutput: 'json-schema',
      headers: { 'X-Team': 'search' },
    },
  },
  roles: {
    draft: [
      { provider: 'local', model: 'qwen3:14b' },
      { provider: 'claude', model: 'claude-sonnet-5-5', maxOutputTokens: 1024 },
    ],
    summarize: [{ provider: 'claude', model: 'claude-haiku-5-5' }],
  },
};
const LOCKED = ['providers.claude.endpoint'];
/** Models a provider reports, beyond those the configuration names. */
const REPORTED = { local: ['llama3.3:70b', 'qwen3:8b'], gateway: ['gpt-5-mini', 'gpt-5'] };

/** The catalog the server bundles, in the form its route returns. */
const CATALOG = JSON.parse(
  readFileSync(
    new URL('../../crates/sparkles-runtime/src/models/catalog/bundled.json', import.meta.url),
    'utf8',
  ),
);
CATALOG.endpoints = [
  { kind: 'anthropic', endpoint: 'https://api.anthropic.com', provider: 'anthropic' },
  { kind: 'openai', endpoint: 'https://api.openai.com/v1', provider: 'openai' },
  {
    kind: 'openai',
    endpoint: 'https://generativelanguage.googleapis.com/v1beta/openai',
    provider: 'google',
  },
  { kind: 'openai', endpoint: 'https://openrouter.ai/api/v1', provider: 'openrouter' },
];
for (const p of Object.values(CATALOG.providers))
  for (const m of Object.values(p.models)) {
    m.mode ??= 'chat';
    m.pricingStatus = !m.pricing
      ? 'unknown'
      : m.pricing.tiers
        ? 'unsupported'
        : m.pricing.cacheReadPerMTok === undefined || m.pricing.cacheWritePerMTok === undefined
          ? 'incomplete'
          : 'complete';
  }

let runtime = {};
let version = 1;
/** Stored keys by secret name. */
const stored = new Set(['gateway', 'hook-signing']);

/** The effective configuration of a runtime layer: declared, then runtime, then the locks. */
const effectiveOf = (rt) =>
  effectiveLayer({
    base: { providers: {}, roles: {}, ...clone(DECLARED) },
    declared: DECLARED,
    locked: LOCKED,
    runtime: rt,
  });

// a role list is one field
const isRoleLeaf = (_v, base) => base.length === 2 && base[0] === 'roles';

/** The checks of the server's model configuration that a form can trip. */
function check(cfg) {
  const fail = (p, m) => {
    throw new Refused(pathOf(p), m);
  };
  for (const [name, p] of Object.entries(cfg.providers ?? {})) {
    const base = ['providers', name];
    if (!['ollama', 'openai', 'anthropic', 'local'].includes(p.kind))
      fail([...base, 'kind'], `provider ${name}: unknown variant \`${p.kind}\``);
    if (p.kind !== 'local' && !/^https?:\/\/[^/@?#]+[^?#]*$/i.test(p.endpoint ?? ''))
      fail(
        [...base, 'endpoint'],
        `provider ${name}: endpoint ${JSON.stringify(p.endpoint ?? '')}: use an http or https URL`,
      );
    if (p.apiKey && !/^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$/.test(p.apiKey.secret ?? ''))
      fail(
        [...base, 'apiKey', 'secret'],
        `provider ${name}: apiKey: secret name ${JSON.stringify(p.apiKey.secret)}: use 1 to 128 letters, digits, '_', '-' and '.', not starting with '.' or '-'`,
      );
    for (const h of Object.keys(p.headers ?? {}))
      if (
        ['authorization', 'x-api-key', 'api-key', 'proxy-authorization'].includes(h.toLowerCase())
      )
        fail(
          [...base, 'headers', h],
          `provider ${name}: the header ${h} carries a key; name the key with apiKey and a secret`,
        );
    if (p.keepAlive !== undefined && p.kind !== 'ollama')
      fail([...base, 'keepAlive'], `provider ${name}: keepAlive applies to the ollama kind only`);
    if (p.concurrency === 0)
      fail([...base, 'concurrency'], `provider ${name}: concurrency must be at least 1`);
    const entries = [
      ['(defaults)', p, base],
      ...Object.entries(p.models ?? {}).map(([m, o]) => [m, o, [...base, 'models', m]]),
    ];
    for (const [m, o, b] of entries) {
      const what = `provider ${name}, model ${m}`;
      if (o.contextTokens !== undefined && !(o.contextTokens >= 1))
        fail([...b, 'contextTokens'], `${what}: contextTokens must be at least 1`);
      if (o.maxOutputTokens !== undefined && !(o.maxOutputTokens >= 1))
        fail([...b, 'maxOutputTokens'], `${what}: maxOutputTokens must be at least 1`);
      if (o.temperature !== undefined && !(o.temperature >= 0 && o.temperature <= 2))
        fail([...b, 'temperature'], `${what}: temperature must be between 0 and 2`);
      if (o.requestTimeoutSecs !== undefined && !(o.requestTimeoutSecs > 0))
        fail(
          [...b, 'requestTimeoutSecs'],
          `${what}: requestTimeoutSecs must be a positive number of seconds`,
        );
      if (o.structuredOutput === 'json-object' && p.kind === 'anthropic')
        fail([...b, 'structuredOutput'], `${what}: the anthropic kind offers no json-object level`);
      if (o.structuredOutput === 'tool' && p.kind === 'ollama')
        fail([...b, 'structuredOutput'], `${what}: the ollama kind offers no tool level`);
    }
  }
  for (const [role, list] of Object.entries(cfg.roles ?? {}))
    (list ?? []).forEach((e, i) => {
      const b = ['roles', role, String(i)];
      const p = cfg.providers?.[e.provider];
      if (!p)
        fail(
          [...b, 'provider'],
          `role ${role}: no provider named ${JSON.stringify(e.provider)} is defined`,
        );
      if (!e.model) fail([...b, 'model'], `role ${role}: an entry names no model`);
      if (Array.isArray(p.allowedModels) && !p.allowedModels.includes(e.model))
        fail(
          [...b, 'model'],
          `role ${role}: provider ${e.provider} does not allow the model ${JSON.stringify(e.model)} (allowedModels)`,
        );
    });
}

/** `GET /$/server/settings/models`. */
const modelsKind = () =>
  buildSettingsKind({
    kind: 'models',
    effective: effectiveOf(runtime),
    declared: DECLARED,
    runtime,
    locked: LOCKED,
    version,
    check,
    isLeaf: isRoleLeaf,
    fallbackSource: 'declared',
    removedSection: 'providers',
    skipLockedOverrides: true,
  });

/** `GET /$/models`. */
function status() {
  const eff = effectiveOf(runtime);
  const providers = Object.entries(eff.providers).map(([name, p]) => {
    const models = new Set(Object.keys(p.models ?? {}));
    for (const list of Object.values(eff.roles ?? {}))
      for (const e of list ?? []) if (e.provider === name) models.add(e.model);
    for (const m of REPORTED[name] ?? []) models.add(m);
    const secret = p.apiKey?.secret;
    const source = !secret
      ? undefined
      : stored.has(secret)
        ? 'runtime'
        : secret === 'anthropic'
          ? 'declared'
          : 'missing';
    const catalogProvider = CATALOG.endpoints.find(
      (e) => e.kind === p.kind && e.endpoint === p.endpoint,
    )?.provider;
    return {
      name,
      kind: p.kind,
      endpoint: p.endpoint ?? '',
      ...(catalogProvider ? { catalogProvider } : {}),
      status: source === 'missing' ? 'secret-missing' : 'ok',
      concurrency: p.concurrency ?? 4,
      ...(secret ? { apiKey: { secret, source } } : {}),
      models: [...models].map((m) => ({ name: m, status: { state: 'untested' } })),
    };
  });
  return { configured: true, providers, roles: eff.roles ?? {}, catalog: CATALOG };
}

/** `GET /$/server/secrets`. */
function secrets() {
  const eff = effectiveOf(runtime);
  const names = new Map();
  for (const [name, p] of Object.entries(eff.providers))
    if (p.apiKey?.secret) names.set(p.apiKey.secret, [...(names.get(p.apiKey.secret) ?? []), name]);
  const channels = channelSecretUsers();
  for (const s of channels.keys()) if (!names.has(s)) names.set(s, []);
  for (const s of stored) if (!names.has(s)) names.set(s, []);
  return {
    storage: 'sealed',
    keySource: 'configured',
    keyMemory: 'locked',
    secrets: [...names].map(([name, providers]) => {
      const declared = name === 'anthropic';
      const runtimeSet = stored.has(name);
      return {
        name,
        source: runtimeSet ? 'runtime' : declared ? 'declared' : 'missing',
        declared,
        locked: false,
        setAt: runtimeSet ? '2026-10-24T09:00:00Z' : null,
        overridden: false,
        providers,
        channels: channels.get(name) ?? [],
      };
    }),
  };
}

/** Handles the routes above; false when the request is not one of them. */
export function handleModels(req, res, seg, ctx) {
  const { send, fail } = ctx;
  if (seg[0] !== 'api' || seg[1] !== 'v1' || seg[2] !== 'server') return false;
  const path = seg.slice(3).join('/');
  if (path === 'models') {
    if (req.method !== 'GET') return (fail(res, 405, 'method not allowed'), true);
    send(res, 200, status());
    return true;
  }
  if (path === 'secrets') {
    send(res, 200, secrets());
    return true;
  }
  if (path === 'secrets/rotate' && req.method === 'POST') {
    send(res, 200, { rotated: stored.size });
    return true;
  }
  if (seg[3] === 'secrets' && seg.length === 5) {
    const name = decodeURIComponent(seg[4]);
    if (req.method === 'PUT')
      void readBody(req).then(() => {
        stored.add(name);
        res.writeHead(204).end();
      });
    else if (req.method === 'DELETE') {
      stored.delete(name);
      res.writeHead(204).end();
    } else fail(res, 405, 'method not allowed');
    return true;
  }
  if (path !== 'settings/models') return false;
  const url = new URL(req.url, 'http://mock');
  if (req.method === 'GET') {
    send(res, 200, modelsKind());
    return true;
  }
  const ifMatch = req.headers['if-match'];
  if (ifMatch && ifMatch !== `"mock-models-${version}"`) {
    fail(res, 412, 'the models settings of the server changed; read them again');
    return true;
  }
  if (req.method === 'DELETE') {
    const field = url.searchParams.get('field');
    if (field) removeAt(runtime, parse(field));
    else runtime = {};
    runtime = prune(runtime);
    version++;
    send(res, 200, modelsKind());
    return true;
  }
  if (req.method !== 'PATCH') return (fail(res, 405, 'method not allowed'), true);
  void readBody(req).then((text) => {
    let patch;
    try {
      patch = JSON.parse(text);
    } catch {
      return send(res, 400, { error: 'the body is not JSON', code: 'bad-settings' });
    }
    let next = merge(runtime, patch);
    // `null` for a declared provider removes it: the layer keeps the null
    keepRemovedDeclared(next, patch, DECLARED, 'providers');
    next = prune(next);
    for (const l of LOCKED) {
      const p = parse(l);
      if (covers(patch, p) && JSON.stringify(at(next, p)) !== JSON.stringify(at(DECLARED, p))) {
        return send(res, 409, {
          error: `the settings file locks ${l} of models for the server`,
          code: 'locked-by-config',
          fields: [l],
        });
      }
    }
    try {
      check(effectiveOf(next));
    } catch (e) {
      if (!(e instanceof Refused)) throw e;
      return send(res, 400, {
        error: `models: ${e.message}`,
        code: 'bad-settings',
        field: e.field,
      });
    }
    runtime = next;
    version++;
    send(res, 200, modelsKind());
  });
  return true;
}
