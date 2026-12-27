// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { bindLoginRecoveryReplay,bindLoginReplay,replaySchema } from './login-replay.mjs';
import { bindLocalPortalSessions,provisionLocalPortalSessions } from './portal-session.mjs';
import { sessionEraser } from './portal-storage.mjs';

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
  f.move(1003);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid','the clock has caught up');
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

test('same stable browser does not replace a live session; the finite cap is never refilled',async t=>{
  const f=fixture(t,{issueSlots:5});
  assert.ok(await f.issue(1));
  assert.equal(await f.issue(2,{...credentials,sessionId:id(102)}),false);
  assert.equal(f.remaining(),4);
  for(let i=3;i<=6;i++) assert.ok(await f.issue(i,{browser:id(100+i),sessionId:id(120+i)}));
  assert.equal(await f.issue(7,{browser:id(107),sessionId:id(127)}),false);
  assert.equal(f.remaining(),0);
  f.move(1002);
  assert.equal(await f.issue(8,{browser:id(108),sessionId:id(128)}),false);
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
  let plan,observationPlan,ordinaryIssue;
  const db={get isTransaction(){return f.db.isTransaction;},exec:(...args)=>f.db.exec(...args),prepare(text){
    const stmt=f.db.prepare(text);
    return {all(...args){
       if (text.startsWith('INSERT INTO portal_session(')) {
         ordinaryIssue={text,arity:args.length};plan=f.db.prepare('EXPLAIN QUERY PLAN '+text).all(...args);
       }
      if (text.startsWith('SELECT CAST(')) observationPlan=f.db.prepare('EXPLAIN QUERY PLAN '+text).all(...args);
      return stmt.all(...args);
    }};
  }};
  const alternate=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall:baseline,elapsed:0})});
  const m=marker(1);f.burn(m);
  const c=f.complete(m,{authority:alternate}), witness=await c.run();
  assert.ok(await alternate.issue(witness,{...credentials,expiresAt:baseline+1000},c.ctx));
  // Preserve the ordinary write SQL, not just its observable outcome.
  const primary="CAST(round(unixepoch('subsec') * 1000) AS INTEGER)";
  assert.deepEqual(ordinaryIssue,{arity:13,text:`INSERT INTO portal_session(digest,browser,subject,retire_at,tag,expires_at,purge_at)
 SELECT ?,?,?,?,?,?,? WHERE EXISTS(SELECT 1 FROM portal_session_profile WHERE singleton=1 AND pin=? AND remaining>0) AND EXISTS(SELECT 1 FROM login_replay WHERE retire_at=? AND tag=?) AND NOT EXISTS(SELECT 1 FROM portal_session INDEXED BY portal_session_browser
 WHERE browser IS NOT NULL AND browser=? AND expires_at>${primary})
 AND ${primary} >= ? AND ${primary} < ? ON CONFLICT DO NOTHING RETURNING 1 AS issued`});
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

