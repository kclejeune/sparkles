import { describe, expect, it } from 'vitest';
import { connectionStatus, navLink, datasetSwitchHref } from './shell';

describe('datasetSwitchHref', () => {
  const at = (path: string) => new URL(`http://localhost${path}`);

  it('reopens a page that names its dataset in ?ds= without the old dataset parameters', () => {
    expect(datasetSwitchHref(at('/ui/explore?ds=uni&iri=x&branch=b'), 'foaf')).toBe(
      '/ui/explore?ds=foaf',
    );
  });

  it('opens the new dataset on the same tab of a dataset page', () => {
    expect(datasetSwitchHref(at('/ui/datasets/world?tab=communities&branch=b'), 'org')).toBe(
      '/ui/datasets/org?tab=communities',
    );
    expect(datasetSwitchHref(at('/ui/datasets/world'), 'a b')).toBe('/ui/datasets/a%20b');
  });

  it('leaves any other page where it is', () => {
    expect(datasetSwitchHref(at('/ui/datasets'), 'org')).toBeNull();
    expect(datasetSwitchHref(at('/ui/query'), 'org')).toBeNull();
  });
});

it('only forwards supported selectors in the same dataset', () => {
  const scope = new URLSearchParams({ ds: 'a b', branch: 'draft', at: 'commit:5', iri: 'urn:one' });
  expect(navLink('/ui', '/query', 'a b', scope)).toBe(
    '/ui/query?ds=a%20b&branch=draft&at=commit%3A5',
  );
  for (const [key, value] of [
    ['from', 'commit:2'],
    ['against', 'other/branch'],
  ]) {
    const comparison = new URLSearchParams(scope);
    comparison.set(key, value);
    expect(navLink('/ui', '/query', 'a b', comparison)).toBe(
      `/ui/query?ds=a%20b&branch=draft&at=commit%3A5&${key}=${encodeURIComponent(value)}`,
    );
    expect(navLink('/ui', '/explore', 'a b', comparison)).toBe(
      '/ui/explore?ds=a%20b&branch=draft&at=commit%3A5',
    );
    expect(navLink('/ui', '/query', 'other', comparison)).toBe('/ui/query?ds=other');
  }
  expect(navLink('/ui', '/explore', 'other', scope)).toBe('/ui/explore?ds=other');
  expect(navLink('/ui', '/ask', 'a b', scope)).toBe('/ui/ask?ds=a%20b');
  expect(navLink('/ui', '/admin/server', 'a b', scope)).toBe('/ui/admin/server');
});

it('ages out connection evidence, including a formerly successful ping', () => {
  expect(connectionStatus(true, 10, 30, 1).online).toBe(true);
  expect(connectionStatus(false, 10, 30, null).online).toBe(false);
  expect(connectionStatus(true, 10, 60011, 1)).toMatchObject({
    online: null,
    label: expect.stringMatching(/stale/),
  });
});
