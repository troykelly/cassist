// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { replaySchema } from './login-replay.mjs';
import { bindLocalPortalSessions,provisionLocalPortalSessions } from './portal-session.mjs';

const baseline=1_800_000_000_000;
const id=n=>Buffer.alloc(32,n).toString('base64url');
const browser=id(100), sessionId=id(101), credentials={browser,sessionId};
const scope={localQualification:true,epoch:'fixture',environment:'test',group:'portal-group',issuer:'https://issuer.invalid',
  clientId:'portal',redirect:'https://portal.invalid/_auth/callback',ttlMs:1000,skewMs:2,issueSlots:8};
const identity={environment:scope.environment,group:scope.group,issuer:scope.issuer,subject:'synthetic'};
const marker=n=>({tag:id(n),expiresAt:baseline+100,retireAt:baseline+200});
const prepareCompletion=({m,accepted,claim,skip})=>({claim,verify:async ({claim})=>skip||await claim(m)?accepted:null});
function fixture(t,options={}) {
  const db=new DatabaseSync(':memory:');t.after(()=>db.close());
  db.exec(replaySchema);
  let ms=baseline,primaryOffset=0,epoch=scope.epoch;
  db.function('unixepoch',mode=>{assert.equal(mode,'subsec');return (ms+primaryOffset)/1000;});
  const input={...scope,...options};
  assert.ok(provisionLocalPortalSessions(db,input));
  const clock=()=>({epoch,wall:ms,elapsed:Math.max(0,ms-baseline)});
  const open=(config=input,port=clock)=>bindLocalPortalSessions(db,config,{clock:port,prepareCompletion});
  const owner=open();
  function context(signal=new AbortController().signal){return {signal,deadline:ms+1000,elapsedDeadline:ms-baseline+1000};}
  function burn(m){db.prepare('INSERT INTO login_replay VALUES (?,?)').run(m.retireAt,Buffer.from(m.tag,'base64url'));}
  function complete(m,opts={}) {
    const {accepted=identity, claim=async()=>true, ctx=context(), binding=browser, authority=owner, skip=false}=opts;
    const run=authority.bindCompletion(ctx,{m,accepted,claim,skip});
    return {run:()=>run(scope.redirect+'?synthetic',binding),ctx};
  }
  async function issue(n, creds=credentials, opts={}) {
    const m=marker(n);burn(m);
    const {run,ctx}=complete(m,{...opts,binding:creds.browser});
    return owner.issue(await run(),{...creds,expiresAt:ms+1000},ctx);
  }
  return {db,input,open,owner,context,burn,complete,issue,move:value=>{ms=baseline+value;},
    primary:value=>{primaryOffset=value;},epoch:value=>{epoch=value;},
    remaining:()=>db.prepare('SELECT remaining FROM portal_session_profile').get().remaining};
}

test('local setup is explicit and immutable; invalid owner, forged witness and denied identity do no session writes',async t=>{
  const f=fixture(t);
  assert.equal(provisionLocalPortalSessions(f.db,f.input),false);
  assert.throws(()=>f.open({...scope,localQualification:false}));
  const m=marker(1);f.burn(m);
  for(const opts of [{accepted:null},{claim:async()=>false},{accepted:{...identity,group:'other'}},{skip:true}]) {
    const {run}=f.complete(m,opts);assert.equal(await run(),null);
  }
  assert.equal(await f.owner.issue({}, {...credentials,expiresAt:baseline+1000},f.context()),false);
  assert.equal(await f.owner.issue(null, {...credentials,expiresAt:baseline+1000},f.context()),false);
  const foreign=f.open({...scope,clientId:'foreign'}), {run,ctx}=f.complete(m,{authority:foreign});
  assert.equal(await foreign.issue(await run(),{...credentials,expiresAt:baseline+1000},ctx),false);
  assert.equal(f.remaining(),8);
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,0);
});