test('recovery witness is mode- and context-bound; atomic issue preserves prior pair and conservatively fences live B',async t=>{
  const f=fixture(t),seen=[];
  const db={get isTransaction(){return f.db.isTransaction;},exec:(...args)=>f.db.exec(...args),prepare(text){
    const stmt=f.db.prepare(text);
    return {all(...args){if(text.startsWith('INSERT INTO portal_session(')) seen.push({text,args,
      plan:f.db.prepare('EXPLAIN QUERY PLAN '+text).all(...args).map(row=>row.detail).join('\n')});return stmt.all(...args);}};
  }};
  const localDigest=async(p,v)=>new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(`cassist:portal-local:v1:${p}:${v}`)));
  const bd=await localDigest('browser',browser),sd=await localDigest('session',sessionId),newId=id(201),nd=await localDigest('session',newId);
  const other=id(99),otherDigest=await localDigest('browser',other);
  // Present S owned by another browser: exact pair is invalid, not global S.
  f.db.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)').run(sd,otherDigest,'synthetic',baseline+100,
    Buffer.alloc(32,90),baseline+1000,baseline+1000);
  const old=()=>f.db.prepare('SELECT * FROM portal_session WHERE digest=?').get(sd),original=old();
  let calls=0;
  const owner=bindLocalPortalSessions(db,f.input,{clock:()=>({epoch:scope.epoch,wall:baseline,elapsed:0}),prepareCompletion,
    prepareRecovery({m,descriptor},context,priorDigest){return {claim(exact,fence){
      calls++;assert.deepEqual(exact,{...m,mode:'recover'});assert.equal(fence.mode,'recover');assert.equal(fence.low,baseline-2);assert.equal(fence.high,baseline+100);
      assert.deepEqual(fence.session,sd);assert.deepEqual(fence.binding,bd);return true;
    },verify:async ({claim})=>await claim(m,descriptor??{browser,priorDigest})?identity:null};}});
  async function witness(n,descriptor){const ctx=f.context(),priorDigest=await owner.recoveryDigest(sessionId,ctx),m=marker(n);f.burn(m);
    assert.equal(priorDigest,sd.toBase64({alphabet:'base64url',omitPadding:true}));
    const run=owner.bindRecoveryCompletion(ctx,{m,descriptor},sessionId),w=await run(scope.redirect+'?synthetic',browser);
    assert.equal(await run(scope.redirect+'?synthetic',browser),null);return {w,ctx,m};}
  const proposal={sessionId:newId,expiresAt:baseline+1000};
  assert.equal((await witness(1,{browser:other,priorDigest:'A'.repeat(43)})).w,null);assert.equal(calls,0);
  for(const kind of ['ordinary','context','proposal']) {
    const {w,ctx}=await witness(calls+2);assert.ok(w);
    if(kind==='ordinary') assert.equal(await owner.issue(w,{browser,...proposal},ctx),false);
    if(kind==='context') assert.equal(await owner.issueRecovery(w,proposal,f.context()),false);
    if(kind==='proposal') assert.equal(await owner.issueRecovery(w,{...proposal,browser},ctx),false);
    assert.equal(await owner.issueRecovery(w,proposal,ctx),false);
  }
  const ordinary=marker(20);f.burn(ordinary);
  const c=f.complete(ordinary,{authority:owner}),ordinaryWitness=await c.run();
  assert.ok(ordinaryWitness);assert.equal(await owner.issueRecovery(ordinaryWitness,proposal,c.ctx),false);
  assert.equal(await owner.issue(ordinaryWitness,{browser,...proposal},c.ctx),false);
  assert.equal(await owner.issueRecovery({},proposal,f.context()),false);
  // A different live session on B, even in the skew band, forbids replacement.
  const competing=Buffer.alloc(32,91);
  f.db.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)').run(competing,bd,'synthetic',baseline+100,
    Buffer.alloc(32,91),baseline-1,baseline+100);
  const denied=await witness(30);assert.equal(await owner.issueRecovery(denied.w,proposal,denied.ctx),false);
  f.db.prepare('UPDATE portal_session SET expires_at=? WHERE digest=?').run(baseline+1,competing);
  const live=await witness(32);assert.equal(await owner.issueRecovery(live.w,proposal,live.ctx),false);
  f.db.prepare('UPDATE portal_session SET expires_at=? WHERE digest=?').run(baseline-2,competing);
  const moved=await witness(33);
  f.db.prepare('UPDATE portal_session SET browser=?,expires_at=?,purge_at=? WHERE digest=?').run(bd,baseline-1,baseline+100,sd);
  assert.equal(await owner.issueRecovery(moved.w,proposal,moved.ctx),false);
  f.db.prepare('UPDATE portal_session SET browser=?,expires_at=?,purge_at=? WHERE digest=?').run(otherDigest,baseline+1000,baseline+1000,sd);
  const allowed=await witness(31);assert.ok(await owner.issueRecovery(allowed.w,proposal,allowed.ctx));
  assert.equal(await owner.issueRecovery(allowed.w,proposal,allowed.ctx),false);
  assert.deepEqual(old(),original);assert.equal(await owner.localStatusOutcome({browser:other,sessionId},f.context()),'current');
  assert.equal(f.remaining(),7);
  const {args,plan}=seen.at(-1),lo=baseline-2,hi=baseline+3,{pin}=f.db.prepare('SELECT pin FROM portal_session_profile').get();
  assert.deepEqual(args,[nd,bd,identity.subject,allowed.m.retireAt,Uint8Array.from(Buffer.from(allowed.m.tag,'base64url')),
    proposal.expiresAt,proposal.expiresAt,pin,allowed.m.retireAt,Uint8Array.from(Buffer.from(allowed.m.tag,'base64url')),
    bd,lo,lo,hi,pin,sd,bd,lo]);
  assert.match(plan,/SEARCH login_replay.*PRIMARY KEY.*retire_at=\? AND tag=\?/);
  assert.match(plan,/SEARCH portal_session.*COVERING INDEX portal_session_browser \(browser=\? AND expires_at>\?\)/);
  assert.match(plan,/SEARCH portal_session USING PRIMARY KEY/);assert.match(plan,/SEARCH portal_session_profile.*INTEGER PRIMARY KEY/);
  assert.doesNotMatch(plan,/SCAN (portal_session|login_replay)/);
});

test('recovery issue rolls back known-late slot reservation and never releases ambiguous commit',async t=>{
  for(const fault of ['late','lost']) {
    const f=fixture(t),m=marker(200),ctx=f.context();f.burn(m);
    let wall=baseline;
    const db={get isTransaction(){return f.db.isTransaction;},exec(text){
      f.db.exec(text);
      if(text==='COMMIT' && fault==='lost') throw Error('synthetic unknown acknowledgement');
    },prepare(text){const stmt=f.db.prepare(text);return {all(...args){
      const rows=stmt.all(...args);
      if(text.startsWith('UPDATE portal_session_profile') && fault==='late') wall=m.expiresAt;
      return rows;
    }};}};
    const owner=bindLocalPortalSessions(db,f.input,{clock:()=>({epoch:scope.epoch,wall,elapsed:wall-baseline}),prepareCompletion,
      prepareRecovery(_scope,_ctx,priorDigest){return {claim:()=>true,
        verify:async({claim})=>await claim(m,{browser,priorDigest})?identity:null};}});
    const witness=await owner.bindRecoveryCompletion(ctx,{},sessionId)(scope.redirect+'?synthetic',browser);
    assert.ok(witness);
    const proposal={sessionId:id(202),expiresAt:baseline+1000};
    assert.equal(await owner.issueRecovery(witness,proposal,ctx),false);
    assert.equal(await owner.issueRecovery(witness,proposal,ctx),false);
    assert.equal(f.remaining(),fault==='late'?8:7);
    assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,fault==='late'?0:1);
  }
});

