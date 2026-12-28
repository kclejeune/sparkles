// Typed client for the `/api/v1/auth/*` routes (see docs/API.md).

import { json, request } from './api';
import type { AuthConfig, Level, Whoami } from './auth';

const enc = encodeURIComponent;

const jsonInit = (method: string, body: unknown): RequestInit => ({
  method,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

// These reads implement the 401 hook. A refusal here is the reload's own error.
const callerRead = { cache: 'no-store', onUnauthorized: () => {} } as const;

export const authConfig = () => json<AuthConfig>('/api/v1/auth/config', callerRead);

export const whoami = () => json<Whoami>('/api/v1/auth/me', callerRead);

/** Password or token sign-in: the server answers with a session cookie. */
export async function login(body: { user: string; password: string } | { token: string }) {
  await request('/api/v1/auth/login', jsonInit('POST', body));
}

/** Sign out; `redirect` is the identity provider's or proxy's logout page, if any. */
export async function logout(): Promise<{ redirect: string | null }> {
  return (
    (await json<{ redirect: string | null }>('/api/v1/auth/logout', { method: 'POST' })) ?? {
      redirect: null,
    }
  );
}

export type TokenInfo = {
  id: string;
  name: string;
  scope?: { datasets: Record<string, Level>; server: string[] };
  created?: string;
  expires?: string | null;
  lastUsed?: string | null;
  via?: 'api' | 'ui' | 'cli-loopback' | 'cli-device';
  client?: { label?: string; hostname?: string };
  owner?: string;
  parent?: string;
  /** Static tokens of the configuration file (`?all=true`). */
  static?: boolean;
  grants?: string;
};

type TokenRequestOptions = {
  signal?: AbortSignal;
  onUnauthorized?: () => void;
  beforeSend?: () => void;
};

export async function listTokens(
  all = false,
  options: TokenRequestOptions = {},
): Promise<TokenInfo[]> {
  const r = await json<{ tokens: TokenInfo[] }>(`/api/v1/auth/tokens${all ? '?all=true' : ''}`, {
    cache: 'no-store',
    ...options,
  });
  return r?.tokens ?? [];
}

export type MintRequest = {
  name: string;
  datasets: Record<string, Level>;
  server: string[];
  expiresIn: string;
};

/** Mint a token; the response is the only time the token is shown. */
export const mintToken = (m: MintRequest, options: TokenRequestOptions = {}) =>
  json<TokenInfo & { token: string }>('/api/v1/auth/tokens', {
    ...jsonInit('POST', { ...m, via: 'ui' }),
    ...options,
  });

export async function revokeToken(id: string, options: TokenRequestOptions = {}) {
  await request(`/api/v1/auth/tokens/${enc(id)}`, { method: 'DELETE', ...options });
}

export type DeviceGrant = {
  userCode: string;
  label: string;
  hostname: string;
  expiresIn: number;
  status: 'pending' | 'approved' | 'denied';
};

export const deviceGrant = (code: string, options: TokenRequestOptions = {}) =>
  json<DeviceGrant>(`/api/v1/auth/device/${enc(code)}`, { cache: 'no-store', ...options });

export const approveDevice = (
  code: string,
  m: Partial<MintRequest>,
  options: TokenRequestOptions = {},
) =>
  json<{ approved: boolean }>(`/api/v1/auth/device/${enc(code)}/approve`, {
    ...jsonInit('POST', m),
    ...options,
  });

export const denyDevice = (code: string, options: TokenRequestOptions = {}) =>
  json<{ denied: boolean }>(`/api/v1/auth/device/${enc(code)}/deny`, {
    method: 'POST',
    ...options,
  });

/** Approve a CLI waiting on 127.0.0.1: the answer is where to send the browser. */
export const authorizeCli = (
  body: {
    port: number;
    state: string;
    codeChallenge: string;
    label: string;
    hostname: string;
    name: string;
    datasets: Record<string, Level>;
    server: string[];
    expiresIn: string;
  },
  options: TokenRequestOptions = {},
) =>
  json<{ redirect: string }>('/api/v1/auth/cli/authorize', {
    ...jsonInit('POST', body),
    ...options,
  });
