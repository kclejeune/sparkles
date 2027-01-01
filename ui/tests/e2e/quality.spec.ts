// The quality record and its card against a real server
// (docs/specs/U07-data-quality-and-schema-diagram.md §7, A3, A4, A6 and A7).
import type { APIRequestContext } from '@playwright/test';
import { expect, open } from './fixtures';
import { exploreUrl, validationBadges } from '../helpers/explore';
import { historyPanel, qualityCard, writeValidationPanel } from '../helpers/datasets';

const EX = 'http://example.org/';
const SHAPES = `@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <${EX}> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .`;

async function create(request: APIRequestContext, name: string) {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: name, dbType: 'persistent' },
  });
  expect(r.ok(), await r.text()).toBe(true);
}
async function write(request: APIRequestContext, name: string, update: string) {
  const r = await request.post(`/${name}/update?receipt=true`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `PREFIX ex: <${EX}> ${update}`,
  });
  expect(r.ok(), await r.text()).toBe(true);
  return (await r.json()).commit.seq as number;
}
async function guard(request: APIRequestContext, name: string) {
  const r = await request.put(`/api/v1/datasets/${name}/settings/validation`, {
    data: { mode: 'warn', shapes: { inline: SHAPES } },
  });
  expect(r.ok(), await r.text()).toBe(true);
}

open('A3 and A4: the timeline, its jump and the diff of a group', async ({ page, request }) => {
  const name = 'quality';
  await create(request, name);
  await guard(request, name);
  const one = await write(request, name, 'INSERT DATA { ex:x a ex:Person ; ex:name "X" }');
  const two = await write(
    request,
    name,
    'INSERT DATA { ex:a a ex:Person . ex:b a ex:Person . ex:c a ex:Person }',
  );
  const three = await write(request, name, 'INSERT DATA { ex:a ex:name "Ana" }');

  await page.goto(`/ui/datasets/${name}?tab=schema`);
  const card = qualityCard(page);
  const plot = card.getByRole('slider', { name: 'Commit' });
  await plot.focus();
  await expect(plot).toHaveAttribute(
    'aria-valuetext',
    new RegExp(`^Commit ${three} .*2 violations · 1 resolved`),
  );
  await plot.press('ArrowLeft');
  await expect(plot).toHaveAttribute(
    'aria-valuetext',
    new RegExp(`^Commit ${two} .*3 violations · 3 introduced`),
  );
  await expect(card.getByRole('list', { name: 'Jumps' }).getByRole('listitem')).toHaveCount(1);
  await expect(card.getByRole('list', { name: 'Jumps' })).toContainText(`commit ${two}`);
  // the table has the same values
  await card.getByRole('button', { name: 'Table' }).click();
  const table = card.getByRole('table', { name: 'Recorded commits' });
  for (const [commit, text] of [
    [one, 'no results'],
    [two, '3 violations'],
    [three, '2 violations'],
  ] as const)
    await expect(
      table
        .getByRole('row')
        .filter({ has: page.getByRole('cell', { name: new RegExp(`^${commit}\\s*▲?$`) }) }),
    ).toContainText(text);

  // a group opens into its results
  const groups = card.getByRole('table', { name: 'Current results by shape' });
  await expect(groups).toContainText('minCount');
  await expect(groups).toContainText(`2 in commit ${two}`);
  await groups.getByRole('button', { name: /PersonShape/ }).click();
  const results = card.getByRole('list', { name: 'Results' });
  await expect(results.getByRole('listitem')).toHaveCount(2);
  await expect(results.getByRole('link').first()).toHaveAttribute('href', /explore.*iri=.*b$/);

  await groups.getByRole('link', { name: `Changes of commit ${two}` }).click();
  const history = historyPanel(page);
  await expect(history.locator('tr[aria-current="true"]')).toContainText(String(two));
  await expect(history.getByRole('textbox', { name: 'to', exact: true })).toHaveValue(String(two));
  await expect(history).toContainText('+3');
});

open('A6 and A7: older commits are found and backfilled', async ({ page, request }) => {
  const name = 'quality-past';
  await create(request, name);
  await write(request, name, 'INSERT DATA { ex:x a ex:Person ; ex:name "X" }');
  const since = await write(request, name, 'INSERT DATA { ex:a a ex:Person }');
  await write(request, name, 'INSERT DATA { ex:y a ex:Person ; ex:name "Y" }');
  await page.goto(`/ui/datasets/${name}?tab=schema`);
  await expect(writeValidationPanel(page)).toContainText('Writes are not validated.');
  await expect(qualityCard(page)).toHaveCount(0);
  await guard(request, name);
  await page.reload();
  const card = qualityCard(page);
  await expect(card).toContainText('1 older than the record');
  await card.getByRole('button', { name: /^Find the commits/ }).click();
  await expect(card).toContainText(`1 in commit ${since}`);

  await card.getByRole('button', { name: 'Backfill' }).click();
  await expect(card).toContainText('were validated by a backfill', { timeout: 30_000 });
  await expect(card).not.toContainText('older than the record');
  await expect(card.getByRole('list', { name: 'Jumps' })).toContainText(`commit ${since}`);
});

open('setup offers to validate past commits', async ({ page, request }) => {
  const name = 'quality-setup';
  await create(request, name);
  await write(request, name, 'INSERT DATA { ex:a a ex:Person }');
  await write(request, name, 'INSERT DATA { ex:b a ex:Person }');
  await page.goto(`/ui/datasets/${name}?tab=schema`);
  const panel = writeValidationPanel(page);
  await panel.getByRole('button', { name: 'Configure validation' }).click();
  await panel.getByRole('textbox', { name: 'Shapes', exact: true }).fill(SHAPES);
  await panel.getByRole('checkbox', { name: 'Validate past commits after saving' }).check();
  await panel.getByRole('button', { name: 'Save validation' }).click();
  await expect(qualityCard(page)).toContainText('were validated by a backfill', {
    timeout: 30_000,
  });
});

open('the overlay reads the head from the record', async ({ page, request }) => {
  const name = 'quality-overlay';
  await create(request, name);
  await guard(request, name);
  await write(
    request,
    name,
    'INSERT DATA { ex:p1 a ex:Person ; ex:knows ex:p2 . ex:p2 a ex:Person }',
  );
  const asked: string[] = [];
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (r.method() === 'POST' && /\/(results|shacl)$/.test(u.pathname))
      asked.push(`${u.pathname.split('/').pop()} ${r.postData() ?? ''}`);
  });
  await page.goto(exploreUrl(name, `${EX}p1`));
  await expect
    .poll(async () => Object.keys(await validationBadges(page)).length, { timeout: 20_000 })
    .toBe(2);
  expect(asked.some((a) => a.startsWith('results '))).toBe(true);
  // the only validation is the probe of the guard's language
  expect(asked.filter((a) => a.startsWith('shacl ') && !a.includes('overlay-probe'))).toEqual([]);
});