test('separate request capability and durable exact completion uniqueness, even after logout',async t=>{
  const f=fixture(t), m=marker(1);f.burn(m);
  const {run,ctx}=f.complete(m), witness=await run();
  assert.ok(witness);assert.deepEqual(Object.keys(witness),[]);assert.equal(await run(),null);
  const proposal={...credentials,expiresAt:baseline+1000};
  const secondOwner=f.open();
  assert.equal(await secondOwner.issue(witness,proposal,ctx),false);
  assert.deepEqual(await Promise.all([f.owner.issue(witness,proposal,ctx),f.owner.issue(witness,proposal,ctx)]),[true,false]);
  assert.ok(await f.owner.localStatus(credentials,f.context()));
  assert.equal(await f.owner.localStatus({...credentials,browser:id(99)},f.context()),false);
  assert.equal(await f.owner.localLogout({...credentials,browser:id(99)},f.context()),false);
  assert.ok(await secondOwner.localLogout(credentials,f.context()));
  assert.equal(await f.owner.localLogout(credentials,f.context()),false);
  assert.equal(await f.owner.localStatus(credentials,f.context()),false);
  const later=f.complete(m,{binding:id(98),authority:secondOwner});
  assert.equal(await secondOwner.issue(await later.run(),{browser:id(98),sessionId:id(102),expiresAt:proposal.expiresAt},later.ctx),false);
  const stored=f.db.prepare('SELECT browser,subject,length(digest) AS size FROM portal_session').get();
  assert.deepEqual({...stored},{browser:null,subject:null,size:32});
  assert.equal(f.remaining(),7);
});

test('typed local outcomes distinguish exact invalid pairs from unavailable authority',async t=>{
  const f=fixture(t);
  const status=(pair=credentials,ctx=f.context())=>f.owner.localStatusOutcome(pair,ctx);
  const logout=(pair=credentials,ctx=f.context())=>f.owner.localLogoutOutcome(pair,ctx);
  assert.equal(await status(), 'invalid');
  assert.equal(await logout(), 'invalid');
  assert.equal(await status(null), 'invalid');
  assert.equal(await logout({browser,sessionId:'malformed'}), 'invalid');
  assert.equal(await status(null,null), 'unavailable');
  const abort=new AbortController();abort.abort();
  assert.equal(await logout(null,f.context(abort.signal)), 'unavailable');
  assert.ok(await f.issue(1));
  const changes=()=>f.db.prepare('SELECT total_changes() AS n').get().n;
  const prior=changes();
  for(const pair of [{...credentials,browser:id(99)},{...credentials,sessionId:id(102)}]) {
    assert.equal(await status(pair), 'invalid');
    assert.equal(await logout(pair), 'invalid');
  }
  const foreign=f.open({...scope,clientId:'foreign'});
  assert.equal(await foreign.localStatusOutcome(credentials,f.context()), 'unavailable');
  assert.equal(await foreign.localLogoutOutcome(credentials,f.context()), 'unavailable');
  f.primary(10);
  assert.equal(await status(), 'unavailable');
  assert.equal(await logout(), 'unavailable');
  f.primary(0);
  assert.equal(changes(),prior);
  assert.equal(await status(), 'current');
  assert.equal(await logout(), 'revoked');
  const revoked=changes();
  assert.equal(await status(), 'invalid');
  assert.equal(await logout(), 'invalid');
  assert.equal(changes(),revoked);
  assert.equal(f.remaining(),7);
  assert.ok(await f.issue(2,{...credentials,sessionId:id(102)}));
  assert.equal(await logout(), 'invalid');
  assert.equal(await status({...credentials,sessionId:id(102)}), 'current');
});

test('typed expiry distinguishes a skew band from definite expiry and preserves active-primary logout',async t=>{
  const f=fixture(t);
  const other={browser:id(98),sessionId:id(99)};
  assert.ok(await f.issue(1));assert.ok(await f.issue(2,other));
  f.move(997);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'current');
  f.move(998);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
  assert.equal(await f.owner.localLogout(other,f.context()),true);
  f.move(1000);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
  assert.equal(await f.owner.localLogoutOutcome(credentials,f.context()),'unavailable');
  f.move(1002);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid');
  assert.equal(await f.owner.localLogoutOutcome(credentials,f.context()),'invalid');
  f.move(1001);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
  f.move(1003);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
});

