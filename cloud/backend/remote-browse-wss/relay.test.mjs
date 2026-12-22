import test from 'node:test';
import assert from 'node:assert/strict';
import { BrowseRelay } from './relay.mjs';
import { decodeApp, utf8Fits } from './app-wire.mjs';
import { encodeEngineResult } from './engine-wire.mjs';

// Synthetic runtime and typed-codec boundary, not an implementation or proof
// of the native upgrade, app parser, private attestation or Cloudflare runtime.
function fixture(ports = {}) {
  let now = 1;
  let serial = 0;
  const counts = { accept: 0, lookup: 0, attach: 0, verify: 0, authority: [], dispatch: 0, send: 0, close: 0, storage: 0, timers: 0, polls: 0 };
  const sockets = new Map();
  const allowed = { value: true, before: undefined };
  const instance = 'synthetic_instance_id';
  const peer = (leg, overrides = {}) => ({ v: 1, leg, instance, authority: `synthetic_authority_${leg}`, lease: `synthetic_lease_${leg}_${serial}`, route: 'synthetic_registration_route', generation: 'synthetic_route_generation', expires: 10000, ...overrides });
  const forbidden = (name) => () => { counts[name]++; throw Error(`unexpected ${name}`); };
  const ctx = {
    get storage() { return forbidden('storage')(); },
    getWebSockets(tag) { counts.lookup++; return Array.from(sockets).filter(([w, t]) => !w.closed && !w.unlisted && t === tag).map(([w]) => w); },
    acceptWebSocket(ws, [tag]) { counts.accept++; sockets.set(ws, tag); },
    setWebSocketAutoResponse: forbidden('timers'),
    waitUntil: forbidden('polls'),
  };
  const deps = {
    ...ports,
    monotonicClock: () => now, wallClock: () => now,
    async verifyUpgrade(r) { counts.verify++; return r; },
    async withAuthority(input, release) {
      counts.authority.push(input.stage);
      const refused = allowed.before && await allowed.before(input) === 'refuse';
      if (refused || !allowed.value) return undefined;
      const outcome = release();
      if (allowed.after) await allowed.after(input);
      return outcome;
    },
    webSocketPair() {
      const server = {
        number: ++serial, sent: [], closed: false, readyState: 1,
        send(wire) {
          assert.ok(!this.closed);
          const msg = JSON.parse(wire);
          this.beforeSend?.(msg);
          if (msg.type === 'private-read') counts.dispatch++;
          counts.send++;
          this.sent.push(msg);
        },
        close() { if (this.withhold) { this.readyState = 2; return; } if (this.suppressClose) return; if (!this.closed) counts.close++; this.closed = true; this.readyState = 3; },
        serializeAttachment(a) { if (a === null && this.rejectRetire) throw Error('attachment unavailable'); counts.attach++; this.saved = structuredClone(a); },
        deserializeAttachment() { return structuredClone(this.saved); },
      };
      return [{ server }, server];
    },
    upgradeResponse: ({ server }) => ({ status: 101, server }),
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
    result(ws, id, binding = {}) { return this.raw(ws, encodeEngineResult({ ...ws.saved, ...binding }, id,
      { maxSessions: 1, maxQueueEntries: 1 })); },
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
  assert.match(app.sent[0].connectionId, /^[A-Za-z0-9_-]{21}[AQgw]$/);
  assert.equal(app.sent[0].binding, 'remote_attested');
  assert.deepEqual(app.sent[1].body.targetSetIds, []);
  assert.deepEqual(app.sent[1].body.graphIds, []);
  assert.ok(Object.values(app.sent[1].body.features).every((v) => v === 'unsupported'));
  assert.ok(!Object.hasOwn(app.sent[1].body, 'ignored'));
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
  assert.deepEqual(app.sent.slice(1), [{ type: 'error', id: 2, code: 'deadline_exceeded' }]);
});