test('expired sessions go with the next sign-in, four at a time, never one that may still be valid',async t=>{
  const f=fixture(t,{skewMs:10,issueSlots:30}), count=()=>f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n;
  const at=n=>({tag:id(n),expiresAt:baseline+3000,retireAt:baseline+3100});
  const signIn=async(n,expiresAt,again=false)=>{
    const m=at(n), creds={browser:id(100+n),sessionId:id(150+n+(again?50:0))};if (!again) f.burn(m);
    const c=f.complete(m,{binding:creds.browser});return f.owner.issue(await c.run(),{...creds,expiresAt},c.ctx);
  };
  // Kept until its sign-in can no longer be repeated, even if the session is over before.
  for (let n=1;n<=9;n++) assert.ok(await signIn(n,baseline+1000));
  f.move(2500);assert.ok(await signIn(10,baseline+3400));assert.equal(count(),10);
  assert.equal(await signIn(1,baseline+3400,true),false,'and it is not repeated');
  f.db.exec(`UPDATE portal_session SET retire_at=${baseline},purge_at=max(expires_at,${baseline})`);
  for (const [n,left] of [[11,7],[12,4],[13,4]]) {assert.ok(await signIn(n,baseline+3400));assert.equal(count(),left);}
  const personal=f.db.prepare('SELECT count(*) AS n FROM portal_session WHERE subject IS NOT NULL AND expires_at<=?').get(baseline+2500).n;
  assert.equal(personal,0,'no expired person is left');
  // To the moment, and with the clock uncertainty on the safe side.
  for (const [move,left] of [[3409,4],[3410,1]]) {
    const g=fixture(t,{skewMs:10}), old=g.db.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)');
    for (let i=1;i<=3;i++) old.run(Buffer.alloc(32,i),Buffer.alloc(32,i+10),'synthetic',baseline,Buffer.alloc(32,i+20),baseline+3400,baseline+3400);
    g.move(move);const m={tag:id(240),expiresAt:baseline+move+100,retireAt:baseline+move+200};g.burn(m);const c=g.complete(m);
    assert.ok(await g.owner.issue(await c.run(),{...credentials,expiresAt:baseline+move+1000},c.ctx));
    assert.equal(g.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,left,`${move}`);
  }
  // A sign-in that fails on the way removes nothing; one that is only refused may.
  const h=fixture(t,{skewMs:10});h.db.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)').run(Buffer.alloc(32,1),Buffer.alloc(32,2),'synthetic',baseline-9,Buffer.alloc(32,3),baseline-20,baseline-9);
  h.move(100);h.db.exec("CREATE TRIGGER deny_slot BEFORE UPDATE ON portal_session_profile BEGIN SELECT RAISE(ABORT,'fixture'); END;");
  const m={tag:id(241),expiresAt:baseline+300,retireAt:baseline+400};h.burn(m);const c=h.complete(m);
  assert.equal(await h.owner.issue(await c.run(),{...credentials,expiresAt:baseline+900},c.ctx),false);
  assert.equal(h.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,1);
  const plan=f.db.prepare('EXPLAIN QUERY PLAN DELETE FROM portal_session WHERE digest IN (SELECT digest FROM portal_session WHERE purge_at<=? ORDER BY purge_at,digest LIMIT 4)').all(baseline);
  assert.ok(plan.every(row=>!row.detail.includes('SCAN portal_session')),JSON.stringify(plan));
});

// One storage step (the lock, a write or the commit) takes `effect` time. The
// request clock and the database clock move together unless the effect says so.
function slowIssue(t,{step,effect,recover=false,expiresIn=5000,database=false}) {
  const f=fixture(t,{skewMs:10}), m={tag:id(210),expiresAt:baseline+expiresIn,retireAt:baseline+expiresIn+100};
  f.burn(m);
  let ms=0,wall=0,elapsed=0,armed=false;
  const now={advance(n){ms+=n;f.move(ms);},wall(n){wall+=n;},elapsed(n){elapsed+=n;},primary:f.primary};
  const read=f.db.prepare("SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER) AS t");
  const clock=database?()=>{const {t}=read.get();return {epoch:scope.epoch,wall:t,elapsed:t-baseline};}:
    ()=>({epoch:scope.epoch,wall:baseline+ms+wall,elapsed:ms+elapsed});
  const steps=[];
  const hit=name=>{if (armed) {steps.push(name);if (name===step) effect(now);}};
  const db={get isTransaction(){return f.db.isTransaction;},exec(sql){f.db.exec(sql);hit(sql);},prepare(sql){
    const stmt=f.db.prepare(sql);
    return {all(...args){const rows=stmt.all(...args);hit(sql.split(' ')[0]);return rows;}};
  }};
  const owner=bindLocalPortalSessions(db,f.input,{clock,prepareCompletion,prepareRecovery(_scope,_ctx,priorDigest){
    return {claim:()=>true,verify:async({claim})=>await claim(m,{browser,priorDigest})?identity:null};}});
  const ctx=f.context(), proposal={sessionId:id(211),expiresAt:baseline+1000};
  return {f,steps,rows:()=>f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n,
    status:()=>owner.localStatusOutcome({browser,sessionId:id(211)},f.context()),
    async run(){
      const run=recover?owner.bindRecoveryCompletion(ctx,{},sessionId):
        owner.bindCompletion(ctx,{m,accepted:identity,claim:async()=>true});
      const witness=await run(scope.redirect+'?synthetic',browser);
      assert.ok(witness);armed=true;
      const done=recover?await owner.issueRecovery(witness,proposal,ctx):await owner.issue(witness,{browser,...proposal},ctx);
      armed=false;return done;
    }};
}
const lock='BEGIN IMMEDIATE', modes=[false,true];

