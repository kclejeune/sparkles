// The signed-in state of the UI: `/api/v1/auth/config` and `/api/v1/auth/me`, and the request
// hooks (CSRF header, sign-in on 401).

import { uiRoot } from './deployment';
import { goto } from '$app/navigation';
import { page } from '$app/state';
import { onDestroy, untrack } from 'svelte';
import { setAuthHooks } from './api';
import * as authApi from './auth-api';
import {
  can,
  hasServer,
  loginHref,
  principalKey,
  signedIn,
  type AuthConfig,
  type Level,
  type ServerPerm,
  type Whoami,
} from './auth';

/** Pages that must stay reachable without signing in. */
function publicPath(path: string) {
  return path === uiRoot + '/login' || path.startsWith(uiRoot + '/login/');
}

// A superseded read resolves immediately with no caller, even if its response stalls.
type CallerLoad = PromiseWithResolvers<Whoami | null> & {
  refused: boolean;
  repeat: boolean;
};

/** The failure of an action whose lease ended before its request went out. */
const NOT_SENT = 'The view closed or changed, or the signed-in account did, so nothing was sent.';

/** Who `who` is and what they may do, or null while the caller is unknown. */
const accessKey = (who: Whoami | null) =>
  who && JSON.stringify([principalKey(who), who.server, who.datasets, who.restricted ?? null]);

/** How long views wait to read again after a second refusal in a row, doubling up to the cap. */
const REST_MS = 1000;
const MAX_REST_MS = 60_000;

export type Lease = {
  /** Whether the access still holds, so that the action may go on. */
  stands: () => boolean;
  /** Whether the same caller is confirmed now, so that the outcome may be reported. */
  mine: () => boolean;
  /** For `request`: throws once the access ended, so that nothing is sent. */
  beforeSend: () => void;
};

class AuthStore {
  config = $state<AuthConfig | null>(null);
  who = $state<Whoami | null>(null);
  loaded = $state(false);
  error = $state<string | null>(null);

  constructor() {
    setAuthHooks({
      csrf: () => this.who?.csrfToken,
      unauthorized: () => this.unauthorized(),
      tenure: () => this.tenure,
      ready: () => this.ensure(),
    });
  }

  get enabled() {
    return this.who?.authEnabled === true;
  }

  get signedIn() {
    return signedIn(this.who);
  }

  can(ds: string | null | undefined, need: Level) {
    return can(this.who, ds, need);
  }

  hasServer(perm: ServerPerm) {
    return hasServer(this.who, perm);
  }

  /**
   * Whether the server confirmed a server admin. `hasServer` also says yes while the caller
   * is unknown, so a control that changes the server asks this instead. An empty answer to
   * `whoami` leaves `who` undefined, which confirms nothing.
   */
  get serverAdmin() {
    // A recheck retains the previous caller until the new answer arrives.
    return !!this.who && !this.rechecking && this.error === null && this.hasServer('server-admin');
  }

  /**
   * Whether the server confirmed that the caller has `need` on `ds`. Like `serverAdmin`, it is
   * false while the caller is unknown, where `can` says yes.
   */
  confirmed(ds: string, need: Level) {
    return !!this.who && this.error === null && this.can(ds, need);
  }

  /**
   * The confirmed caller, as `principalKey` names it. While the caller is read again, or that
   * read failed, nobody is confirmed.
   */
  get caller(): string | null {
    return !this.rechecking && this.error === null ? principalKey(this.who) : null;
  }

  /** The confirmed caller who has `need` on `ds`, or for a null `ds` administers the server. */
  holder(ds: string | null, need: Level): string | null {
    const allowed = ds === null ? this.hasServer('server-admin') : this.can(ds, need);
    return allowed ? this.caller : null;
  }

  #refusals = 0;
  #refusedAt = 0;
  #resting = $state(false);
  #rest: ReturnType<typeof setTimeout> | undefined;

  /**
   * The confirmed caller for whom views read. A view that reads anew for each confirmed caller
   * follows this and not `caller`: a read that is refused has the caller read again, and when
   * that confirms the same one with the same grants every time, the views wait longer after
   * each refusal.
   */
  get reader(): string | null {
    return this.#resting ? null : this.caller;
  }

  /** `reader`, if they have `need` on `ds`. */
  readerOf(ds: string, need: Level): string | null {
    return this.holder(ds, need) === null ? null : this.reader;
  }

