// The live plan against a real server (spec U04 §7): A1 shows the operators of a query that
// is still running, and A7 marks the slow filter and explains the query once it is stopped.

import { expect, open } from './fixtures';
import { resultsRegion as results, runQuery } from '../helpers/query';

const DS = 'live-plan-e2e';
// each row waits 20 ms, and the argument reads the row so that no answer is reused
const SLOW = `PREFIX ex: <http://example.org/>
SELECT * WHERE {
  ?s ex:n ?n
  FILTER(<http://jena.apache.org/ARQ/function#wait>(?n - ?n + 20))
}`;

open(
  'a running query shows its hot operator and can be stopped and explained',
  async ({ page, request }) => {
    const made = await request.post('/api/v1/datasets', { data: { dbName: DS, dbType: 'mem' } });
    expect(made.ok() || made.status() === 409, await made.text()).toBe(true);
    const triples = Array.from({ length: 3000 }, (_, i) => `ex:s${i} ex:n ${i} .`).join('\n');
    const insert = await request.post(`/${DS}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <http://example.org/>\nINSERT DATA {\n${triples}\n}`,
    });
    expect(insert.ok(), await insert.text()).toBe(true);

    // without `at=`, which would run the example query at once: its result would stay on
    // screen while the slow query runs, in place of the live plan
    await page.goto(`/ui/query?ds=${DS}`);
    await expect(page.getByRole('button', { name: new RegExp(DS) })).toBeVisible();
    await runQuery(page, SLOW, { clear: true });
    const live = results(page).getByRole('region', { name: 'Live plan' });
    await expect(live).toBeVisible({ timeout: 15_000 });
    await expect(live.locator('.tr .state[data-state="running"]').first()).toBeVisible();
    await expect(live).toContainText(/takes \d+% of the time so far/);

    const explained = page.waitForRequest(
      (r) => new URL(r.url()).pathname === `/api/v1/datasets/${DS}/ai/query-explanations`,
    );
    await live.getByRole('button', { name: 'Stop and explain' }).click();
    expect((await explained).postDataJSON()).toMatchObject({ profile: 'given' });
    await expect(results(page).getByText(/Stopped after .*The counts are partial\./)).toBeVisible();
    // the server ran the cancellation, so nothing is left running
    await expect
      .poll(
        async () =>
          (await (await request.get(`/api/v1/server/queries?dataset=${DS}`)).json()).length,
      )
      .toBe(0);
  },
);