test('one expired read is reported once and costs neither the engine leg nor another app', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1, 1);
  const lost = engine.sent.at(-1).id;
  f.now = 2;
  // No result ever came for A. B's request is the next event.
  await f.read(b, 1);
  assert.deepEqual(a.sent.slice(1), [{ type: 'error', id: 1, code: 'deadline_exceeded' }]);
  assert.equal(a.saved.pending, false);
  const ticket = engine.sent.at(-1).id;
  assert.ok(ticket > lost);
  const before = structuredClone(f.counts);
  await f.result(engine, lost);
  await f.result(engine, lost);
  assert.deepEqual(f.counts, before, 'late and duplicate results do no work');
  await f.result(engine, ticket);
  await f.result(engine, ticket);
  assert.deepEqual(b.sent.slice(1).map((m) => [m.type, m.id]), [['result', 1]]);
  await f.read(a, 2);
  await f.result(engine, lost);
  assert.equal(a.sent.length, 2, 'an old ticket cannot answer a newer request');
  await f.result(engine, engine.sent.at(-1).id);
  assert.deepEqual([a.sent.at(-1).type, a.sent.at(-1).id], ['result', 2]);
  assert.equal(f.counts.close, 0);
});

test('a deadline passing during either authority wait is reported exactly once', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1, 10);
  let release;
  f.allowed.before = ({ stage }) => stage === 'result' && new Promise((r) => { release = r; });
  const settling = f.result(engine, engine.sent.at(-1).id);
  f.now = 11;
  await f.read(b, 1);
  release();
  await settling;
  assert.deepEqual(a.sent.slice(1), [{ type: 'error', id: 1, code: 'deadline_exceeded' }]);
  // The same, but the waiting result is itself what notices the deadline.
  f.allowed.before = ({ stage }) => { if (stage === 'result') f.now = 9000; };
  await f.result(engine, engine.sent.at(-1).id);
  assert.deepEqual(b.sent.slice(1), [{ type: 'error', id: 1, code: 'deadline_exceeded' }]);
  assert.ok(!engine.closed && !a.closed && !b.closed);
});

test('repeated 1 ms reads do fixed work each, retain nothing and never disturb another app', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  let now = 1;
  const work = () => [f.counts.attach, f.counts.dispatch, f.counts.send, f.counts.authority.length];
  await f.read(a, 1, 1);
  for (let id = 2; id <= 200; id++) {
    const before = work();
    f.now = ++now;
    await f.read(a, id, 1);
    assert.deepEqual(work().map((n, i) => n - before[i]), [3, 1, 2, 2]);
  }
  assert.equal(a.sent.length, 200, 'hello and one error for each finished read');
  f.now = ++now;
  await f.read(b, 1);
  await f.result(engine, engine.sent.at(-1).id);
  assert.equal(b.sent.at(-1).type, 'result');
  assert.equal(new Set(a.sent.slice(1).map((m) => m.id)).size, 200);
  assert.equal(f.counts.close + f.counts.storage + f.counts.timers + f.counts.polls, 0);
  // Hurrying does not queue: a second read inside the first is refused.
  await f.read(a, 201, 5000);
  await f.read(a, 202, 1);
  assert.ok(a.closed && !b.closed && !engine.closed);
});

test('an expired read survives hibernation once reported; an unreported one fences only its app', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1, 1);
  const lost = engine.sent.at(-1).id;
  f.now = 2;
  await f.result(engine, lost);
  assert.equal(a.sent.at(-1).code, 'deadline_exceeded');
  f.wake();
  await f.result(engine, lost);
  await f.read(a, 2);
  assert.ok(engine.sent.at(-1).id > lost);
  await f.result(engine, engine.sent.at(-1).id);
  assert.equal(a.sent.at(-1).type, 'result');
  await f.read(a, 3, 1);
  f.now = 3;
  f.wake();
  await f.read(b, 1);
  await f.result(engine, engine.sent.at(-1).id);
  assert.ok(a.closed && !engine.closed);
  assert.equal(b.sent.at(-1).type, 'result');
});

test('an expired read is not reported without current authority', async () => {
  for (const lose of [(f) => { f.allowed.value = false; }, (f) => { f.now = 50; }]) {
    const f = fixture();
    const engine = await f.open('engine');
    const a = await f.open('app', { expires: 50 });
    await f.read(a, 1, 1);
    f.now = 2;
    lose(f);
    await f.result(engine, engine.sent.at(-1).id);
    assert.ok(a.closed && !engine.closed);
    assert.equal(a.sent.length, 1);
  }
});