test('typed logout denies rollback, ambiguous result and lost commit acknowledgement',async t=>{
  const f=fixture(t);assert.ok(await f.issue(1));
  let mode='observe';
  const db={get isTransaction(){return f.db.isTransaction;},exec(sql){
    f.db.exec(sql);if(mode==='commit' && sql==='COMMIT') throw Error('lost commit acknowledgement');
  },prepare(sql){
    const stmt=f.db.prepare(sql);
    return {all(...args){
      if (mode==='observe' && sql.startsWith('SELECT CAST(')) throw Error('storage unavailable');
      const rows=stmt.all(...args);
      if (mode==='ack' && sql.startsWith('UPDATE portal_session SET')) return [];
      return rows;
    }};
  }};
  const owner=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall:baseline,elapsed:0})});
  assert.equal(await owner.localStatusOutcome(credentials,f.context()),'unavailable');
  assert.equal(await owner.localLogoutOutcome(credentials,f.context()),'unavailable');
  mode='ack';assert.equal(await owner.localLogoutOutcome(credentials,f.context()),'unavailable');
  assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'current');
  mode='commit';assert.equal(await owner.localLogoutOutcome(credentials,f.context()),'unavailable');
  assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid');
  assert.equal(f.remaining(),7);
});

test('late local observations and logout acknowledgements never release an outcome',async t=>{
  const f=fixture(t);assert.ok(await f.issue(1));
  let wall=baseline,mode='observe';
  const db={get isTransaction(){return f.db.isTransaction;},exec(sql){
    f.db.exec(sql);if(mode==='commit' && sql==='COMMIT') wall=baseline+10;
  },prepare(sql){
    const stmt=f.db.prepare(sql);
    return {all(...args){
      const rows=stmt.all(...args);
      if (mode==='observe' && sql.startsWith('SELECT CAST(')) wall=baseline+10;
      return rows;
    }};
  }};
  const owner=()=>bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall,elapsed:wall-baseline})});
  const context=()=>({...f.context(),deadline:baseline+10,elapsedDeadline:10});
  assert.equal(await owner().localStatusOutcome(credentials,context()),'unavailable');
  wall=baseline;
  assert.equal(await owner().localLogoutOutcome(credentials,context()),'unavailable');
  assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'current');
  mode='commit';wall=baseline;
  assert.equal(await owner().localLogoutOutcome(credentials,context()),'unavailable');
  assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid');
});

test('missing burn, mismatched context, aborted completion, and exact expiry do not use slots',async t=>{
  const f=fixture(t), m=marker(1), p={...credentials,expiresAt:baseline+1000};
  let c=f.complete(m);assert.equal(await f.owner.issue(await c.run(),p,c.ctx),false);
  f.burn(m); c=f.complete(m);
  const wrong=await c.run();assert.equal(await f.owner.issue(wrong,p,f.context()),false);
  assert.equal(await f.owner.issue(wrong,p,c.ctx),false);
  const abort=new AbortController();c=f.complete(m,{ctx:f.context(abort.signal)});
  const witness=await c.run();abort.abort();assert.equal(await f.owner.issue(witness,p,c.ctx),false);
  c=f.complete(m);const late=await c.run();f.move(100);
  assert.equal(await f.owner.issue(late,p,c.ctx),false);
  assert.equal(f.remaining(),8);
  assert.equal(await f.owner.localStatus(credentials,f.context()),false);
});

