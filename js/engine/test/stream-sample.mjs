// Run outside node:test. The runner tracks async resources, including promises
// created for each row, and contributes its own GC pauses and external memory.
import assert from 'node:assert/strict';
import { monitorEventLoopDelay, performance } from 'node:perf_hooks';
import { Dataset, factory as f } from '../dist/index.js';

const streams = 8;
const duration = Number(process.env.SPARKLES_NODE_STREAM_MS ?? 200);
assert.ok(Number.isFinite(duration) && duration > 0);
const select = 'SELECT ?s ?o WHERE { ?s <urn:p> ?o }';
const quad = (i, text) => f.quad(f.namedNode('urn:s' + i), f.namedNode('urn:p'), f.literal(text));
const ds = Dataset.memory({ queryDefaults: { batchSize: 64, batchBytes: 16384 } });
try {
  const count = 1024;
  await ds.addAll(Array.from({ length: count }, (_, i) => quad(i, '😀'.repeat(32) + i)));
  const delay = monitorEventLoopDelay({ resolution: 1 });
  const baseline = process.memoryUsage().external;
  let peak = baseline,
    reads = 0;
  const measure = setInterval(() => {
    peak = Math.max(peak, process.memoryUsage().external);
  }, 2);
  const until = performance.now() + duration;
  delay.enable();
  try {
    await Promise.all(
      Array.from({ length: streams }, async () => {
        do {
          const rows = await ds.select(select, { execution: 'streaming' });
          let seen = 0;
          for await (const row of rows) {
            assert.equal(row.get('o').value, '😀'.repeat(32) + row.get('s').value.slice(5));
            seen++;
          }
          assert.equal(seen, count);
          reads++;
        } while (performance.now() < until);
      }),
    );
  } finally {
    clearInterval(measure);
    delay.disable();
  }
  const end = process.memoryUsage().external;
  process.stdout.write(
    JSON.stringify({
      streams,
      duration,
      reads,
      rows: reads * count,
      samples: delay.count,
      p99Ms: delay.percentile(99) / 1e6,
      maxMs: delay.max / 1e6,
      externalBaseline: baseline,
      externalPeak: Math.max(peak, end),
      externalEnd: end,
    }),
  );
} finally {
  await ds.close();
}
