import { expect, test } from '@playwright/test';

const UNI = 'http://example.org/uni#';
test.describe.configure({ timeout: 60_000 });

test('a directly opened missing entity frame is read-only and blocks new edits', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-fresh';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);
  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'DoesNotExist')}`,
  );
  await expect(page.getByText('The ontology neither declares nor uses this IRI.')).toBeVisible();
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toHaveAttribute('data-iri', UNI + 'DoesNotExist');
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
});

test('discarding a draft after remote entity deletion leaves the missing frame read-only', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-discard';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);
  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Employee');
  await expect(page.getByText('Following changes')).toBeVisible();

  await frame.getByRole('button', { name: 'Add annotation', exact: true }).first().click();
  const form = frame.getByRole('form', { name: /^Annotation of / });
  await form.getByRole('combobox', { name: 'Property', exact: true }).fill('rdfs:comment');
  await form.getByRole('textbox', { name: 'Value', exact: true }).fill('Discard after deletion');

  const posts: string[] = [];
  page.on('request', (r) => {
    if (r.method() === 'POST' && /\/axioms(?:\?|$)/.test(r.url())) posts.push(r.url());
  });

  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);

  await expect(frame.locator('[data-coedit-conflict]')).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );
  await frame.getByRole('button', { name: 'Accept remote and discard draft', exact: true }).click();
  await expect(form).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
  expect(posts).toEqual([]);
});

test('keeping a draft across remote entity deletion reaches OntoPreview conflict flow then locks the missing frame', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-keep';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);
  const beforeSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const preDeleteCommit: number = beforeSummary.commit;

  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Employee');
  await expect(page.getByText('Following changes')).toBeVisible();

  await frame.getByRole('button', { name: 'Add annotation', exact: true }).first().click();
  const form = frame.getByRole('form', { name: /^Annotation of / });
  await form.getByRole('combobox', { name: 'Property', exact: true }).fill('rdfs:comment');
  await form
    .getByRole('textbox', { name: 'Value', exact: true })
    .fill('Recover across remote deletion');

  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);
  const afterSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const postDeleteCommit: number = afterSummary.commit;
  expect(postDeleteCommit).toBeGreaterThan(preDeleteCommit);

  const conflictBox = frame.locator('[data-coedit-conflict]');
  await expect(conflictBox).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );

  const seenRequests: {
    url: string;
    body: { merge?: boolean; ifHead?: number; entity?: string };
  }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    const url = route.request().url();
    const body = route.request().postDataJSON() as {
      merge?: boolean;
      ifHead?: number;
      entity?: string;
    };
    seenRequests.push({ url, body });
    await route.fulfill({
      status: 409,
      contentType: 'application/json',
      json: {
        error: `concurrent edit conflict between commit ${preDeleteCommit} and commit ${postDeleteCommit}`,
        code: 'coedit-conflict',
        baseCommit: preDeleteCommit,
        headCommit: postDeleteCommit,
        conflicts: [
          {
            kind: 'entity-removed-remotely',
            message: `entity <${UNI}Professor> was removed by a concurrent commit`,
          },
        ],
        remoteAdded: [],
        remoteRemoved: [],
        remoteTruncated: false,
      },
    });
  });

  await frame
    .getByRole('button', { name: `Keep my draft on commit ${postDeleteCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);

  // Immediately after keeping the annotation draft — before previewing or clearing it —
  // all fresh edit controls on the missing frame must stay locked/absent while the
  // retained annotation draft itself remains previewable.
  await expect(frame.getByRole('heading', { name: 'Add an axiom', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: /^Remove / })).toHaveCount(0);
  await expect(form.getByRole('button', { name: 'Preview', exact: true })).toBeEnabled();

  await form.getByRole('button', { name: 'Preview', exact: true }).click();

  await expect.poll(() => seenRequests.length).toBe(1);
  const reqUrl = new URL(seenRequests[0].url);
  expect(reqUrl.searchParams.get('dryRun')).toBe('true');
  expect(seenRequests[0].body.merge).toBe(true);
  expect(seenRequests[0].body.ifHead).toBe(preDeleteCommit);
  expect(seenRequests[0].body.entity).toBe(UNI + 'Professor');

  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText(`entity <${UNI}Professor> was removed by a concurrent commit`);
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(dialog).toBeHidden();

  // After the kept draft is submitted and cleared, the missing frame must stay read-only.
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
});

