import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { BrowseQuota, initialize, LIMITS } from './quota.mjs';

function fixture() {
  const db = new DatabaseSync(':memory:');
  const count = { reads: 0, writes: 0, writeBytes: 0, fences: 0, sends: 0, bytes: 0 };
  const f = { db, count, now: 100_000, mono: 100, tenant: true, service: true };
  const storage = {
    sql: { exec(query, ...args) {
      if (query.startsWith('UPDATE')) { count.writes++; count.writeBytes += args[0].byteLength; }
      if (!query.startsWith('SELECT')) {
        db.prepare(query).run(...args.map((a) => a instanceof ArrayBuffer ? new Uint8Array(a) : a));
        return;
      }
      count.reads++;
      return { one: () => {
        const rows = db.prepare(query).all(...args);
        if (rows.length !== 1) throw Error('singleton missing');
        return { ledger: rows[0].ledger.slice().buffer };
      } };
    } },
    transactionSync(fn) {
      db.exec('BEGIN');
      try {
        const value = fn();
        if (f.failCommit) throw Error('simulated failed commit');
        db.exec('COMMIT');
        if (f.advanceAfterCommit) { f.now++; f.mono++; }
        return value;
      } catch (e) { db.exec('ROLLBACK'); throw e; }
    },
  };
  initialize(storage);
  f.restart = () => {
    f.owner = new BrowseQuota(storage, {
      clock: () => f.now, monotonicClock: () => f.mono,
      withFence(context, cb) {
        count.fences++;
        if (f.delay) f.delay(context);
        if (f.tenant && f.service) { cb(); cb(); }
        else f.escaped = cb;
      },
      send(binding, id, payload) {
        count.sends++; count.bytes += payload.byteLength;
        f.last = { binding, id, payload };
        if (f.unknownDelivery) throw Error('simulated ambiguous send');
      },
    });
    f.route = f.owner.openRoute('synthetic_only_binding_123');
    return f.route;
  };
  f.restart();
  f.admit = (id, duration = 5000) => f.owner.admit(f.route, id, duration);
  f.release = (permit, length = 1) => f.owner.release(permit, new Uint8Array(length));
  f.tick = (n) => { f.now += n; f.mono += n; };
  f.bytesOnDisk = () => db.prepare('SELECT length(ledger) n FROM quota WHERE slot=1').get().n;
  return f;
}

const snapshot = (f) => ({ ...f.count });

test('admissions are aggregate across recipients, reconnect and reconstruction; exact cutoff', () => {
  const f = fixture();
  const other = f.owner.openRoute('synthetic_other_binding_1');
  for (let i = 1; i <= 60; i++) {
    assert.ok(f.admit(i));
    assert.ok(f.owner.admit(other, i, 1));
  }
  assert.equal(f.bytesOnDisk(), 252);
  assert.deepEqual(f.count, { reads: 120, writes: 120, writeBytes: 15_960, fences: 120, sends: 0, bytes: 0 });
  f.restart();
  f.tick(59_999);
  assert.equal(f.admit(1), null);
  assert.equal(f.count.writes, 120);
  f.tick(1);
  assert.ok(f.admit(2));
  assert.equal(f.bytesOnDisk(), 14);
  assert.ok(fixture().admit(1)); // separate tenant storage
});

test('eight MiB exactly via legal sends, rejection performs one keyed read and no writes', () => {
  const f = fixture();
  for (let i = 1; i <= 120; i++) assert.ok(f.release(f.admit(i), LIMITS.payload));
  f.tick(59_999);
  // Cannot yet admit; waiting for the boundary ages out bytes too. Instead use a
  // 5s admission/release offset to separate the two rolling cutoffs.
  const g = fixture();
  const first = Array.from({ length: 120 }, (_, i) => g.admit(i + 1));
  assert.ok(first.every(Boolean));
  g.tick(4_999);
  for (const p of first) assert.ok(g.release(p, LIMITS.payload));
  g.tick(55_001);
  for (let i = 121; i <= 128; i++) assert.ok(g.release(g.admit(i), LIMITS.payload));
  assert.equal(g.count.bytes, LIMITS.bytes);
  const excess = g.admit(129);
  const before = snapshot(g);
  assert.equal(g.release(excess, 1), false);
  assert.deepEqual(g.count, { ...before, reads: before.reads + 1, fences: before.fences + 1 });
  assert.equal(g.release(excess, 1), false);
  g.tick(4_998);
  assert.equal(g.release(g.admit(130), 1), false);
  g.tick(1);
  assert.ok(g.release(g.admit(131), 1));
  assert.equal(f.count.bytes, 120 * LIMITS.payload);
});