test('primary skew, epoch movement and ambiguous commit fail closed without retry or slot refund',async t=>{
  const f=fixture(t), m=marker(1), p={...credentials,expiresAt:baseline+1000};
  f.burn(m);let c=f.complete(m); const skew=await c.run();f.primary(100);
  assert.equal(await f.owner.issue(skew,p,c.ctx),false);assert.equal(f.remaining(),8);f.primary(0);
  c=f.complete(m);const uncertain=await c.run();
  const db={get isTransaction(){return f.db.isTransaction;},prepare:(...args)=>f.db.prepare(...args),exec(sql){
    f.db.exec(sql);if(sql==='COMMIT') throw Error('synthetic lost acknowledgment');
  }};
  const alternate=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall:baseline,elapsed:0})});
  const pending=f.complete(m,{authority:alternate});
  const owned=await pending.run();assert.equal(await alternate.issue(owned,p,pending.ctx),false);
  assert.equal(await alternate.issue(owned,p,pending.ctx),false);assert.equal(f.remaining(),7);
  assert.equal(await f.owner.issue(uncertain,p,c.ctx),false);
  f.epoch('other'); assert.equal(await f.owner.localStatus(credentials,f.context()),false);
  f.epoch(scope.epoch); assert.equal(await f.owner.localStatus(credentials,f.context()),false);
});

test('same stable browser does not replace a live session; finite cap and four-row due purge never refill',async t=>{
  const f=fixture(t,{issueSlots:5});
  assert.ok(await f.issue(1));
  assert.equal(await f.issue(2,{...credentials,sessionId:id(102)}),false);
  assert.equal(f.remaining(),4);
  for(let i=3;i<=6;i++) assert.ok(await f.issue(i,{browser:id(100+i),sessionId:id(120+i)}));
  assert.equal(await f.issue(7,{browser:id(107),sessionId:id(127)}),false);
  assert.equal(f.remaining(),0);
  assert.equal(f.owner.prune(f.context()),0);
  f.move(1002);
  assert.equal(f.owner.prune(f.context()),4);
  assert.equal(f.owner.prune(f.context()),1);
  assert.equal(f.owner.prune(f.context()),0);
  assert.equal(f.remaining(),0);
  assert.equal(await f.open().localStatus(credentials,f.context()),false);
  assert.ok(f.db.prepare('EXPLAIN QUERY PLAN SELECT digest FROM portal_session WHERE purge_at<=? ORDER BY purge_at,digest LIMIT 4').all(baseline)
    .some(row=>row.detail.includes('COVERING INDEX portal_session_due')));
});

test('slot update failure rolls back the inserted session and a late commit acknowledgment never releases',async t=>{
  const f=fixture(t), proposal={...credentials,expiresAt:baseline+1000};
  f.db.exec(`CREATE TRIGGER deny_slot BEFORE UPDATE ON portal_session_profile BEGIN SELECT RAISE(ABORT,'fixture'); END;`);
  assert.equal(await f.issue(1),false);
  assert.equal(f.remaining(),8);
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,0);
  f.db.exec('DROP TRIGGER deny_slot');
  const db={get isTransaction(){return f.db.isTransaction;},prepare:(...args)=>f.db.prepare(...args),exec(sql){
    f.db.exec(sql);if(sql==='COMMIT') f.move(100);
  }};
  const alternate=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,
    wall:Math.round(f.db.prepare("SELECT unixepoch('subsec') AS t").get().t*1000), elapsed:0})});
  const m=marker(2);f.burn(m);
  const c=f.complete(m,{authority:alternate}), witness=await c.run();
  assert.equal(await alternate.issue(witness,proposal,c.ctx),false);
  assert.equal(f.remaining(),7);
  assert.equal(await alternate.issue(witness,proposal,c.ctx),false);
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,1);
});

