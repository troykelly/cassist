// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

import test from 'node:test';
import assert from 'node:assert/strict';
import { parseRequest, parseRoute, parsePage } from './protocol.mjs';
import { openLookup } from './gate.mjs';
import { deflateSync } from 'node:zlib';
import { signature, join, chunk, header, png, maxRaster, largeBody } from './png-fixtures.mjs';

const encode = s => new TextEncoder().encode(s);
const wire = obj => encode(JSON.stringify(obj));
const ref = (kind, n = 1) => `${kind}_${n.toString(16).padStart(32, '0')}`;
const library = ref('library'), item = ref('item'), art = ref('art');
const list = { v: 1, op: 'list', library, item: null, cursor: null };
const search = { v: 1, op: 'search', library, query: 'Synthetic', cursor: null };
const detail = { v: 1, op: 'detail', library, item };
const thumbnail = { v: 1, op: 'thumbnail', library, item, art };
const row = { item, kind: 'book', title: 'Test', subtitle: null, art };
const page = { v: 1, rows: [row], next: null };
const now = 1_000_000;
const generations = ['environment', 'tenant', 'viewer', 'device', 'session', 'engine',
  'registration', 'connection', 'membership', 'entitlement', 'account', 'library',
  'role', 'permission', 'rights', 'revision', 'key'];
const flags = ['authenticated', 'deviceApproved', 'registered', 'connected', 'paid',
  'member', 'canBrowse', 'enabled', 'visible', 'cleared', 'withinQuota', 'canViewImage'];
const live = {
  ...Object.fromEntries(generations.map(k => [k, ref(k)])),
  ...Object.fromEntries(flags.map(k => [k, true])),
  validUntil: now + 60_000, operation: 'thumbnail', item, art, cursor: null, query: null,
};
const indexKey = await crypto.subtle.generateKey({ name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign']);
const lookup = (state = live, request = thumbnail) => openLookup(wire(request), state, indexKey, now);
const descriptorKey = await crypto.subtle.generateKey({ name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign', 'verify']);
const body = png();
const sha = async bytes => Buffer.from(await crypto.subtle.digest('SHA-256', bytes)).toString('hex');
const digest = await sha(body);
const read = (snapshot = live, when = now) => () => ({ snapshot, when });
const decide = () => true;
const reply = ({ v, nonce, connection, index, phase, expiresAt }, change = {}) =>
  wire({ v, nonce, connection, index, phase, digest, expiresAt, allowed: true, ...change });

test('closed canonical read-only requests, no playback or relay', () => {
  for (const request of [list, search, detail, thumbnail, { ...list, item, cursor: ref('cursor') }]) {
    assert.deepEqual(parseRequest(wire(request)), request);
    const paths = ['/remote/1/asset', '/remote/1/browse'];
    const [right, wrong] = request === thumbnail ? paths : paths.reverse();
    assert.deepEqual(parseRoute('POST', right, wire(request)), request);
    assert.equal(parseRoute('POST', wrong, wire(request)), null);
    assert.equal(parseRoute('POST', right + '?url=x', wire(request)), null);
    assert.equal(parseRoute('GET', right, wire(request)), null);
    for (const extra of [{ v: 2 }, { range: '0-' }, { url: 'https://example.invalid' },
      { library: item }, { token: 'fake' }, { op: 'preview' }, { op: 'play' }, { op: 'get-source' }]) {
      assert.equal(parseRequest(wire({ ...request, ...extra })), null);
    }
  }
  const raw = JSON.stringify(list);
  for (const invalid of [encode(raw.replace('"v":1', '"v":1,"v":1')), encode(' ' + raw),
    encode('\uFEFF' + raw), encode(raw.replace('list', 'li\\u0073t')), new Uint8Array(4097),
    new Uint8Array([0xff]), wire({ ...search, query: '\ud800' }), wire({ ...search, query: 'x'.repeat(129) }),
    wire({ ...list, cursor: 1 }), wire({ ...thumbnail, art: null }), wire({ ...detail, item: null })]) {
    assert.equal(parseRequest(invalid), null);
  }
});

test('bounded typed page excludes unknown fields, markup, links and wrong selections', () => {
  assert.deepEqual(parsePage(wire(page), detail), page);
  const rows = Array.from({ length: 32 }, (_, i) => ({ ...row, item: ref('item', i) }));
  const full = { ...page, rows, next: ref('cursor') };
  assert.deepEqual(parsePage(wire(full), search), full);
  assert.equal(parsePage(wire(full), { ...search, cursor: full.next }), null);
  assert.equal(parsePage(wire(page), thumbnail), null);
  assert.equal(parsePage(wire(page), { ...detail, item: ref('item', 2) }), null);
  for (const bad of [[row, row], [...rows, { ...row, item: ref('item', 32) }],
    [{ ...row, title: '<img>' }], [{ ...row, title: 'https://example.invalid' }],
    [{ ...row, path: '/private' }], [{ ...row, kind: 'stream' }], [{ ...row, art: item }]]) {
    assert.equal(parsePage(wire({ ...page, rows: bad }), list), null);
  }
  assert.equal(parsePage(new Uint8Array(65537), list), null);
});

test('HMAC index separates scopes, operations, search terms and revisions', async () => {
  const { index } = await lookup();
  assert.match(index, /^[0-9a-f]{64}$/);
  assert.equal((await lookup()).index, index);
  for (const k of generations.filter(k => k !== 'library')) {
    assert.notEqual((await lookup({ ...live, [k]: ref(k, 2) })).index, index);
  }
  const read = { ...live, operation: 'search', item: null, art: null, query: search.query, canViewImage: false };
  const a = await lookup(read, search);
  const other = { ...search, query: 'other' };
  assert.equal(await lookup(read, other), null);
  assert.notEqual(a.index, (await lookup({ ...read, query: other.query }, other)).index);
  assert.notEqual(a.index, index);
});

async function cold() {
  return (await lookup()).start(null, live, now, descriptorKey);
}

async function publish() {
  const gate = await cold();
  let record;
  assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), body, decide));
  assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), undefined,
    (_phase, _bytes, _state, descriptor) => { record = descriptor; return true; }));
  return record;
}

