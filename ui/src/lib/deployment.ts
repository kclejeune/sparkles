// The SPA bootstrap records the base before SvelteKit starts. Dev and
// test builds use the default mount.
export const uiRoot =
  (typeof document !== 'undefined' && document.documentElement.dataset.uiBase) || '/ui';
const prefix = uiRoot.slice(0, -3);

export function deploymentPath(path: string): string {
  return path.startsWith('/') && !path.startsWith('//') ? prefix + path : path;
}
