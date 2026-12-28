// Editing forms generated from shapes (docs/specs/U02-shape-driven-forms.md) against the
// mock (mock/forms.mjs): the layout, the browser checks, the server check, saves to main
// and to a session branch, conflicts, the error summary and the empty state. The dataset
// `formsw` holds a few people and companies of the `world` vocabulary, whose classes the
// mock has form layouts for.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import { openEntityForm } from '../helpers/datasets';
import { exploreUrl } from '../helpers/explore';
import { selectDataset } from '../helpers/query';

test.describe.configure({ mode: 'serial', timeout: 60_000 });

const W = 'http://example.org/world/';
const DS = 'formsw';

const update = (request: APIRequestContext, sparql: string) =>
  request
    .post(`/${DS}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <${W}> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ${sparql}`,
    })
    .then((r) => expect(r.ok()).toBe(true));

test.beforeAll(async ({ request }) => {
  const r = await request.post('/api/v1/datasets', { data: { dbName: DS, dbType: 'persistent' } });
  if (r.status() === 409) return;
  expect(r.ok()).toBe(true);
  await update(
    request,
    `INSERT DATA {
      ex:dubai a ex:City ; rdfs:label "Dubai"@en .
      ex:lima a ex:City ; rdfs:label "Lima"@en .
      ex:meridian a ex:Company ; rdfs:label "Meridian Logistics"@en ; ex:headquarters ex:dubai .
      ex:andes a ex:Company ; rdfs:label "Andes Cargo"@en ; ex:headquarters ex:lima .
      ex:amira a ex:Person ; rdfs:label "Amira Haddad"@en ; ex:jobTitle "Chief executive"@en ;
        ex:livesIn ex:dubai ; ex:worksFor ex:meridian ; ex:age "47"^^xsd:integer ;
        ex:joined "2009-03-01"^^xsd:date ; ex:nickname "Ami" .
      ex:omar a ex:Person ; rdfs:label "Omar Rahman"@en ; ex:worksFor ex:meridian ; ex:knows ex:amira .
      ex:valentina a ex:Person ; rdfs:label "Valentina Ruiz"@en ; ex:worksFor ex:andes .
      ex:sofia a ex:Person ; rdfs:label "Sofía Martínez"@en ; ex:worksFor ex:andes .
      ex:route1 rdfs:label "Dubai to Lima" .
      GRAPH <urn:x-mock:readonly> { ex:andes ex:hasOffice ex:dubai }
    }`,
  );
});

test.beforeEach(async ({ page }) => {
  await selectDataset(page, DS);
});

const openEdit = async (page: Page, who: string) => {
  const form = await openEntityForm(page, DS, W + who, { encode: 'component' });
  await expect(form.getByRole('group', { name: 'Identity' })).toBeVisible({ timeout: 30_000 });
  return form;
};

test('A1 and A7: Explore offers Edit, and the form follows the shapes', async ({ page }) => {
  await page.goto(exploreUrl(DS, `${W}amira`));
  const edit = page.getByRole('button', { name: 'Edit', exact: true });
  await expect(edit).toBeVisible({ timeout: 30_000 });
  await edit.click();
  const form = page.getByRole('region', { name: /^Edit Amira Haddad/ });
  await expect(form).toBeVisible();
  // groups in their order, fields in theirs, required ones marked in words
  const legends = await form.locator('fieldset.group > legend').allTextContents();
  expect(legends.map((l) => l.trim())).toEqual([
    'Identity',
    'Work',
    'Network',
    'Other properties not in the shapes',
  ]);
  const identity = form.getByRole('group', { name: 'Identity' });
  await expect(identity.locator('.ff-label')).toHaveText(['Name', 'Email', 'Age', 'Lives in']);
  await expect(identity.locator('.ff').first()).toContainText('required');
  // Status is a radio group of its three values
  const status = form.getByRole('radiogroup', { name: 'Status' });
  await expect(status.getByRole('radio')).toHaveCount(3);
  // the value outside the shapes is listed read-only
  const other = form.getByRole('group', { name: /Other properties/ });
  await expect(other).toContainText('Ami');
  await expect(other).toContainText('read-only');
  // the inputs have their values and names
  await expect(form.getByLabel('Age', { exact: true })).toHaveValue('47');
  await expect(form.getByLabel('Joined', { exact: true })).toHaveValue('2009-03-01');
  // Cancel goes back to the properties
  await form.getByRole('button', { name: 'Cancel' }).click();
  await expect(page.getByRole('heading', { name: /^Properties/ })).toBeVisible();
});