async function warm() {
  return (await lookup()).start(await publish(), live, now, descriptorKey);
}

test('cold publish and hit decryption both require ordered, fresh single-use confirmations', async () => {
  for (const hit of [true, false]) {
    const lookupState = await lookup();
    const gate = await lookupState.start(hit ? await publish() : null, live, now, descriptorKey);
    assert.equal(await lookupState.start(null, live, now, descriptorKey), null);
    const nonces = new Set();
    for (const phase of hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release']) {
      const c = gate.challenge(live, now);
      assert.equal(c.phase, phase);
      assert.equal(c.digest, phase === 'fill' ? null : digest);
      assert.ok(!nonces.has(c.nonce));
      nonces.add(c.nonce);
      assert.ok(Object.isFrozen(c.scope) && Object.isFrozen(c.request));
      const input = phase === 'fill' || (hit && phase === 'release') ? body : undefined;
      let calls = 0;
      assert.equal(await gate.accept(reply(c), live.connection, read(), input, (step, bytes, state, descriptor) => {
        calls++;
        assert.equal(step, phase);
        assert.equal(state, live);
        assert.notEqual(bytes, body);
        assert.deepEqual(bytes, phase === 'publish' || phase === 'release' ? body : null);
        if (phase === 'publish') {
          assert.equal(descriptor.digest, digest);
          bytes.fill(0); // must not mutate the retained cold release copy
        }
        return true;
      }), true);
      assert.equal(calls, 1);
    }
    assert.equal(gate.challenge(live, now), null);
  }
});

