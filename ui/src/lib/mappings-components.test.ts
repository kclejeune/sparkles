import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import MappingHistory from './components/MappingHistory.svelte';
import MappingRunPanel from './components/MappingRunPanel.svelte';
import { MappingRunState } from './mapping-run.svelte';
import type { StoredMapping } from './mappings';
import { navItems, navLink } from './shell';

const mapping = {
  name: 'people',
  kind: 'rml',
  version: { version: 2, created: '2026-01-01T00:00:00Z', digest: '' },
  summary: {
    kind: 'rml',
    triplesMaps: 1,
    files: ['people.csv'],
    connections: [],
    graphs: [],
    warnings: [],
  },
} as StoredMapping;

const panel = (run: MappingRunState, over: object = {}) =>
  render(MappingRunPanel, { props: { run, branch: 'dev', allowed: true, ...over } }).body;

describe('MappingRunPanel', () => {
  it('asks for the files and holds the run back until it was previewed', () => {
    const run = new MappingRunState();
    run.open('org@dev', mapping);
    const body = panel(run, { unsaved: true });
    expect(body).toContain('Run on dev');
    expect(body).toContain('File for people.csv');
    expect(body).toContain('Choose the file for people.csv.');
    expect(body).toMatch(/title="Preview the run first"/);
    expect(body).toContain('leaves out the unsaved edits');
  });

  it('shows the preview and its first changes', async () => {
    const run = new MappingRunState({
      preview: (async () => ({
        preview: {
          dryRun: true,
          wouldCommit: true,
          outcome: 'commit',
          head: 1,
          commit: { inserted: 2, deleted: 0 },
          changes: {
            total: 2,
            limit: 1,
            truncated: true,
            quads: [
              { op: '+', subject: '<urn:a>', predicate: '<urn:p>', object: '"x"', graph: null },
            ],
          },
        },
        revision: { datasetId: 'd', branchId: 'd', commit: 1 },
      })) as never,
    });
    run.open('org', mapping);
    run.setFile('people.csv', new File([''], 'people.csv'));
    await run.dryRun();
    const body = panel(run);
    expect(body).toContain('The run would add 2 quads and remove 0 quads.');
    expect(body.replace(/\s+/g, ' ')).toContain('first 1 of 2 changes');
    expect(body).not.toContain('Preview the run first');
    expect(body).not.toContain('run-unverified');
  });

  it('says why a preview without a confirmed head cannot run', async () => {
    const run = new MappingRunState({
      preview: (async () => ({
        preview: { dryRun: true, wouldCommit: true, outcome: 'commit', head: 1 },
        revision: null,
      })) as never,
    });
    run.open('org@dev', mapping);
    run.setFile('people.csv', new File([''], 'people.csv'));
    await run.dryRun();
    const body = panel(run).replace(/\s+/g, ' ');
    expect(body).toContain('did not confirm which commit of dev it previewed');
    expect(body).toMatch(/disabled(="")? title="The previewed commit is not confirmed"/);
  });

  it('offers no run to a caller who may not write', () => {
    const run = new MappingRunState();
    run.open('org', mapping);
    const body = panel(run, { allowed: false });
    expect(body).toContain('needs write access to dev');
    expect(body).not.toContain('Run and commit');
  });
});

describe('MappingHistory', () => {
  const props = {
    lastRun: {
      time: '2026-01-01T00:00:00Z',
      version: 2,
      mode: 'replace' as const,
      commit: 9,
      quads: 3,
      rows: 2,
      warnings: ['row 2 has no id'],
    },
    history: {
      runs: [
        {
          version: 1,
          note: 'May',
          commit: { seq: 8, inserted: 3, deleted: 0, timestamp: '2026-01-01T00:00:00Z' } as never,
        },
      ],
      scanned: 200,
      before: 4,
      loading: false,
      error: null,
    },
    versions: [
      { version: 2, created: '', digest: '' },
      { version: 1, created: '', digest: '', message: 'first' },
    ],
    current: 2,
    branch: 'main',
    onmore: () => {},
  };

  it('shows the last run with its warnings and the runs in the commits', () => {
    const { body } = render(MappingHistory, { props: { ...props, onrestore: () => {} } });
    const text = body.replace(/\s+/g, ' ');
    expect(text).toContain('version 2 in replace mode');
    expect(text).toContain('It made commit 9.');
    expect(text).toContain('row 2 has no id');
    expect(text).toContain('+3 −0');
    expect(text).toContain('newest 200 commits of main');
    expect(text).toContain('Scan older commits');
    expect(text).toContain('Open version 1 in the editor');
    expect(text).not.toContain('Open version 2 in the editor');
  });

  it('says when nothing ran, and restores nothing for a reader', () => {
    const history = { ...props.history, runs: [], before: null };
    const { body } = render(MappingHistory, { props: { ...props, lastRun: undefined, history } });
    expect(body).toContain('This mapping has not run.');
    expect(body).toContain('No run of this mapping is');
    expect(body).not.toContain('in the editor');
    expect(body).not.toContain('Scan older commits');
  });
});

it('links the page from the Workbench with the dataset and the branch', () => {
  const bench = navItems({ workbench: true }).find((i) => i.label === 'Workbench');
  expect(bench?.children?.map((c) => c.href)).toContain('/workbench/mappings');
  const scope = new URLSearchParams({ ds: 'org', branch: 'dev' });
  expect(navLink('/ui', '/workbench/mappings', 'org', scope)).toBe(
    '/ui/workbench/mappings?ds=org&branch=dev',
  );
});
