// Requests the UI makes that the server's operation catalog refuses, a known defect: a page
// whose address names a past state or a branch, asked for as a reload or a shared link does,
// and the Classify buttons, which name the commit on screen. Each test asserts the refusal
// that the server gives now, so it fails both when the server answers the request and when it
// fails in another way. fixtures.ts holds the matching workarounds. Once the server answers,
// assert that here instead (200 for a page, 404 for the classifier of a missing dataset) and
// delete the workaround.

import type { APIResponse } from '@playwright/test';
import { expect, open } from './fixtures';

const AT = { error: 'this operation does not take at' };
const BRANCH = {
  error: 'this operation does not take a branch',
  code: 'invalid-branch',
};

async function expectRefused(r: APIResponse, refusal: { error: string; code?: string }) {
  expect(r.status(), await r.text()).toBe(400);
  expect(await r.json()).toEqual({ ...refusal, requestId: expect.any(String) });
}

for (const [query, refusal] of [
  ['at=', AT],
  ['at=commit%3A1', AT],
  ['branch=draft', BRANCH],
] as const)
  open(`the server refuses a page address with ${query}`, async ({ request }) => {
    const page = '/ui/query?ds=addresses';
    await expectRefused(await request.get(`${page}&${query}`), refusal);
    // the selector alone is refused
    expect((await request.get(page)).status()).toBe(200);
  });

open('the server refuses a commit on the classifier', async ({ request }) => {
  const classify = '/api/v1/datasets/addresses/ontology/classify';
  await expectRefused(await request.post(`${classify}?at=commit%3A1`), AT);
  // without the selector the request reaches the lookup of the dataset, which does not exist
  const r = await request.post(classify);
  expect(r.status(), await r.text()).toBe(404);
});