test('apps of an engine whose transport ended without a close event yet hold no slot of its replacement', async () => {
  const f = fixture();
  const old = await f.open('engine');
  const apps = [];
  for (let i = 0; i < 16; i++) apps.push(await f.open('app'));
  old.unlisted = true;
  const replacement = await f.open('engine', { lease: 'synthetic_lease_replacement' });
  const current = await f.open('app');
  assert.ok(apps.every((s) => s.closed));
  f.drop(old);
  await f.read(current, 1);
  await f.result(replacement, 1);
  assert.equal(current.sent.at(-1).type, 'result');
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

test('observed engine send failure fences all bound apps across wake and late old socket events', async () => {
  const f = fixture();
  const [old,first] = await connected(f);
  const waiting = await f.open('app');
  await f.read(waiting,1);
  const ticket = old.sent[0].id;
  old.suppressClose = true;
  waiting.suppressClose = true;
  old.beforeSend = m => {
    assert.equal(m.type,'private-read');
    throw Error('ambiguous native send');
  };
  await f.read(first,1);
  assert.ok(first.closed);
  assert.equal(old.saved,null,'terminal attachment invalidated even if close cannot take effect');
  assert.equal((await f.upgrade(f.peer('app'))).status,403);
  f.wake();
  // Reuse route, generation and instance, but never the engine lease.
  const replacement = await f.open('engine');
  const current = await f.open('app');
  f.wake();
  f.drop(old);
  await f.read(waiting,2);
  await f.read(current,1);
  await f.result(replacement,ticket);
  assert.equal(waiting.sent.length,1);
  assert.equal(current.sent.length,2);
  assert.equal(f.counts.dispatch,2,'only original pending and fresh request were sent');
  assert.ok(!replacement.closed && !current.closed);
});

test('app release failure and expired request do not retire a usable engine', async () => {
  const f = fixture();
  const [engine,app] = await connected(f);
  app.beforeSend = () => {throw Error('app send failed');};
  await f.read(app,1);
  await f.result(engine,1);
  assert.ok(app.closed && !engine.closed);
  const next = await f.open('app');
  f.allowed.before = ({stage}) => {if (stage === 'dispatch') f.now=2;};
  await f.read(next,1,1);
  assert.equal(next.sent.at(-1).code,'deadline_exceeded');
  assert.equal(f.counts.dispatch,1);
  assert.ok(!engine.closed);
});

test('admission still refuses a second live engine and a seventeenth live app', async () => {
  for (const wake of [false, true]) {
    const f = fixture();
    const engine = await f.open('engine');
    const apps = [];
    for (let i = 0; i < 16; i++) apps.push(await f.open('app'));
    if (wake) f.wake();
    const before = f.counts.accept;
    assert.equal((await f.upgrade(f.peer('engine', { lease: 'synthetic_lease_second_engine' }))).status, 403);
    assert.equal((await f.upgrade(f.peer('app', { lease: 'synthetic_lease_seventeenth' }))).status, 403);
    assert.equal(f.counts.accept, before);
    assert.ok(!engine.closed && apps.every((s) => !s.closed));
    // Exactly the closing slot is reusable while its socket is still listed.
    apps[3].withhold = true;
    await f.raw(apps[3], '{');
    if (wake) f.wake();
    assert.ok(await f.open('app', { lease: 'synthetic_lease_reclaimed' }));
    assert.equal((await f.upgrade(f.peer('app', { lease: 'synthetic_lease_over_limit' }))).status, 403);
    assert.equal(apps[3].readyState, 2);
    assert.ok(!engine.closed);
  }
});

test('a leg already closing for its own reasons occupies no place before its close event', async () => {
  const f = fixture();
  const engine = await f.open('engine');
  const apps = [];
  for (let i = 0; i < 16; i++) apps.push(await f.open('app'));
  apps[5].readyState = 2;
  await f.open('app');
  assert.equal(apps[5].saved, null);
  assert.equal(apps.filter((s) => s.closed).length, 1);
  engine.readyState = 2;
  await f.open('engine', { lease: 'synthetic_lease_replacement' });
  assert.equal(engine.saved, null);
  assert.ok(apps.every((s) => s.closed), 'apps of the closing engine are fenced');
});

test('a leg whose clear and close were both lost is not adopted and holds no place', async () => {
  const f = fixture();
  const engine = await f.open('engine');
  const apps = [];
  for (let i = 0; i < 16; i++) apps.push(await f.open('app'));
  for (const lost of [apps[2], engine]) lost.rejectRetire = lost.suppressClose = true;
  await f.raw(apps[2], '{');
  assert.ok(apps[2].saved && apps[2].readyState === 1);
  await f.open('app');
  assert.equal((await f.upgrade(f.peer('app', { lease: 'synthetic_lease_over_limit' }))).status, 403);
  await f.raw(engine, '{');
  assert.ok(engine.saved && engine.readyState === 1);
  const replacement = await f.open('engine', { lease: 'synthetic_lease_replacement' });
  const current = await f.open('app');
  await f.read(current, 1);
  await f.result(replacement, 1);
  assert.equal(current.sent.at(-1).type, 'result');
  assert.equal(engine.sent.length, 0);
});

test('an adopted leg that lost current authority holds no place', async () => {
  const revoked = new Set();
  const f = fixture({ recoverAuthority: (a) => !revoked.has(a.lease) });
  const engine = await f.open('engine');
  const apps = [];
  for (let i = 0; i < 16; i++) apps.push(await f.open('app'));
  revoked.add(apps[4].saved.lease);
  await f.open('app');
  assert.equal(apps.filter((s) => s.closed).length, 1);
  assert.ok(apps[4].closed);
  revoked.add(engine.saved.lease);
  await f.open('engine', { lease: 'synthetic_lease_replacement' });
  assert.ok(engine.closed);
});

test('a listed closing leg is cleared once, not on every later pass', async () => {
  const f = fixture();
  const engine = await f.open('engine');
  const app = await f.open('app');
  for (const s of [engine, app]) s.withhold = true;
  const before = f.counts.attach;
  await f.raw(app, '{');
  await f.raw(engine, '{');
  assert.equal(f.counts.attach, before + 2);
  for (let i = 0; i < 3; i++) {
    f.wake();
    await f.raw(app, '{');
    f.drop(engine);
  }
  assert.equal(f.counts.attach, before + 2);
  await f.open('engine', { lease: 'synthetic_lease_replacement' });
  await f.open('app');
  assert.equal(f.counts.attach, before + 4, 'only the two new attachments');
  // An unreadable attachment is never assumed clear.
  const read = app.deserializeAttachment;
  app.deserializeAttachment = () => { throw Error('unreadable'); };
  await f.raw(app, '{');
  assert.equal(f.counts.attach, before + 5);
  app.deserializeAttachment = read;
});

test('send returning with a closing engine still retires the leg without replay', async () => {
  const f = fixture();
  const [engine,app] = await connected(f);
  engine.beforeSend = () => {engine.readyState = 2;};
  await f.read(app,1);
  assert.ok(engine.closed && app.closed);
  assert.equal(engine.saved,null);
  assert.equal(f.counts.dispatch,1);
  assert.equal(app.sent.length,1);
  f.wake();
  assert.equal((await f.upgrade(f.peer('app'))).status,403);
  assert.equal(f.counts.dispatch,1);
});

test('public codecs handle registered unimplemented ops, exact wire tokens, nested duplicates and raw bounds', async () => {
  const prefix = '{"type":"request","id":1,"op":"engine.capabilities","timeoutMs":5000,"body":';
  const good = prefix + '{}}';
  assert.equal(decodeApp(good).op, 'engine.capabilities');
  assert.equal(decodeApp(good.replace('engine.capabilities', 'library.children')).error, 'capability_unsupported');
  assert.equal(decodeApp(good.replace('5000', '5e3')).error, 'invalid_request');
  assert.equal(decodeApp(good.replace('"id":1', '"id":1.0')), null);
  assert.throws(() => decodeApp(prefix + '{"x":1,"\\u0078":2}}'));
  assert.throws(() => decodeApp(prefix + '{"a":"\\ud800"}}'));
  assert.equal(decodeApp(prefix + '{' + ' '.repeat(4095) + '}}').error, 'invalid_request');
  assert.equal(utf8Fits('😃'.repeat(2048), 8192), true);
});

test('misbound engine capability payload never reaches the app', async () => {
  const f = fixture();
  const [engine, app] = await connected(f);
  await f.read(app, 1);
  await f.result(engine, 1, { instance: 'synthetic_wrong_instance' });
  assert.ok(app.closed);
  assert.equal(app.sent.length, 1);
});

test('bounded reusable UTF-8 sizing matches native allocation at every actual limit', () => {
  const encoder = new TextEncoder();
  let seed = 0x85ebca6b;
  const samples = ['a', 'é', '漢', '😃', '\ud800', '\udc00', '\ud800A\udc00', '\ud83d\ude03'];
  for (let i = 0; i < 128; i++) {
    let text = '';
    for (let j = 0; j < 17; j++) {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      text += String.fromCharCode(seed >>> 16);
    }
    samples.push(text);
  }
  for (const max of [4096, 8192, 69632]) {
    for (const sample of samples) {
      const size = encoder.encode(sample).length;
      for (const offset of [-1, 0, 1]) {
        const s = 'a'.repeat(max - size + offset) + sample;
        assert.equal(utf8Fits(s, max), encoder.encode(s).length <= max);
      }
    }
  }
});

// Asynchronous owners: the promise may settle long after the release, and an
// owner may be slow for one app's notice while it serves another app.
const tick = () => new Promise((r) => { setImmediate(r); });
const errors = (s) => s.sent.filter((m) => m.type === 'error').map((m) => [m.id, m.code]);
const terminals = (s) => s.sent.slice(1).map((m) => [m.type, m.id]);
function gate(stage, open = []) { return { open, hold: (s) => (s.stage === stage ? new Promise((r) => { open.push(r); }) : undefined) }; }

test('a slow notice for one app, found while admitting another, does not hold up that other app', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const x = await f.open('app');
  await f.read(x, 1, 5);
  const dispatch = gate('dispatch'), notice = gate('error');
  f.allowed.before = (s) => dispatch.hold(s) ?? notice.hold(s);
  const first = f.read(a, 1);
  f.now = 7;
  dispatch.open.shift()();
  await tick();
  assert.equal(notice.open.length, 1, 'the expiry was found inside the release');
  await f.result(engine, engine.sent.at(-1).id);
  assert.equal(a.saved.pending, false);
  const second = f.read(a, 2);
  dispatch.open.shift()();
  await tick();
  await f.result(engine, engine.sent.at(-1).id);
  assert.deepEqual(terminals(a), [['result', 1], ['result', 2]]);
  assert.equal(x.saved.pending, true, 'a notice still owed is lost work if the owner is evicted');
  let ended = false;
  first.then(() => { ended = true; });
  await tick();
  assert.equal(ended, false, 'the event outlasts its notice');
  notice.open.shift()();
  await Promise.all([first, second]);
  assert.deepEqual(errors(x), [[1, 'deadline_exceeded']]);
  assert.equal(x.saved.pending, false);
  assert.equal(f.counts.close, 0);
});

test('an owner settling after the engine answered leaves no marker and does not end the next request', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  const settle = gate('dispatch');
  f.allowed.after = settle.hold;
  const first = f.read(a, 1);
  await tick();
  await f.result(engine, 1);
  assert.equal(a.saved.pending, false);
  const second = f.read(a, 2);
  await tick();
  settle.open.shift()();
  await first;
  assert.equal(a.saved.pending, true, 'the second read is still outstanding');
  await f.result(engine, 2);
  settle.open.shift()();
  await second;
  assert.deepEqual(terminals(a), [['result', 1], ['result', 2]]);
  f.allowed.after = undefined;
  f.wake();
  await f.read(b, 1);
  assert.ok(!a.closed);
});

