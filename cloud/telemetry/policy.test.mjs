import assert from 'node:assert/strict';
import test from 'node:test';
import { validateReport } from './policy.mjs';

const bytes = (...values) => Uint8Array.of(...values);

test('accepts only the 15 nonempty aggregate combinations for version 1', () => {
  for (let version = 0; version < 256; version += 1) {
    for (let underrun = 0; underrun < 256; underrun += 1) {
      for (let reset = 0; reset < 4; reset += 1) {
        const expected = version === 1 && underrun <= 3 && (underrun || reset)
          ? { underrunBucket: underrun, schedulerResetBucket: reset } : null;
        assert.deepEqual(validateReport(bytes(version, underrun, reset)), expected);
      }
    }
  }
  for (let reset = 4; reset < 256; reset += 1) {
    assert.equal(validateReport(bytes(1, 1, reset)), null);
  }
});

test('rejects non-bytes, truncated and appended data, media and identifier shapes', () => {
  const encode = text => new TextEncoder().encode(text);
  for (const invalid of [undefined, null, '101', [1, 0, 1], { 0: 1, 1: 0, 2: 1, length: 3 },
    bytes(), bytes(1), bytes(1, 0), bytes(1, 0, 1, 255), bytes(73, 68, 51), // ID3 signature
    bytes(255, 216, 255), // JPEG signature prefix
    encode('RIFFsyntheticWAVE'), encode('synthetic-device'), encode('https://synthetic.invalid/image'),
    encode('{"underrunBucket":1,"source":"fixture"}'), new Uint8Array(1024)]) {
    assert.equal(validateReport(invalid), null);
  }
});

test('rejects spoofed objects and byte views with an overridden length', () => {
  const fake = { __proto__: Uint8Array.prototype, 0: 1, 1: 0, 2: 1, byteLength: 3 };
  const extended = bytes(1, 0, 1, 255);
  Object.defineProperty(extended, 'byteLength', { value: 3 });
  assert.equal(validateReport(fake), null);
  assert.equal(validateReport(extended), null);
  assert.equal(validateReport(Uint16Array.of(1, 0, 1)), null);
});

test('decodes a bounded byte view without retaining its backing data', () => {
  const backing = bytes(255, 1, 3, 2, 255);
  const result = validateReport(backing.subarray(1, 4));
  backing.fill(0);
  assert.deepEqual(result, { underrunBucket: 3, schedulerResetBucket: 2 });
});
