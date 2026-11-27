// Run with `node --test web/transport.split.test.mjs`.
import test from 'node:test';
import assert from 'node:assert/strict';
import { splitDatagram } from './transport.js';

test('gap_280 splitDatagram keeps small packets whole and splits large ones to the datagram limit', () => {
  const small = new Uint8Array([1, 2, 3]);
  assert.deepEqual(splitDatagram(small, 1, 1150), [small]);

  const big = Uint8Array.from({ length: 1400 }, (_, i) => (i * 7) & 0xff);
  const pieces = splitDatagram(big, 42, 1150);
  assert.equal(pieces.length, 2);
  let rebuilt = [];
  pieces.forEach((p, i) => {
    assert.ok(p.byteLength <= 1150);
    assert.deepEqual([...p.subarray(0, 4)], [0xfe, 0xff, 0xff, 0xff]);
    assert.equal(new DataView(p.buffer).getInt32(4, true), 42);
    assert.equal(p[8], (i << 4) | 2);
    rebuilt = rebuilt.concat([...p.subarray(9)]);
  });
  assert.deepEqual(rebuilt, [...big]);

  assert.equal(splitDatagram(new Uint8Array(20000), 1, 1150), null);
  assert.equal(splitDatagram(big, 1, 9), null);
  // Unknown limit: sent as is.
  assert.deepEqual(splitDatagram(big, 1, undefined), [big]);
});
