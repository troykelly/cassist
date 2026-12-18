// Local SQLite measurement only. Never contacts a provider or Cloudflare.
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { performance } from 'node:perf_hooks';
import { ArtworkIndex, queries } from './index.mjs';

const key = n => n.toString(16).padStart(64, '0');
function fixture(withIndex) {
  const db = new DatabaseSync(':memory:');
  new ArtworkIndex({ sql: {exec: sql => ({toArray: () => db.prepare(sql).all()})},
    transactionSync: op => op() }).initialize();
  if (!withIndex) db.exec('DROP INDEX art_cleanup');
  const insert = db.prepare(`INSERT INTO art_descriptor
    (attempt,generation,idx,state,charge,reserved_at,expires_at) VALUES (?,?,?,0,1025,0,?)`);
  db.exec('BEGIN');
  // Exact cap for one owner; the retired generations plus current together
  // still occupy at most 1,024 rows. Direct insertion isolates query plans.
  for (let i = 0; i < 1024; i++) insert.run(key(1024-i), i < 8 ? 1 : 2, key(i), i < 24 ? 100 : 1000);
  db.exec('COMMIT');
  return db;
}
const plan = (db, sql, args) => db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...args).map(row => row.detail);
const bytes = db => db.prepare(`SELECT page_count * page_size AS n FROM pragma_page_count(), pragma_page_size()`).get().n;
const loops = 5000;
const report = {};
for (const [name, sql, args] of [
  ['expiry', queries.due, [2, -1, '', 100, 32]],
  ['stale', queries.stale, [2, 0, -1, '', 32]],
  ['next', queries.next, [2]],
]) {
  report[name] = {};
  let expected;
  for (const [label, indexed] of [['withoutLifecycleIndex', false], ['indexed', true]]) {
    const db = fixture(indexed);
    const statement = db.prepare(sql);
    const rows = statement.all(...args);
    if (expected) assert.deepEqual(rows, expected); else expected = rows;
    const run = () => { for (let n=0; n<loops; n++) statement.all(...args); };
    run();
    const start = performance.now(); run();
    report[name][label] = {rows: rows.length, plan: plan(db, sql, args),
      meanMicroseconds: (performance.now() - start) * 1000 / loops, allocatedBytes: bytes(db)};
    db.close();
  }
}
console.log(JSON.stringify({sqlite: new DatabaseSync(':memory:').prepare('SELECT sqlite_version() AS v').get().v,
  physicalRows: 1024, loops, report}, null, 2));
