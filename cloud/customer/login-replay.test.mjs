// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { bindLoginReplay, bindLoginRecoveryReplay, replaySchema, reclaimSql, burnSql, recoveryBurnSql,
  leasedReplaySchema, leasedReplayReclaim, leasedReplayBurn, leasedRecoveryReplayBurn } from './login-replay.mjs';
import { provisionLocalPortalSessions } from './portal-session.mjs';

const base = 1_800_000_000_000;
const profile = Object.freeze({epoch:'fixture',clockSkewMs:10,arrivalMs:100,replyMs:200,
  minRetentionMs:120,maxRowsRead:64,maxBytes:1_048_576});
const marker = (n=1,expiresAt=base+1000,retireAt=expiresAt+120) => {
  const tag = Buffer.alloc(32); tag.writeUInt32BE(n);
  return {tag:tag.toString('base64url'),expiresAt,retireAt};
};

test('leased replay statements enforce exact lease, profile, prior pair and separate retirement',()=>{
  const db=new DatabaseSync(':memory:');
  try {
    // SQLite dispatches UDFs by arity; a zero-argument stub misses this call.
    db.function('unixepoch',mode=>{assert.equal(mode,'subsec');return base/1000;});
    assert.equal(db.prepare("SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER) AS ms").get().ms,base);
    db.exec(replaySchema);db.exec(leasedReplaySchema);
    db.exec(`CREATE TABLE portal_session_profile(singleton INTEGER PRIMARY KEY,pin TEXT);
      INSERT INTO portal_session_profile VALUES(1,'p');
      CREATE TABLE portal_binding_lease(digest BLOB PRIMARY KEY,expires_at INTEGER);
      CREATE TABLE portal_session(digest BLOB PRIMARY KEY,browser BLOB,expires_at INTEGER);`);
    const b=new Uint8Array(32).fill(1),s=new Uint8Array(32).fill(2),tag=new Uint8Array(32).fill(3), L=base+10000;
    db.prepare('INSERT INTO portal_binding_lease VALUES(?,?)').run(b,L);
    const a=[base+1000,tag,base-10,base+11,'p',b,L];
    for (const args of [[...a.slice(0,4),'wrong',b,L],[...a.slice(0,5),s,L],[...a.slice(0,6),L+1],
      [a[0],tag,base-11,base,...a.slice(4)]]) assert.deepEqual(db.prepare(leasedReplayBurn).all(...args),[]);
    db.prepare('INSERT INTO portal_session VALUES(?,?,?)').run(s,b,base+1);
    assert.deepEqual(db.prepare(leasedRecoveryReplayBurn).all(...a,s,b,base-10),[]);
    assert.equal(db.prepare('SELECT count(*) n FROM portal_leased_replay').get().n,0);
    const ordinary=[a[0],new Uint8Array(32).fill(7),...a.slice(2)];
    assert.deepEqual(db.prepare(leasedReplayBurn).all(...ordinary).map(row=>row.burned),[1]);
    assert.deepEqual(db.prepare(leasedReplayBurn).all(...ordinary),[]);
    db.exec('UPDATE portal_session SET expires_at=0');
    assert.deepEqual(db.prepare(leasedRecoveryReplayBurn).all(...a,s,b,base-10).map(row=>row.burned),[1]);
    assert.deepEqual(db.prepare(leasedReplayBurn).all(...a),[]);
    for(let n=1;n<=6;n++) {
      db.prepare('INSERT INTO portal_leased_replay VALUES(?,?)').run(base-n,new Uint8Array(32).fill(n));
      db.prepare('INSERT INTO login_replay VALUES(?,?)').run(base-n,new Uint8Array(32).fill(n));
    }
    assert.equal(db.prepare(leasedReplayReclaim).all(base-10,base+11).length,4);
    assert.equal(db.prepare('SELECT count(*) n FROM portal_leased_replay').get().n,4);
    assert.equal(db.prepare('SELECT count(*) n FROM login_replay').get().n,6);
    db.prepare(reclaimSql).run(base-10,base+11);
    assert.equal(db.prepare('SELECT count(*) n FROM portal_leased_replay').get().n,4);
  } finally {db.close();}
});

