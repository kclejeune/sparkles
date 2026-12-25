import { createHash } from 'node:crypto';
import { expect, it } from 'vitest';
import { sha256 } from './sha256';

it('agrees with the platform at every padding length and beyond ASCII', () => {
  const texts = Array.from({ length: 200 }, (_, n) => 'a'.repeat(n));
  for (const t of [...texts, 'SELECT ("é→😀" AS ?x) {}'.repeat(400)])
    expect(sha256(t)).toBe(createHash('sha256').update(t, 'utf8').digest('hex'));
});