test('time that passes while waiting for the lock or a write is not clock skew: sign-in succeeds',async t=>{
  for (const recover of modes) for (const step of [lock,'DELETE','INSERT','UPDATE','COMMIT']) for (const delay of [0,11,25,250]) {
    const s=slowIssue(t,{recover,step,effect:now=>now.advance(delay)}), label=JSON.stringify({recover,step,delay});
    assert.equal(await s.run(),true,label);
    assert.deepEqual(s.steps,[lock,'DELETE','INSERT','UPDATE','COMMIT'],label);
    assert.equal(s.f.remaining(),7,label);assert.equal(s.rows(),1,label);
    assert.equal(await s.status(),'current',label);
  }
});

test('a delay past the request deadline or the sign-in expiry leaves no session and spends no slot',async t=>{
  const late=[
    {effect:now=>now.advance(1000)}, // request deadline
    {effect:now=>now.elapsed(1000)}, // monotonic deadline alone
    {expiresIn:100,effect:now=>now.advance(100)}, // the sign-in expires between two samples
    {expiresIn:100,effect:now=>now.advance(95)}, // within the clock uncertainty before expiry
  ];
  for (const recover of modes) for (const step of [lock,'DELETE','INSERT','UPDATE']) for (const [i,options] of late.entries()) {
    const s=slowIssue(t,{recover,step,...options}), label=JSON.stringify({recover,step,i});
    assert.equal(await s.run(),false,label);
    assert.equal(s.f.remaining(),8,label);assert.equal(s.rows(),0,label);
    assert.equal(s.steps.at(-1),'ROLLBACK',label);
  }
  // Known late only after the commit: the session exists but is never released.
  for (const recover of modes) {
    const s=slowIssue(t,{recover,step:'COMMIT',effect:now=>now.advance(1000)});
    assert.equal(await s.run(),false);assert.equal(s.f.remaining(),7);
  }
});

test('a clock that runs backwards between samples rolls back and disables the owner',async t=>{
  for (const recover of modes) for (const step of [lock,'DELETE','INSERT','UPDATE']) for (const kind of ['wall','elapsed']) {
    const s=slowIssue(t,{recover,step,effect:now=>{now.advance(25);now[kind](-26);}}), label=JSON.stringify({recover,step,kind});
    assert.equal(await s.run(),false,label);
    assert.equal(s.f.remaining(),8,label);assert.equal(s.rows(),0,label);
    assert.equal(await s.status(),'unavailable',label);
  }
});

test('real disagreement with the database clock is still refused beyond skewMs, also when it starts midway',async t=>{
  for (const recover of modes) for (const step of [lock,'INSERT']) for (const [offset,ok] of [[10,true],[11,false],[-10,true],[-11,false]]) {
    const s=slowIssue(t,{recover,step,effect:now=>{now.advance(25);now.primary(offset);}}), label=JSON.stringify({recover,step,offset});
    assert.equal(await s.run(),ok,label);
    assert.equal(s.f.remaining(),ok?7:8,label);assert.equal(s.rows(),ok?1:0,label);
  }
});

// The real replay claim and the real session owner on one database.
async function slowClaim(t,{recover,where='before',delay=0,offset=0,deadline=1000,expiresIn=1000}) {
  const f=fixture(t,{skewMs:10}), m={tag:id(220),expiresAt:baseline+expiresIn,retireAt:baseline+expiresIn+120};
  let ms=0;
  const clock=()=>({epoch:scope.epoch,wall:baseline+ms,elapsed:ms}), wait=()=>{ms+=delay;f.move(ms);};
  f.primary(offset);
  const port={prepare:text=>({bind:(...args)=>({text,args})}),async batch(statements){
    if (where==='before') wait();
    f.db.exec('BEGIN IMMEDIATE');
    const results=statements.map(({text,args},i)=>{
      const rows=f.db.prepare(text).all(...args.map(a=>a instanceof ArrayBuffer?new Uint8Array(a):a));
      const changes=f.db.prepare('SELECT changes() AS n').get().n;
      if (where==='between' && i===0) wait();
      return {success:true,results:rows,meta:{served_by_primary:true,total_attempts:1,changes,rows_read:0,rows_written:changes,size_after:1}};
    });
    f.db.exec('COMMIT');return results;
  }};
  const claim=(recover?bindLoginRecoveryReplay:bindLoginReplay)(port,{epoch:scope.epoch,clockSkewMs:10,arrivalMs:100,replyMs:200,
    minRetentionMs:120,maxRowsRead:64,maxBytes:1_000_000},{clock,reserve:()=>true});
  const owner=bindLocalPortalSessions(f.db,f.input,{clock,prepareCompletion,prepareRecovery:(_scope,_ctx,priorDigest)=>
    ({claim,verify:async({claim})=>await claim(m,{browser,priorDigest})?identity:null})});
  const ctx={signal:new AbortController().signal,deadline:baseline+deadline,elapsedDeadline:deadline};
  const run=recover?owner.bindRecoveryCompletion(ctx,{},sessionId):owner.bindCompletion(ctx,{m,accepted:identity,claim});
  const witness=await run(scope.redirect+'?synthetic',browser);
  return [witness!==null,f.db.prepare('SELECT count(*) AS n FROM login_replay').get().n];
}