function fixture() {
  const sql = new DatabaseSync(':memory:');
  sql.exec(replaySchema);
  let primary=base, wall=base, elapsed=0, epoch=profile.epoch, permit=true;
  let fault=null, batchCount=0, prepared=[], reservations=[];
  const bindings=[];
  sql.function('unixepoch', mode => {
    assert.equal(mode,'subsec');return primary/1000;
  });
  const db = {prepare(text) {
    prepared.push(text);
    return {bind:(...args)=>({text,args})};
  },async batch(statements) {
    batchCount++;
    bindings.push(statements.map(s=>s.args));
    sql.exec('BEGIN');
    let results;
    try {
      results=statements.map(({text,args})=>{
        // D1 binds ArrayBuffer as BLOB; Node SQLite expects a view.
        const records=sql.prepare(text).all(...args.map(a=>a instanceof ArrayBuffer?new Uint8Array(a):a));
        const changes=sql.prepare('SELECT changes() AS n').get().n;
        return {success:true,meta:{served_by_primary:true,total_attempts:1,changes,
          rows_read:8,rows_written:changes,size_after:4096},results:records};
      });
      if (fault==='rollback') throw Error('synthetic rollback');
      sql.exec('COMMIT');
    } catch(e) {sql.exec('ROLLBACK');throw e;}
    if (fault==='lost') throw Error('synthetic lost acknowledgment');
    return typeof fault==='function'?fault(results):results;
  }};
  const open=(recovery=false)=>(recovery?bindLoginRecoveryReplay:bindLoginReplay)(db,profile,{clock:()=>({wall,elapsed,epoch}),reserve:cost=>{
    reservations.push(cost);return permit;
  }});
  return {sql,open,setPrimary:t=>{primary=t;},setWall:t=>{wall=t;},setElapsed:t=>{elapsed=t;},
    setEpoch:e=>{epoch=e;},deny:()=>{permit=false;},fault:f=>{fault=f;},
     batches:()=>batchCount,prepared,reservations,bindings,
    count:()=>sql.prepare('SELECT count(*) AS n FROM login_replay').get().n,
    seed:(at,n)=>sql.prepare('INSERT INTO login_replay VALUES (?,?)').run(at,Buffer.from(marker(n).tag,'base64url'))};
}

test('one committed winner, distinct same-expiry states, no repeat on the same port',async()=>{
  const f=fixture(), claim=f.open();
  assert.equal(await claim(marker()),true);
  assert.equal(await claim(marker(2)),false);
  assert.equal(await f.open()(marker()),false);
  assert.equal(await f.open()(marker(2)),true);
  assert.equal(f.count(),2);
  assert.equal(f.batches(),3);
  assert.deepEqual(f.prepared,[reclaimSql,burnSql,reclaimSql,burnSql,reclaimSql,burnSql]);
  const now="CAST(round(unixepoch('subsec') * 1000) AS INTEGER)";
  assert.equal(burnSql,`INSERT INTO login_replay(retire_at, tag)
SELECT ?, ? WHERE ${now} BETWEEN ? AND ? AND ${now} < ?
ON CONFLICT(retire_at, tag) DO NOTHING RETURNING 1 AS burned`);
  assert.deepEqual(f.bindings.map(batch=>batch.map(args=>args.length)),[[2,5],[2,5],[2,5]]);
  assert.deepEqual(f.reservations[0],{epoch:'fixture',batches:1,statements:2,rowsRead:128,rowsWritten:5,maxBytes:1_048_576});
});

