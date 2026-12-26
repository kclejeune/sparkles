// Changes to the address that do not navigate.

import { replaceState } from '$app/navigation';
import { page } from '$app/state';

let pending: URL | null = null;

/**
 * The address including a change that `replaceAddress` has started. The router resolves the
 * route before it writes the address, so `location` is behind until then.
 */
export function address(): URL {
  return new URL(pending ?? location.href);
}

/**
 * Replace the address without a navigation. This is not `goto` with `shallow`, which also
 * calls the navigation hooks.
 */
export function replaceAddress(to: string | URL) {
  const url = new URL(to, location.href);
  pending = url;
  void replaceState(url, page.state)
    // the router refuses the call until it has started
    .catch(() => history.replaceState(history.state, '', url))
    .finally(() => {
      if (pending === url) pending = null;
    });
}