test('A2: the browser checks as the person types, without a request', async ({ page }) => {
  const form = await openEdit(page, 'omar');
  let checks = 0;
  page.on('request', (r) => {
    if (r.url().includes('/forms') && r.method() === 'POST') checks++;
  });
  const email = form.getByLabel('Email', { exact: true });
  await email.fill('omar@example');
  const problem = form.getByText(/must match/);
  await expect(problem).toBeVisible();
  await expect(email).toHaveAttribute('aria-invalid', 'true');
  const describedBy = (await email.getAttribute('aria-describedby')) ?? '';
  expect(describedBy).toMatch(/problems/);
  await expect(form.getByText(/^1 problem · 1 change/)).toBeVisible();
  await form.getByLabel('Age', { exact: true }).fill('12');
  await expect(form.getByText('must be at least 18')).toBeVisible();
  await expect(form.getByText(/^2 problems · 2 changes/)).toBeVisible();
  expect(checks).toBe(0);
});

test('A3: Preview shows the server check under its field', async ({ page }) => {
  const form = await openEdit(page, 'valentina');
  const works = form.getByRole('combobox', { name: 'Works for' });
  // clear the employer and pick a city instead, which the browser cannot check
  await form.getByRole('button', { name: 'Clear Works for' }).click();
  await works.fill(`<${W}lima>`);
  await page.getByRole('option', { name: /Use/ }).click();
  await form.getByRole('button', { name: 'Preview' }).click();
  const preview = form.getByRole('region', { name: 'Preview' });
  await expect(preview).toContainText('The save would commit.');
  await expect(preview.getByLabel('Changes the save would make')).toContainText('worksFor');
  await expect(form.locator('[data-field$="worksFor>"]')).toContainText(
    'Value does not have class',
  );
});

test('A4: saves go to a session branch while main is protected', async ({ page, request }) => {
  const p = await request.patch(`/api/v1/datasets/${DS}/branches/main`, {
    data: { protected: true },
  });
  expect(p.ok()).toBe(true);
  try {
    const form = await openEdit(page, 'sofia');
    await expect(form.getByRole('note').filter({ hasText: /main is protected/ })).toContainText(
      'edits.anonymous.',
    );
    await form.getByLabel('Email', { exact: true }).fill('sofia@andes.example');
    await form.getByLabel('Message', { exact: true }).fill('add email');
    await form.getByRole('button', { name: 'Save' }).click();
    await expect(page.getByText(/Saved commit \d+ to branch edits\.anonymous\./)).toBeVisible();
    // the form now edits the branch and links to its review
    const banner = form.getByRole('status').filter({ hasText: 'Editing on branch' });
    await expect(banner).toContainText('1 commit');
    const review = banner.getByRole('link', { name: 'Review and merge' });
    await expect(review).toHaveAttribute('href', /\/merge\?source=edits\.anonymous\./);
    await expect(form.getByLabel('Email', { exact: true })).toHaveValue('sofia@andes.example');
    await expect(page).toHaveURL(/branch=edits\.anonymous\./);
    // main is unchanged
    const r = await request.get(
      `/${DS}/sparql?query=${encodeURIComponent(`ASK { <${W}sofia> <${W}email> ?e }`)}`,
      { headers: { Accept: 'application/sparql-results+json' } },
    );
    expect((await r.json()).boolean).toBe(false);
  } finally {
    await request.patch(`/api/v1/datasets/${DS}/branches/main`, { data: { protected: false } });
  }
});