test('waiting for storage does not refuse a sign-in claim, ordinary or recovery; its own limits do',async t=>{
  for (const recover of modes) {
    for (const where of ['before','between']) {
      for (const delay of [0,10,11,50,110]) assert.deepEqual(await slowClaim(t,{recover,where,delay}),[true,1],`${recover} ${where} ${delay}`);
      for (const late of [{delay:111},{delay:60,expiresIn:60}])
        assert.deepEqual(await slowClaim(t,{recover,where,...late}),[false,0],JSON.stringify({recover,where,...late}));
      // Past the request deadline nothing goes on; the recovery fence also leaves no marker.
      assert.deepEqual(await slowClaim(t,{recover,where,delay:60,deadline:60}),[false,recover?0:1]);
    }
    // A database clock ahead is accepted within the arrival window, one behind only within skewMs.
    for (const [offset,ok] of [[-11,false],[-10,true],[50,true],[110,true],[111,false]])
      assert.deepEqual(await slowClaim(t,{recover,offset}),[ok,Number(ok)],`${recover} ${offset}`);
  }
});

test('discard takes away exactly the one session, needs no clock and never frees its slot',async t=>{
  const f=fixture(t), other={browser:id(98),sessionId:id(99)};
  assert.ok(await f.issue(1));assert.ok(await f.issue(2,other));
  assert.equal(await f.issue(3,{...credentials,sessionId:id(102)}),false);
  for (const wrong of [id(103),browser,'x',null]) assert.equal(await f.owner.discard(wrong),false);
  assert.equal(await f.open({...f.input,clientId:'foreign'}).discard(sessionId),false);
  f.epoch('other');assert.equal(await f.owner.localStatus(credentials,f.context()),false); // the owner's clock is refused from now on
  assert.equal(await f.owner.discard(sessionId),true);assert.equal(await f.owner.discard(sessionId),false);
  f.epoch(scope.epoch);
  const fresh=f.open();
  assert.equal(await fresh.localStatusOutcome(credentials,f.context()),'invalid');
  assert.equal(await fresh.localStatusOutcome(other,f.context()),'current');
  assert.equal(f.remaining(),6);
  const m=marker(4);f.burn(m);const c=f.complete(m,{authority:fresh});
  assert.ok(await fresh.issue(await c.run(),{browser,sessionId:id(104),expiresAt:baseline+1000},c.ctx));
});

test('a request clock that stands still, as on Cloudflare, refuses safely; the database clock for both signs in',async t=>{
  const work=now=>now.advance(25), frozen=now=>{now.advance(25);now.wall(-25);now.elapsed(-25);};
  for (const recover of modes) for (const step of [lock,'INSERT']) {
    const still=slowIssue(t,{recover,step,effect:frozen});
    assert.equal(await still.run(),false);assert.equal(still.rows(),0);assert.equal(still.f.remaining(),8);
    const one=slowIssue(t,{recover,step,effect:work,database:true});
    assert.equal(await one.run(),true);assert.equal(one.rows(),1);
  }
});

