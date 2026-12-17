// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import test from 'node:test';
import { admitCommand, canDispatch, isId, MAX_COMMAND_BYTES, MAX_COMMAND_TTL_MS, parseCommand } from './policy.ts';
import type { Admission, AdmissionStore, Id, Lookup, Snapshot } from './policy.ts';

const now = 1_800_000_000_000;
const expiresAt = now + 1_000;
const lease = { expiresAt, state: 'active' } as const;
const encoder = new TextEncoder();

function id<K extends Parameters<typeof isId>[1]>(kind: K, digit = 'a'): Id<K> {
  const value = `${kind}_${digit.repeat(32)}`;
  assert(isId(value, kind));
  return value;
}

const scope = { tenant: id('tenant'), engine: id('engine'), principal: id('principal') };
const connection = id('connection');
const control = id('control');
const registration = id('registration');
const entitlement = id('entitlement');
const membership = id('membership');
const speaker = id('speaker');
const source = id('source');
const mix = id('mix');
const session = id('session');
const target = session;
const wire = { v: 1, control, seq: 1, expiresAt, action: 'select-session-source', target, source };
const encode = (data: object = wire) => encoder.encode(JSON.stringify(data));

function snapshot(overrides: Partial<Snapshot> = {}): Snapshot {
  return {
    registration: { ...scope, id: registration, state: 'opted-in' },
    membership: { ...scope, ...lease, id: membership, role: 'operator' },
    entitlement: { ...scope, ...lease, id: entitlement },
    connection: { ...scope, ...lease, id: connection, registration, direction: 'engine-outbound' },
    control: { ...scope, ...lease, id: control, connection, membership, entitlement, watermark: 0 },
    target: { ...scope, id: target },
    source: { ...scope, id: source },
    ...overrides,
  };
}

type Decide = Parameters<AdmissionStore['admit']>[1];
// Test-only serializer. Production must persist the watermark and handoff together.
class TestStore implements AdmissionStore {
  time = now;
  state: Snapshot;
  handoffs: Admission[] = [];
  lookups: Lookup[] = [];
  failCommit = false;
  #serial: Promise<unknown> = Promise.resolve();
  constructor(state = snapshot()) { this.state = state; }
  admit(lookup: Lookup, decide: Decide): Promise<boolean> {
    const next = this.#serial.then(() => {
      this.lookups.push(lookup);
      const admitted = decide(this.state, this.time);
      if (!admitted) return false;
      if (this.failCommit) throw new Error('synthetic storage fault');
      assert(this.state.control);
      this.state = { ...this.state, control: { ...this.state.control, watermark: admitted.command.seq } };
      this.handoffs.push(admitted);
      return true;
    });
    this.#serial = next.catch(() => {});
    return next;
  }
}

const check = async (store: TestStore, bytes = encode()) => (await admitCommand(store, scope, bytes)).status;

test('admits only the typed command and pins it to the authenticated outbound connection', async () => {
  const store = new TestStore();
  assert.equal(await check(store), 'admitted');
  assert.deepEqual(store.lookups, [{ ...scope, control, target, source }]);
  assert.deepEqual(store.handoffs, [{ scope, command: wire, connection }]);
  assert.equal(store.state.control?.watermark, 1);
  assert(canDispatch(store.handoffs[0]!, store.state, now));
  assert(Object.isFrozen(store.handoffs[0]!.command));
});

test('every allowed action, numeric boundary, and viewer permission', async () => {
  const commands = [
    { action: 'get-speaker', target: speaker }, { action: 'get-source', target: source },
    { action: 'get-mix', target: mix }, { action: 'get-session', target: session },
    { action: 'pause-session', target: session }, { action: 'resume-session', target: session },
    { action: 'set-speaker-volume', target: speaker, percent: 0 },
    { action: 'set-speaker-volume', target: speaker, percent: 100 },
    { action: 'set-mix-gain', target: mix, percent: 42 },
    { action: 'select-session-source', target: session, source },
  ];
  for (const action of commands) {
    const bytes = encode({ v: 1, control, seq: 1, expiresAt: now + MAX_COMMAND_TTL_MS, ...action });
    const state = snapshot({ target: { ...scope, id: action.target } });
    assert(state.membership);
    assert.equal(await check(new TestStore(state), bytes), 'admitted', action.action);
    const viewer = { ...state, membership: { ...state.membership, role: 'viewer' as const } };
    assert.equal(await check(new TestStore(viewer), bytes), action.action.startsWith('get-') ? 'admitted' : 'denied', action.action);
  }
});