test('240 live release entries are reachable across 5s overlap; one batch per recipient', () => {
  const f = fixture();
  const first = Array.from({ length: 120 }, (_, i) => f.admit(i + 1));
  f.tick(4_999);
  for (const p of first) assert.ok(f.release(p));
  f.tick(55_001);
  const second = Array.from({ length: 120 }, (_, i) => f.admit(i + 121));
  for (const p of second) assert.ok(f.release(p));
  assert.equal(f.bytesOnDisk(), 1212);
  assert.equal(f.count.sends, 240);
  assert.equal(f.count.writes, 480);
  assert.equal(f.count.reads, 480);
  assert.equal(f.count.writeBytes, 265_680);
  const plan = f.db.prepare('EXPLAIN QUERY PLAN SELECT ledger FROM quota WHERE slot=1').get().detail;
  assert.match(plan, /SEARCH quota USING INTEGER PRIMARY KEY/);
});

test('packed ledger versus timestamp-index rows: SQL commands, write amplification and payload sizes', () => {
  const f = fixture();
  const db = new DatabaseSync(':memory:');
  db.exec('CREATE TABLE events (kind INTEGER NOT NULL, at INTEGER NOT NULL, n INTEGER NOT NULL, id INTEGER PRIMARY KEY); CREATE INDEX by_expiry ON events(at, kind)');
  const read = db.prepare('SELECT count(*) AS n, sum(n) AS bytes FROM events WHERE kind = ? AND at > ?');
  const prune = db.prepare('DELETE FROM events WHERE at <= ?');
  const insert = db.prepare('INSERT INTO events (kind, at, n) VALUES (?, ?, ?)');
  let deleted = 0, inserts = 0, reads = 0, pruneCalls = 0;
  const record = (kind, bytes) => {
    reads++;
    const live = read.get(kind, f.now - 60_000);
    assert.ok(kind ? (live.bytes ?? 0) + bytes <= LIMITS.bytes : live.n < LIMITS.admissions);
    pruneCalls++;
    deleted += prune.run(f.now - 60_000).changes;
    inserts += insert.run(kind, f.now, bytes).changes;
  };
  for (let burst = 0; burst < 3; burst++) {
    for (let i = 1; i <= 4; i++) {
      const p = f.admit(burst * 4 + i);
      record(0, 0);
      assert.ok(f.release(p, 512));
      record(1, 512);
    }
    f.tick(60_000);
  }
  assert.equal(f.count.reads, 24);
  assert.equal(f.count.writes, 24);
  assert.equal(f.count.writeBytes, 600);
  // Fixed-width argument comparison; SQLite's actual row/index encoding differs.
  assert.equal(inserts * (1 + 8 + 4), 312);
  assert.deepEqual({ reads, pruneCalls, inserts, deleted }, { reads: 24, pruneCalls: 24, inserts: 24, deleted: 16 });
  const pages = (d) => d.prepare('SELECT sum(payload) AS used, sum(pgsize) AS allocated FROM dbstat WHERE name != \'sqlite_schema\'').get();
  const packed = pages(f.db), indexed = pages(db);
  assert.equal(f.bytesOnDisk(), 36);
  assert.ok(packed.used < indexed.used);
  assert.ok(packed.allocated < indexed.allocated);
  console.log('SQLite dbstat current pages (bytes):', { packed, indexed });
});

