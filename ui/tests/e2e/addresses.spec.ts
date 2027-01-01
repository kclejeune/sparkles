// Requests the UI makes that the server's operation catalog refuses: a page whose address
// names a past state or a branch, asked for as a reload or a shared link does, and the
// Classify buttons, which name the commit on screen. Each test expects to fail, so the run
// reports it once the server answers. fixtures.ts holds the matching workarounds.

import { expect, open } from './fixtures';

for (const query of ['at=', 'at=commit%3A1', 'branch=draft'])
  open.fail(`a page loads from an address with ${query}`, async ({ request }) => {
    const r = await request.get(`/ui/query?ds=addresses&${query}`);
    expect(r.status(), await r.text()).toBe(200);
  });

open.fail('the classifier takes a commit', async ({ request }) => {
  // the catalog refuses the selector before it looks for the dataset, which does not exist
  const r = await request.post('/api/v1/datasets/addresses/ontology/classify?at=commit%3A1');
  expect(r.status(), await r.text()).toBe(404);
});
