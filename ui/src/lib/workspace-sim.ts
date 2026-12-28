// Query and Explore send raw SPARQL. Keep its body and signal at the fetch boundary,
// and let SimServer hold the caller reads as in the other privileged page tests.
import { mount, unmount, type Component, type Snippet } from 'svelte';
import Fixture from './WorkspaceFixture.svelte';
import { afterAll, beforeAll, expect, vi } from 'vitest';
import { app, toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { may, reply, settle, signIn, SimServer, type Request } from './auth-sim';

type HeldRead = {
  response: PromiseWithResolvers<Response>;
  signal?: AbortSignal | null;
};

export class WorkspaceServer extends SimServer {
  #pending = new Map<string, HeldRead>();

  /** Hold one response even if the browser cancels it after dispatch. */
  holdNext(path: string) {
    const read: HeldRead = { response: Promise.withResolvers<Response>() };
    this.#pending.set(path, read);
    return read;
  }

  constructor() {
    super(['wiki', 'notes']);
    this.caller = { name: 'alice', grant: 'read' };
  }

  read(_url: URL, _text: string, _signal: AbortSignal | null): Promise<Response> | undefined {
    return undefined;
  }

  handle = (path: string, init: RequestInit = {}) => {
    const url = new URL(path, location.href);
    if (url.pathname === '/api/v1/auth/me' || url.pathname === '/api/v1/auth/config')
      return this.fetch(path, init);
    this.requests++;
    const text = String(init.body ?? '');
    const method = init.method ?? 'GET';
    if (
      method !== 'GET' &&
      !(
        method === 'POST' &&
        /\/(sparql|sparql\/check|shacl|validation\/shacl|validation\/shex|stored-queries\/[^/]+\/run)$/.test(
          url.pathname,
        )
      )
    )
      this.faults.push(`${method} ${path}`);
    if (init.signal?.aborted) return Promise.reject(init.signal.reason);
    const held = this.#pending.get(path);
    if (held) {
      this.#pending.delete(path);
      held.signal = init.signal ?? null;
    }
    const result = held?.response.promise ?? this.read(url, text, init.signal ?? null);
    if (result) {
      if (!may(this.confirmed, 'read') || !auth.reader)
        this.faults.push(`unconfirmed read ${path}`);
      return result;
    }
    return Promise.resolve(reply({ error: 'unsupported' }, 404));
  };

  protected answer(r: Request): Response {
    throw new Error(r.path);
  }

  settle() {
    return settle(this);
  }

  async recheck(replace = false) {
    void (replace ? auth.load() : auth.recheck());
    await this.settle();
  }

  async confirm() {
    this.answerRead();
    await this.settle();
  }
}

export function useWorkspace() {
  beforeAll(async () => {
    vi.useFakeTimers({
      toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
    });
    const first = new WorkspaceServer();
    vi.stubGlobal('fetch', first.handle);
    const ready = auth.ensure();
    await first.settle();
    first.answerRead();
    await ready;
  });
  afterAll(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
}

export async function openWorkspace(
  Layout: Component<{ children: Snippet }>,
  Page: Component,
  server: WorkspaceServer,
  beforeMount?: () => void,
) {
  document.body.replaceChildren();
  localStorage.clear();
  sessionStorage.clear();
  toasts.items = [];
  app.current = 'wiki';
  app.queryBranch = app.queryAt = '';
  vi.stubGlobal('fetch', server.handle);
  await signIn(server);
  beforeMount?.();
  const component = mount(Fixture, { target: document.body, props: { Layout, Page } });
  await server.settle();
  return async () => {
    await unmount(component);
    await server.settle();
    expect(server.faults).toEqual([]);
  };
}
