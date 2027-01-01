// The app shell's navigation: the pages of the rail and the drawer, in two groups, and
// how a link carries the open dataset.

import type { ReadonlyURL, ReadonlyURLSearchParams } from '$app/state';

export interface NavLink {
  href: string;
  label: string;
  icon: string;
  /** The path whose pages make the link current, when it is not `href`. */
  match?: string;
  /** Current only on `match` itself, not on the pages under it. */
  exact?: boolean;
}

export interface NavItem extends NavLink {
  /** The working pages come first; the administration pages follow a rule. */
  group: 'work' | 'admin';
  /**
   * The pages of a group, shown under it in the rail and the drawer and in a flyout on the
   * icon rail (ROADMAP item 633). A page has at most one tab row, so a merged area's pages
   * are links here rather than tabs. Making a group separate entries is a change of this list.
   */
  children?: NavLink[];
}

/** The pages whose link carries the open dataset as `?ds=`. */
const CARRIES_DATASET = new Set([
  '/query',
  '/dashboards',
  '/ask',
  '/explore',
  '/browse',
  '/graphql',
  '/workbench/ontology',
  '/workbench/thesaurus',
  '/workbench/shapes',
  '/workbench/mappings',
  '/workbench/change-requests',
  '/similar',
  '/similar/map',
  '/memory',
  '/admin/replication',
  '/admin/storage',
]);

/** The Admin group's pages; Backups only for a caller who may see backups. */
export function adminPages(backupsVisible: boolean): NavLink[] {
  return [
    { href: '/admin/server', label: 'Server', icon: 'server' },
    ...(backupsVisible ? [{ href: '/admin/backups', label: 'Backups', icon: 'archive' }] : []),
    { href: '/admin/replication', label: 'Replication', icon: 'swap' },
    { href: '/admin/storage', label: 'Storage', icon: 'database' },
    { href: '/admin/tokens', label: 'Tokens', icon: 'key' },
  ];
}

/** The Workbench group's editors (ROADMAP item 633), the place for authoring tools. */
export const WORKBENCH_PAGES: NavLink[] = [
  { href: '/workbench/ontology', label: 'Ontology', icon: 'tree' },
  { href: '/workbench/thesaurus', label: 'Thesaurus', icon: 'layers' },
  { href: '/workbench/shapes', label: 'SHACL shapes', icon: 'check' },
  { href: '/workbench/mappings', label: 'Mappings', icon: 'swap' },
  { href: '/workbench/change-requests', label: 'Change requests', icon: 'merge' },
];

/** What the caller may see in the rail. */
export interface NavAccess {
  /** Backups: server admins, and dataset admins in a reduced form. */
  backupsVisible?: boolean;
  /** The Workbench: callers who may write the open dataset. */
  workbench?: boolean;
  /** Sources: callers whom the resource catalog answers. */
  sources?: boolean;
}

/**
 * The rail's pages in order. Readers get Browse; writers also get the Workbench's editors.
 * The Ask page of the ask-ui lane goes after Query.
 */
export function navItems({
  backupsVisible = false,
  workbench = false,
  sources = false,
}: NavAccess = {}): NavItem[] {
  return [
    { href: '/query', label: 'Query', icon: 'query', group: 'work' },
    { href: '/dashboards', label: 'Dashboards', icon: 'layers', group: 'work' },
    { href: '/ask', label: 'Ask', icon: 'sparkle', group: 'work' },
    { href: '/explore', label: 'Explore', icon: 'explore', group: 'work' },
    { href: '/browse', label: 'Browse', icon: 'book', group: 'work' },
    { href: '/graphql', label: 'GraphQL', icon: 'code', group: 'work' },
    ...(workbench
      ? [
          {
            href: '/workbench/ontology',
            label: 'Workbench',
            icon: 'pencil',
            group: 'work' as const,
            match: '/workbench',
            children: WORKBENCH_PAGES,
          },
        ]
      : []),
    {
      href: '/similar',
      label: 'Similar',
      icon: 'similar',
      group: 'work',
      children: [
        { href: '/similar', label: 'Search', icon: 'search', exact: true },
        { href: '/similar/map', label: 'Map', icon: 'map' },
      ],
    },
    { href: '/memory', label: 'Memory', icon: 'brain', group: 'work' },
    { href: '/datasets', label: 'Datasets', icon: 'database', group: 'admin' },
    ...(sources
      ? [{ href: '/sources', label: 'Sources', icon: 'download', group: 'admin' as const }]
      : []),
    {
      href: '/admin/server',
      label: 'Admin',
      icon: 'server',
      group: 'admin',
      match: '/admin',
      children: adminPages(backupsVisible),
    },
  ];
}

/** The link of `href` under `base`, with the open dataset where the page takes one. */
export function navLink(
  base: string,
  href: string,
  ds: string | null,
  scope?: ReadonlyURLSearchParams,
): string {
  const url = base + href;
  if (!CARRIES_DATASET.has(href) || !ds) return url;
  let link = `${url}?ds=${encodeURIComponent(ds)}`;
  if (scope?.get('ds') === ds) {
    const branch = scope.get('branch');
    if (
      branch &&
      [
        '/query',
        '/explore',
        '/browse',
        '/graphql',
        '/similar',
        '/similar/map',
        '/workbench/ontology',
        '/workbench/shapes',
        '/workbench/thesaurus',
        '/workbench/mappings',
      ].includes(href)
    )
      link += '&branch=' + encodeURIComponent(branch);
    const at = scope.get('at');
    if (at && ['/query', '/explore'].includes(href)) link += '&at=' + encodeURIComponent(at);
    if (href === '/query') {
      for (const key of ['from', 'against']) {
        const value = scope.get(key);
        if (value) link += `&${key}=${encodeURIComponent(value)}`;
      }
    }
  }
  return link;
}

/** Whether `pathname` is the page of `href` or one under it. */
export function navActive(base: string, href: string, pathname: string, exact = false): boolean {
  const full = base + href;
  if (pathname === full) return true;
  if (exact) return false;
  return pathname === full || pathname.startsWith(full + '/');
}

/**
 * Where choosing dataset `ds` goes from `url`: a page that names its dataset in `?ds=`
 * reopens on the new one, without the parameters that belonged to the old one (an
 * entity, a graph, a branch). A dataset's own page opens the new dataset's page on the same
 * tab. Any other page stays where it is.
 */
export function datasetSwitchHref(url: ReadonlyURL, ds: string): string | null {
  // a dataset's own page names it in the path, and keeps its tab
  const own = /^(.*\/datasets\/)[^/]+$/.exec(url.pathname);
  if (own) {
    const tab = url.searchParams.get('tab');
    return `${own[1]}${encodeURIComponent(ds)}${tab ? `?tab=${encodeURIComponent(tab)}` : ''}`;
  }
  if (!url.searchParams.has('ds')) return null;
  return `${url.pathname}?ds=${encodeURIComponent(ds)}`;
}

export function connectionStatus(
  online: boolean | null,
  checked: number | null,
  now: number,
  latency: number | null,
) {
  if (online == null || checked == null) return { label: 'Connecting…', online: null };
  if (now - checked > 60_000)
    return { label: 'Connection status is stale. Waiting for a fresh check.', online: null };
  return {
    online,
    label: online
      ? `Connected${latency == null ? '' : ', ' + latency.toFixed(0) + ' ms'}`
      : 'Offline. The server did not respond.',
  };
}
