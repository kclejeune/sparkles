// The SPA bootstrap records the base before SvelteKit starts. Dev and
// test builds use the default mount.
export const uiRoot =
  (typeof document !== 'undefined' && document.documentElement.dataset.uiBase) || '/ui';
const prefix = uiRoot.slice(0, -3);

export function deploymentPath(path: string): string {
  return path.startsWith('/') && !path.startsWith('//') ? prefix + path : path;
}

// Discovery is network input, even when the server normally validates its config.
export function isWorkbenchUrl(value: string): boolean {
  if (typeof value !== 'string' || !/^https?:\/\//i.test(value) || /[\\\s?#]/.test(value))
    return false;
  try {
    const url = new URL(value);
    const loopback =
      ['localhost', '[::1]'].includes(url.hostname) || /^127\.\d+\.\d+\.\d+$/.test(url.hostname);
    if (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback)) return false;
    if (url.username || url.password || !url.pathname.endsWith('/ui/')) return false;
    // The bootstrap treats the first /ui segment as the asset and API mount.
    const prefix = url.pathname.slice(0, -4);
    return prefix.split('/').every((segment) => {
      const decoded = decodeURIComponent(segment);
      return decoded !== 'ui' && !/[/\\%?#]/.test(decoded);
    });
  } catch {
    return false;
  }
}