test('recovery burn atomically rechecks exact pair and primary profile; bounded due reclaim still runs',async()=>{
  const f=fixture(),s=Buffer.alloc(32,1),b=Buffer.alloc(32,2);
  assert.ok(provisionLocalPortalSessions(f.sql,{localQualification:true,epoch:profile.epoch,environment:'test',group:'group',
    issuer:'https://issuer.invalid',clientId:'portal',redirect:'https://portal.invalid/_auth/callback',ttlMs:1000,skewMs:10,issueSlots:2}));
  const {pin}=f.sql.prepare('SELECT pin FROM portal_session_profile').get(),lo=base-10,hi=base+11;
  const fence={mode:'recover',low:lo,high:hi,pin,session:s,binding:b};
  const recoveryMarker={...marker(),mode:'recover'};
  const other=Buffer.alloc(32,3),seed=f.sql.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)');
  seed.run(s,b,'synthetic',base+200,other,base-1,base+200); // skew-band expiry
  for(let i=100;i<106;i++) f.seed(base-1,i);
  f.seed(base,106);f.seed(base+1,107);
  assert.equal(await f.open()(recoveryMarker,fence),false);
  assert.equal(await f.open()(recoveryMarker),false); // wrapper discards the fence
  assert.equal(await f.open(true)(marker(),fence),false);
  assert.equal(await f.open(true)(recoveryMarker,{signal:new AbortController().signal,deadline:hi,elapsedDeadline:1}),false);
  assert.equal(await f.open(true)(recoveryMarker,{...fence,mode:undefined}),false);
  assert.equal(f.count(),8);assert.deepEqual(f.reservations,[]);assert.deepEqual(f.prepared,[]);
  assert.equal(await f.open(true)(recoveryMarker,fence),false);
  assert.equal(f.count(),4); // 4 due removed, including no future entry
  assert.deepEqual(f.prepared,[reclaimSql,recoveryBurnSql]);
  const args=f.bindings[0][1];
  assert.deepEqual(args,[marker().retireAt,args[1],
    base-10,base+110,marker().expiresAt,lo,hi,pin,s,b,lo]);
  assert.deepEqual(new Uint8Array(args[1]),Uint8Array.from(Buffer.from(marker().tag,'base64url')));
  assert.equal(f.reservations[0].rowsRead,130);
  const plan=f.sql.prepare('EXPLAIN QUERY PLAN '+recoveryBurnSql).all(...args.map(a=>a instanceof ArrayBuffer?new Uint8Array(a):a)).map(r=>r.detail).join('\n');
  assert.match(plan,/SEARCH portal_session_profile(?: EXISTS)? USING INTEGER PRIMARY KEY/);
  assert.match(plan,/SEARCH portal_session USING PRIMARY KEY/);assert.doesNotMatch(plan,/SCAN (portal_session|login_replay)/);
  assert.equal(await f.open(true)(recoveryMarker,{...fence,pin:'foreign'}),false);
  assert.equal(f.count(),1); // future due boundary retained
  f.sql.prepare('UPDATE portal_session SET expires_at=?').run(lo);
  f.setPrimary(hi);
  assert.equal(await f.open(true)(recoveryMarker,fence),false); // profile exclusive boundary
  f.setPrimary(base);
  assert.equal(await f.open(true)(recoveryMarker,fence),true);
  assert.equal(await f.open(true)(recoveryMarker,fence),false);
  assert.equal(f.sql.prepare('SELECT remaining FROM portal_session_profile').get().remaining,2);
});

test('rollback vs lost commit are both denied; only uncommitted work can claim anew',async()=>{
  for (const fault of ['rollback','lost']) {
    const f=fixture(); f.fault(fault);
    assert.equal(await f.open()(marker()),false);
    assert.equal(f.count(),fault==='lost'?1:0);
    f.fault(null);
    assert.equal(await f.open()(marker()),fault==='rollback');
    assert.equal(f.count(),1);
  }
});

test('primary clock applies expiry and arrival limits inside the transaction',async()=>{
  for (const [offset,wins,cleaned] of [[-11,false,false],[-10,true,true],
    [99,true,true],[100,false,true],[101,false,true],[110,false,true],[111,false,false]]) {
    const f=fixture();f.setPrimary(base+offset);f.seed(base-20,100);
    assert.equal(await f.open()(marker(1,base+100)),wins,`at ${offset}ms`);
    assert.equal(f.count(),Number(wins)+Number(!cleaned),`at ${offset}ms`);
  }
});

