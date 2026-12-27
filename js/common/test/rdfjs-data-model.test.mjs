// The RDF/JS Data Model suite that @rdfjs/data-model, the reference implementation,
// publishes for other factories, unchanged, on this package's factory.
import { describe, it } from 'node:test';
import runTests from '@rdfjs/data-model/test/index.js';
import { factory } from '../dist/index.js';

describe('@rdfjs/data-model suite', () => {
  runTests({ factory, mocha: { describe, it } });
});
