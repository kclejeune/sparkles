// A CLI approval belongs to one interactive caller and one authorization link.
// A replacement starts with its own form, even if the route stays mounted.
import { page } from '$app/state';
import { untrack } from 'svelte';
import { interactive } from './auth';
import { auth, type Lease } from './auth.svelte';

export function cliGrant(start: (lease: Lease) => void) {
  let current = $state.raw<Lease | null>(null);
  $effect(() => {
    const link = page.url.href;
    if (!auth.enabled || auth.reader === null) return;
    if (!auth.signedIn || !interactive(auth.who)) {
      auth.toLogin();
      return;
    }
    let open = true;
    const lease = auth.lease(null, null, () => open && page.url.href === link);
    if (!lease) return;
    current = lease;
    untrack(() => start(lease));
    return () => {
      open = false;
      current = null;
    };
  });
  return () => current;
}

/** A refusal for a previous approval cannot restart the current one. */
export const cliRequest = (lease: Lease) => ({
  beforeSend: lease.beforeSend,
  onUnauthorized: () => {
    if (lease.stands()) void auth.unauthorized();
  },
});
