import { untrack } from 'svelte';
import { json, workspaceRead } from '$lib/api';
import { can, callerSessionKey, graphRestricted, type Whoami, type Level } from '$lib/auth';
import { auth } from '$lib/auth.svelte';

// Keep the shell's main-branch grants intact. An outstanding read never grants access
// to a new branch, even during the render before its effect starts.
// `keyOf` says whose displayed grant stays while it is read again: that of the same session, or
// with `principalKey` that of the same principal in a new one.
export function branchAccess(
  dataset: () => string,
  branch: () => string | null,
  keyOf: (who: Whoami | null) => string | null = callerSessionKey,
) {
  const caller = $derived(keyOf(auth.who));
  type Result = { caller: string; branch: string; who: Whoami | null; source: Whoami };
  let result = $state.raw<Result>();
  let again = $state(0);
  $effect(() => {
    const source = auth.who;
    const b = branch();
    const key = caller;
    void again;
    if (!source?.authEnabled || !b || !key || auth.error) {
      result = undefined;
      return;
    }
    // A replacement whoami for this session revalidates the displayed grant.
    // A different caller or branch must wait for its own answer.
    const previous = untrack(() => result);
    if (previous?.caller !== key || previous.branch !== b) result = undefined;
    // a refusal here has the caller read again, so a branch that stays refused is asked for
    // at the pace of `auth.reader`, and not for each answer about the caller
    if (auth.reader === null) return;
    const ctl = new AbortController();
    void json<Whoami & { branch?: string }>(
      `/api/v1/auth/me?${new URLSearchParams({ branch: b })}`,
      {
        cache: 'no-store',
        ...workspaceRead(ctl.signal),
      },
    ).then(
      (who) => {
        if (ctl.signal.aborted) return;
        result = {
          caller: key,
          branch: b,
          who: who.branch === b && keyOf(who) === key ? who : null,
          source,
        };
      },
      () => {
        if (!ctl.signal.aborted) result = { caller: key, branch: b, who: null, source };
      },
    );
    return () => ctl.abort();
  });
  const who = $derived(
    !auth.loaded || auth.error
      ? null
      : !branch() || !auth.who?.authEnabled
        ? auth.who
        : result?.branch === branch() && result?.caller === caller
          ? result?.who
          : undefined,
  );
  const ready = $derived(auth.loaded && who !== undefined);
  return {
    get ready() {
      return ready;
    },
    /** Whether the grants are those of the newest answer about the caller, not of an earlier one. */
    get confirmed() {
      const main = !branch() || !auth.who?.authEnabled;
      return ready && auth.caller !== null && (main || result?.source === auth.who);
    },
    /** Ask again when the last answer failed. */
    retry() {
      if (result?.who === null) again++;
    },
    /** Whether the server said what the caller may do on the branch. */
    get known() {
      return !!who;
    },
    get restricted() {
      return !who || graphRestricted(who, dataset());
    },
    get triples() {
      return !!who?.restricted?.[dataset()]?.triples && !auth.hasServer('server-admin');
    },
    can(level: Level) {
      return !!who && can(who, dataset(), level);
    },
  };
}
