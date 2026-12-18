// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

import test from 'node:test';
import assert from 'node:assert/strict';
import { parseRequest, parseRoute, parsePage } from './protocol.mjs';
import { openLookup } from './gate.mjs';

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
const digest = 'd'.repeat(64);
const record = index => ({ index, digest, createdAt: now, expiresAt: now + 900_000 });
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

test('cold publish and hit decryption both require ordered, fresh single-use confirmations', async () => {
  for (const hit of [true, false]) {
    const lookupState = await lookup();
    const gate = lookupState.start(hit ? record(lookupState.index) : null, live, now);
    assert.equal(lookupState.start(null, live, now), null);
    const nonces = new Set();
    for (const phase of hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release']) {
      const c = gate.challenge(live, now);
      assert.equal(c.phase, phase);
      assert.equal(c.digest, phase === 'fill' ? null : digest);
      assert.ok(!nonces.has(c.nonce));
      nonces.add(c.nonce);
      assert.ok(Object.isFrozen(c.scope) && Object.isFrozen(c.request));
      assert.equal(gate.accept(reply(c), live.connection, live, now, digest), true);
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
    const gate = (await lookup()).start(null, live, now);
    const c = gate.challenge(live, now);
    const stale = { ...live, [k]: flags.includes(k) ? false : ref(k, 2) };
    assert.equal(gate.accept(reply(c), live.connection, stale, now, digest), false);
    assert.equal(gate.challenge(live, now), null);
  }
});

test('reject stale, corrupt and foreign descriptors without converting to misses', async () => {
  for (const change of [{ createdAt: now + 1 }, { expiresAt: now }, { expiresAt: now + 900_001 },
    { digest: 'invalid' }, { index: '0'.repeat(64) }]) {
    const l = await lookup();
    assert.equal(l.start({ ...record(l.index), ...change }, live, now), null);
    assert.equal(l.start(null, live, now), null);
  }
});

test('reject reply substitution, wrong channel, timeout, clock rollback and replay', async () => {
  for (const [change, channel = live.connection, at = now, checked = digest] of [
    [{ nonce: ref('nonce') }], [{ phase: 'fill' }], [{ allowed: false }], [{ extra: 1 }],
    [{ index: 'x' }], [{ connection: 'x' }], [{ expiresAt: now }], [{ v: 2 }],
    [{ digest: '0'.repeat(64) }], [{}, 'wrong'], [{}, undefined, now + 5000],
    [{}, undefined, now - 1], [{}, undefined, now, '0'.repeat(64)],
  ]) {
    const l = await lookup();
    const gate = l.start(record(l.index), live, now);
    const c = gate.challenge(live, now);
    assert.equal(gate.accept(reply(c, change), channel, live, at, checked), false);
    assert.equal(gate.accept(reply(c), live.connection, live, now, digest), false);
  }
  const gate = (await lookup()).start(null, live, now);
  const first = reply(gate.challenge(live, now));
  assert.ok(gate.accept(first, live.connection, live, now, digest));
  gate.challenge(live, now);
  assert.equal(gate.accept(first, live.connection, live, now, digest), false);
});

test('release fails closed after valid warm proof on disconnect, expiry or generation change', async () => {
  for (const [state, when] of [[null, now], [{ ...live, rights: ref('rights', 9) }, now],
    [{ ...live, paid: false }, now], [live, now + 10]]) {
    const l = await lookup();
    const gate = l.start({ ...record(l.index), expiresAt: now + 10 }, live, now);
    assert.ok(gate.accept(reply(gate.challenge(live, now)), live.connection, live, now, digest));
    const c = gate.challenge(live, now);
    assert.equal(gate.accept(reply(c), live.connection, state, when, digest), false);
  }
});