test('rejects ambiguous encoding, non-control payloads and invalid limits before any storage work', async () => {
  const clean = JSON.stringify(wire);
  const forbidden = [
    { media: 'AAECAw==' }, { text: 'synthetic message' }, { url: 'https://example.invalid/' }, { tunnel: {} },
    { artwork: [] }, { tenant: scope.tenant }, { entitlement }, { telemetry: true }, { v: 2 },
    { seq: 0 }, { seq: -1 }, { seq: 1.5 }, { seq: Number.MAX_SAFE_INTEGER + 1 }, { expiresAt: '1' },
    { action: 'get-screen' }, { action: 'open-tunnel' }, { action: ['get-session'] }, { target: speaker },
    { target: 'session_abc' }, { target: `${target}\n` }, { source: source.toUpperCase() },
    { source: `source_${'a'.repeat(29)}.mp3` }, { source: 'https://example.invalid/a' },
    { source: { id: source, payload: [1, 2, 3] } }, { source: undefined }, { percent: 0 },
  ];
  const cases = forbidden.map(patch => encode({ ...wire, ...patch }));
  for (const percent of [-1, 101, 0.5, '20', null, true, undefined]) {
    cases.push(encode({ v: 1, control, seq: 1, expiresAt, action: 'set-mix-gain', target: mix, percent }));
  }
  cases.push(...[
    '', ' ', '[]', 'null', 'false', '42', '"message"', '{', `\uFEFF${clean}`, `${clean}\n`,
    clean.replace('"seq":1', '"seq":1,"seq":1'), clean.replace('"seq":1', '"seq":1e0'),
    clean.replace('"seq":1', '"seq":1.0'), clean.replace('"seq":1', '"seq" : 1'),
    clean.replace('"v":1', '"x":"AAEC","v":1'), clean.replace('"v":1', '"__proto__":{},"v":1'),
    clean.replace('select-session', '\\u0073elect-session'),
    JSON.stringify({ action: wire.action, ...wire }), '[1,'.repeat(64),
  ].map(text => encoder.encode(text)), Uint8Array.of(255), new Uint8Array(MAX_COMMAND_BYTES + 1));
  const store = new TestStore();
  for (const bytes of cases) {
    assert.equal(await check(store, bytes), 'invalid-command');
    assert.equal(parseCommand(bytes), undefined);
  }
  assert.deepEqual(store.lookups, []);
  assert.deepEqual(store.handoffs, []);
});

test('all authority and inventory gates fail closed, without moving watermark', async () => {
  const s = snapshot();
  const otherTenant = id('tenant', 'b');
  const otherEngine = id('engine', 'b');
  const otherPrincipal = id('principal', 'b');
  const cases: Partial<Snapshot>[] = [
    { registration: undefined }, { registration: { ...s.registration!, state: 'disabled' } },
    { registration: { ...s.registration!, state: 'revoked' } }, { registration: { ...s.registration!, tenant: otherTenant } },
    { registration: { ...s.registration!, id: id('registration', 'b') } },
    { membership: undefined }, { membership: { ...s.membership!, state: 'revoked' } },
    { membership: { ...s.membership!, principal: otherPrincipal } }, { membership: { ...s.membership!, tenant: otherTenant } },
    { membership: { ...s.membership!, id: id('membership', 'b') } },
    { entitlement: undefined }, { entitlement: { ...s.entitlement!, state: 'revoked' } },
    { entitlement: { ...s.entitlement!, expiresAt: now } }, { entitlement: { ...s.entitlement!, tenant: otherTenant } },
    { entitlement: { ...s.entitlement!, id: id('entitlement', 'b') } },
    { connection: undefined }, { connection: { ...s.connection!, state: 'revoked' } },
    { connection: { ...s.connection!, engine: otherEngine } }, { connection: { ...s.connection!, id: id('connection', 'b') } },
    { connection: { ...s.connection!, direction: 'inbound' as 'engine-outbound' } },
    { control: undefined }, { control: { ...s.control!, state: 'revoked' } },
    { control: { ...s.control!, principal: otherPrincipal } }, { control: { ...s.control!, tenant: otherTenant } },
    { control: { ...s.control!, id: id('control', 'b') } }, { control: { ...s.control!, watermark: -1 } },
    { control: { ...s.control!, watermark: Infinity } }, { control: { ...s.control!, watermark: 1 } },
    { target: undefined }, { target: { ...s.target!, id: id('session', 'b') } },
    { target: { ...s.target!, tenant: otherTenant } }, { target: { ...s.target!, engine: otherEngine } },
    { source: undefined }, { source: { ...s.source!, tenant: otherTenant } }, { source: { ...s.source!, engine: otherEngine } },
  ];
  for (const override of cases) {
    const store = new TestStore(snapshot(override));
    const initial = store.state;
    assert.equal(await check(store), 'denied', JSON.stringify(override));
    assert.equal(store.state, initial);
    assert.deepEqual(store.handoffs, []);
  }
  const store = new TestStore();
  assert.equal((await admitCommand(store, { ...scope, principal: 'invalid' as Id<'principal'> }, encode())).status, 'denied');
  assert.deepEqual(store.lookups, []);
});