test('A5: a stale form gets the conflict view and resolves it', async ({ page, request }) => {
  const form = await openEdit(page, 'amira');
  // another writer changes the age after the form loaded
  await update(
    request,
    'DELETE DATA { ex:amira ex:age "47"^^xsd:integer } ; INSERT DATA { ex:amira ex:age "48"^^xsd:integer }',
  );
  await form.getByLabel('Age', { exact: true }).fill('50');
  await form.getByRole('button', { name: 'Save' }).click();
  const conflicts = form.getByRole('region', { name: 'Conflicting changes' });
  await expect(conflicts).toContainText('You loaded');
  await expect(conflicts).toContainText('47');
  await expect(conflicts).toContainText('48');
  await expect(conflicts).toContainText('50');
  const summary = form.getByRole('alert').filter({ hasText: /problem/ });
  await expect(summary).toBeFocused();
  await conflicts.getByRole('button', { name: 'Keep mine' }).click();
  await expect(conflicts).toHaveCount(0);
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
  await expect(form.getByLabel('Age', { exact: true })).toHaveValue('50');
});

test('A9: the error summary links each problem to its field', async ({ page }) => {
  const form = await openEdit(page, 'omar');
  const email = form.getByLabel('Email', { exact: true });
  await email.fill('broken');
  await form.getByRole('button', { name: 'Save' }).click();
  // a guard in warn mode or none: the save asks first, and the summary lists the problem
  const summary = form.getByRole('alert').filter({ hasText: /There is 1 problem/ });
  await expect(summary).toBeFocused();
  await expect(form.getByRole('button', { name: 'Save with problems' })).toBeVisible();
  await page.keyboard.press('Tab');
  const link = summary.getByRole('link', { name: /Email: must match/ });
  await expect(link).toBeFocused();
  // the input's accessible description carries its problem
  await expect(email).toHaveAccessibleDescription(/must match/);
  await page.keyboard.press('Enter');
  await expect(email).toBeFocused();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type('omar@meridian.example');
  await expect(form.getByText(/^0 problems · 1 change/)).toBeVisible();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
});

test('a resource no shape describes says so', async ({ page }) => {
  await page.goto(`/ui/datasets/${DS}/edit?iri=${encodeURIComponent(`${W}route1`)}`);
  await expect(page.getByText('No shape describes this resource.')).toBeVisible({
    timeout: 30_000,
  });
  // and Explore offers no Edit
  await page.goto(`/ui/explore?ds=${DS}&iri=${encodeURIComponent(`${W}route1`)}`);
  await expect(page.getByRole('button', { name: 'Describe' })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole('button', { name: 'Edit', exact: true })).toHaveCount(0);
});

test('the edit page fits a phone', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openEdit(page, 'amira');
  await expectNoSidewaysScroll(page, 'the edit page');
});

test('A8: a DASH editor makes Notes a text area', async ({ page }) => {
  const form = await openEdit(page, 'amira');
  const notes = form.getByLabel('Notes', { exact: true });
  await expect(notes).toBeVisible();
  expect(await notes.evaluate((e) => e.tagName)).toBe('TEXTAREA');
});