test('deny missing authority, revoked flags, mismatched resources and regranted generations', async () => {
  for (const k of flags) {
    assert.equal(await lookup({ ...live, [k]: undefined }), null);
    assert.equal(await lookup({ ...live, [k]: false }), null);
  }
  for (const change of [{ operation: 'list' }, { item: null }, { art: ref('art', 3) },
    { library: ref('library', 2) }, { cursor: 1 }, { validUntil: now }]) {
    assert.equal(await lookup({ ...live, ...change }), null);
  }
  for (const k of [...flags, ...generations]) {
    const gate = await cold();
    const c = gate.challenge(live, now);
    const stale = { ...live, [k]: flags.includes(k) ? false : ref(k, 2) };
    assert.equal(await gate.accept(reply(c), live.connection, read(stale), body, decide), false);
    assert.equal(gate.challenge(live, now), null);
  }
});

test('reject stale, corrupt and foreign descriptors without converting to misses', async () => {
  for (const change of [{ createdAt: now + 1 }, { expiresAt: now }, { expiresAt: now + 900_001 },
    { digest: 'invalid' }, { digest: '0'.repeat(64) }, { tag: 'f'.repeat(64) }, { tag: undefined },
    { expiresAt: now + 20 }, { index: '0'.repeat(64) }]) {
    const l = await lookup();
    assert.equal(await l.start({ ...await publish(), ...change }, live, now, descriptorKey), null);
    assert.equal(await l.start(null, live, now, descriptorKey), null);
  }
  assert.equal(await (await lookup()).start(null, live, now, indexKey), null);
  assert.equal(await (await lookup()).start(await publish(), live, now), null);
});

test('reject reply substitution, wrong channel, timeout, clock rollback and replay', async () => {
  for (const [change, channel = live.connection, at = now, checked] of [
    [{ nonce: ref('nonce') }], [{ phase: 'fill' }], [{ allowed: false }], [{ extra: 1 }],
    [{ index: 'x' }], [{ connection: 'x' }], [{ expiresAt: now }], [{ v: 2 }],
    [{ digest: '0'.repeat(64) }], [{}, 'wrong'], [{}, undefined, now + 5000],
    [{}, undefined, now - 1], [{}, undefined, now, '0'.repeat(64)],
  ]) {
    const gate = await warm();
    const c = gate.challenge(live, now);
    assert.equal(await gate.accept(reply(c, change), channel, read(live, at), checked, decide), false);
    assert.equal(await gate.accept(reply(c), live.connection, read(), undefined, decide), false);
  }
  const gate = await cold();
  const first = reply(gate.challenge(live, now));
  assert.ok(await gate.accept(first, live.connection, read(), body, decide));
  gate.challenge(live, now);
  assert.equal(await gate.accept(first, live.connection, read(), undefined, decide), false);
});

test('release fails closed after valid warm proof on disconnect, expiry or generation change', async () => {
  for (const [state, when] of [[null, now], [{ ...live, rights: ref('rights', 9) }, now],
    [{ ...live, paid: false }, now], [live, now + 5000]]) {
    const gate = await warm();
    assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), undefined, decide));
    const c = gate.challenge(live, now);
    assert.equal(await gate.accept(reply(c), live.connection, read(state, when), body, decide), false);
  }
});

test('neither fill nor decrypted release can substitute a digest for bounded body bytes', async () => {
  const detached = new Uint8Array(body);
  detached.buffer.transfer();
  for (const hit of [false, true]) {
    for (const input of [undefined, digest, detached, new Uint8Array(), new Uint8Array(65537),
      new Uint8Array(new SharedArrayBuffer(4)), Uint8Array.of(1, 2, 3, 5)]) {
      const gate = hit ? await warm() : await cold();
      if (hit) assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), undefined, decide));
      let calls = 0;
      assert.equal(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), input,
        () => { calls++; return true; }), false);
      assert.equal(calls, 0);
      assert.equal(gate.challenge(live, now), null);
    }
  }
});