test('a clock that steps back stops the owner for a limited time only, and no request goes on across it',async t=>{
  const minute=60_000, start=2*3_600_000;
  for (const step of [1,10_000,3_600_000]) {
    const f=fixture(t,{ttlMs:86_400_000,skewMs:10});f.move(start);
    const m={tag:id(230),expiresAt:baseline+start+minute,retireAt:baseline+start+minute+100};f.burn(m);
    const c=f.complete(m);assert.ok(await f.owner.issue(await c.run(),{...credentials,expiresAt:baseline+start+7_200_000},c.ctx));
    const status=()=>f.owner.localStatusOutcome(credentials,f.context()), old=f.context(), bound=f.owner.bindCompletion(old,{m,accepted:identity,claim:async()=>true});
    assert.equal(await status(),'current');
    f.move(start-step);assert.equal(await status(),'unavailable',`${step}`);
    const wait=Math.min(step,30_000);
    f.move(start-step+wait-1);assert.equal(await status(),'unavailable',`${step} still`);
    // Another step back begins the wait again.
    if (step===3_600_000) {f.move(start-step-5);assert.equal(await status(),'unavailable');f.move(start-step+29_994);assert.equal(await status(),'unavailable');f.move(start-step+29_995);}
    else {f.move(start-step+wait);assert.equal(await status(),'current');f.move(start-step);assert.equal(await status(),'unavailable','a second step');f.move(start-step+wait-1);assert.equal(await status(),'unavailable','waits as long again');f.move(start-step+wait);}
    assert.equal(await status(),'current',`${step} again`);
    assert.equal(await f.owner.localLogoutOutcome(credentials,f.context()),'revoked');
    if (step===3_600_000) assert.equal(await bound(scope.redirect+'?synthetic',browser),null,'a request from before has ended');
  }
  // A later step back waits its own time, whatever an earlier one was.
  const h=fixture(t,{skewMs:10}), state=()=>h.owner.localStatusOutcome(credentials,h.context());
  for (const [at,expected] of [[start,'invalid'],[start-3_600_000,'unavailable'],[start-3_570_000,'invalid'],[start,'invalid'],[start-60_000,'unavailable'],[start-30_001,'unavailable'],[start-30_000,'invalid']]) {
    h.move(at);assert.equal(await state(),expected,`${at-start}`);
  }
  // One request that is under way when the clock steps an hour back never ends in a session.
  const f=fixture(t,{skewMs:10,ttlMs:86_400_000});f.move(start);const m={tag:id(231),expiresAt:baseline+start+300_000,retireAt:baseline+start+300_100};f.burn(m);
  const ctx={signal:new AbortController().signal,deadline:baseline+start+15_000,elapsedDeadline:start+15_000};
  const witness=await f.owner.bindCompletion(ctx,{m,accepted:identity,claim:async()=>true})(scope.redirect+'?synthetic',browser);assert.ok(witness);
  f.move(start-3_600_000);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
  f.move(start-3_570_000);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid','the owner works again');
  assert.equal(await f.owner.issue(witness,{...credentials,expiresAt:baseline+start-3_500_000},ctx),false);assert.equal(f.remaining(),8);
  // A wrong set-up is not a moment that passes.
  const g=fixture(t);g.epoch('other');assert.equal(await g.owner.localStatusOutcome(credentials,g.context()),'unavailable');
  g.epoch(scope.epoch);g.move(minute);assert.equal(await g.owner.localStatusOutcome(credentials,g.context()),'unavailable');
});

test('the clean-up needs the database clock to agree, too',async t=>{
  const f=fixture(t,{skewMs:10});f.db.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)').run(Buffer.alloc(32,1),Buffer.alloc(32,2),'synthetic',baseline-500,Buffer.alloc(32,3),baseline-500,baseline-500);
  const rows=()=>f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n;
  for (const [offset,left] of [[11,1],[-11,1],[10,1]]) {
    f.primary(offset);assert.equal(await f.issue(offset+20),offset===10,`${offset}`);assert.equal(rows(),left);
  }
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM portal_session WHERE purge_at<?').get(baseline).n,0);
});

test('what was over stays over when the clock steps back, for this owner and for a new one',async t=>{
  const hour=3_600_000, start=3*hour;
  for (const fresh of [false,true]) {
    const f=fixture(t,{ttlMs:86_400_000,skewMs:10}), signIn=async(owner,n,creds,at,ttl)=>{
      f.move(at);const m={tag:id(n),expiresAt:baseline+at+300_000,retireAt:baseline+at+300_100};f.burn(m);
      const c=f.complete(m,{binding:creds.browser,authority:owner});return owner.issue(await c.run(),{...creds,expiresAt:baseline+at+ttl},c.ctx);
    };
    const short={browser:id(60),sessionId:id(61)}, long={browser:id(62),sessionId:id(63)}, out={browser:id(64),sessionId:id(65)};
    assert.ok(await signIn(f.owner,1,short,0,hour));assert.ok(await signIn(f.owner,2,out,0,86_400_000));
    assert.ok(await f.owner.localLogout(out,f.context()));assert.ok(await signIn(f.owner,3,long,start,86_400_000));
    assert.equal(await f.owner.localStatusOutcome(short,f.context()),'invalid');assert.equal(f.owner.transactionEpoch(f.context()),scope.epoch);
    // Two and a half hours back: the short one would be valid again.
    const owner=fresh?f.open():f.owner, at=start-2.5*hour, ask=creds=>owner.localStatusOutcome(creds,f.context());
    f.move(at);assert.equal(await ask(short),'unavailable');assert.equal(owner.transactionEpoch(f.context()),null);
    f.move(at+29_999);assert.equal(await ask(long),'unavailable');f.move(at+30_000);
    assert.equal(await ask(short),'invalid',`${fresh}`);assert.equal(await ask(out),'invalid');
    // Sign-ins that were under way have another seal; the next owner knows it as well.
    assert.equal(owner.transactionEpoch(f.context()),scope.epoch+'-1');assert.equal(f.open().transactionEpoch(f.context()),scope.epoch+'-1');
    assert.ok(await signIn(owner,4,{browser:id(66),sessionId:id(67)},at+40_000,hour));
  }
  // The clock had been a year ahead by mistake: nothing made then lasts a year.
  const f=fixture(t,{ttlMs:86_400_000,skewMs:10}), year=365*86_400_000;f.move(year);
  const m={tag:id(9),expiresAt:baseline+year+1000,retireAt:baseline+year+1100};f.burn(m);const c=f.complete(m);
  assert.ok(await f.owner.issue(await c.run(),{...credentials,expiresAt:baseline+year+86_400_000},c.ctx));
  f.move(1000);await f.owner.localStatusOutcome(credentials,f.context());f.move(31_000);
  assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid');
});