test('the entity picker offers instances of the field class only', async ({ page }) => {
  const form = await openEdit(page, 'omar');
  await form.getByRole('button', { name: 'Clear Works for' }).click();
  await form.getByRole('combobox', { name: 'Works for' }).fill('an');
  // Andes Cargo is a company; nothing else whose label holds "an" (Dubai, Omar Rahman…) is
  const list = page.getByRole('listbox', { name: 'Works for choices' });
  await expect(list.getByRole('option', { name: /Andes Cargo/ })).toBeVisible();
  await expect(list.getByRole('option', { name: /Rahman/ })).toHaveCount(0);
  await expect(list.getByRole('option', { name: /Andes Cargo/ })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await form.getByRole('combobox', { name: 'Works for' }).press('Enter');
  await expect(form.getByText(/^0 problems · 1 change/)).toBeVisible();
});

test('New instance in the schema tab makes a resource with a minted IRI', async ({ page }) => {
  await page.goto(`/ui/explore?ds=${DS}&tab=schema`);
  await page
    .getByRole('treeitem', { name: /Person/ })
    .first()
    .click();
  const add = page.getByRole('link', { name: 'New instance' });
  await expect(add).toBeVisible({ timeout: 30_000 });
  await add.click();
  const form = page.getByRole('region', { name: /^New ex:Person|^New http/ });
  await expect(form.getByRole('group', { name: 'Identity' })).toBeVisible({ timeout: 30_000 });
  // the instance's type is a change of its own, so an empty form can be saved
  await expect(form.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  await form.getByRole('textbox', { name: 'Name', exact: true }).fill('Lucía Moreno');
  await form.getByRole('combobox', { name: 'Works for' }).fill(`<${W}andes>`);
  await page.getByRole('option', { name: /Use/ }).click();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page).toHaveURL(/iri=urn%3Auuid%3A/);
  const edit = page.getByRole('region', { name: /^Edit / });
  await expect(edit.getByRole('textbox', { name: 'Name', exact: true })).toHaveValue(
    'Lucía Moreno',
  );
  await expect(edit).toContainText('Person');
});

const openCompany = async (page: Page, which: string) => {
  await page.goto(`/ui/datasets/${DS}/edit?iri=${encodeURIComponent(W + which)}`);
  const form = page.getByRole('region', { name: /^Edit / });
  await expect(form.locator(`[data-field="<${W}sector>"]`)).toBeVisible({ timeout: 30_000 });
  return form;
};

test('an empty scalar list of more than six values is a select that sets the value', async ({
  page,
}) => {
  const form = await openCompany(page, 'meridian');
  const sector = form.getByLabel('Sector', { exact: true });
  await expect(sector).toHaveJSProperty('tagName', 'SELECT');
  await sector.selectOption({ label: 'Sea' });
  await expect(form.getByText(/^0 problems · 1 change/)).toBeVisible();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
  await expect(form.getByLabel('Sector', { exact: true })).toHaveValue(/Sea/);
});

test('a value in a graph the person cannot write is shown read-only', async ({ page }) => {
  const form = await openCompany(page, 'andes');
  const offices = form.locator(`[data-field="<${W}hasOffice>"]`);
  await expect(offices.getByText('in a graph you cannot write to')).toBeVisible();
  await expect(offices.getByRole('button', { name: /^Remove/ })).toHaveCount(0);
  await expect(offices.getByRole('button', { name: /Add Offices/ })).toBeEnabled();
});

test('a field through a sequence path edits the triple each value names', async ({
  page,
  request,
}) => {
  await update(
    request,
    `INSERT DATA {
      ex:hub a ex:Person ; rdfs:label "Hub Person"@en ; ex:worksFor ex:andes ;
        ex:knows ex:spokeA , ex:spokeB , ex:spokeC .
      ex:spokeA a ex:Person ; rdfs:label "Spoke A"@en ; ex:email "a@old.example" , "all@old.example" .
      ex:spokeB a ex:Person ; rdfs:label "Spoke B"@en ; ex:email "b@old.example" , "all@old.example" .
      ex:spokeC a ex:Person ; rdfs:label "Spoke C"@en ; ex:email "c@old.example" .
      ex:lone a ex:Person ; rdfs:label "Lone Person"@en ; ex:worksFor ex:andes ; ex:knows ex:spokeC .
    }`,
  );
  const form = await openEdit(page, 'hub');
  const emails = form.locator('.ff', { hasText: 'Contact emails' });
  // the value that two contacts share names no single triple
  await expect(emails.locator('.ro-value')).toContainText('all@old.example');
  await expect(emails.locator('.ro-value')).toContainText('reached by more than one statement');
  // three contacts have no single place for a new value
  const add = emails.getByRole('button', { name: '+ Add Contact emails' });
  await expect(add).toHaveCount(0);
  const values = () =>
    emails.locator('input').evaluateAll((els) => els.map((e) => (e as HTMLInputElement).value));
  expect((await values()).sort()).toEqual(['a@old.example', 'b@old.example', 'c@old.example']);
  // drop the first value and edit the last: the new value goes to the last one's contact
  const [first, , last] = await values();
  await emails.getByRole('button', { name: 'Remove Contact emails 1' }).click();
  await expect(add).toBeVisible();
  await emails.locator('input').last().fill('new@example.org');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText(/^Saved commit/)).toBeVisible();
  const spoke = (v: string) => `spoke${v[0].toUpperCase()}`;
  const r = await request.get(`/${DS}/sparql`, {
    params: {
      query: `SELECT ?s ?e { ?s <${W}email> ?e FILTER(STRSTARTS(STR(?s), "${W}spoke")) }`,
    },
    headers: { Accept: 'application/sparql-results+json' },
  });
  const rows = (await r.json()).results.bindings.map(
    (b: { s: { value: string }; e: { value: string } }) =>
      `${b.s.value.slice(W.length)} ${b.e.value}`,
  );
  expect(rows).toContain(`${spoke(last)} new@example.org`);
  expect(rows).not.toContain(`${spoke(first)} ${first}`);
  expect(rows).toHaveLength(4);
  // a path with one end takes new values
  const lone = await openEdit(page, 'lone');
  await expect(lone.getByRole('button', { name: '+ Add Contact emails' })).toBeVisible();
});

