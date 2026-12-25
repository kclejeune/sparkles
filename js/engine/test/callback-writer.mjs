import { parentPort, workerData } from 'node:worker_threads';
import { BusyError, Dataset } from '../dist/index.js';
// Writes once for each `write` message. `workerData.done` tells a main thread that is
// blocked in a callback that the write has ended.
const ds = await Dataset.open(workerData.path);
const done = new Int32Array(workerData.done);
parentPort.on('message', async (message) => {
  if (message === 'close') {
    await ds.close();
    parentPort.close();
    return;
  }
  const write = ds.update('INSERT DATA { <urn:worker> <urn:p> 1 }').then(
    () => 'written',
    (error) => (error instanceof BusyError ? 'busy' : String(error)),
  );
  // The write has reached the queue of the writer permit by then.
  setTimeout(() => parentPort.postMessage({ queued: true }), 150);
  const outcome = await write;
  Atomics.store(done, 0, 1);
  Atomics.notify(done, 0);
  parentPort.postMessage({ outcome });
});
parentPort.postMessage({ ready: true });
