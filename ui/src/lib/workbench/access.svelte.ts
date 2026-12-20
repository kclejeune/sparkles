import { untrack } from 'svelte';
import { json } from '$lib/api';
import { can, callerSessionKey, graphRestricted, type Whoami, type Level } from '$lib/auth';
import { auth } from '$lib/auth.svelte';

// Keep the shell's main-branch grants intact. An outstanding read never grants access
// to a new branch, even during the render before its effect starts.
export function branchAccess(dataset: () => string, branch: () => string | null) {
  const caller = $derived(callerSessionKey(auth.who));
  let result = $state.raw<{ caller: string; branch: string; who: Whoami | null }>();
  $effect(() => {
    const source = auth.who;
    const b = branch();
    const key = caller;
    if (!source?.authEnabled || !b || !key || auth.error) {
      result = undefined;
      return;
    }
    // A replacement whoami for this session revalidates the displayed grant.
    // A different caller or branch must wait for its own answer.
    const previous = untrack(() => result);
    if (previous?.caller !== key || previous.branch !== b) result = undefined;
    const ctl = new AbortController();
    void json<Whoami & { branch?: string }>(`/$/whoami?${new URLSearchParams({ branch: b })}`, {
      cache: 'no-store',
      signal: ctl.signal,
    }).then(
      (who) => {
        if (ctl.signal.aborted) return;
        result = {
          caller: key,
          branch: b,
          who: who.branch === b && callerSessionKey(who) === key ? who : null,
        };
      },
      () => {
        if (!ctl.signal.aborted) result = { caller: key, branch: b, who: null };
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