test('cleanup removes at most four due rows and preserves the live tail',async()=>{
  const f=fixture();
  for(let n=100;n<110;n++) f.seed(base-1,n);
  f.seed(base,110);f.seed(base+1,111);
  assert.equal(await f.open()(marker()),true);
  assert.equal(f.count(),9);
  assert.equal(await f.open()(marker()),false);
  assert.equal(f.count(),5);
  assert.equal(await f.open()(marker()),false);
  assert.equal(f.count(),2);
  assert.equal(f.sql.prepare('SELECT count(*) AS n FROM login_replay WHERE retire_at <= ?').get(base).n,0);
});

test('invalid input, epoch or admission denies before any SQL',async()=>{
  for (const m of [{...marker(),tag:'x'}, {...marker(),tag:'A'.repeat(42)+'B'},
    marker(1,base),marker(1,base+300001),marker(1,base+100,base+219),marker(1,base+100,base+300101)]) {
    const f=fixture();assert.equal(await f.open()(m),false);assert.equal(f.batches(),0);
  }
  const f=fixture();f.deny();assert.equal(await f.open()(marker()),false);assert.equal(f.batches(),0);
  const other=fixture();other.setEpoch('restored');assert.equal(await other.open()(marker()),false);assert.equal(other.batches(),0);
});

test('a committed marker never releases a stale, rolled-back or paused caller',async()=>{
  for (const mutate of [f=>f.setEpoch('replaced'),f=>f.setWall(base-1),f=>f.setElapsed(-1),
    f=>f.setElapsed(201),f=>f.setWall(base+1000),f=>f.setWall(base+50)]) {
    const f=fixture();f.fault(r=>{mutate(f);return r;});
    assert.equal(await f.open()(marker()),false);
    assert.equal(f.count(),1);
  }
});

test('strict batch evidence rejects uncertain results including implicit retries',async()=>{
  for (const mutate of [r=>[],r=>[r[0]],r=>[...r,r[1]],r=>{r[0].success=1;return r;},
    r=>{r[0].meta.served_by_primary=false;return r;},r=>{r[1].meta.total_attempts=2;return r;},
    r=>{delete r[1].meta.total_attempts;return r;},r=>{r[0].meta.changes=5;return r;},
    r=>{r[1].meta.changes=0;return r;},r=>{r[1].results=[];return r;},
    r=>{r[1].results=[{burned:'1'}];return r;},r=>{r[1].results=[{burned:1,extra:0}];return r;},
    r=>{r[0].meta.rows_read=65;return r;},r=>{r[1].meta.rows_written=2;return r;},
    r=>{r[1].meta.size_after=1_048_577;return r;}]) {
    const f=fixture();f.fault(mutate);
    assert.equal(await f.open()(marker()),false);
    assert.equal(f.count(),1);
  }
});

test('SQLite schema rejects malformed stored keys; actual plan uses retirement range',t=>{
  const f=fixture();
  assert.throws(()=>f.sql.prepare('INSERT INTO login_replay VALUES (?,?)').run(1,'not a blob'));
  assert.throws(()=>f.sql.prepare('INSERT INTO login_replay VALUES (?,?)').run(1,Buffer.alloc(31)));
  assert.throws(()=>f.sql.prepare('INSERT INTO login_replay VALUES (?,?)').run(1.5,Buffer.alloc(32)));
  f.sql.exec('BEGIN');
  for (let i=0;i<10_000;i++) f.seed(base+(i<10?-1:1000),i+100);
  f.sql.exec('COMMIT');
  const details=f.sql.prepare(`EXPLAIN QUERY PLAN ${reclaimSql}`).all(base-10,base+110).map(r=>r.detail);
  t.diagnostic(details.join('; '));
  assert.ok(details.some(s=>/SEARCH login_replay USING PRIMARY KEY \(retire_at<\?\)/.test(s)),details.join('\n'));
  assert.ok(details.some(s=>/SEARCH login_replay USING PRIMARY KEY \(retire_at=\? AND tag=\?\)/.test(s)),details.join('\n'));
  assert.ok(!details.some(s=>/SCAN login_replay|USE TEMP B-TREE/i.test(s)),details.join('\n'));
});