test('a value typed over another one of a sequence path keeps both places apart', async ({
  page,
  request,
}) => {
  await update(
    request,
    `INSERT DATA {
      ex:pivot a ex:Person ; rdfs:label "Pivot Person"@en ; ex:worksFor ex:andes ;
        ex:knows ex:wingA , ex:wingB .
      ex:wingA a ex:Person ; rdfs:label "Wing A"@en ; ex:email "a@wing.example" .
      ex:wingB a ex:Person ; rdfs:label "Wing B"@en ; ex:email "b@wing.example" .
    }`,
  );
  const form = await openEdit(page, 'pivot');
  const inputs = form.locator('.ff', { hasText: 'Contact emails' }).locator('input');
  await expect(inputs).toHaveCount(2);
  const first = await inputs.first().inputValue();
  const second = await inputs.last().inputValue();
  await inputs.last().fill('c@wing.example');
  await inputs.first().fill(second);
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText(/^Saved commit/)).toBeVisible();
  const r = await request.get(`/${DS}/sparql`, {
    params: {
      query: `SELECT ?s ?e { ?s <${W}email> ?e FILTER(STRSTARTS(STR(?s), "${W}wing")) }`,
    },
    headers: { Accept: 'application/sparql-results+json' },
  });
  const rows = (await r.json()).results.bindings.map(
    (b: { s: { value: string }; e: { value: string } }) =>
      `${b.s.value.slice(W.length)} ${b.e.value}`,
  );
  const wing = (v: string) => `wing${v[0].toUpperCase()}`;
  expect(rows.sort()).toEqual(
    [`${wing(first)} ${second}`, `${wing(second)} c@wing.example`].sort(),
  );
});