  /** The caller was read. `again` says that a refusal asked for it and that nothing changed. */
  #pace(again: boolean) {
    clearTimeout(this.#rest);
    this.#resting = false;
    const now = Date.now();
    if (!again || now - this.#refusedAt > 2 * MAX_REST_MS) this.#refusals = 0;
    if (!again) return;
    this.#refusedAt = now;
    // one refusal is an ordinary change of the grants
    if (this.#refusals++ === 0) return;
    this.#resting = true;
    const wait = Math.min(REST_MS * 2 ** (this.#refusals - 2), MAX_REST_MS);
    this.#rest = setTimeout(() => (this.#resting = false), wait);
  }

  /**
   * The access that an action of the present caller runs under, or null when nobody confirmed
   * has it. It ends for good once the caller is read again, whatever the answer is, and with
   * `goesOn`, as when the view that started the action closes. For a null `need` only `goesOn`
   * judges the grants, such as those on a branch, which `who` does not tell.
   */
  lease(ds: string | null, need: Level | null, goesOn = () => true): Lease | null {
    const holder = () => (need === null ? this.caller : this.holder(ds, need));
    const by = holder();
    if (by === null) return null;
    const signal = this.tenure;
    const stands = () => !signal.aborted && holder() === by && goesOn();
    return {
      stands,
      mine: () => this.caller === by,
      beforeSend: () => {
        if (!stands()) throw new Error(NOT_SENT);
      },
    };
  }

  #first: Promise<void> | null = null;

  /** The first load (started now if needed); later calls reuse it. */
  ensure(): Promise<void> {
    this.#first ??= this.load();
    return this.#first;
  }

  #session = 0;
  #pending = $state.raw<CallerLoad | null>(null);

  get rechecking() {
    return this.#pending !== null;
  }

  /** An explicit load (including after sign-in) replaces any earlier caller check. */
  async load() {
    this.#session++;
    await this.#start(false);
  }

  /** A name check needs its own fresh evidence. Never borrow an older read. */
  recheck() {
    return this.#pending || this.error !== null ? Promise.resolve(null) : this.#start(false);
  }

  /**
   * A 401 supersedes a name check. Refusals during a refusal check share one
   * follow-up read, started after them, without releasing the pending gate.
   */
  async unauthorized() {
    if (!this.enabled) return;
    const active = this.#pending;
    if (active?.refused) {
      active.repeat = true;
      await active.promise;
    } else await this.#start(true);
  }

  #tenure = new AbortController();

  /**
   * Ends as soon as the caller is read again or signs out, before any answer. Work that
   * belongs to the present caller runs under it, so that none of it continues as another.
   */
  get tenure(): AbortSignal {
    return this.#tenure.signal;
  }

  #invalidate() {
    this.#tenure.abort();
    this.#tenure = new AbortController();
    this.#pending?.resolve(null);
    this.#pending = null;
  }

  #start(refused: boolean) {
    this.#invalidate();
    const load = { ...Promise.withResolvers<Whoami | null>(), refused, repeat: false };
    this.#pending = load;
    // Refusals in the same turn can share the first request too.
    queueMicrotask(() => {
      if (this.#pending === load) void this.#read(load);
    });
    return load.promise;
  }

  async #read(load: CallerLoad) {
    const wasSignedIn = this.signedIn;
    for (;;) {
      load.repeat = false;
      const result = await Promise.all([authApi.authConfig(), authApi.whoami()]).then(
        ([config, who]) => ({ config, who }),
        (error: unknown) => ({ error }),
      );
      // Only the current load can publish state, release the gate or navigate.
      if (this.#pending !== load) return;
      if (load.repeat) continue;
      this.#pending = null;
      this.loaded = true;
      if ('error' in result) {
        const e = result.error;
        const message = e instanceof Error ? e.message : String(e);
        this.error = message.trim() || 'The server did not provide an error message.';
        load.resolve(null);
        // An anonymous visitor can still sign in with the last known config.
        if (load.refused && !wasSignedIn) this.toLogin();
        return;
      }
      this.config = result.config;
      const before = accessKey(this.who);
      this.who = result.who;
      this.#pace(load.refused && before !== null && before === accessKey(this.who));
      this.error = null;
      load.resolve(this.who);
      // Publish the refreshed caller first, so login cannot redirect an expired
      // session straight back to the page that received the 401.
      if (load.refused && !(wasSignedIn && this.signedIn)) this.toLogin();
      return;
    }
  }

  /** Go to the sign-in page (and come back here afterwards). */
  toLogin() {
    const path = page.url.pathname;
    if (!this.enabled || publicPath(path)) return;
    void goto(loginHref(path + page.url.search), { replace: true });
  }

  /** After loading: an anonymous caller who can see nothing is sent to sign in. */
  guard() {
    const who = this.who;
    if (!who?.authEnabled || who.principal.kind !== 'anonymous') return;
    if (Object.keys(who.datasets).length > 0) return;
    this.toLogin();
  }

  async logout() {
    const session = this.#session;
    const r = await authApi.logout();
    if (this.#session !== session) return;
    const signedOut = ++this.#session;
    this.#invalidate();
    this.who = null;
    this.error = null;
    if (r.redirect) {
      window.location.href = r.redirect;
      return;
    }
    await this.#start(false);
    if (this.#session === signedOut) await goto(loginHref(uiRoot + '/'));
  }
}

export const auth = new AuthStore();

/**
 * `auth.lease` for the component being created: each lease also ends when the component is
 * destroyed, besides what `goesOn` says of the dialog that asked for it.
 */
export function viewLeases() {
  let destroyed = false;
  onDestroy(() => (destroyed = true));
  return (ds: string | null, need: Level, goesOn = () => true) =>
    auth.lease(ds, need, () => !destroyed && goesOn());
}

/**
 * Ends a dialog with the caller who opened it. `end` runs when another caller takes over, or
 * when `may` no longer holds for the last known one. `revoke` runs whenever the confirmed
 * holder of the access changes, so that no confirmation outlives a new read of the caller.
 */
export function endWithCaller(o: {
  open: () => boolean;
  /** The access the dialog acts with: a dataset, or null for the server. */
  access: () => { ds: string | null; need: Level };
  /** Besides the access: what the page itself allows. */
  may?: () => boolean;
  end: () => void;
  revoke?: () => void;
}) {
  let opener: { key: string | null } | null = null;
  $effect(() => {
    if (!o.open()) {
      opener = null;
      return;
    }
    const key = principalKey(auth.who);
    opener ??= { key };
    const { ds, need } = o.access();
    const allowed = ds === null ? auth.hasServer('server-admin') : auth.can(ds, need);
    if (key !== opener.key || !allowed || o.may?.() === false) untrack(o.end);
  });
  $effect(() => {
    if (!o.open()) return;
    const { ds, need } = o.access();
    void auth.holder(ds, need);
    if (o.revoke) untrack(o.revoke);
  });
}