test('a request that began before a step back does not end in a session, however small the step',async t=>{
  for (const step of [1,40_000]) {
    const f=fixture(t,{ttlMs:86_400_000,skewMs:10});f.move(200_000);
    const m={tag:id(70),expiresAt:baseline+400_000,retireAt:baseline+400_100};f.burn(m);const c=f.complete(m), witness=await c.run();assert.ok(witness);
    f.move(200_000-step);assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'unavailable');
    f.move(200_000-step+Math.min(step,30_000));assert.equal(await f.owner.localStatusOutcome(credentials,f.context()),'invalid');
    assert.equal(await f.owner.issue(witness,{...credentials,expiresAt:baseline+300_000},c.ctx),false,`${step}`);
  }
  // The longest request, with a clock that is ahead by no more than the allowed difference.
  for (const [ahead,ok] of [[0,true],[10,true],[11,false]]) {
    const f=fixture(t,{skewMs:10}), end=baseline+15_000+ahead;
    assert.equal(await f.owner.localStatusOutcome(credentials,{signal:new AbortController().signal,deadline:end,elapsedDeadline:15_000}),ok?'invalid':'unavailable',`${ahead}`);
  }
});

test('a session that ended is not revived by a step back, also if nothing was cleaned up in between',async t=>{
  const f=fixture(t,{ttlMs:86_400_000,skewMs:10}), hour=3_600_000, m={tag:id(75),expiresAt:baseline+1000,retireAt:baseline+1100};f.burn(m);
  const c=f.complete(m);assert.ok(await f.owner.issue(await c.run(),{...credentials,expiresAt:baseline+hour},c.ctx));
  const ask=()=>f.owner.localStatusOutcome(credentials,f.context());
  f.move(hour+11);assert.equal(await ask(),'invalid');f.move(hour-59_989);assert.equal(await ask(),'unavailable');
  f.move(hour-29_989);assert.equal(await ask(),'invalid');
});

test('the answer to the restart is lost: the owner and the next one agree on the generation',async t=>{
  const f=fixture(t,{skewMs:10});f.move(100_000);let lose=false,now=100_000;
  const db={get isTransaction(){return f.db.isTransaction;},prepare:(...args)=>f.db.prepare(...args),exec(sql){f.db.exec(sql);if (sql==='COMMIT' && lose) {lose=false;throw Error('lost');}}};
  const owner=bindLocalPortalSessions(db,f.input,{prepareCompletion,clock:()=>({epoch:scope.epoch,wall:baseline+now,elapsed:now})}), epoch=()=>{try {return owner.transactionEpoch({...f.context(),deadline:baseline+now+1000,elapsedDeadline:now+1000});} catch {return 'lost';}};
  assert.equal(epoch(),scope.epoch);now=10_000;assert.equal(epoch(),null);now=40_000;lose=true;assert.equal(epoch(),'lost');
  assert.equal(epoch(),scope.epoch+'-2');f.move(40_000);assert.equal(f.open().transactionEpoch(f.context()),scope.epoch+'-2');
  for (const long of ['x'.repeat(23),7]) assert.equal(provisionLocalPortalSessions(f.db,{...f.input,epoch:long}),false);
  assert.throws(()=>f.open({...f.input,epoch:'x'.repeat(23)}),TypeError);
});

// An alarm as Cloudflare keeps it: one, and none while it is firing.
function alarms(t,options={}) {
  const day=86_400_000, f=fixture(t,{ttlMs:day,skewMs:10,issueSlots:40}), s={f,day,alarm:null,sets:0,gets:0,now:0,fail:null,hold:null};
  const storage={async getAlarm(){s.gets++;const at=s.alarm;await s.hold;return at;},setAlarm(at){s.sets++;if (s.fail==='throws') throw Error('storage');if (s.fail) return Promise.reject(Error('storage'));s.alarm=at;return Promise.resolve();}};
  s.start=()=>{s.eraser=sessionEraser({alarm(){}},storage,()=>baseline+s.now);
    s.own=bindLocalPortalSessions(f.db,f.input,{clock:()=>({epoch:scope.epoch,wall:baseline+s.now,elapsed:s.now}),prepareCompletion,eraser:s.eraser});};
  s.move=at=>{s.now=at;f.move(at);};
  s.context=()=>({signal:new AbortController().signal,deadline:baseline+s.now+1000,elapsedDeadline:s.now+1000});
  s.signIn=async(n,at=s.now)=>{s.move(at);const m={tag:id(n),expiresAt:baseline+at+1000,retireAt:baseline+at+1100};f.burn(m);
    const c=f.complete(m,{binding:id(n+50),authority:s.own,ctx:s.context()});return s.own.issue(await c.run(),{browser:id(n+50),sessionId:id(n+80),expiresAt:baseline+at+day},c.ctx);};
  s.people=()=>f.db.prepare('SELECT count(*) AS n FROM portal_session').get().n;
  s.fire=async erase=>{const at=s.alarm;s.alarm=null;s.move(at-baseline);await s.eraser.fired(erase??(()=>s.own.eraseExpired()));};
  s.start();return s;
}