test('reject body mutation or revocation across hashing, consume exceptions and concurrent challenges', async () => {
  for (const race of ['mutate', 'revoke', 'throw', 'overlap']) {
    const gate = await cold();
    const bytes = new Uint8Array(body);
    let snapshot = live;
    let calls = 0;
    const result = gate.accept(reply(gate.challenge(live, now)), live.connection,
      () => ({ snapshot, when: now }), bytes, () => { calls++; throw new Error('synthetic'); });
    if (race === 'mutate') bytes.fill(0);
    if (race === 'revoke') snapshot = { ...live, validUntil: now };
    if (race === 'overlap') assert.equal(gate.challenge(live, now), null);
    assert.equal(await result, false);
    assert.equal(calls, race === 'throw' ? 1 : 0);
    assert.equal(gate.challenge(live, now), null);
  }
});

test('catalogue fill requires a valid page even when an invalid body has a matching hash', async () => {
  const state = { ...live, operation: 'detail', art: null };
  for (const payload of [body, wire(page), wire({ ...page, next: ref('cursor') })]) {
    const gate = await (await lookup(state, detail)).start(null, state, now, descriptorKey);
    const proof = reply(gate.challenge(state, now), { digest: await sha(payload) });
    assert.equal(await gate.accept(proof, state.connection, read(state), payload, decide),
      parsePage(payload, detail) !== null);
  }
});

test('only exact validated request identities or canonical bytes reach lookup', async () => {
  const input = wire(thumbnail);
  const parsed = parseRoute('POST', '/remote/1/asset', input);
  input.fill(0);
  assert.equal((await openLookup(parsed, live, indexKey, now)).index, (await lookup()).index);
  for (const invalid of [input, thumbnail, Object.freeze({ ...parsed }), Object.create(parsed),
    new Proxy(parsed, {}), { ...parsed, extra: true }, null, wire({ ...parsed, extra: true })]) {
    assert.equal(await openLookup(invalid, live, indexKey, now), null);
  }
});

test('one canonical request parse and one body validation per route, all live proofs retained', async t => {
  const input = wire(list), original = wire(page), sum = await sha(original);
  const state = { ...live, operation: 'list', item: null, art: null };
  const parse = t.mock.method(JSON, 'parse');
  const hash = t.mock.method(crypto.subtle, 'digest');
  let record = null;
  for (const hit of [false, true]) {
    parse.mock.resetCalls();
    hash.mock.resetCalls();
    const request = parseRoute('POST', '/remote/1/browse', input);
    const lookup = await openLookup(request, state, indexKey, now);
    const gate = await lookup.start(record, state, now, descriptorKey);
    const payload = original.slice();
    const steps = hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release'];
    let reads = 0;
    for (const phase of steps) {
      const proof = reply(gate.challenge(state, now), { digest: sum });
      const incoming = phase === 'fill' || (hit && phase === 'release');
      assert.ok(await gate.accept(proof, state.connection, () => { reads++; return read(state)(); },
        incoming ? payload : undefined, (step, bytes, snapshot, descriptor) => {
          assert.equal(step, phase);
          if (step === 'publish') {
            record = descriptor;
            assert.deepEqual(bytes, original);
            bytes.fill(0);
          }
          if (step === 'release') assert.deepEqual(bytes, original);
          return true;
        }));
      if (phase === 'fill') payload.fill(0);
    }
    assert.equal(reads, steps.length);
    assert.ok(record);
    const texts = parse.mock.calls.map(call => call.arguments[0]);
    assert.equal(texts.length, steps.length + 2);
    for (const bytes of [input, original]) {
      assert.deepEqual(texts.filter(text => text === new TextDecoder().decode(bytes)).map(s => encode(s).length), [bytes.length]);
    }
    assert.deepEqual(hash.mock.calls.map(c => [c.arguments[0], c.arguments[1].byteLength]), [['SHA-256', original.length]]);
  }
});

