import { expect, open } from './fixtures';
import { selectDataset } from '../helpers/query';

for (const recreate of [false, true]) {
  open(
    `a saved read stays read-only after ${recreate ? 'recreation' : 'replacement'}`,
    async ({ page, request }) => {
      const ds = recreate ? 'read-recreated' : 'read-replaced';
      expect(
        (await request.post('/api/v1/datasets', { data: { dbName: ds, dbType: 'mem' } })).ok(),
      ).toBe(true);
      const def = `/api/v1/datasets/${ds}/stored-queries/named`;
      const put = await request.put(def, {
        data: {
          query: 'SELECT ?s WHERE { ?s ?p ?wanted }',
          parameters: { wanted: { type: 'string' } },
        },
      });
      expect(put.ok(), await put.text()).toBe(true);
      const { version } = await put.json();
      await selectDataset(page, ds);
      await page.goto('/ui/query?saved=named');
      const field = page.getByLabel('Saved query parameters').getByRole('textbox');
      await field.fill('chosen');
      const route = `**/api/v1/datasets/${ds}/stored-queries/named/run?*`;
      await page.route(route, async (held) => {
        const req = held.request();
        expect(req.headers()['sparkles-query-digest']).toBe(version.digest);
        expect(new URL(req.url()).searchParams.get('at')).toBe('head');
        if (recreate) expect((await request.delete(def)).ok()).toBe(true);
        const changed = await request.put(def, {
          data: {
            kind: 'update',
            query: 'INSERT { <urn:s> <urn:p> ?wanted } WHERE {}',
            parameters: { wanted: { type: 'string' } },
          },
        });
        expect(changed.ok(), await changed.text()).toBe(true);
        expect((await changed.json()).version.version).toBe(recreate ? 1 : 2);
        await held.continue();
      });
      const response = page.waitForResponse(route);
      await field.press('Enter');
      expect((await response).status()).toBe(recreate ? 412 : 200);
      const result = await request.get(`/${ds}/sparql`, {
        params: { query: 'ASK { ?s ?p ?o }' },
        headers: { Accept: 'application/sparql-results+json' },
      });
      expect((await result.json()).boolean).toBe(false);
    },
  );
}