test('duplicate, closed route, unavailable service, lost authority, cancellation and escaped fence never spend bytes', () => {
  const f = fixture();
  const p = f.admit(1);
  assert.equal(f.admit(1), null);
  const p2 = f.admit(2);
  f.owner.cancel(p2);
  assert.equal(f.release(p2), false);
  const p3 = f.admit(3);
  f.service = false;
  const before = snapshot(f);
  assert.equal(f.release(p), false);
  assert.equal(f.admit(4), null);
  f.escaped();
  assert.deepEqual(f.count, { ...before, fences: before.fences + 2 });
  f.service = true;
  f.tenant = false;
  assert.equal(f.release(p3), false);
  f.tenant = true;
  assert.equal(f.admit(4), null);
  const p5 = f.admit(5);
  f.owner.closeRoute(f.route);
  assert.equal(f.release(p5), false);
  assert.equal(f.admit(6), null);
  assert.equal(f.count.sends, 0);
  assert.equal(f.count.writes, 4);
});

test('ambiguous delivery remains charged once and stale permits cannot resume after reset', () => {
  const f = fixture();
  const p = f.admit(1);
  const pending = f.admit(2);
  f.unknownDelivery = true;
  assert.equal(f.release(p, 1234), false);
  assert.equal(f.release(p, 1234), false);
  assert.equal(f.count.writes, 3);
  assert.equal(f.count.bytes, 1234);
  const old = f.route;
  f.restart();
  assert.equal(f.owner.admit(old, 3, 1), null);
  assert.equal(f.release(pending), false);
  assert.equal(f.bytesOnDisk(), 20);
});

test('deadlines, clock rollover, failed commits and malformed ledgers safely reject', () => {
  const delayed = fixture();
  delayed.delay = () => { delayed.tick(1); };
  assert.equal(delayed.admit(1, 1), null);
  assert.equal(delayed.count.writes, 0);
  const f = fixture();
  const p = f.admit(1, 1);
  f.advanceAfterCommit = true;
  assert.equal(f.release(p), false); // deadline passed during the commit: no send
  assert.equal(f.count.writes, 2);
  assert.equal(f.count.sends, 0);
  const g = fixture();
  const q = g.admit(1);
  g.mono += 5000;
  assert.equal(g.release(q), false);
  assert.equal(g.count.writes, 1);
  g.restart(); g.now--;
  assert.equal(g.admit(1), null);
  assert.equal(g.count.writes, 1);
  const h = fixture();
  const r = h.admit(1);
  h.failCommit = true;
  assert.equal(h.release(r), false);
  assert.equal(h.bytesOnDisk(), 14);
  assert.equal(h.count.sends, 0);
  for (const damage of [blob => { blob[1] = 0; }, blob => { blob[3] = 241; },
    blob => { blob[12] = blob[13] = 255; }, blob => { new DataView(blob.buffer).setFloat64(4, Infinity); }]) {
    const j = fixture();
    assert.ok(j.admit(1));
    const blob = j.db.prepare('SELECT ledger FROM quota WHERE slot=1').get().ledger;
    damage(blob);
    j.db.prepare('UPDATE quota SET ledger=?').run(blob);
    assert.equal(j.admit(2), null);
    assert.equal(j.count.writes, 1);
  }
  const overflow = fixture();
  overflow.now = Number.MAX_SAFE_INTEGER;
  assert.equal(overflow.admit(1), null);
  assert.equal(overflow.count.writes, 0);
});

test('idle, invalid payload and overlong client identifiers do not touch SQL', () => {
  const f = fixture();
  f.tick(60_000);
  assert.equal(f.admit(0xffffffff + 1), null);
  assert.equal(f.release({}), false);
  assert.deepEqual(f.count, { reads: 0, writes: 0, writeBytes: 0, fences: 0, sends: 0, bytes: 0 });
  const p = f.admit(1);
  assert.equal(f.release(p, LIMITS.payload + 1), false);
  assert.equal(f.release(p, 1), false);
  assert.equal(f.release(f.admit(2), 0), false);
  assert.equal(f.count.writes, 2);
});