test('expired and over-horizon commands, expired authority and invalid clocks fail closed', async () => {
  for (const badTime of [now - 1, now, now + MAX_COMMAND_TTL_MS + 1]) {
    assert.equal(await check(new TestStore(), encode({ ...wire, expiresAt: badTime })), 'denied');
  }
  for (const key of ['membership', 'entitlement', 'connection', 'control'] as const) {
    assert.equal(await check(new TestStore(snapshot({ [key]: { ...snapshot()[key]!, expiresAt: now } }))), 'denied');
  }
  for (const clock of [0, NaN, Infinity]) {
    const store = new TestStore();
    store.time = clock;
    assert.equal(await check(store), 'denied');
  }
});

test('serialized replay watermark admits only one concurrent duplicate and rejects older commands', async () => {
  const store = new TestStore();
  const burst = await Promise.all(Array.from({ length: 32 }, () => check(store)));
  assert.equal(burst.filter(status => status === 'admitted').length, 1);
  assert.equal(store.handoffs.length, 1);
  assert.equal(await check(store, encode({ ...wire, seq: 3 })), 'admitted');
  assert.equal(await check(store, encode({ ...wire, seq: 2 })), 'denied');
  assert.equal(store.handoffs.length, 2);
});

test('checks clock and revocation inside the admission transaction rather than before it', async () => {
  const store = new TestStore();
  const pending = check(store);
  store.state = { ...store.state, registration: { ...store.state.registration!, state: 'revoked' } };
  assert.equal(await pending, 'denied');
  store.state = snapshot();
  const waiting = check(store);
  store.time = expiresAt;
  assert.equal(await waiting, 'denied');
  assert.equal(store.state.control?.watermark, 0);
  assert.deepEqual(store.handoffs, []);
});

test('transaction failure, revocation and reconnect do not leak or reroute a handoff', async () => {
  const store = new TestStore();
  store.failCommit = true;
  assert.deepEqual(await admitCommand(store, scope, encode()), { status: 'unavailable' });
  assert.equal(store.state.control?.watermark, 0);
  assert.equal(store.handoffs.length, 0);
  store.failCommit = false;
  assert.equal(await check(store), 'admitted');
  const handoff = store.handoffs[0]!;
  const s = store.state;
  assert(!canDispatch(handoff, snapshot(), now));
  assert(!canDispatch(handoff, s, expiresAt));
  for (const override of [
    { registration: undefined }, { entitlement: undefined }, { membership: undefined }, { source: undefined },
    { control: { ...s.control!, state: 'revoked' as const } },
    { connection: { ...s.connection!, state: 'revoked' as const } },
    { connection: { ...s.connection!, id: id('connection', 'b') },
      control: { ...s.control!, connection: id('connection', 'b') } },
  ]) assert(!canDispatch(handoff, { ...s, ...override }, now));
  const noConnection = { ...s, connection: undefined };
  store.state = noConnection;
  assert.equal(await check(store, encode({ ...wire, seq: 2 })), 'denied');
  const newConnection = id('connection', 'b');
  const newControl = id('control', 'b');
  store.state = { ...s, connection: { ...s.connection!, id: newConnection },
    control: { ...s.control!, id: newControl, connection: newConnection, watermark: 0 } };
  assert.equal(await check(store, encode({ ...wire, seq: 2 })), 'denied');
  assert.equal(await check(store, encode({ ...wire, control: newControl })), 'admitted');
  assert(!canDispatch(handoff, store.state, now));
  assert(canDispatch(store.handoffs[1]!, store.state, now));
});