test('Keep mine writes no value of a sequence path to a place it cannot prove', async ({
  page,
  request,
}) => {
  await update(
    request,
    `INSERT DATA {
      ex:keeper a ex:Person ; rdfs:label "Keeper Person"@en ; ex:worksFor ex:andes ;
        ex:knows ex:keepA , ex:keepB .
      ex:keepA a ex:Person ; rdfs:label "Keep A"@en ; ex:email "a@keep.example" .
      ex:keepB a ex:Person ; rdfs:label "Keep B"@en ; ex:email "b@keep.example" .
    }`,
  );
  const stored = async () => {
    const r = await request.get(`/${DS}/sparql`, {
      params: {
        query: `SELECT ?s ?e { ?s <${W}email> ?e FILTER(STRSTARTS(STR(?s), "${W}keep")) }`,
      },
      headers: { Accept: 'application/sparql-results+json' },
    });
    return (await r.json()).results.bindings
      .map(
        (b: { s: { value: string }; e: { value: string } }) =>
          `${b.s.value.slice(W.length)} ${b.e.value}`,
      )
      .sort();
  };
  const form = await openEdit(page, 'keeper');
  const inputs = form.locator('.ff', { hasText: 'Contact emails' }).locator('input');
  await expect(inputs).toHaveCount(2);
  const a = (await inputs.first().inputValue()) === 'a@keep.example' ? 0 : 1;
  await inputs.nth(a).fill('c@keep.example');
  // another writer deletes the other value and adds one at the resource being edited
  await update(
    request,
    'DELETE DATA { ex:keepB ex:email "b@keep.example" } ; INSERT DATA { ex:keepA ex:email "d@keep.example" }',
  );
  const save = form.getByRole('button', { name: 'Save' });
  await save.click();
  const conflicts = form.getByRole('region', { name: 'Conflicting changes' });
  await expect(conflicts).toContainText('d@keep.example');
  await conflicts.getByRole('button', { name: 'Keep mine' }).click();
  await expect(page.getByText('These values cannot be kept')).toBeVisible();
  await expect(conflicts).toBeVisible();
  await expect(inputs.nth(a)).toHaveValue('c@keep.example');
  expect(await stored()).toEqual(['keepA a@keep.example', 'keepA d@keep.example']);

  // the stored values show what there is to edit, and the edit then goes where it belongs
  await conflicts.getByRole('button', { name: 'Take the stored values' }).click();
  await expect(conflicts).toHaveCount(0);
  await expect(inputs).toHaveCount(2);
  const d = (await inputs.first().inputValue()) === 'd@keep.example' ? 0 : 1;
  await inputs.nth(d).fill('');
  // removing a value needs no place, so it can be kept over another commit
  await update(request, 'INSERT DATA { ex:keepB ex:email "e@keep.example" }');
  await save.click();
  await expect(conflicts).toContainText('e@keep.example');
  await conflicts.getByRole('button', { name: 'Keep mine' }).click();
  await expect(conflicts).toHaveCount(0);
  await save.click();
  await expect(page.getByText(/^Saved commit/)).toBeVisible();
  expect(await stored()).toEqual(['keepA a@keep.example']);
});