test('a label draft kept across an earlier conflict keeps Preview after subsequent entity deletion', async ({
  page,
  request,
}) => {
  const RDFS_LABEL = 'http://www.w3.org/2000/01/rdf-schema#label';
  const branch = 'coedit-missing-double-keep';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);
  const beforeSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const origCommit: number = beforeSummary.commit;

  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Employee');
  await expect(page.getByText('Following changes')).toBeVisible();

  await frame.getByRole('button', { name: 'Edit rdfs:label Professor', exact: true }).click();
  const form = frame.getByRole('form', { name: /^Annotation of / });
  await form.getByRole('textbox', { name: 'Value', exact: true }).fill('Distinguished Professor');

  // First remote commit replaces the label while leaving the entity present.
  const editRes = await request.post(`/api/v1/datasets/uni/ontology/axioms?branch=${branch}`, {
    data: {
      remove: [
        {
          type: 'AnnotationAssertion',
          property: RDFS_LABEL,
          subject: UNI + 'Professor',
          value: { '@value': 'Professor', '@language': 'en' },
        },
      ],
      add: [
        {
          type: 'AnnotationAssertion',
          property: RDFS_LABEL,
          subject: UNI + 'Professor',
          value: { '@value': 'Senior Professor', '@language': 'en' },
        },
      ],
    },
  });
  expect(editRes.ok(), await editRes.text()).toBe(true);
  const afterEditSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const afterEditCommit: number = afterEditSummary.commit;
  expect(afterEditCommit).toBeGreaterThan(origCommit);

  const conflictBox = frame.locator('[data-coedit-conflict]');
  await expect(conflictBox).toContainText(
    'another editor modified or removed an axiom you are editing locally',
  );
  await frame
    .getByRole('button', { name: `Keep my draft on commit ${afterEditCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);
  await expect(form.getByRole('textbox', { name: 'Value', exact: true })).toHaveValue(
    'Distinguished Professor',
  );

  // Second remote commit deletes the entity while the earlier kept draft is still open.
  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);
  const afterDeleteSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const afterDeleteCommit: number = afterDeleteSummary.commit;
  expect(afterDeleteCommit).toBeGreaterThan(afterEditCommit);

  await expect(conflictBox).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );

  const seenRequests: {
    url: string;
    body: { merge?: boolean; ifHead?: number; entity?: string };
  }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    const url = route.request().url();
    const body = route.request().postDataJSON() as {
      merge?: boolean;
      ifHead?: number;
      entity?: string;
    };
    seenRequests.push({ url, body });
    await route.fulfill({
      status: 409,
      contentType: 'application/json',
      json: {
        error: `concurrent edit conflict between commit ${origCommit} and commit ${afterDeleteCommit}`,
        code: 'coedit-conflict',
        baseCommit: origCommit,
        headCommit: afterDeleteCommit,
        conflicts: [
          {
            kind: 'entity-removed-remotely',
            message: `entity <${UNI}Professor> was removed by a concurrent commit`,
          },
        ],
        remoteAdded: [],
        remoteRemoved: [],
        remoteTruncated: false,
      },
    });
  });

  await frame
    .getByRole('button', { name: `Keep my draft on commit ${afterDeleteCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);

  // Fresh controls stay locked/absent, while the retained label draft keeps Preview enabled.
  await expect(frame.getByRole('heading', { name: 'Add an axiom', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: /^Remove / })).toHaveCount(0);
  await expect(form.getByRole('button', { name: 'Preview', exact: true })).toBeEnabled();

  await form.getByRole('button', { name: 'Preview', exact: true }).click();

  await expect.poll(() => seenRequests.length).toBe(1);
  const reqUrl = new URL(seenRequests[0].url);
  expect(reqUrl.searchParams.get('dryRun')).toBe('true');
  expect(seenRequests[0].body.merge).toBe(true);
  expect(seenRequests[0].body.ifHead).toBe(origCommit);
  expect(seenRequests[0].body.entity).toBe(UNI + 'Professor');

  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText(`entity <${UNI}Professor> was removed by a concurrent commit`);
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(dialog).toBeHidden();

  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
});

test('a property carried over from a completed assertion cannot start a fresh assertion after remote individual deletion', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-carried-assert';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);

  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Logic 101');
  await expect(page.getByText('Following changes')).toBeVisible();

  // Submit and confirm a property assertion; its property stays selected for reuse.
  const assertForm = frame.getByRole('form', { name: 'Add a property assertion' });
  await assertForm.getByLabel('Property', { exact: true }).fill('works for');
  await assertForm.getByLabel('Value', { exact: true }).fill('Computer science');
  await assertForm.getByRole('button', { name: 'Add', exact: true }).click();

  const commitDialog = page.getByRole('dialog');
  await expect(commitDialog.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  await commitDialog.getByRole('button', { name: 'Commit', exact: true }).click();
  await expect(commitDialog).toBeHidden();

  await expect(frame.locator('[data-section="objectAssertions"]')).toContainText(
    'Computer science',
  );
  await expect(assertForm.getByLabel('Property', { exact: true })).toHaveValue('works for');
  await expect(assertForm.getByLabel('Value', { exact: true })).toHaveValue('');

  const beforeSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const preDeleteCommit: number = beforeSummary.commit;

  // Start an annotation draft without typing a new assertion value.
  await frame.getByRole('button', { name: 'Add annotation', exact: true }).first().click();
  const annForm = frame.getByRole('form', { name: /^Annotation of / });
  await annForm.getByRole('combobox', { name: 'Property', exact: true }).fill('rdfs:comment');
  await annForm
    .getByRole('textbox', { name: 'Value', exact: true })
    .fill('Recover annotation without unlocking assertions');

  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);
  const afterSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const postDeleteCommit: number = afterSummary.commit;
  expect(postDeleteCommit).toBeGreaterThan(preDeleteCommit);

  const conflictBox = frame.locator('[data-coedit-conflict]');
  await expect(conflictBox).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );

  const seenRequests: {
    url: string;
    body: { merge?: boolean; ifHead?: number; entity?: string };
  }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    const url = route.request().url();
    const body = route.request().postDataJSON() as {
      merge?: boolean;
      ifHead?: number;
      entity?: string;
    };
    seenRequests.push({ url, body });
    await route.fulfill({
      status: 409,
      contentType: 'application/json',
      json: {
        error: `concurrent edit conflict between commit ${preDeleteCommit} and commit ${postDeleteCommit}`,
        code: 'coedit-conflict',
        baseCommit: preDeleteCommit,
        headCommit: postDeleteCommit,
        conflicts: [
          {
            kind: 'entity-removed-remotely',
            message: `entity <${UNI}ada> was removed by a concurrent commit`,
          },
        ],
        remoteAdded: [],
        remoteRemoved: [],
        remoteTruncated: false,
      },
    });
  });

  await frame
    .getByRole('button', { name: `Keep my draft on commit ${postDeleteCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);

  // The carried-over property must NOT unlock a fresh assertion form; only the annotation draft
  // stays previewable.
  await expect(frame.getByRole('form', { name: 'Add a property assertion' })).toHaveCount(0);
  await expect(frame.getByRole('heading', { name: 'Add an axiom', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: /^Remove / })).toHaveCount(0);
  await expect(annForm.getByRole('button', { name: 'Preview', exact: true })).toBeEnabled();

  await annForm.getByRole('button', { name: 'Preview', exact: true }).click();

  await expect.poll(() => seenRequests.length).toBe(1);
  const reqUrl = new URL(seenRequests[0].url);
  expect(reqUrl.searchParams.get('dryRun')).toBe('true');
  expect(seenRequests[0].body.merge).toBe(true);
  expect(seenRequests[0].body.ifHead).toBe(preDeleteCommit);
  expect(seenRequests[0].body.entity).toBe(UNI + 'ada');

  const conflictDialog = page.getByRole('dialog');
  await expect(conflictDialog).toBeVisible();
  await expect(conflictDialog).toContainText(
    `entity <${UNI}ada> was removed by a concurrent commit`,
  );
  await conflictDialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(conflictDialog).toBeHidden();

  await expect(frame.getByRole('form', { name: 'Add a property assertion' })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
});

test('editing only the language tag on a carried data-property assertion is preserved across remote individual deletion', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-carried-lang-edit';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);

  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Logic 101');
  await expect(page.getByText('Following changes')).toBeVisible();

  // Submit and commit a tagged data property assertion; property and language tag carry forward.
  const assertForm = frame.getByRole('form', { name: 'Add a property assertion' });
  await assertForm.getByLabel('Property', { exact: true }).fill('name');
  await assertForm.getByLabel('Value', { exact: true }).fill('Ada');
  await assertForm.getByLabel('Language', { exact: true }).fill('en');
  await assertForm.getByRole('button', { name: 'Add', exact: true }).click();

  const commitDialog = page.getByRole('dialog');
  await expect(commitDialog.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  await commitDialog.getByRole('button', { name: 'Commit', exact: true }).click();
  await expect(commitDialog).toBeHidden();

  await expect(frame.locator('[data-section="dataAssertions"]')).toContainText('Ada');
  await expect(assertForm.getByLabel('Property', { exact: true })).toHaveValue('name');
  await expect(assertForm.getByLabel('Value', { exact: true })).toHaveValue('');
  await expect(assertForm.getByLabel('Language', { exact: true })).toHaveValue('en');

  const beforeSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const preDeleteCommit: number = beforeSummary.commit;

  // Edit ONLY the language tag (leave Value empty, no other draft open).
  await assertForm.getByLabel('Language', { exact: true }).fill('fr');

  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);
  const afterSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const postDeleteCommit: number = afterSummary.commit;
  expect(postDeleteCommit).toBeGreaterThan(preDeleteCommit);

  // Remote deletion must surface the conflict prompt instead of clearing the edited language tag.
  const conflictBox = frame.locator('[data-coedit-conflict]');
  await expect(conflictBox).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );

  const seenRequests: {
    url: string;
    body: {
      merge?: boolean;
      ifHead?: number;
      entity?: string;
      add?: Array<{
        type?: string;
        property?: string;
        source?: string;
        value?: { '@value'?: string; '@language'?: string };
      }>;
    };
  }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    const url = route.request().url();
    const body = route.request().postDataJSON() as (typeof seenRequests)[number]['body'];
    seenRequests.push({ url, body });
    await route.fulfill({
      status: 409,
      contentType: 'application/json',
      json: {
        error: `concurrent edit conflict between commit ${preDeleteCommit} and commit ${postDeleteCommit}`,
        code: 'coedit-conflict',
        baseCommit: preDeleteCommit,
        headCommit: postDeleteCommit,
        conflicts: [
          {
            kind: 'entity-removed-remotely',
            message: `entity <${UNI}ada> was removed by a concurrent commit`,
          },
        ],
        remoteAdded: [],
        remoteRemoved: [],
        remoteTruncated: false,
      },
    });
  });

  await frame
    .getByRole('button', { name: `Keep my draft on commit ${postDeleteCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);

  // The edited language tag stays preserved and fresh edit controls remain locked.
  await expect(assertForm).toBeVisible();
  await expect(assertForm.getByLabel('Property', { exact: true })).toHaveValue('name');
  await expect(assertForm.getByLabel('Language', { exact: true })).toHaveValue('fr');
  await expect(assertForm.getByLabel('Value', { exact: true })).toHaveValue('');
  await expect(frame.getByRole('heading', { name: 'Add an axiom', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: /^Remove / })).toHaveCount(0);

  // Complete the retained assertion and preview against its pre-deletion base commit.
  await assertForm.getByLabel('Value', { exact: true }).fill('Ada Lovelace');
  await assertForm.getByRole('button', { name: 'Add', exact: true }).click();

  await expect.poll(() => seenRequests.length).toBe(1);
  const reqUrl = new URL(seenRequests[0].url);
  expect(reqUrl.searchParams.get('dryRun')).toBe('true');
  expect(seenRequests[0].body.merge).toBe(true);
  expect(seenRequests[0].body.ifHead).toBe(preDeleteCommit);
  expect(seenRequests[0].body.entity).toBe(UNI + 'ada');
  expect(seenRequests[0].body.add).toEqual([
    {
      type: 'DataPropertyAssertion',
      property: UNI + 'name',
      source: UNI + 'ada',
      value: { '@value': 'Ada Lovelace', '@language': 'fr' },
    },
  ]);

  const conflictDialog = page.getByRole('dialog');
  await expect(conflictDialog).toBeVisible();
  await expect(conflictDialog).toContainText(
    `entity <${UNI}ada> was removed by a concurrent commit`,
  );
  await conflictDialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(conflictDialog).toBeHidden();

  await expect(frame.getByRole('form', { name: 'Add a property assertion' })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add annotation', exact: true })).toHaveCount(0);
  await expect(frame.getByRole('button', { name: 'Add', exact: true })).toHaveCount(0);
});

test('clearing a carried data-property language tag preserves the assertion slot alongside another draft after remote deletion', async ({
  page,
  request,
}) => {
  const branch = 'coedit-missing-carried-lang-clear';
  expect(
    (await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);

  await page.goto(
    `/ui/workbench/ontology?ds=uni&branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  const frame = page.locator('.frame[data-iri]');
  await expect(frame).toContainText('Logic 101');
  await expect(page.getByText('Following changes')).toBeVisible();

  // Submit and commit a tagged data property assertion; property and language tag carry forward.
  const assertForm = frame.getByRole('form', { name: 'Add a property assertion' });
  await assertForm.getByLabel('Property', { exact: true }).fill('name');
  await assertForm.getByLabel('Value', { exact: true }).fill('Ada');
  await assertForm.getByLabel('Language', { exact: true }).fill('en');
  await assertForm.getByRole('button', { name: 'Add', exact: true }).click();

  const commitDialog = page.getByRole('dialog');
  await expect(commitDialog.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  await commitDialog.getByRole('button', { name: 'Commit', exact: true }).click();
  await expect(commitDialog).toBeHidden();

  const beforeSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const preDeleteCommit: number = beforeSummary.commit;

  // Intentionally clear the carried language tag and also open an annotation draft.
  await assertForm.getByLabel('Language', { exact: true }).fill('');
  await frame.getByRole('button', { name: 'Add annotation', exact: true }).first().click();
  const annForm = frame.getByRole('form', { name: /^Annotation of / });
  await annForm.getByRole('combobox', { name: 'Property', exact: true }).fill('rdfs:comment');
  await annForm
    .getByRole('textbox', { name: 'Value', exact: true })
    .fill('Annotation alongside cleared language tag');

  const del = await request.delete(
    `/api/v1/datasets/uni/ontology/entity?branch=${branch}&iri=${encodeURIComponent(UNI + 'ada')}`,
  );
  expect(del.ok(), await del.text()).toBe(true);
  const afterSummary = await (
    await request.get(`/api/v1/datasets/uni/ontology?branch=${branch}`)
  ).json();
  const postDeleteCommit: number = afterSummary.commit;
  expect(postDeleteCommit).toBeGreaterThan(preDeleteCommit);

  const conflictBox = frame.locator('[data-coedit-conflict]');
  await expect(conflictBox).toContainText(
    'another editor removed this entity while you have an unsaved draft',
  );

  const seenRequests: {
    url: string;
    body: {
      merge?: boolean;
      ifHead?: number;
      entity?: string;
      add?: Array<{
        type?: string;
        property?: string;
        source?: string;
        value?: { '@value'?: string; '@language'?: string };
      }>;
    };
  }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    const url = route.request().url();
    const body = route.request().postDataJSON() as (typeof seenRequests)[number]['body'];
    seenRequests.push({ url, body });
    await route.fulfill({
      status: 409,
      contentType: 'application/json',
      json: {
        error: `concurrent edit conflict between commit ${preDeleteCommit} and commit ${postDeleteCommit}`,
        code: 'coedit-conflict',
        baseCommit: preDeleteCommit,
        headCommit: postDeleteCommit,
        conflicts: [
          {
            kind: 'entity-removed-remotely',
            message: `entity <${UNI}ada> was removed by a concurrent commit`,
          },
        ],
        remoteAdded: [],
        remoteRemoved: [],
        remoteTruncated: false,
      },
    });
  });

  await frame
    .getByRole('button', { name: `Keep my draft on commit ${postDeleteCommit}`, exact: true })
    .click();
  await expect(conflictBox).toHaveCount(0);

  // Both the cleared-language assertion slot and the annotation draft stay preserved.
  await expect(assertForm).toBeVisible();
  await expect(assertForm.getByLabel('Property', { exact: true })).toHaveValue('name');
  await expect(assertForm.getByLabel('Language', { exact: true })).toHaveValue('');
  await expect(annForm).toBeVisible();

  await assertForm.getByLabel('Value', { exact: true }).fill('Ada Byron');
  await assertForm.getByRole('button', { name: 'Add', exact: true }).click();

  await expect.poll(() => seenRequests.length).toBe(1);
  const reqUrl = new URL(seenRequests[0].url);
  expect(reqUrl.searchParams.get('dryRun')).toBe('true');
  expect(seenRequests[0].body.merge).toBe(true);
  expect(seenRequests[0].body.ifHead).toBe(preDeleteCommit);
  expect(seenRequests[0].body.entity).toBe(UNI + 'ada');
  expect(seenRequests[0].body.add).toEqual([
    {
      type: 'DataPropertyAssertion',
      property: UNI + 'name',
      source: UNI + 'ada',
      value: { '@value': 'Ada Byron' },
    },
  ]);

  const conflictDialog = page.getByRole('dialog');
  await expect(conflictDialog).toBeVisible();
  await conflictDialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(conflictDialog).toBeHidden();

  // Assertion slot was consumed; annotation draft remains previewable and fresh controls stay locked.
  await expect(frame.getByRole('form', { name: 'Add a property assertion' })).toHaveCount(0);
  await expect(frame.getByRole('heading', { name: 'Add an axiom', exact: true })).toHaveCount(0);
  await expect(annForm.getByRole('button', { name: 'Preview', exact: true })).toBeEnabled();
});
