// The ontology editor's live co-editing against a real server, as it connects. The stream
// opens with a presence snapshot that names the head. A page that has not read the entity's
// frame by then takes that head for news and reads the same commit again, a known defect.
// The first test orders the two so that the defect always shows, and fails once it is fixed.
// The second checks that coeditAfterFrame, which the other ontology tests use, leaves
// co-editing on and avoids only that read.

import { setTimeout as delay } from 'node:timers/promises';
import type { Page } from '@playwright/test';
import { expect, open } from './fixtures';
import { coeditAfterFrame, ontologyUrl } from '../helpers/workbench';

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

/** The commits of the heads the page has read, in order. */
function headsRead(page: Page) {
  const commits: number[] = [];
  page.on('response', async (r) => {
    const url = new URL(r.url());
    if (url.pathname !== `/api/v1/datasets/${DS}/ontology`) return;
    if (url.searchParams.get('view') === 'head') commits.push((await r.json()).commit);
  });
  return commits;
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

open('a snapshot that arrives before the frame reads the same head again', async ({ page }) => {
  const heads = headsRead(page);
  const joined = snapshotHandled(page);
  await holdFrame(page, () => joined);
  await page.goto(ontologyUrl({ ds: DS, iri: COURSE }));
  expect((await joined).status()).toBe(200);
  await expect
    .poll(() => heads.length, {
      message:
        'the head is read twice; if the page now reads it once, delete this test and coeditAfterFrame',
    })
    .toBe(2);
  await expect(frame(page)).toContainText('Course');
  expect(heads).toEqual([heads[0], heads[0]]);
});

open('a snapshot that arrives after the frame reads nothing again', async ({ page }) => {
  const heads = headsRead(page);
  const joined = snapshotHandled(page);
  await page.clock.install();
  await coeditAfterFrame(page);
  // without the helper the snapshot wins this race, and the page reads the head again
  await holdFrame(page, () => Promise.race([joined, delay(1_000)]));
  await page.goto(ontologyUrl({ ds: DS, iri: COURSE }));
  await expect(frame(page)).toContainText('Course');
  expect((await joined).status()).toBe(200);
  // pass the page's 150 ms delay before a second read, then complete a later request
  await page.clock.runFor(1_000);
  await page.evaluate((url) => fetch(url).then((r) => r.text()), `/api/v1/datasets/${DS}`);
  expect(heads).toHaveLength(1);
});
