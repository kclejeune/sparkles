import { json } from '$lib/api';
import { can, callerSessionKey, graphRestricted, type Whoami, type Level } from '$lib/auth';
import { auth } from '$lib/auth.svelte';

// Keep the shell's main-branch grants intact. An outstanding read never grants access
// to a new branch, even during the render before its effect starts.
export function branchAccess(dataset: () => string, branch: () => string | null) {
  let result = $state.raw<{ source: Whoami; branch: string; who: Whoami | null }>();
  $effect(() => {
    const source = auth.who;
    const b = branch();
    if (!source || !b || !source.authEnabled || auth.error) return;
    const ctl = new AbortController();
    result = undefined;
    void json<Whoami & { branch?: string }>(`/$/whoami?${new URLSearchParams({ branch: b })}`, {
      cache: 'no-store',
      signal: ctl.signal,
    }).then(
      (who) => {
        if (ctl.signal.aborted) return;
        result = {
          source,
          branch: b,
          who: who.branch === b && callerSessionKey(who) === callerSessionKey(source) ? who : null,
        };
      },
      () => {
        if (!ctl.signal.aborted) result = { source, branch: b, who: null };
      },
    );
    return () => ctl.abort();
  });
  const who = $derived(
    !auth.loaded || auth.error
      ? null
      : !branch() || !auth.who?.authEnabled
        ? auth.who
        : result?.branch === branch() && result?.source === auth.who
          ? result?.who
          : undefined,
  );
  return {
    get ready() {
      return auth.loaded && who !== undefined;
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