test('retained cold bytes cannot override a new denial, digest mismatch or stale authority', async () => {
  for (const phase of ['publish', 'release']) {
    for (const reason of ['digest', 'denied', 'stale', 'extraBody']) {
      const gate = await cold();
      assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), body, decide));
      if (phase === 'release') assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), undefined, decide));
      const change = reason === 'digest' ? { digest: '0'.repeat(64) } : reason === 'denied' ? { allowed: false } : {};
      const state = reason === 'stale' ? { ...live, revision: ref('revision', 2) } : live;
      let calls = 0;
      assert.equal(await gate.accept(reply(gate.challenge(live, now), change), live.connection, read(state),
        reason === 'extraBody' ? body : undefined, () => { calls++; return true; }), false);
      assert.equal(calls, 0);
      assert.equal(gate.challenge(live, now), null);
    }
  }
});

async function fillImage(bytes, expected) {
  const gate = await cold();
  const proof = reply(gate.challenge(live, now), { digest: await sha(bytes) });
  let calls = 0;
  assert.equal(await gate.accept(proof, live.connection, read(), bytes, () => { calls++; return true; }), expected);
  assert.equal(calls, Number(expected));
  if (!expected) assert.equal(gate.challenge(live, now), null);
}

test('PNG framing, CRC, dimensions, split IDAT and static RGB/RGBA policy', async () => {
  const h = chunk('IHDR', header()), end = chunk('IEND');
  const compressed = deflateSync(Uint8Array.of(4, 1, 2, 3));
  const data = chunk('IDAT', compressed);
  for (const bytes of [body, maxRaster(), largeBody(), join(signature, h,
    ...Array.from(compressed, b => chunk('IDAT', Uint8Array.of(b))), end)]) await fillImage(bytes, true);
  for (const idx of [0, 29, body.length - 13, body.length - 1]) {
    const bytes = body.slice();
    bytes[idx] ^= 1;
    await fillImage(bytes, false);
  }
  const oversized = body.slice();
  oversized.fill(255, 33, 37);
  for (const bad of [oversized, body.slice(0, -1), join(body, end), join(signature, data, h, end),
    join(signature, h, h, data, end), join(signature, h, end), join(signature, h, data, chunk('IEND', Uint8Array.of(0))),
    ...['PLTE', 'tEXt', 'acTL', 'abcd'].map(type => join(signature, h, data, chunk(type), end)),
    ...[header(0), header(1, 0), header(257), header(1, 257), header(1, 1, 3), header().slice(0, 12)].map(x => png(x))]) {
    await fillImage(bad, false);
  }
  for (const offset of [8, 10, 11, 12]) {
    const ihdr = header();
    ihdr[offset] = 1;
    await fillImage(png(ihdr), false);
  }
});

test('reject deflate errors even with valid CRC and matching proof digest', async () => {
  const valid = deflateSync(new Uint8Array(4));
  const corrupt = new Uint8Array(valid);
  corrupt[corrupt.length - 1] ^= 1;
  for (const stream of [valid.slice(0, -1), corrupt, join(valid, valid), join(valid, Uint8Array.of(0)),
    deflateSync(new Uint8Array(3)), deflateSync(new Uint8Array(5)), deflateSync(new Uint8Array(2 ** 20)),
    deflateSync(Uint8Array.of(5, 1, 2, 3))]) await fillImage(png(header(), stream), false);
  const later = new Uint8Array(256 * 1025);
  later[255 * 1025] = 5;
  await fillImage(png(header(256, 256, 6), deflateSync(later)), false);
});

