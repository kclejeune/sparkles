import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import WorkbenchStatusBanners from './components/WorkbenchStatusBanners.svelte';
import { validateRenameIri } from './workbench';

describe('validateRenameIri', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('rejects a non-absolute IRI and an unchanged IRI before querying', async () => {
    const spy = vi.fn();
    vi.stubGlobal('fetch', spy);
    expect(await validateRenameIri('uni', null, 'http://example.org/a', 'not-an-iri')).toEqual({
      ok: false,
      error: 'The new IRI is not an absolute IRI.',
    });
    expect(
      await validateRenameIri('uni', null, 'http://example.org/a', '  http://example.org/a  '),
    ).toEqual({
      ok: false,
      error: 'The new IRI is the same as the old one.',
    });
    expect(spy).not.toHaveBeenCalled();
  });

  it('rejects an IRI already used in the graph and accepts an unused IRI', async () => {
    let used = true;
    vi.stubGlobal('fetch', async () => new Response(JSON.stringify({ boolean: used })));

    expect(
      await validateRenameIri('uni', null, 'http://example.org/a', 'http://example.org/b'),
    ).toEqual({
      ok: false,
      error: 'The graph already uses the new IRI.',
    });

    used = false;
    expect(
      await validateRenameIri('uni', null, 'http://example.org/a', '  http://example.org/b  '),
    ).toEqual({
      ok: true,
      to: 'http://example.org/b',
    });
  });

  it('surfaces query failures as an error result', async () => {
    vi.stubGlobal('fetch', async () => new Response('boom', { status: 500 }));
    const res = await validateRenameIri(
      'uni',
      'http://example.org/g',
      'http://example.org/a',
      'http://example.org/b',
    );
    expect(res.ok).toBe(false);
    if (!res.ok) expect(res.error).toContain('boom');
  });
});

describe('WorkbenchStatusBanners', () => {
  const baseProps = {
    name: 'uni',
    branch: null,
    canWrite: true,
    protectedBranch: false,
    sessionError: null,
    sessionNotice: null,
    ondismissNotice: () => {},
    readonlyViews: 'The tree still reads.',
    loadErrorTitle: 'The ontology could not be read.',
  };

  it('keeps the titled load alert when the error detail is an empty string', () => {
    const emptyDetail = render(WorkbenchStatusBanners, {
      props: { ...baseProps, loadError: '' },
    }).body;
    expect(emptyDetail).toContain('role="alert"');
    expect(emptyDetail).toContain('The ontology could not be read.');

    const noError = render(WorkbenchStatusBanners, {
      props: { ...baseProps, loadError: null },
    }).body;
    expect(noError).not.toContain('role="alert"');
    expect(noError).not.toContain('The ontology could not be read.');
  });
});
