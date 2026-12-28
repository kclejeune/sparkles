import { createContext } from 'svelte';
import { askPayload, decodeHandoff, type Handoff } from '$lib/handoff';

// A real navigation supplies the target once. When the page remounts after an
// access check, its selectors and shallow address may have changed since then.
type Link = Handoff | Error | null;
// A navigation without a fragment still owns one opportunity to read history.
// Null means the page already took this navigation, even if access remounted it.
export const [getQueryScope, setQueryScope] = createContext<() => { link: Link } | null>();

export function queryLink(hash: string): Link {
  const payload = askPayload(hash);
  if (payload === null) return null;
  try {
    return decodeHandoff(payload);
  } catch (error) {
    return error as Error;
  }
}