test('an owner evicted before a slow notice closes only the app that is still owed it', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const x = await f.open('app');
  await f.read(x, 1, 1);
  const notice = gate('error');
  f.allowed.before = notice.hold;
  f.now = 2;
  void f.read(a, 1);
  await tick();
  await f.result(engine, engine.sent.at(-1).id);
  f.wake();
  await f.read(a, 2);
  assert.ok(x.closed && !a.closed && !engine.closed);
});

test('one app cannot use up the authority calls of the others while its notices are slow', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  const notice = gate('error');
  f.allowed.before = notice.hold;
  const events = [];
  for (let id = 1; id <= 100 && !a.closed; id++) {
    events.push(f.read(a, id, 1));
    await tick();
    f.now = id + 1;
  }
  assert.ok(a.closed && notice.open.length <= 4);
  events.push(f.read(b, 1));
  await tick();
  await f.result(engine, engine.sent.at(-1).id);
  assert.deepEqual(terminals(b), [['result', 1]]);
  for (const go of notice.open) go();
  await Promise.all(events);
  assert.ok(!b.closed && !engine.closed);
  assert.equal(a.sent.length, 1);
});

test('an owner that rejects after a release still tells the app whose read expired', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const x = await f.open('app');
  await f.read(x, 1, 5);
  f.allowed.before = ({ stage }) => { if (stage === 'dispatch') f.now = 7; };
  f.allowed.after = ({ stage }) => { if (stage === 'dispatch') throw Error('synthetic owner fault'); };
  await f.read(a, 1);
  assert.ok(a.closed && !x.closed && !engine.closed);
  assert.deepEqual(errors(x), [[1, 'deadline_exceeded']]);
});