test('actual issue plan uses exact burn and expiry range; expired/revoked browser history does not block replacement',async t=>{
  const f=fixture(t);
  const browserDigest=new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder()
    .encode(`cassist:portal-local:v1:browser:${browser}`)));
  const legacy=f.db.prepare('INSERT INTO portal_session VALUES(?,?,?,?,?,?,?)');
  for(let i=1;i<=120;i++) {
    legacy.run(Buffer.alloc(32,i),browserDigest,'synthetic',baseline+10,Buffer.alloc(32,i),baseline-1,baseline+10);
    legacy.run(Buffer.alloc(32,i+120),null,null,baseline+10,Buffer.alloc(32,i+120),baseline+1000,baseline+1000);
  }
  let plan,observationPlan;
  const db={get isTransaction(){return f.db.isTransaction;},exec:(...args)=>f.db.exec(...args),prepare(text){
    const stmt=f.db.prepare(text);
    return {all(...args){
      if (text.startsWith('INSERT INTO portal_session(')) plan=f.db.prepare('EXPLAIN QUERY PLAN '+text).all(...args);
      if (text.startsWith('SELECT CAST(')) observationPlan=f.db.prepare('EXPLAIN QUERY PLAN '+text).all(...args);
      return stmt.all(...args);
    }};
  }};
  const alternate=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall:baseline,elapsed:0})});
  const m=marker(1);f.burn(m);
  const c=f.complete(m,{authority:alternate}), witness=await c.run();
  assert.ok(await alternate.issue(witness,{...credentials,expiresAt:baseline+1000},c.ctx));
  assert.ok(plan.some(row=>/SEARCH login_replay.*PRIMARY KEY.*retire_at=\? AND tag=\?/.test(row.detail)));
  assert.ok(plan.some(row=>/SEARCH portal_session.*COVERING INDEX portal_session_browser \(browser=\? AND expires_at>\?\)/.test(row.detail)));
  assert.ok(!plan.some(row=>/SCAN (portal_session|login_replay)/.test(row.detail)));
  // A cookie delivered after its local logout does not authenticate, even after
  // another distinct completion signs in with the same stable browser binding.
  assert.ok(await alternate.localLogout(credentials,f.context()));
  assert.ok(observationPlan.some(row=>/SEARCH portal_session_profile.*INTEGER PRIMARY KEY/.test(row.detail)));
  assert.ok(observationPlan.some(row=>/SEARCH portal_session USING PRIMARY KEY \(digest=\?\)/.test(row.detail)));
  assert.ok(!observationPlan.some(row=>/SCAN (portal_session|login_replay)/.test(row.detail)));
  assert.ok(await f.issue(2,{...credentials,sessionId:id(250)}));
  assert.equal(await alternate.localStatus(credentials,f.context()),false);
  assert.ok(await alternate.localStatus({...credentials,sessionId:id(250)},f.context()));
});

test('expiry scrubs four active rows without removing later completion witnesses',async t=>{
  const f=fixture(t);
  assert.equal(f.owner.scrubExpired(f.context()),0);
  for(let i=1;i<=5;i++) {
    // Retention outlives the synthetic short session. Use the actual durable
    // issuance path with a fresh authenticated marker for each browser.
    const m={...marker(i),expiresAt:baseline+1500,retireAt:baseline+2000}, creds={browser:id(150+i),sessionId:id(160+i)};
    f.burn(m);const c=f.complete(m,{binding:creds.browser});
    assert.ok(await f.owner.issue(await c.run(),{...creds,expiresAt:baseline+1000},c.ctx));
  }
  assert.equal(f.owner.scrubExpired(f.context()),0);
  f.move(1002);
  assert.equal(f.owner.scrubExpired(f.context()),4);
  assert.equal(f.owner.scrubExpired(f.context()),1);
  assert.equal(f.owner.scrubExpired(f.context()),0);
  assert.equal(f.owner.prune(f.context()),0);
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session WHERE browser IS NULL AND subject IS NULL').get().n,5);
  const replay=f.complete({...marker(1),expiresAt:baseline+1500,retireAt:baseline+2000});
  assert.equal(await f.owner.issue(await replay.run(),{...credentials,expiresAt:baseline+1900},replay.ctx),false);
  assert.equal(f.remaining(),3);
  const plan=f.db.prepare(`EXPLAIN QUERY PLAN SELECT digest FROM portal_session INDEXED BY portal_session_expiry
    WHERE browser IS NOT NULL AND expires_at<=? ORDER BY expires_at,digest LIMIT 4`).all(baseline);
  assert.ok(plan.some(row=>row.detail.includes('INDEX portal_session_expiry')),JSON.stringify(plan));
  f.move(2002);
  assert.equal(f.owner.prune(f.context()),4);
  assert.equal(f.owner.prune(f.context()),1);
  assert.equal(f.remaining(),3);
});
