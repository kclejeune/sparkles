import { it, expect } from 'vitest';
import { readScope, resourceParams, scopedStatement } from './explore-scope';
it('keeps branch, named graph and commit together for linked resources and reads', () => {
  expect(Object.fromEntries(resourceParams('places@edit', 'urn:a', 'urn:g', 'commit:4'))).toEqual({
    ds: 'places',
    branch: 'edit',
    iri: 'urn:a',
    graph: 'urn:g',
    at: 'commit:4',
  });
  expect(readScope('urn:g', 'commit:4')).toEqual({ defaultGraphUris: ['urn:g'], at: 'commit:4' });
  expect(scopedStatement('DESCRIBE <urn:a>', 'urn:g')).toBe('DESCRIBE <urn:a> FROM <urn:g>');
  expect(scopedStatement('SELECT * WHERE {}', 'urn:g')).toBe('SELECT * FROM <urn:g> WHERE {}');
});