test('a refused result whose read was already pruned and reported is not reported again', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1, 5);
  let refuse;
  f.allowed.before = ({ stage }) => stage === 'result' && new Promise((r) => { refuse = r; });
  const settling = f.result(engine, 1);
  f.now = 7;
  await f.read(b, 1);
  assert.deepEqual(errors(a), [[1, 'deadline_exceeded']]);
  refuse('refuse');
  await settling;
  assert.equal(errors(a).length, 1);
  assert.ok(!a.closed);
});

test('a cancelled read is never reported as expired, at any stage', async () => {
  // Outstanding at the engine, then pruned by another event.
  let f = fixture();
  let [, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1, 5);
  await f.cancel(a, 1);
  f.now = 7;
  await f.read(b, 1);
  assert.deepEqual([a.sent.length, a.saved.pending, a.closed], [1, false, false]);
  assert.ok(!f.counts.authority.includes('error'), 'nothing to ask the owner');
  // Still waiting for dispatch, released late or refused late.
  for (const verdict of [undefined, 'refuse']) {
    f = fixture();
    [, a] = await connected(f);
    let release;
    f.allowed.before = ({ stage }) => stage === 'dispatch' && new Promise((r) => { release = r; });
    const pending = f.read(a, 1, 5);
    await f.cancel(a, 1);
    f.now = 7;
    release(verdict);
    await pending;
    assert.deepEqual([a.sent.length, a.saved.pending, a.closed, f.counts.dispatch], [1, false, false, 0]);
  }
  // Waiting for the notice itself.
  f = fixture();
  [, a] = await connected(f);
  await f.read(a, 1, 5);
  const notice = gate('error');
  f.allowed.before = notice.hold;
  f.now = 7;
  const next = f.read(a, 2);
  await f.cancel(a, 1);
  notice.open.shift()();
  await next;
  assert.deepEqual(errors(a), []);
  assert.ok(!a.closed);
});

