// The ontology editor's live co-editing against a real server, as it connects. The stream
// opens with a presence snapshot that names the head. The page reads that head once, whether
// the snapshot arrives before or after the entity's frame, and it still reads again when
// another writer commits while the frame is being read.

import type { Page, Request } from '@playwright/test';
import { expect, open } from './fixtures';
import { ontologyUrl } from '../helpers/workbench';

open.describe.configure({ mode: 'serial' });

const DS = 'onto-coedit-e2e';
const COURSE = 'http://example.org/uni#Course';

open.beforeAll(async ({ request }) => {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: DS, dbType: 'mem' },
  });
  expect(r.ok(), await r.text()).toBe(true);
  const loaded = await request.post(`/${DS}/data`, {
    headers: { 'Content-Type': 'text/turtle' },
    data: `<${COURSE}> a <http://www.w3.org/2002/07/owl#Class> ;
      <http://www.w3.org/2000/01/rdf-schema#label> "Course"@en .`,
  });
  expect(loaded.ok(), await loaded.text()).toBe(true);
});

/** The page's requests for the head, in order, each counted as it is sent. */
function headRequests(page: Page) {
  const requests: Request[] = [];
  page.on('request', (r) => {
    const url = new URL(r.url());
    if (url.pathname !== `/api/v1/datasets/${DS}/ontology`) return;
    if (url.searchParams.get('view') === 'head') requests.push(r);
  });
  return requests;
}

/** The commit that a request for the head was answered with. */
async function commitRead(request: Request): Promise<number> {
  const response = await request.response();
  expect(response?.status()).toBe(200);
  return (await response!.json()).commit;
}

/** The first heartbeat, which the page sends as it handles the stream's opening snapshot. */
const snapshotHandled = (page: Page) =>
  page.waitForResponse(
    (r) => r.request().method() === 'POST' && /\/ontology\/coedit\/presence$/.test(r.url()),
  );

/** Holds the read of the entity's axioms, without which the page has no frame, for `until`. */
const holdFrame = (page: Page, until: () => Promise<unknown>) =>
  page.route(/\/ontology\/axioms\?.*about=/, async (route) => {
    await until();
    await route.continue();
  });

const frame = (page: Page) => page.locator(`.frame[data-iri="${COURSE}"]`);

/** Passes the page's 150 ms delay before a second read, then completes a later request. */
async function settle(page: Page) {
  await page.clock.runFor(1_000);
  await page.evaluate((url) => fetch(url).then((r) => r.text()), `/api/v1/datasets/${DS}`);
}

open('a snapshot that arrives before the frame reads the head once', async ({ page }) => {
  const heads = headRequests(page);
  const joined = snapshotHandled(page);
  await page.clock.install();
  await holdFrame(page, () => joined);
  await page.goto(ontologyUrl({ ds: DS, iri: COURSE }));
  expect((await joined).status()).toBe(200);
  await expect(frame(page)).toContainText('Course');
  await settle(page);
  expect(heads).toHaveLength(1);
});

open('a snapshot that arrives after the frame reads the head once', async ({ page }) => {
  const heads = headRequests(page);
  const joined = snapshotHandled(page);
  await page.clock.install();
  await page.route(/\/ontology\/coedit\/stream\?/, async (route) => {
    await expect(frame(page)).toContainText('Course');
    await route.continue();
  });
  await page.goto(ontologyUrl({ ds: DS, iri: COURSE }));
  expect((await joined).status()).toBe(200);
  await settle(page);
  expect(heads).toHaveLength(1);
});

open('a commit made while the frame is being read is shown', async ({ page, request }) => {
  const heads = headRequests(page);
  const joined = snapshotHandled(page);
  let committed: Promise<number> | undefined;
  const commit = async () => {
    await joined;
    const r = await request.post(`/${DS}/data`, {
      headers: { 'Content-Type': 'text/turtle' },
      data: `<${COURSE}> <http://www.w3.org/2000/01/rdf-schema#comment> "A unit of study"@en .`,
    });
    expect(r.ok(), await r.text()).toBe(true);
    return Number(r.headers()['sparkles-commit']);
  };
  // the page reads the frame again at the new commit, which is not to commit again
  await holdFrame(page, () => (committed ??= commit()));
  await page.goto(ontologyUrl({ ds: DS, iri: COURSE }));
  await expect(frame(page)).toContainText('A unit of study');
  expect(await commitRead(heads[0])).toBeLessThan(await committed!);
  expect(await commitRead(heads.at(-1)!)).toBe(await committed!);
});
