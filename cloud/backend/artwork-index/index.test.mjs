import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { ArtworkIndex, limits, queries } from './index.mjs';

const key = n => n.toString(16).padStart(64, '0');
const setup = () => {
  const db = new DatabaseSync(':memory:');
  const calls = [];
  const storage = {
    sql: { exec(sql, ...args) {
      calls.push(sql);
      return { toArray: () => db.prepare(sql).all(...args).map(row => ({ ...row })) };
    } },
    transactionSync(fn) {
      db.exec('SAVEPOINT artwork');
      try { const result = fn(); db.exec('RELEASE artwork'); return result; }
      catch (error) { db.exec('ROLLBACK TO artwork; RELEASE artwork'); throw error; }
    },
  };
  const index = new ArtworkIndex(storage);
  index.initialize();
  calls.length = 0;
  return { db, storage, index, calls };
};
const request = (n, generation = 1, now = 100, maxStoredBytes = 4096) =>
  ({ index: key(n), generation, now, rightsUntil: now + 3000, maxStoredBytes });
const descriptor = ({ index, now, rightsUntil }) =>
  ({ index, createdAt: now, expiresAt: rightsUntil, digest: key(9999), tag: key(9998) });
const changes = db => db.prepare('SELECT total_changes() n').get().n;

function published(index, req) {
  const handle = index.reserve(req);
  assert.ok(handle);
  assert.equal(index.publish(handle, descriptor(req), req.maxStoredBytes, req.now), true);
  return handle;
}

test('joined lookup is one statement with two keyed searches and never hides blocked/malformed or failed storage', () => {
  const { db, index, calls } = setup();
  const req = request(42);
  assert.deepEqual(index.lookupOutcome(req.index, 1, 100), {kind:'confirmedAbsent'});
  assert.deepEqual(calls, [queries.lookupState]);
  const plan = db.prepare(`EXPLAIN QUERY PLAN ${queries.lookupState}`).all(1, 1, req.index).map(x=>x.detail);
  assert.equal(plan.length,2);
  assert.match(plan[0], /SEARCH b USING INTEGER PRIMARY KEY/);
  assert.match(plan[1], /SEARCH d USING INDEX .*generation=\? AND idx=\?.*LEFT-JOIN/);
  assert.deepEqual(index.lookupOutcome(req.index, 2, 100), {kind:'blocked'});
  const h = index.reserve(req);
  assert.deepEqual(index.lookupOutcome(req.index, 1, 100), {kind:'blocked'});
  assert.equal(index.publish(h,descriptor(req),req.maxStoredBytes,100),true);
  assert.equal(index.lookupOutcome(req.index, 1, 100).kind,'hit');
  assert.deepEqual(index.lookupOutcome(req.index, 1, req.rightsUntil), {kind:'blocked'});
  db.prepare("UPDATE art_descriptor SET digest='malformed'").run();
  assert.deepEqual(index.lookupOutcome(req.index, 1, 100), {kind:'blocked'});
  db.exec('DELETE FROM art_budget');
  assert.throws(()=>index.lookupOutcome(req.index, 1, 100),/not initialized/);
  db.exec('DROP TABLE art_descriptor');
  assert.throws(()=>index.lookupOutcome(req.index, 1, 100),/no such table/);
});

test('signed descriptor remains opaque; fenced lookup costs two exact reads, idle costs zero', () => {
  const { db, storage, index, calls } = setup();
  const req = request(1);
  const handle = index.reserve(req);
  assert.ok(handle);
  assert.equal(index.lookup(req.index, 1, 100), null);
  assert.equal(index.publish(handle, descriptor(req), req.maxStoredBytes, 101), true);
  const writes = changes(db);
  calls.length = 0;
  const wake = new ArtworkIndex(storage);
  assert.deepEqual(calls, []);
  assert.deepEqual(wake.lookup(req.index, 1, 102), { attempt: handle.attempt, generation: 1, ...descriptor(req) });
  assert.deepEqual(calls, [queries.budget, queries.byIndex]);
  assert.equal(wake.lookup(req.index, 1, req.rightsUntil), null);
  assert.equal(changes(db), writes);
  assert.equal(wake.invalidate(1), true);
  assert.equal(wake.invalidate(1), false);
  assert.equal(changes(db), writes + 1);
  assert.equal(wake.lookup(req.index, 1, 100), null);
  assert.equal(wake.lookup(req.index, 2, 100), null);
  assert.equal(wake.usage().objects, 1);
});

test('uncertain uploads remain charged; late cleanup cannot touch replacement', () => {
  const { index, db } = setup();
  const req = request(1);
  const old = index.reserve(req);
  const slot2 = index.reserve(request(2));
  assert.ok(slot2);
  assert.equal(index.reserve(request(3)), null);
  assert.equal(index.confirmDeletion(old), false);
  assert.equal(index.invalidate(1), true);
  assert.equal(index.publish(old, descriptor(req), 1000, 101), false);
  assert.equal(index.reserve(request(1, 2)), null);
  assert.equal(index.retireQuiesced(old), true);
  const budget = index.usage();
  assert.deepEqual(budget, {generation: 2, objects: 2, bytes: 10240, fills: 1});
  const writes = changes(db);
  assert.equal(index.retireQuiesced(old), false);
  assert.equal(index.confirmDeletion({...old, generation: 2}), false);
  assert.equal(changes(db), writes);
  const fresh = published(index, request(1, 2));
  assert.notEqual(fresh.attempt, old.attempt);
  assert.equal(index.confirmDeletion(old), true);
  assert.equal(index.confirmDeletion(old), false);
  assert.ok(index.lookup(req.index, 2, 101));
  assert.deepEqual(index.usage(), {generation: 2, objects: 2, bytes: 10240, fills: 1});
});

