import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import ReadReceiptBadge from './components/ReadReceiptBadge.svelte';
import { readScope, type AnswerIdentity } from './read-receipt';

const receipt = {
  version: 1,
  dataset: 'uni',
  branch: 'main',
  commit: 42,
  evidenceSource: 'materialized',
  effectiveReasoning: { profile: 'rdfs', freshness: 'fresh' },
  completionStatus: 'complete',
  caps: { rows: 10 },
};
const body = (
  value: unknown,
  props: { head?: number; open?: boolean; answer?: AnswerIdentity } = {},
) => render(ReadReceiptBadge, { props: { value, scope: readScope('uni'), ...props } }).body;

describe('ReadReceiptBadge', () => {
  it('names the state of the read', () => {
    expect(body(receipt)).toContain('aria-label="Read receipt: Complete"');
    expect(body(receipt, { head: 43 })).toContain('data-state="stale"');
    expect(body({ ...receipt, completionStatus: 'truncated' })).toContain(
      'data-state="incomplete"',
    );
  });

  it('lists the receipt when it is open', () => {
    expect(body(receipt)).not.toContain('<dl');
    const open = body(receipt, { open: true });
    expect(open).toContain('Asserted facts and stored inferences');
    expect(open).toContain('Download receipt');
    expect(open).toContain('effectiveReasoning');
  });

  it('shows the reason for a receipt that it cannot use', () => {
    const later = body({ version: 2 }, { open: true });
    expect(later).toContain('data-state="unsupported"');
    expect(later).toContain('version 2');
    expect(later).not.toContain('<dl');
    expect(body({ ...receipt, dataset: 'other' })).toContain('data-state="unavailable"');
    const mismatched = body(receipt, { open: true, answer: { commit: 43 } });
    expect(mismatched).toContain('data-state="unavailable"');
    expect(mismatched).toContain('read at commit 43');
    expect(mismatched).not.toContain('<dl');
  });
});