test('the end of a cancelled read keeps the marker of a newer one', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const b = await f.open('app');
  await f.read(a, 1);
  await f.cancel(a, 1);
  await f.read(a, 2);
  await f.result(engine, 1);
  assert.equal(a.saved.pending, true);
  f.wake();
  await f.read(b, 1);
  assert.ok(a.closed, 'the second read was lost with the owner');
});

test('an owner settling after the deadline adds no second reply to a read it did release', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const settle = gate('dispatch');
  f.allowed.after = settle.hold;
  const first = f.read(a, 1, 5);
  await tick();
  f.now = 7;
  settle.open.shift()();
  await first;
  await f.result(engine, 1);
  assert.deepEqual(errors(a), [[1, 'deadline_exceeded']]);
  // Likewise for a result that was sent in time.
  f.allowed.after = undefined;
  await f.read(a, 2, 5);
  f.allowed.after = ({ stage }) => { if (stage === 'result') f.now = 20; };
  await f.result(engine, 2);
  assert.deepEqual(terminals(a), [['error', 1], ['result', 2]]);
});

test('a request still in admission keeps its turn and its marker', async () => {
  // Against the late settlement of an earlier, already answered request.
  let f = fixture();
  let [engine, a] = await connected(f);
  const settle = gate('dispatch'), admit = gate('dispatch');
  f.allowed.after = settle.hold;
  const first = f.read(a, 1);
  await tick();
  await f.result(engine, 1);
  f.allowed.before = admit.hold;
  const second = f.read(a, 2);
  settle.open.shift()();
  await first;
  assert.equal(a.saved.pending, true);
  f.allowed.after = undefined;
  const third = f.read(a, 3);
  assert.ok(a.closed, 'one request at a time');
  for (const go of admit.open) go();
  await Promise.all([second, third]);
  assert.equal(f.counts.dispatch, 1);
  // Against the notice of an earlier, expired request.
  f = fixture();
  [engine, a] = await connected(f);
  await f.read(a, 1, 5);
  const wait = gate('dispatch');
  f.allowed.before = wait.hold;
  f.now = 7;
  const next = f.read(a, 2);
  await tick();
  assert.deepEqual([errors(a).length, a.saved.pending], [1, true]);
  wait.open.shift()();
  await next;
  await f.result(engine, 2);
  assert.deepEqual([terminals(a), a.saved.pending], [[['error', 1], ['result', 2]], false]);
});