test('deadlines and quotas are hard; rollback prevents budget drift', () => {
  const { db, storage, index } = setup();
  const req = request(1);
  const handle = index.reserve(req);
  const writes = changes(db);
  const desc = descriptor(req);
  assert.equal(index.publish(handle, {...desc, expiresAt: desc.expiresAt + 1}, 1024, 100), false);
  assert.equal(index.publish(handle, desc, 4097, 100), false);
  assert.equal(index.publish(handle, desc, 4096, desc.expiresAt), false);
  assert.equal(index.publish(handle, {...desc, index: key(2)}, 4096, 100), false);
  assert.equal(index.reserve(req), null);
  assert.equal(changes(db), writes);
  db.exec(`CREATE TRIGGER rollback_budget BEFORE UPDATE ON art_budget BEGIN SELECT RAISE(ABORT, 'test rollback'); END`);
  assert.throws(() => index.reserve(request(2)), /rollback/);
  db.exec('DROP TRIGGER rollback_budget');
  assert.equal(db.prepare('SELECT count(*) n FROM art_descriptor').get().n, 1);
  assert.equal(index.usage().fills, 1);
  assert.equal(index.publish(handle, desc, 4096, 100), true);
  const wake = new ArtworkIndex(storage);
  for (let n = 2; n <= limits.objects; n++) published(wake, request(n, 1, 100, 1));
  assert.equal(wake.usage().objects, limits.objects);
  assert.equal(wake.reserve(request(limits.objects + 1)), null);
  assert.equal(wake.reserve({...request(1), index: 'https://forbidden.invalid'}), null);

  const large = setup().index;
  const max = Math.floor(limits.bytes / (limits.blobBytes + limits.descriptorCharge));
  for (let n = 1; n <= max; n++) published(large, request(n, 1, 100, limits.blobBytes));
  assert.equal(large.reserve(request(max + 1, 1, 100, limits.blobBytes)), null);
  assert.equal(large.usage().bytes, max * (limits.blobBytes + limits.descriptorCharge));
});

test('bounded keysets include ties exactly once; stale cleanup never lists current rows', () => {
  const { index, db } = setup();
  const expectations = new Set();
  for (let n = 0; n < 70; n++) expectations.add(published(index, request(n)).attempt);
  assert.equal(index.nextExpiry(1), 3100);
  const list = (type, generation) => {
    let after = null;
    const found = new Set();
    const writes = changes(db);
    while (true) {
      const rows = index.cleanupPage({type, generation, now: 3100, after});
      assert.ok(rows.length <= limits.page);
      if (!rows.length) break;
      for (const row of rows) { assert.ok(!found.has(row.attempt)); found.add(row.attempt); }
      after = rows.at(-1);
    }
    assert.equal(changes(db), writes);
    return found;
  };
  assert.deepEqual(list('due', 1), expectations);
  index.invalidate(1);
  published(index, request(1, 2));
  assert.deepEqual(list('stale', 2), expectations);
  assert.equal(index.cleanupPage({type: 'due', generation: 1, now: 3100}), null);
  assert.equal(index.cleanupPage({type: 'due', generation: 2, now: 3100, limit: 33}), null);
});

test('a shorter signed deadline reindexes; equal publish and duplicates avoid churn', () => {
  const { index, calls, db } = setup();
  const req = request(1);
  const handle = index.reserve(req);
  const shorter = {...descriptor(req), expiresAt: req.rightsUntil - 1};
  assert.equal(index.publish(handle, shorter, 2048, 102), true);
  assert.equal(index.nextExpiry(1), shorter.expiresAt);
  assert.equal(index.lookup(req.index, 1, shorter.expiresAt), null);
  const writes = changes(db);
  assert.equal(index.publish(handle, shorter, 2048, 102), false);
  assert.equal(changes(db), writes);
  calls.length = 0;
  published(index, request(2));
  assert.ok(calls.some(sql => sql.startsWith('UPDATE art_descriptor SET state = 1') && !sql.includes(', expires_at = ?')));
});

test('SQLite plans use one exact descriptor search and a covering ordered lifecycle range', () => {
  const { db } = setup();
  const plan = (sql, args) => db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...args).map(row => row.detail).join('; ');
  assert.match(plan(queries.byIndex, [1,key(1),100]), /SEARCH .*generation=\? AND idx=\?/);
  assert.match(plan(queries.exact, [key(1),1]), /SEARCH .*PRIMARY KEY/);
  for (const [sql,args] of [
    [queries.due, [2, 100, key(1), 3100, 32]], [queries.stale, [3, 2, 100, key(1), 32]], [queries.next, [2]],
  ]) {
    const detail = plan(sql, args);
    assert.match(detail, /SEARCH .*USING COVERING INDEX art_cleanup/);
    assert.doesNotMatch(detail, /SCAN|TEMP B-TREE/);
  }
});
