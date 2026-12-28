import { expect, test, type Page } from '@playwright/test';
import { emit, holdStreams, snapshot } from './coedit-stream';

const uni = 'http://example.org/uni#';
const badges = '[data-coedit-presence]';

async function openRoom(page: Page) {
  let name = 'sam';
  let displayName = 'Sam';
  const joins: string[] = [];
  const leaves: string[] = [];
  const release = Promise.withResolvers<void>();
  await page.clock.install();
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name, displayName },
        method: 'session',
        csrfToken: name,
        server: [],
        datasets: { uni: 'read' },
        canMintTokens: false,
        logout: true,
      },
    }),
  );
  await page.route('**/coedit/presence*', async (route) => {
    const req = route.request();
    if (req.method() === 'DELETE') {
      leaves.push(new URL(req.url()).searchParams.get('sessionId')!);
      return route.fulfill({ status: 204 });
    }
    const id: string = req.postDataJSON().sessionId;
    joins.push(id);
    if (id !== joins[0]) await release.promise;
    const peer = id === joins[0] ? 'Original peer' : 'Heartbeat peer';
    return route.fulfill({
      json: { editors: [{ sessionId: 'other', displayName: peer, mode: 'viewing' }] },
    });
  });

  await holdStreams(page);
  await page.route('**/coedit/stream*', (route) => route.fulfill(snapshot));

  await page.goto('/ui/workbench/ontology?ds=uni&iri=' + encodeURIComponent(uni + 'Professor'));
  await expect(page.locator('.frame[data-iri]')).toContainText('Employee');
  await expect(page.locator(badges)).toContainText('Original peer');
  async function refresh(user: string, label: string) {
    name = user;
    displayName = label;
    await page.evaluate(async (path) => {
      const { auth } = await import(/* @vite-ignore */ path);
      await auth.load();
    }, '/ui/src/lib/auth.svelte.ts');
    await expect(page.getByRole('button', { name: 'Account: ' + label })).toBeVisible();
  }
  async function sendPeer(id: string, displayName: string) {
    await emit(page, id, 'presence', {
      action: 'snapshot',
      editors: [{ sessionId: 'other', displayName, mode: 'editing' }],
    });
  }
  return { joins, leaves, release: release.resolve, refresh, sendPeer };
}

for (const transition of ['caller', 'entity']) {
  test(`co-edit badges follow the new ${transition} before its first reply`, async ({ page }) => {
    const room = await openRoom(page);
    const peers = page.locator(badges);
    // Record even a transient mismatch while the replacement requests are held.
    const leaked = await page.evaluateHandle(() => {
      const seen: string[] = [];
      new MutationObserver(() => {
        const changed =
          document.querySelector('[aria-label="Account: Alex"]') ||
          document.querySelector('.entity-head .iri')?.textContent?.endsWith('#Employee');
        const text = document.querySelector('[data-coedit-presence]')?.textContent;
        if (changed && text?.includes('Original peer')) seen.push(text);
      }).observe(document.body, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
      return seen;
    });
    try {
      if (transition === 'caller') await room.refresh('alex', 'Alex');
      else {
        const frame = page.locator('.frame[data-iri]');
        await frame.getByRole('button', { name: 'Employee', exact: true }).click();
        await expect(frame).toHaveAttribute('data-iri', uni + 'Employee');
      }
      await expect.poll(() => room.leaves).toEqual([room.joins[0]]);
      await expect.poll(() => room.joins.length).toBe(2);
      expect(room.joins[1]).not.toBe(room.joins[0]);
      expect(await leaked.jsonValue()).toEqual([]);
      await expect(peers).toHaveCount(0);
      await room.sendPeer(room.joins[1], 'Current peer');
      await expect(peers).toContainText('Current peer');
      await room.sendPeer(room.joins[0], 'Obsolete event');
      await page.clock.runFor(100);
      await expect(peers).toContainText('Current peer');
      await expect(peers).not.toContainText('Obsolete event');
      room.release();
      await expect(peers).toContainText('Heartbeat peer');
    } finally {
      room.release();
    }
  });
}

test('a same-session refresh keeps the badge and the next heartbeat in the same room', async ({
  page,
}) => {
  const room = await openRoom(page);
  try {
    await room.refresh('sam', 'Sam Reader');
    await expect(page.locator(badges)).toContainText('Original peer');
    expect(room.joins).toHaveLength(1);
    await room.sendPeer(room.joins[0], 'Updated peer');
    await expect(page.locator(badges)).toContainText('Updated peer');
    await page.clock.runFor(21_000);
    await expect.poll(() => room.joins).toEqual([room.joins[0], room.joins[0]]);
    await expect(page.locator(badges)).toContainText('Original peer');
    expect(room.leaves).toEqual([]);
  } finally {
    room.release();
  }
});
