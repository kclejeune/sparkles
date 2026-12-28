import test from 'node:test';
import assert from 'node:assert/strict';
import { adminResult, evidenceResult } from '../dist/admin/decode.js';

test('admin and evidence versions decode as bigint without rounding', () => {
  for (const decode of [adminResult, evidenceResult]) {
    const version = '9007199254740993';
    assert.deepEqual(decode({ version, ifVersion: '1', limit: '10', settings: { version } }), {
      version: 9007199254740993n,
      ifVersion: 1n,
      limit: 10,
      settings: { version },
    });
  }
});
