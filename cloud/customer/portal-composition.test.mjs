// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {bindLoginReplay,replaySchema} from './login-replay.mjs';
import {exercisePortalOidc} from './portal-oidc.exercise.mjs';
import {bindPortalTransaction,portalTransactionTtl} from './portal-transaction.mjs';

// The private D1 port shape is simulated; the schema, SQL, transaction and
// protocol adapters are real. No socket, public handler or cookie parser.
function storage(t,clock,issuedAt,loseAcknowledgment) {
  const sql=new DatabaseSync(':memory:');
  t.after(()=>sql.close());
  sql.exec(replaySchema);
  sql.function('unixepoch', mode=>{
    assert.equal(mode,'subsec');return clock()/1000;
  });
  let batches=0;
  const db={prepare(text){return {bind:(...args)=>({text,args})};},async batch(statements){
    batches++;
    assert.equal(statements.length,2);
    assert.deepEqual(statements.map(s=>s.args.length),[2,5]);
    const [retireAt,tag,lower,upper,expiry]=statements[1].args;
    assert.equal(retireAt-expiry,120);
    assert.equal(tag.byteLength,32);
    assert.equal(expiry,issuedAt+portalTransactionTtl);
    assert.deepEqual(statements[0].args,[lower,upper]);
    assert.ok([retireAt,lower,upper,expiry].every(Number.isSafeInteger));
    sql.exec('BEGIN');
    let results;
    try {
      results=statements.map(({text,args})=>{
        const rows=sql.prepare(text).all(...args.map(a=>a instanceof ArrayBuffer?new Uint8Array(a):a));
        const {n:changes}=sql.prepare('SELECT changes() AS n').get();
        return {success:true,meta:{served_by_primary:true,total_attempts:1,changes,
          rows_read:0,rows_written:changes,size_after:4096},results:rows};
      });
      sql.exec('COMMIT');
    } catch (e) {sql.exec('ROLLBACK');throw e;}
    if (loseAcknowledgment && batches===1) throw Error('synthetic lost acknowledgment');
    return results;
  }};
  return {db,counts:()=>({batches,markers:sql.prepare('SELECT count(*) AS n FROM login_replay').get().n})};
}

async function browserFlow(t,fixture,loseAcknowledgment=false) {
  const f=fixture(), s=storage(t,f.clock,f.baseline,loseAcknowledgment);
  const epoch='fixture', retentionMs=120;
  const key=await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  const replayKey=await crypto.subtle.generateKey({name:'HMAC',hash:'SHA-256',length:256},false,['sign']);
  const profile={epoch,current:{id:'fixture',key,from:f.baseline-1,until:f.baseline+portalTransactionTtl},replayKey,retentionMs};
  let cookie=null, reservations=0;
  function bind(initiation) {
    const claim=bindLoginReplay(s.db,{epoch,clockSkewMs:10,arrivalMs:100,replyMs:200,
      minRetentionMs:retentionMs,maxRowsRead:64,maxBytes:1_048_576}, {
      clock:()=>({epoch,wall:f.clock(),elapsed:f.clock()-f.baseline}),reserve:cost=>{
        reservations++;
        assert.equal(cost.epoch,epoch);
        return true;
      },
    });
    const delivered=cookie; // each callback sees its own incoming cookie snapshot
    const tx=bindPortalTransaction(profile,{
      clock:f.clock,claim,stage(seal) {assert.ok(initiation && !cookie);cookie=seal;return true;},
      read() {assert.ok(!initiation);return delivered;},
    });
    return f.request(tx);
  }
  const callback=await f.initiate(bind(true));
  assert.ok(callback && typeof cookie==='string');
  assert.deepEqual(s.counts(),{batches:0,markers:0});
  return {...f,callback,complete:(url,browser)=>bind(false).complete(url,browser),
    state:()=>({...s.counts(),reservations})};
}

test('fresh browser request bindings compose sealed transaction, actual SQLite and synthetic OIDC',async t=>{
  await exercisePortalOidc(async ({fixture,browser,otherBrowser})=>{
    const f=await browserFlow(t,fixture);
    assert.equal(await f.complete(f.callback,otherBrowser),null);
    assert.equal(await f.complete(f.callback+'&state=duplicate',browser),null);
    assert.deepEqual(f.state(),{batches:0,markers:0,reservations:0});
    assert.equal(f.counts.token,0);
    const winners=(await Promise.all([f.complete(f.callback,browser),f.complete(f.callback,browser)])).filter(Boolean);
    assert.equal(winners.length,1);
    assert.equal(winners[0].subject,'synthetic-sub');
    assert.deepEqual(f.state(),{batches:2,markers:1,reservations:2});
    assert.deepEqual(f.counts,{discovery:2,token:1,jwks:1,put:0,take:0});
    assert.equal(await f.complete(f.callback,browser),null);
    assert.equal(f.counts.token,1);

    const expired=await browserFlow(t,fixture);
    expired.advance(portalTransactionTtl);
    assert.equal(await expired.complete(expired.callback,browser),null);
    assert.deepEqual(expired.state(),{batches:0,markers:0,reservations:0});
    assert.deepEqual(expired.counts,{discovery:1,token:0,jwks:0,put:0,take:0});

    const lost=await browserFlow(t,fixture,true);
    assert.equal(await lost.complete(lost.callback,browser),null);
    assert.deepEqual(lost.state(),{batches:1,markers:1,reservations:1});
    assert.equal(await lost.complete(lost.callback,browser),null);
    assert.deepEqual(lost.state(),{batches:2,markers:1,reservations:2});
    assert.deepEqual(lost.counts,{discovery:1,token:0,jwks:0,put:0,take:0});
  });
});