test('one alarm: set by the first session only, deletes what is over within the day, then rests',async t=>{
  const s=alarms(t), {day}=s, hour=3_600_000;
  assert.ok(await s.signIn(1,0));assert.equal(s.alarm,baseline+day+20*hour);
  for (let n=2;n<=15;n++) assert.ok(await s.signIn(n,n*hour));
  assert.deepEqual([s.sets,s.gets],[1,1],'later sign-ins write no alarm');
  s.start();assert.ok(await s.signIn(16,40*hour));assert.deepEqual([s.sets,s.gets],[1,2],'after a start it is looked up once');
  await s.fire();assert.equal(s.people(),1,'all that were over are gone, not only four');assert.equal(s.alarm,baseline+40*hour+day+20*hour);
  // It fails: the runtime hears of it, another try comes in an hour, still within the day.
  await assert.rejects(s.fire(()=>{throw Error('storage');}),/storage/);assert.equal(s.people(),1);assert.equal(s.alarm,baseline+s.now+hour);
  assert.ok(s.alarm-(baseline+40*hour+day)<day);
  await s.fire();assert.equal(s.people(),0);assert.equal(s.alarm,null,'nobody left, nothing wakes up');
  assert.equal(s.f.db.prepare('SELECT count(*) AS n FROM login_replay').get().n,0);
  assert.equal(s.f.db.prepare('SELECT seen FROM portal_session_profile').get().seen,baseline+s.now,'the time is known without the markers');
  assert.ok(await s.signIn(17,s.now+1000));assert.equal(s.alarm,baseline+s.now+day+20*hour);
});

test('an object without an alarm() does not start',()=>{
  for (const object of [undefined,{},{alarm:true}]) assert.throws(()=>sessionEraser(object,{}),{name:'TypeError',message:'the object needs an alarm()'});
});

test('an alarm that could not be set is set by the next sign-in, and a failed one is reported',async t=>{
  for (const fail of ['rejects','throws']) {
    const s=alarms(t);s.fail=fail;assert.ok(await s.signIn(1,0),fail);assert.equal(s.alarm,null);
    s.fail=null;assert.ok(await s.signIn(2,1000));assert.notEqual(s.alarm,null,fail);
    assert.ok(await s.signIn(3,s.day));s.fail=fail;const at=s.alarm;await assert.rejects(s.fire(),/storage/,'the runtime tries again');
    s.fail=null;s.alarm=at;await s.fire();assert.equal(s.people(),1);assert.notEqual(s.alarm,null);await s.fire();assert.equal(s.people(),0);
  }
  // It fires while a sign-in is asking whether one is set.
  const s=alarms(t), gate=Promise.withResolvers();s.alarm=baseline+500;s.hold=gate.promise;
  const waiting=s.signIn(1,1000);await new Promise(setImmediate);s.alarm=null;await s.eraser.fired(()=>s.own.eraseExpired());
  gate.resolve();assert.ok(await waiting);assert.notEqual(s.alarm,null);
});

test('an alarm that was set while the clock was ahead does not stay a year away',async t=>{
  const year=365*86_400_000;
  for (const how of ['restart','new owner']) {
    const s=alarms(t);assert.ok(await s.signIn(1,year));assert.ok(s.alarm>baseline+year);
    s.move(1000);if (how==='new owner') s.start();
    await s.own.localStatusOutcome(credentials,s.context());s.move(31_000);await s.own.localStatusOutcome(credentials,s.context());
    assert.ok(await s.signIn(2,32_000),how);assert.equal(s.alarm,baseline+32_000+s.day+20*3_600_000,how);
  }
  // Sessions that go on across the step get a right one at once, without a new sign-in.
  const s=alarms(t);assert.ok(await s.signIn(1,0));s.alarm=baseline+year;s.start();
  s.move(100_000);assert.equal(await s.own.localStatusOutcome(credentials,s.context()),'invalid');
  await s.eraser.ready();s.move(10_000);await s.own.localStatusOutcome(credentials,s.context());s.move(40_000);await s.own.localStatusOutcome(credentials,s.context());
  assert.equal(s.alarm,baseline+s.day+20*3_600_000);
});

test('the alarm removes the markers of used login cookies, and both the running and a new owner know the time',async t=>{
  for (const fresh of [false,true]) {
    const s=alarms(t);assert.ok(await s.signIn(1,0));
    s.move(400_000);s.own.eraseExpired();assert.equal(s.f.db.prepare('SELECT count(*) AS n FROM login_replay').get().n,0);
    s.move(100_000);if (fresh) s.start();
    assert.equal(s.own.transactionEpoch(s.context()),null,'a step back, although nobody had asked for anything');
    s.move(130_000);assert.equal(s.own.transactionEpoch(s.context()),scope.epoch+'-1',`${fresh}`);
  }
});

test('an alarm is set again if it is more than 48 hours away, not before',async t=>{
  for (const [away,sets] of [[48*3_600_000,0],[48*3_600_000+1,1]]) {
    const s=alarms(t);s.alarm=baseline+1000+away;assert.ok(await s.signIn(1,1000));assert.equal(s.sets,sets,`${away}`);
  }
});