test('one inflate per private fill or decrypted hit, none on bad digest; cancel while reading', async t => {
  const pipe = t.mock.method(ReadableStream.prototype, 'pipeThrough');
  let record = null;
  for (const hit of [false, true]) {
    const gate = await (await lookup()).start(record, live, now, descriptorKey);
    for (const phase of hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release']) {
      const bytes = phase === 'fill' || (hit && phase === 'release') ? body : undefined;
      assert.ok(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), bytes,
        (step, output, state, descriptor) => {
          if (step === 'publish') record = descriptor;
          if (step === 'release') assert.deepEqual(output, body);
          return true;
        }));
    }
    assert.equal(pipe.mock.callCount(), hit ? 2 : 1);
  }
  const gate = await cold();
  assert.equal(await gate.accept(reply(gate.challenge(live, now)), live.connection, read(), largeBody(), decide), false);
  assert.equal(pipe.mock.callCount(), 2);
  const cancelled = await cold();
  const bytes = largeBody();
  const proof = reply(cancelled.challenge(live, now), { digest: await sha(bytes) });
  const original = ReadableStreamDefaultReader.prototype.read;
  let calls = 0;
  t.mock.method(ReadableStreamDefaultReader.prototype, 'read', function () {
    const pending = original.call(this);
    cancelled.cancel();
    return pending;
  });
  assert.equal(await cancelled.accept(proof, live.connection, read(), bytes, () => { calls++; return true; }), false);
  assert.equal(pipe.mock.calls.at(-1).arguments[1].signal.aborted, true);
  assert.equal(calls, 0);
  assert.equal(cancelled.challenge(live, now), null);
});

test('authenticated legacy hit cannot release malformed PNG even with matching hash and proof', async () => {
  const bytes = png(header(), deflateSync(Uint8Array.of(5, 1, 2, 3)));
  const digest = await sha(bytes);
  const lookupState = await lookup();
  const scope = Object.fromEntries(generations.map(k => [k, live[k]]));
  const index = lookupState.index, expiresAt = live.validUntil;
  const signed = wire(['descriptor/1', scope, index, digest, now, expiresAt]);
  const tag = Buffer.from(await crypto.subtle.sign('HMAC', descriptorKey, signed)).toString('hex');
  const gate = await lookupState.start({ index, digest, createdAt: now, expiresAt, tag }, live, now, descriptorKey);
  assert.ok(await gate.accept(reply(gate.challenge(live, now), { digest }), live.connection, read(), undefined, decide));
  let releases = 0;
  assert.equal(await gate.accept(reply(gate.challenge(live, now), { digest }), live.connection, read(), bytes,
    () => { releases++; return true; }), false);
  assert.equal(releases, 0);
  assert.equal(gate.challenge(live, now), null);
});

test('only proven exact all-stored streams use a large write; native checksum and filters remain mandatory', async t => {
  const raw = new Uint8Array(1025);
  const ihdr = header(256, 1, 6);
  const stored = deflateSync(raw, { level: 0 });
  const enqueue = t.mock.method(ReadableStreamDefaultController.prototype, 'enqueue');
  async function check(stream, accepted, fast) {
    enqueue.mock.resetCalls();
    await fillImage(png(ihdr, stream), accepted);
    // Native inflate may itself enqueue output through another controller.
    const source = enqueue.mock.calls[0].this;
    const writes = enqueue.mock.calls.filter(call => call.this === source).map(call => call.arguments[0].length);
    assert.ok(writes.length);
    if (fast) assert.deepEqual(writes, [stream.length]);
    else assert.ok(writes.every(n => n <= 256));
  }
  await check(stored, true, true);
  const emptyBlock = Uint8Array.of(0, 0, 0, 255, 255);
  await check(join(stored.subarray(0, 2), emptyBlock, stored.subarray(2)), true, true);
  // An initial stored block is not proof that subsequent blocks are stored.
  const mixed = join(stored.subarray(0, 2), emptyBlock, deflateSync(raw).subarray(2));
  await check(join(mixed.subarray(0, 2), ...Array(55).fill(emptyBlock), mixed.subarray(2)), true, false);
  for (const i of [2, 3, 5, stored.length - 1]) {
    const bad = new Uint8Array(stored);
    bad[i] ^= 1;
    await check(bad, false, i === stored.length - 1);
  }
  await check(join(stored, Uint8Array.of(0)), false, false);
  await check(deflateSync(new Uint8Array(1026), { level: 0 }), false, false);
  raw[0] = 5;
  await check(deflateSync(raw, { level: 0 }), false, true);
});
