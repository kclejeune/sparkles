// Selectors in the addresses that the UI makes: a page that names a past state or a branch,
// asked for as a reload or a shared link does, and the classifier at the commit on screen,
// which the Classify buttons send.

import { expect, open } from './fixtures';

const DS = 'addresses-e2e';
const NS = 'http://example.org/addresses#';

for (const query of ['at=', 'at=commit%3A1', 'branch=draft', 'branch=draft&at=commit%3A1'])
  open(`the server answers a page address with ${query}`, async ({ request }) => {
    const page = '/ui/query?ds=addresses';
    const plain = await request.get(page);
    expect(plain.status()).toBe(200);
    const r = await request.get(`${page}&${query}`);
    expect(r.status(), await r.text()).toBe(200);
    expect(r.headers()['content-type']).toContain('text/html');
    expect(await r.text()).toBe(await plain.text());
  });

open('the classifier answers at the commit that a request names', async ({ request }) => {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: DS, dbType: 'persistent' },
  });
  expect(r.ok(), await r.text()).toBe(true);
  const load = async (name: string) => {
    const loaded = await request.post(`/${DS}/data`, {
      headers: { 'Content-Type': 'text/turtle' },
      data: `<${NS}${name}> a <http://www.w3.org/2002/07/owl#Class> .`,
    });
    expect(loaded.ok(), await loaded.text()).toBe(true);
    return Number(loaded.headers()['sparkles-commit']);
  };
  const first = await load('First');
  const second = await load('Second');
  expect(second).toBeGreaterThan(first);

  const classify = `/api/v1/datasets/${DS}/ontology/classify`;
  const classes = async (query: string) => {
    const answer = await request.post(`${classify}${query}`, {
      data: { nodes: true },
    });
    expect(answer.status(), await answer.text()).toBe(200);
    const body: { commit: number; nodes: { classes: string[] }[] } = await answer.json();
    return {
      commit: body.commit,
      classes: body.nodes.flatMap((n) => n.classes),
    };
  };
  const past = await classes(`?at=commit%3A${first}`);
  expect(past.commit).toBe(first);
  expect(past.classes).toContain(`${NS}First`);
  expect(past.classes).not.toContain(`${NS}Second`);
  const head = await classes('');
  expect(head.commit).toBe(second);
  expect(head.classes).toContain(`${NS}Second`);

  // a taxonomy is written to the head only
  const write = await request.post(`${classify}?at=commit%3A${first}`, {
    data: { target: 'urn:addresses:taxonomy' },
  });
  expect(write.status(), await write.text()).toBe(400);
  expect((await write.json()).code).toBe('at-on-write');
});