test('the fields wait while a save is in flight', async ({ page }) => {
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**/api/v1/datasets/${DS}/forms/save*`, async (route) => {
    await held;
    await route.continue();
  });
  const form = await openEdit(page, 'valentina');
  const email = form.getByLabel('Email', { exact: true });
  await email.fill('valentina@andes.example');
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(email).toBeDisabled();
  await expect(form.getByLabel('Age', { exact: true })).toBeDisabled();
  release();
  await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
  await expect(email).toBeEnabled();
  await expect(email).toHaveValue('valentina@andes.example');
});

test('a refused recheck cannot reuse an earlier reject-guard approval', async ({
  page,
  request,
}) => {
  await update(
    request,
    'INSERT DATA { ex:boundedCheck a ex:Person ; rdfs:label "Bounded Check"@en ; ex:worksFor ex:meridian }',
  );
  await page.route(
    (url) => url.pathname === `/api/v1/datasets/${DS}/forms`,
    async (route) => {
      const response = await route.fetch();
      const model = await response.json();
      await route.fulfill({
        response,
        json: { ...model, guard: { language: 'shacl', mode: 'reject' } },
      });
    },
  );
  let checks = 0;
  let saves = 0;
  await page.route(
    (url) => url.pathname === `/api/v1/datasets/${DS}/forms/check`,
    async (route) => {
      checks++;
      if (checks === 1) return route.continue();
      await route.fulfill({
        status: 507,
        json: {
          error: 'Affected target discovery exceeded its allowance',
          code: 'budget-exceeded',
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === `/api/v1/datasets/${DS}/forms/save`,
    async (route) => {
      saves++;
      await route.fulfill({ status: 507, json: { error: 'Unexpected save after refused check' } });
    },
  );
  const form = await openEdit(page, 'boundedCheck');
  await form.getByRole('textbox', { name: 'Name', exact: true }).fill('Bounded Check Updated');
  await form.getByRole('button', { name: 'Preview', exact: true }).click();
  await expect(form.getByRole('region', { name: 'Preview' })).toContainText(
    'The save would commit.',
  );
  await form.getByRole('button', { name: 'Preview', exact: true }).click();
  await expect(
    form.getByRole('alert').filter({ hasText: 'Affected target discovery exceeded its allowance' }),
  ).toBeVisible();
  const attempted = page.waitForResponse((response) => {
    const path = new URL(response.url()).pathname;
    return (
      path === `/api/v1/datasets/${DS}/forms/check` || path === `/api/v1/datasets/${DS}/forms/save`
    );
  });
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  const response = await attempted;
  expect(
    new URL(response.url()).pathname,
    'a refused check must invalidate previous approval',
  ).toBe(`/api/v1/datasets/${DS}/forms/check`);
  expect(checks).toBe(3);
  expect(saves).toBe(0);
});

test('node choices validate in the browser and switch fields in a single conditional save', async ({
  page,
  request,
}) => {
  await update(
    request,
    'INSERT DATA { ex:choice a ex:Person ; rdfs:label "Choice"@en ; ex:worksFor ex:meridian ; ex:age 25 }',
  );
  let tag = '';
  await page.route(
    (url) => url.pathname === `/api/v1/datasets/${DS}/forms`,
    async (route) => {
      const response = await route.fetch();
      tag = response.headers().etag;
      const model = await response.json();
      const options = ['Age', 'Email'].map((label) => {
        const f = model.fields.find((field: { label: string }) => field.label === label);
        return {
          shape: 'urn:' + label,
          label,
          fields: [
            {
              id: f.id,
              common: false,
              widget: f.widget,
              constraints: { ...f.constraints, minCount: 1 },
            },
          ],
        };
      });
      await route.fulfill({
        response,
        json: { ...model, alternatives: [{ kind: 'xone', options }] },
      });
    },
  );
  const form = await openEdit(page, 'choice');
  await expect(form.getByLabel('Age', { exact: true })).toHaveValue('25');
  await form.getByRole('combobox', { name: /Choose exactly one/ }).selectOption({ label: 'Email' });
  await expect(form.getByLabel('Age', { exact: true })).toHaveCount(0);
  await form.getByLabel('Email', { exact: true }).fill('bad');
  await expect(form.getByText(/must match/).first()).toBeVisible();
  await form.getByLabel('Email', { exact: true }).fill('choice@example.org');
  const preview = page.waitForRequest((r) =>
    r.url().endsWith(`/api/v1/datasets/${DS}/forms/check`),
  );
  await form.getByRole('button', { name: 'Preview' }).click();
  expect(tag).toBeTruthy();
  expect((await preview).headers()['if-match']).toBe(tag);
  await expect(form.getByRole('region', { name: 'Preview' })).toBeVisible();
  const previous = tag;
  await update(
    request,
    'DELETE DATA { ex:choice ex:age 25 } ; INSERT DATA { ex:choice ex:age 26 ; ex:email "other@example.org" }',
  );
  const submit = form.getByRole('button', { name: 'Save', exact: true });
  await submit.click();
  const conflicts = form.getByRole('region', { name: 'Conflicting changes' });
  await expect(conflicts).toContainText('Age');
  await expect(conflicts).toContainText('other@example.org');
  const keep = conflicts.getByRole('button', { name: 'Keep mine' });
  await expect(keep).toHaveCount(2);
  await keep.first().click();
  await keep.click();
  await expect(conflicts).toHaveCount(0);
  const fresh = tag;
  expect(fresh).not.toBe(previous);
  const save = page.waitForRequest((r) => r.url().endsWith(`/api/v1/datasets/${DS}/forms/save`));
  await submit.click();
  const req = await save;
  expect(req.headers()['if-match']).toBe(fresh);
  const age = '<' + W + 'age>',
    email = '<' + W + 'email>';
  const storedAge = [expect.objectContaining({ value: '26' })];
  const storedEmail = [expect.objectContaining({ value: 'other@example.org' })];
  expect(req.postDataJSON().expect).toMatchObject({ [age]: storedAge, [email]: storedEmail });
  expect(req.postDataJSON().changes).toEqual(
    expect.arrayContaining([
      expect.objectContaining({ field: age, remove: storedAge }),
      expect.objectContaining({
        field: email,
        remove: storedEmail,
        add: [expect.objectContaining({ value: 'choice@example.org' })],
      }),
    ]),
  );
  await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
});

test('blank-named graph values stay visible and read-only on an otherwise editable form', async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname === `/api/v1/datasets/${DS}/forms`,
    async (route) => {
      const response = await route.fetch();
      const model = await response.json();
      const age = model.fields.find((field: { label: string }) => field.label === 'Age');
      age.values[0].graph = '_:blank';
      await route.fulfill({ response, json: model });
    },
  );
  const form = await openEdit(page, 'amira');
  await expect(form.locator('[data-field$="age>"] .ro-value')).toContainText(
    'in a graph you cannot write to',
  );
  await expect(form.getByLabel('Age', { exact: true })).toHaveCount(0);
  await expect(form.getByLabel('Email', { exact: true })).toBeEditable();
});

for (const action of ['Preview', 'Save']) {
  test('unrelated commits keep edits during ' + action, async ({ page, request }) => {
    const form = await openEdit(page, 'amira');
    const email = form.getByLabel('Email', { exact: true });
    const value = action.toLowerCase() + '@example.org';
    await email.fill(value);
    await update(request, 'INSERT DATA { ex:other ex:change "' + action + '" }');
    const responses: string[] = [];
    page.on('request', (r) => {
      if (r.url().endsWith(`/api/v1/datasets/${DS}/forms/save`))
        responses.push(r.headers()['if-match']);
    });
    const checked = page.waitForResponse(
      (r) => r.url().endsWith(`/api/v1/datasets/${DS}/forms/check`) && r.ok(),
    );
    await form.getByRole('button', { name: action, exact: true }).click();
    const fresh = (await checked).request().headers()['if-match'];
    expect(fresh).toBeTruthy();
    await expect(form.getByRole('region', { name: 'Preview' })).toContainText(
      'The save would commit.',
    );
    await expect(email).toHaveValue(value);
    await expect(form.getByText('Reload form and discard edits')).toHaveCount(0);
    expect(responses).toHaveLength(action === 'Save' ? 1 : 0);
    await form.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
    expect(responses.at(-1)).toBe(fresh);
    await expect(email).toHaveValue(value);
  });
}

test('a stale Save asks for confirmation when the refreshed guard only warns', async ({
  page,
  request,
}) => {
  const guard = `/api/v1/datasets/${DS}/settings/validation`;
  const shapes = {
    inline: `@prefix sh: <http://www.w3.org/ns/shacl#> .
      <urn:PersonShape> a sh:NodeShape ; sh:targetClass <${W}Person> ;
        sh:property [ sh:path <${W}worksFor> ; sh:class <${W}Company> ] .`,
    syntax: 'text/turtle',
  };
  expect((await request.put(guard, { data: { mode: 'reject', shapes } })).ok()).toBe(true);
  try {
    const form = await openEdit(page, 'valentina');
    // A city in place of the employer violates a class constraint only the server checks.
    await form.getByRole('button', { name: 'Clear Works for' }).click();
    await form.getByRole('combobox', { name: 'Works for' }).fill(`<${W}lima>`);
    await page.getByRole('option', { name: /Use/ }).click();
    await expect(form.getByText(/^0 problems · 1 change/)).toBeVisible();

    expect((await request.put(guard, { data: { mode: 'warn', shapes } })).ok()).toBe(true);
    await update(request, 'INSERT DATA { ex:other ex:change "guard relaxed" }');
    let saves = 0;
    page.on('request', (r) => {
      if (r.url().endsWith(`/api/v1/datasets/${DS}/forms/save`)) saves++;
    });
    const checks: number[] = [];
    page.on('response', (r) => {
      if (r.url().endsWith(`/api/v1/datasets/${DS}/forms/check`)) checks.push(r.status());
    });
    await form.getByRole('button', { name: 'Save', exact: true }).click();
    const confirm = form.getByRole('button', { name: 'Save with problems' });
    await expect(confirm.or(page.getByText(/Saved commit \d+ to main/))).toBeVisible();
    expect(checks).toEqual([412, 200]);
    expect(saves).toBe(0);
    await expect(form.locator('[data-field$="worksFor>"]')).toContainText(
      'Value does not have class',
    );
    await confirm.click();
    await expect(page.getByText(/Saved commit \d+ to main/)).toBeVisible();
    expect(saves).toBe(1);
  } finally {
    await request.delete(guard);
  }
});