test('a result released after both its deadline and the app grant ended closes the app', async () => {
  const f = fixture();
  const engine = await f.open('engine');
  const a = await f.open('app', { expires: 50 });
  await f.read(a, 1, 5);
  f.allowed.before = ({ stage }) => { if (stage === 'result') f.now = 60; };
  await f.result(engine, 1);
  assert.ok(a.closed && !engine.closed);
  assert.equal(a.sent.length, 1);
});

test('a grant that expires while a notice waits ends the app without the notice', async () => {
  for (const short of ['app', 'engine']) {
    const f = fixture();
    const engine = await f.open('engine', short === 'engine' ? { expires: 50 } : {});
    const a = await f.open('app', short === 'app' ? { expires: 50 } : {});
    await f.read(a, 1, 5);
    const notice = gate('error');
    f.allowed.before = notice.hold;
    f.now = 7;
    const event = f.result(engine, 1);
    await tick();
    f.now = 60;
    notice.open.shift()();
    await event;
    assert.ok(a.closed, short);
    assert.equal(a.sent.length, 1);
  }
});

test('a notice owed after a late refusal keeps the marker until it is sent', async () => {
  for (const stage of ['dispatch', 'result']) {
    const f = fixture();
    const [engine, a] = await connected(f);
    const notice = gate('error');
    f.allowed.before = (s) => {
      if (s.stage !== stage) return notice.hold(s);
      f.now = 7;
      return 'refuse';
    };
    const read = f.read(a, 1, 5);
    if (stage === 'result') await read;
    let ended = false;
    const event = (stage === 'result' ? f.result(engine, 1) : read).then(() => { ended = true; });
    await tick();
    assert.equal(ended, false, 'the event outlasts its own notice');
    assert.equal(notice.open.length, 1);
    assert.equal(a.saved.pending, true, stage);
    notice.open.shift()();
    await event;
    assert.deepEqual([errors(a), a.saved.pending, a.closed], [[[1, 'deadline_exceeded']], false, false]);
  }
});

test('an event outlasts the notices it found on arrival', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  await f.read(a, 1, 5);
  const notice = gate('error');
  f.allowed.before = notice.hold;
  f.now = 7;
  let ended = false;
  const event = f.result(engine, 1).then(() => { ended = true; });
  await tick();
  assert.equal(ended, false);
  notice.open.shift()();
  await event;
  assert.equal(errors(a).length, 1);
});

test('an app refused for a second outstanding read is closed before the notice of another settles', async () => {
  const f = fixture();
  const [engine, a] = await connected(f);
  const x = await f.open('app');
  await f.read(x, 1, 5);
  await f.read(a, 1);
  const dispatch = gate('dispatch'), notice = gate('error');
  f.allowed.before = (s) => dispatch.hold(s) ?? notice.hold(s);
  const second = f.read(a, 2);
  f.now = 7;
  dispatch.open.shift()();
  await tick();
  assert.equal(notice.open.length, 1);
  assert.ok(a.closed && !x.closed && !engine.closed);
  notice.open.shift()();
  await second;
  assert.deepEqual(errors(x), [[1, 'deadline_exceeded']]);
});

test('every kind of unsettled authority call counts against its own connection only', async () => {
  // Results that were sent, but whose owner has not settled.
  let f = fixture();
  let [engine, a] = await connected(f);
  let b = await f.open('app');
  const settle = gate('result');
  f.allowed.after = settle.hold;
  const events = [];
  for (const id of [1, 2, 3, 4]) {
    await f.read(a, id);
    events.push(f.result(engine, id));
    await tick();
  }
  assert.equal(terminals(a).length, 4);
  await f.read(b, 1);
  await f.read(a, 5);
  assert.ok(a.closed && !b.closed && !engine.closed);
  for (const go of settle.open) go();
  await Promise.all(events);
  // Neither dispatch nor notice settles: closed on the third expired read.
  f = fixture();
  [engine, a] = await connected(f);
  b = await f.open('app');
  const open = [];
  f.allowed.after = () => new Promise((r) => { open.push(r); });
  const reads = [];
  for (const id of [1, 2, 3]) {
    assert.ok(!a.closed);
    reads.push(f.read(a, id, 1));
    await tick();
    f.now = id + 1;
  }
  assert.ok(a.closed && !b.closed && !engine.closed);
  for (const go of open) go();
  await Promise.all(reads);
});
