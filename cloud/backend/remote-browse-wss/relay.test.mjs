import test from 'node:test';
import assert from 'node:assert/strict';
import { BrowseRelay } from './relay.mjs';

// Synthetic runtime and typed-codec boundary, not an implementation or proof
// of the native upgrade, app parser, private attestation or Cloudflare runtime.
function fixture() {
  let now = 1;
  let serial = 0;
  const counts = { accept: 0, lookup: 0, attach: 0, verify: 0, authority: [], dispatch: 0, send: 0, close: 0, storage: 0, timers: 0, polls: 0 };
  const sockets = new Map();
  const allowed = { value: true, before: undefined };
  const instance = 'synthetic_instance_id';
  const peer = (leg, overrides = {}) => ({ v: 1, leg, instance, authority: `synthetic_authority_${leg}`, route: 'synthetic_registration_route', generation: 'synthetic_route_generation', expires: 10000, ...overrides });
  const forbidden = (name) => () => { counts[name]++; throw Error(`unexpected ${name}`); };
  const ctx = {
    get storage() { return forbidden('storage')(); },
    getWebSockets(tag) { counts.lookup++; return Array.from(sockets).filter(([w, t]) => !w.closed && t === tag).map(([w]) => w); },
    acceptWebSocket(ws, [tag]) { counts.accept++; sockets.set(ws, tag); },
    setWebSocketAutoResponse: forbidden('timers'),
    waitUntil: forbidden('polls'),
  };
  const deps = {
    monotonicClock: () => now, wallClock: () => now,
    async verifyUpgrade(r) { counts.verify++; return r; },
    async withAuthority(input, release) {
      counts.authority.push(input.stage);
      if (allowed.before) await allowed.before(input);
      return allowed.value ? release() : undefined;
    },
    webSocketPair() {
      const server = {
        number: ++serial, sent: [], closed: false,
        send(wire) {
          assert.ok(!this.closed);
          const msg = JSON.parse(wire);
          if (msg.type === 'private-read') counts.dispatch++;
          counts.send++;
          this.sent.push(msg);
        },
        close() { if (!this.closed) counts.close++; this.closed = true; },
        serializeAttachment(a) { counts.attach++; this.saved = structuredClone(a); },
        deserializeAttachment() { return structuredClone(this.saved); },
      };
      return [{ server }, server];
    },
    upgradeResponse: ({ server }) => ({ status: 101, server }),
    encodeHello: (a, maxInFlight) => JSON.stringify({ type: 'hello', version: 1, engineInstance: a.instance, connectionId: 'AAAAAAAAAAAAAAAAAAAAAA', binding: 'remote_attested', maxInFlight }),
    encodeError: (id, code) => JSON.stringify({ type: 'error', id, code }),
    encodeEngineRequest: ({ id, op, timeoutMs }) => JSON.stringify({ type: 'private-read', id, op, timeoutMs }),
    encodeResult: (_op, id, m) => JSON.stringify({ type: 'result', id, body: m.body }),
    decodeApp: JSON.parse, decodeEngine: JSON.parse,
  };
  let relay = new BrowseRelay(ctx, deps);
  return {
    counts, allowed, peer,
    wake() { relay = new BrowseRelay(ctx, deps); },
    set now(n) { now = n; },
    upgrade(r) { return relay.fetch(r); },
    async open(leg, overrides) { const r = await relay.fetch(peer(leg, overrides)); assert.equal(r.status, 101); return r.server; },
    raw(ws, msg) { return relay.webSocketMessage(ws, msg); },
    read(ws, id, timeoutMs = 5000, op = 'engine.capabilities') { return this.raw(ws, JSON.stringify({ type: 'request', id, timeoutMs, op, body: {} })); },
    result(ws, id) { return this.raw(ws, JSON.stringify({ type: 'private-result', id, body: { synthetic: true } })); },
    cancel(ws, id) { return this.raw(ws, JSON.stringify({ type: 'cancel', id })); },
    drop(ws) { relay.webSocketError(ws); },
  };
}

async function connected(f) { return [await f.open('engine'), await f.open('app')]; }

test('denied upgrade does not allocate or access durable state', async () => {
  const f = fixture();
  assert.equal((await f.upgrade(undefined)).status, 403);
  assert.equal((await f.upgrade(f.peer('app'))).status, 403);
  f.allowed.value = false;
  assert.equal((await f.upgrade(f.peer('engine'))).status, 403);
  assert.equal(f.counts.accept, 0);
  assert.equal(f.counts.storage, 0);
});

test('completed reads survive repeated idle state loss with no reconnect, replay, or idle work', async () => {
  const f = fixture();
  assert.deepEqual(f.counts, { accept: 0, lookup: 0, attach: 0, verify: 0, authority: [], dispatch: 0, send: 0, close: 0, storage: 0, timers: 0, polls: 0 });
  const [engine, app] = await connected(f);
  const firstCount = structuredClone(f.counts);
  f.wake();
  assert.deepEqual(f.counts, firstCount, 'constructor performs no runtime or authority I/O');
  for (const id of [8, 9, 10]) {
    await f.read(app, id);
    const ticket = engine.sent.at(-1).id;
    assert.equal(ticket, id - 7);
    await f.result(engine, ticket);
    const snapshot = structuredClone(f.counts);
    await f.result(engine, ticket);
    assert.deepEqual(f.counts, snapshot, 'duplicate reply does no authority or release work');
    f.wake();
    assert.deepEqual(f.counts, snapshot);
  }
  assert.deepEqual(app.sent.map((m) => m.id), [undefined, 8, 9, 10]);
  assert.equal(f.counts.dispatch, 3);
  assert.deepEqual(f.counts.authority, ['upgrade', 'upgrade', 'dispatch', 'result', 'dispatch', 'result', 'dispatch', 'result']);
  assert.equal(f.counts.accept, 2);
  assert.equal(f.counts.lookup, 10, 'two role scans per instance plus one lookup per upgrade');
  assert.equal(f.counts.attach, 11, 'bounded socket metadata, never durable-store I/O');
  assert.equal(f.counts.close + f.counts.storage + f.counts.timers + f.counts.polls, 0);
  await f.read(app, 10);
  assert.ok(app.closed, 'high-water survives reset');
  assert.equal(f.counts.dispatch, 3);
});

test('unexpected reset fences in-flight app but keeps engine and unrelated idle app', async () => {
  const f = fixture();
  const [engine, app] = await connected(f);
  const other = await f.open('app');
  await f.read(app, 1);
  const lost = engine.sent.at(-1).id;
  f.wake();
  await f.result(engine, lost);
  assert.ok(app.closed);
  assert.ok(!engine.closed && !other.closed);
  await f.read(other, 1);
  const current = engine.sent.at(-1).id;
  assert.notEqual(current, lost);
  await f.result(engine, lost);
  await f.result(engine, current);
  assert.equal(app.sent.length, 1);
  assert.equal(other.sent.length, 2);
  assert.equal(f.counts.dispatch, 2);
  assert.equal(f.counts.close, 1);
  assert.equal(f.counts.accept, 3);
});

test('fresh authority revocation at release and dispatch fences sends', async () => {
  for (const stage of ['dispatch', 'result']) {
    const f = fixture();
    const [engine, app] = await connected(f);
    f.allowed.before = async (s) => { if (s.stage === stage) f.allowed.value = false; };
    await f.read(app, 1);
    if (stage === 'result') await f.result(engine, 1);
    assert.ok(app.closed);
    assert.equal(app.sent.length, 1);
    assert.equal(f.counts.dispatch, stage === 'result' ? 1 : 0);
  }
});

test('cancellation detaches result and elapsed budget is not restarted', async () => {
  const f = fixture();
  const [engine, app] = await connected(f);
  f.allowed.before = async ({ stage }) => { if (stage === 'dispatch') f.now = 301; };
  await f.read(app, 1, 1000);
  assert.equal(engine.sent[0].timeoutMs, 700);
  await f.cancel(app, 1);
  await f.result(engine, engine.sent[0].id);
  assert.equal(app.sent.length, 1);
  await f.read(app, 2, 1);
  f.now = 303;
  await f.result(engine, engine.sent.at(-1).id);
  assert.equal(app.sent.length, 1);
});

test('cancel while dispatch authority is pending sends nothing and preserves replay fence', async () => {
  const f = fixture();
  const [, app] = await connected(f);
  let release;
  f.allowed.before = ({ stage }) => stage === 'dispatch' && new Promise((r) => { release = r; });
  const pending = f.read(app, 1);
  await f.cancel(app, 1);
  release();
  await pending;
  assert.equal(f.counts.dispatch, 0);
  assert.equal(app.saved.high, 1);
  assert.equal(app.saved.pending, false);
  f.wake();
  await f.read(app, 1);
  assert.ok(app.closed);
  assert.equal(f.counts.dispatch, 0);
});

test('malformed, binary, oversized messages and scope mismatches fail closed', async () => {
  const f = fixture();
  const [engine, app] = await connected(f);
  assert.equal((await f.upgrade(f.peer('app', { route: 'synthetic_other_registration' }))).status, 403);
  await f.raw(app, '\u{1F603}'.repeat(2049));
  assert.ok(app.closed);
  await f.raw(engine, new ArrayBuffer(4));
  assert.ok(engine.closed);
  assert.equal(f.counts.dispatch, 0);
});

test('no generic operation dispatch, engine replacement cannot take pending results', async () => {
  const f = fixture();
  const [engine, app] = await connected(f);
  await f.read(app, 1, 100, 'library.image');
  assert.equal(app.sent[1].code, 'unsupported_operation');
  await f.read(app, 2, 100);
  f.drop(engine);
  assert.ok(app.closed);
  const replacement = await f.open('engine', { generation: 'synthetic_new_generation' });
  await f.result(replacement, 1);
  assert.equal(app.sent.length, 2);
  await f.read(app, 3, 100);
  assert.ok(app.closed);
  assert.equal(f.counts.dispatch, 1);
});

test('fresh upgrade reclaims an expired idle engine without timers or polling', async () => {
  const f = fixture();
  const old = await f.open('engine', { expires: 9 });
  const app = await f.open('app');
  f.now = 9;
  const current = await f.open('engine', { generation: 'synthetic_new_generation' });
  assert.ok(old.closed && app.closed && !current.closed);
  assert.equal(f.counts.accept, 3);
  assert.equal(f.counts.storage + f.counts.timers + f.counts.polls, 0);
});
