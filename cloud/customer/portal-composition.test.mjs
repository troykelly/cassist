// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {bindLoginReplay,bindLoginRecoveryReplay,replaySchema,recoveryBurnSql,burnSql,reclaimSql} from './login-replay.mjs';
import {createPortalHttp,bindPortalRawPairActions,bindPortalRawBrowserBinding,bindPortalRawRecovery} from './portal-http.mjs';
import {exercisePortalOidc} from './portal-oidc.exercise.mjs';
import {bindPortalTransaction,bindPortalRecoveryTransaction,portalTransactionTtl} from './portal-transaction.mjs';
import {bindLocalPortalSessions,provisionLocalPortalSessions,provisionLocalLeasedPortal} from './portal-session.mjs';

// The private D1 port shape is simulated; the schema, SQL, transaction and
// protocol adapters are real. No socket or public registration.
function storage(t,clock,issuedAt,loseAcknowledgment) {
  const sql=new DatabaseSync(':memory:');
  t.after(()=>sql.close());
  sql.exec(replaySchema);
  let primaryOffset=0;
  sql.function('unixepoch', mode=>{
    assert.equal(mode,'subsec');return (clock()+primaryOffset)/1000;
  });
  let batches=0;
  const db={prepare(text){return {bind:(...args)=>({text,args})};},async batch(statements){
    batches++;
    assert.equal(statements.length,2);
    const recovery=statements[1].text===recoveryBurnSql;
    assert.deepEqual(statements.map(s=>s.text),[reclaimSql,recovery?recoveryBurnSql:burnSql]);
    assert.deepEqual(statements.map(s=>s.args.length),[2,recovery?11:5]);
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
  // Never accept an independently supplied replay adapter here. Both ports
  // close over this exact SQLite connection, not merely matching profile IDs.
  const sessions=(config,ports)=>bindLocalPortalSessions(sql,config,ports);
  const recoveryReplay=(config,ports)=>bindLoginRecoveryReplay(db,config,ports);
  return {db,sql,sessions,recoveryReplay,primarySkew(ms){
    primaryOffset=ms;
    const {now}=sql.prepare("SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER) AS now").get();
    assert.ok(now===clock()+ms,'synthetic SQL primary clock offset not applied');
  },counts:()=>({batches,markers:sql.prepare('SELECT count(*) AS n FROM login_replay').get().n})};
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

async function httpFlow(t,f,loseAcknowledgment=false,denySession=false,bootstrap=false,recovery=false,crossed=false) {
  const origin=new URL(f.redirect).origin, s=storage(t,f.clock,f.baseline,loseAcknowledgment);
  const epoch='fixture',retentionMs=120;
  const key=await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  const replayKey=await crypto.subtle.generateKey({name:'HMAC',hash:'SHA-256',length:256},false,['sign']);
  const profile={epoch,current:{id:'fixture',key,from:f.baseline-1,until:f.baseline+portalTransactionTtl},replayKey,retentionMs};
  let attempts=0;
  const clock=()=>({epoch,wall:f.clock(),elapsed:f.clock()-f.baseline});
  const local={localQualification:true,epoch,environment:'test',group:'group',issuer:'https://issuer.invalid',
    clientId:'portal',redirect:f.redirect,ttlMs:60_000,skewMs:10,issueSlots:2};
  if (!denySession) assert.ok(provisionLocalPortalSessions(s.sql,local));
  const replayProfile={epoch,clockSkewMs:10,arrivalMs:100,replyMs:200,minRetentionMs:retentionMs,maxRowsRead:64,maxBytes:1_048_576};
  const replayPorts={clock,reserve:()=>true};
  const replay=()=>bindLoginReplay(s.db,replayProfile,replayPorts);
  const recoveryReplay=()=>s.recoveryReplay(replayProfile,replayPorts);
  const sessions=s.sessions(local,{clock,prepareCompletion({stage,read}) {
    return {claim:crossed?recoveryReplay():replay(),verify({target,browser,claim}) {
          return f.request(bindPortalTransaction(profile,{clock:f.clock,claim,stage,read})).complete(target,browser);
    }};
  },...(recovery?{prepareRecovery({stage,read},context,priorDigest){
    const ordinary=crossed?replay():null;
    return {claim:ordinary?marker=>ordinary(marker):recoveryReplay(),verify({target,browser,claim}){
      return f.request(bindPortalRecoveryTransaction(profile,{clock:f.clock,claim,stage,read},priorDigest)).complete(target,browser);
    }};
  }}:{})});
  const config={registered:true,origin,redirect:f.redirect,authorization:f.authorization,sessionTtlMs:60_000,requestTimeoutMs:10_000};
  const ports={
    clock:f.clock,elapsed:()=>f.clock()-f.baseline,
    bind(scope,context) {
      return {
        begin:f.request(bindPortalTransaction(profile,{clock:f.clock,claim:replay(),...scope})).begin,
        complete:sessions.bindCompletion(context,scope),
      };
    },
    issueSession({identity,...proposal},context) {
      attempts++;
      return sessions.issue(identity,proposal,context);
    },
  };
  if (recovery) Object.assign(ports,{
    recoveryStatus:sessions.localStatusOutcome,
    bindRecovery(scope,context,sessionId){
      return {async begin(browser){
        const priorDigest=await sessions.recoveryDigest(sessionId,context);
        return priorDigest?f.request(bindPortalRecoveryTransaction(profile,{clock:f.clock,claim:()=>false,...scope},priorDigest)).begin(browser):null;
      },complete:sessions.bindRecoveryCompletion(context,scope,sessionId)};
    },
    issueRecovery(identity,proposal,context){attempts++;return sessions.issueRecovery(identity,proposal,context);},
  });
  let handle;
  if (recovery) bindPortalRawRecovery({...config,localQualification:true,pairActions:true},{...ports,
    status:sessions.localStatusOutcome,logout:sessions.localLogoutOutcome,
  },fn=>{assert.equal(handle,undefined);handle=fn;});
  else if (bootstrap) bindPortalRawBrowserBinding(config,ports,fn=>{handle=fn;});
  else handle=createPortalHttp(config,ports);
  let pairHandle=handle;
  if (!recovery) assert.equal(bindPortalRawPairActions({registered:true,origin,requestTimeoutMs:10_000},{
    clock:f.clock,elapsed:()=>f.clock()-f.baseline,status:sessions.localStatusOutcome,logout:sessions.localLogoutOutcome,
  },fn=>{pairHandle=fn;}),undefined);
  async function pair(kind,jar,signal) {
    const target='/_auth/'+kind,outcomes=[];
    const response=await pairHandle(new Request(origin+target,{method:'POST',headers:{origin,cookie:jar},signal}),target,
      (...args)=>outcomes.push(args));
    assert.equal(response.status,303);
    assert.deepEqual([...response.headers],[['cache-control','no-store'],['location',origin+'/'],['referrer-policy','no-referrer']]);
    assert.equal(await response.text(),'');
    return outcomes;
  }
  function call(target,method='GET',jar='') {
    return handle(new Request(origin+target,{method,headers:{origin,...(method==='POST'?{'content-type':'application/x-www-form-urlencoded'}:{}),...(jar?{cookie:jar}:{})},
      ...(method==='POST'?{body:''}:{})}),target);
  }
  async function start(jar) {
    const r=await call('/_auth/login','POST',jar);
    assert.equal(r.status,303);
    const set=r.headers.getSetCookie();
    assert.equal(set.length,2);
    assert.ok(set[0].endsWith(`Max-Age=${bootstrap||recovery?86718:300}; Path=/; Secure; HttpOnly; SameSite=Lax`));
    assert.ok(set[1].endsWith('Max-Age=300; Path=/; Secure; HttpOnly; SameSite=Lax'));
    const url=f.authorize(r.headers.get('location'));
    return {target:url.slice(origin.length),jar:set.map(x=>x.split(';')[0]).join('; ')};
  }
  const context=()=>({signal:new AbortController().signal,deadline:f.clock()+10_000,
    elapsedDeadline:f.clock()-f.baseline+10_000});
  return {call,start,pair,origin,sessions,context,primarySkew:s.primarySkew,sql:s.sql,
    remaining:()=>s.sql.prepare('SELECT remaining FROM portal_session_profile').get().remaining,
    counts:()=>({...s.counts(),
    issued:denySession?0:s.sql.prepare('SELECT count(*) AS n FROM portal_session').get().n,attempts})};
}

async function exerciseBootstrap(t,fixture) {
  const f=fixture(), http=await httpFlow(t,f,false,false,true);
  async function first() {
    const r=await http.call('/_auth/login','POST');
    assert.equal(r.status,303);assert.equal(r.headers.get('location'),http.origin+'/');
    const set=r.headers.getSetCookie();assert.equal(set.length,1);
    assert.match(set[0],/^__Host-cassist-browser=[A-Za-z0-9_-]{43}; Max-Age=300; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
    return set[0].split(';')[0];
  }
  const expiryFixture=fixture(), expiry=await httpFlow(t,expiryFixture,false,false,true);
  const expired=await expiry.call('/_auth/login','POST');
  expiryFixture.advance(300_001); // model expiry by omitting B, not sending browser metadata
  const afterExpiry=await expiry.call('/_auth/login','POST');
  assert.equal(afterExpiry.headers.get('location'),expiry.origin+'/');
  assert.equal(afterExpiry.headers.getSetCookie().length,1);
  assert.notEqual(expired.headers.getSetCookie()[0],afterExpiry.headers.getSetCookie()[0]);
  assert.deepEqual(expiry.counts(),{batches:0,markers:0,issued:0,attempts:0});
  assert.deepEqual(expiryFixture.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
  const [a,b]=await Promise.all([first(),first()]);
  assert.notEqual(a,b);
  assert.deepEqual(http.counts(),{batches:0,markers:0,issued:0,attempts:0});
  assert.deepEqual(f.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
  // A and B are separately delivered first responses. Start with B, then
  // model late delivery of A and partial cookie delivery independently.
  const intent=await http.start(b);
  const [binder,transaction]=intent.jar.split('; ');
  assert.equal(binder,b);
  assert.deepEqual(f.counts,{discovery:1,token:0,jwks:0,put:0,take:0});
  for (const jar of [transaction,`${a}; ${transaction}`,b]) {
    const r=await http.call(intent.target,'GET',jar);
    assert.equal(r.headers.getSetCookie().length,0);
  }
  assert.deepEqual(http.counts(),{batches:0,markers:0,issued:0,attempts:0});
  assert.deepEqual(f.counts,{discovery:1,token:0,jwks:0,put:0,take:0});
  // Dropping only the renewal preserves the earlier same-value B. If still
  // present it correlates; its remaining life is not visible to the server.
  const newer=await http.start(b);
  assert.equal(newer.jar.split('; ')[0],b);
  assert.equal((await http.call(intent.target,'GET',newer.jar)).headers.getSetCookie().length,0);
  assert.equal((await http.call(newer.target,'GET',intent.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(f.counts,{discovery:2,token:0,jwks:0,put:0,take:0});
  const competing=await Promise.all([http.call(intent.target,'GET',intent.jar),http.call(newer.target,'GET',newer.jar)]);
  assert.deepEqual(competing.map(r=>r.headers.getSetCookie().length).sort(),[0,1]);
  const [session]=competing.flatMap(r=>r.headers.getSetCookie());
  assert.match(session,/^__Host-cassist-session=[A-Za-z0-9_-]{43}; Max-Age=60; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  assert.deepEqual(http.counts(),{batches:2,markers:2,issued:1,attempts:2});
  assert.deepEqual(f.counts,{discovery:4,token:2,jwks:2,put:0,take:0});
  assert.equal(http.remaining(),1);
  for (const jar of [`${b}; ${session.split(';')[0]}`,`${a}; ${session.split(';')[0]}`,session.split(';')[0]]) {
    assert.equal((await http.call('/_auth/login','POST',jar)).headers.getSetCookie().length,0);
    assert.equal((await http.call(intent.target,'GET',jar)).headers.getSetCookie().length,0);
  }
  assert.deepEqual(http.counts(),{batches:2,markers:2,issued:1,attempts:2});
  assert.deepEqual(f.counts,{discovery:4,token:2,jwks:2,put:0,take:0});
}

async function exerciseHttp(t,fixture) {
  const f=fixture(), http=await httpFlow(t,f), first=await http.start();
  assert.deepEqual(http.counts(),{batches:0,markers:0,issued:0,attempts:0});
  const second=await http.start(first.jar);
  // An old callback with newer cookies may not erase or rewrite any cookie.
  assert.equal((await http.call(first.target,'GET',second.jar)).headers.getSetCookie().length,0);
  assert.equal((await http.call(second.target+'&state=duplicate','GET',second.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(http.counts(),{batches:0,markers:0,issued:0,attempts:0});
  const responses=await Promise.all([http.call(second.target,'GET',second.jar),http.call(second.target,'GET',second.jar)]);
  assert.ok(responses.every(r=>r.status===303 && r.headers.get('location')===http.origin+'/' &&
    r.headers.get('cache-control')==='no-store' && r.headers.get('referrer-policy')==='no-referrer'));
  const sessions=responses.flatMap(r=>r.headers.getSetCookie());
  assert.ok(sessions.length===1 && /^__Host-cassist-session=[A-Za-z0-9_-]{43}; Max-Age=60; Path=\/; Secure; HttpOnly; SameSite=Lax$/.test(sessions[0]));
  assert.equal((await http.call(first.target,'GET',`${first.jar}; ${sessions[0].split(';')[0]}`)).headers.getSetCookie().length,0);
  assert.deepEqual(http.counts(),{batches:2,markers:1,issued:1,attempts:1});
  assert.deepEqual(f.counts,{discovery:3,token:1,jwks:1,put:0,take:0});
  const credentials={sessionId:sessions[0].split(';')[0].split('=')[1],browser:second.jar.split(';')[0].split('=')[1]};
  const activeJar=`${second.jar}; ${sessions[0].split(';')[0]}`;
  assert.equal(await http.sessions.localStatus(credentials,http.context()),true);
  assert.deepEqual(await http.pair('status',activeJar),[['status','current']]);
  const wrong={...credentials,browser:crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true})};
  assert.deepEqual(await http.pair('logout',activeJar.replace(credentials.browser,wrong.browser)),[['logout','invalid']]);
  assert.equal(await http.sessions.localStatusOutcome(credentials,http.context()),'current');
  http.primarySkew(100);
  assert.deepEqual(await http.pair('status',activeJar),[['status','unavailable']]);
  assert.deepEqual(await http.pair('logout',activeJar),[['logout','unavailable']]);
  http.primarySkew(0);
  const abort=new AbortController();abort.abort();
  assert.deepEqual(await http.pair('logout',activeJar,abort.signal),[]);
  assert.equal(await http.sessions.localStatus(credentials,http.context()),true);
  assert.deepEqual(await http.pair('logout',activeJar),[['logout','revoked']]);
  assert.deepEqual(await http.pair('logout',activeJar),[['logout','invalid']]);
  assert.deepEqual(await http.pair('status',activeJar),[['status','invalid']]);
  assert.equal(await http.sessions.localStatus(credentials,http.context()),false);
  assert.equal(await http.sessions.localLogout(credentials,http.context()),false);
  assert.equal(http.remaining(),1);
  assert.deepEqual(http.counts(),{batches:2,markers:1,issued:1,attempts:1});

  const overlapFixture=fixture(), overlap=await httpFlow(t,overlapFixture);
  const a=await overlap.start();
  const b=await overlap.start(a.jar);
  // Two distinct sealed intents with the same pre-established browser. Keep
  // spare issuance capacity so the loser can only be denied by the live guard.
  const competing=await Promise.all([overlap.call(a.target,'GET',a.jar),overlap.call(b.target,'GET',b.jar)]);
  assert.deepEqual(competing.map(r=>r.headers.getSetCookie().length).sort(),[0,1]);
  assert.deepEqual(overlap.counts(),{batches:2,markers:2,issued:1,attempts:2});
  assert.equal(overlap.remaining(),1);
  assert.equal(overlapFixture.counts.token,2);

  for (const [mode,lost,deny,expected] of [['valid',true,false,0],['nonce',false,false,0],['valid',false,true,1]]) {
    const ff=fixture(mode), h=await httpFlow(t,ff,lost,deny), login=await h.start();
    assert.equal((await h.call(login.target,'GET',login.jar)).headers.getSetCookie().length,0);
    assert.equal((await h.call(login.target,'GET',login.jar)).headers.getSetCookie().length,0);
    assert.deepEqual(h.counts(),{batches:2,markers:1,issued:0,attempts:expected});
    assert.equal(ff.counts.token,lost?0:1);
  }
}

async function exerciseRecovery(t,fixture) {
  const f=fixture(),h=await httpFlow(t,f,false,false,true,true);
  const value=n=>new Uint8Array(32).fill(n).toBase64({alphabet:'base64url',omitPadding:true});
  const b=`__Host-cassist-browser=${value(17)}`,prior=`__Host-cassist-session=${value(18)}`,pair=b+'; '+prior;
  const digest=async(p,v)=>new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(`cassist:portal-local:v1:${p}:${v}`)));
  const bd=await digest('browser',value(17)),sd=await digest('session',value(18));
  async function recover(flow,provider,jar=pair){
    const r=await flow.call('/_auth/recover','POST',jar),set=r.headers.getSetCookie();
    assert.equal(set.length,1);assert.match(set[0],/^__Host-cassist-login=.*; Max-Age=300; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
    const target=provider.authorize(r.headers.get('location')).slice(flow.origin.length);
    return {target,jar:jar+'; '+set[0].split(';')[0],tx:set[0].split(';')[0]};
  }
  const ordinary=await h.start(b),v2=await recover(h,f);
  for(const [target,jar] of [[ordinary.target,ordinary.jar+'; '+prior],[v2.target,b+'; '+v2.tx],
    [v2.target,b+'; __Host-cassist-session='+value(19)+'; '+v2.tx],
    [v2.target,'__Host-cassist-browser='+value(20)+'; '+prior+'; '+v2.tx]])
    assert.equal((await h.call(target,'GET',jar)).headers.getSetCookie().length,0);
  assert.deepEqual(h.counts(),{batches:0,markers:0,issued:0,attempts:0});assert.equal(f.counts.token,0);
  // Simulate a competing authoritative change after valid start, before claim.
  const existing={tag:new Uint8Array(32).fill(23),expire:f.baseline+30,retire:f.baseline+100};
  h.sql.prepare('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)').run(sd,bd,'synthetic',existing.retire,existing.tag,existing.expire,existing.retire);
  assert.equal((await h.call('/_auth/recover','POST',pair)).headers.getSetCookie().length,0);
  assert.equal((await h.call(v2.target,'GET',v2.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(h.counts(),{batches:1,markers:0,issued:1,attempts:0});assert.equal(f.counts.token,0);
  // Exact unburned T can be deliberately re-presented after definite pair expiry.
  h.sql.prepare('UPDATE portal_session SET expires_at=? WHERE digest=?').run(f.baseline-10,sd);
  const old=h.sql.prepare('SELECT * FROM portal_session WHERE digest=?').get(sd);
  const result=await h.call(v2.target,'GET',v2.jar),set=result.headers.getSetCookie();
  assert.equal(set.length,1);assert.match(set[0],/^__Host-cassist-session=/);
  const fresh=set[0].split(';')[0];
  assert.deepEqual(h.sql.prepare('SELECT * FROM portal_session WHERE digest=?').get(sd),old);
  assert.equal((await h.call(v2.target,'GET',v2.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(h.counts(),{batches:3,markers:1,issued:2,attempts:1});assert.equal(h.remaining(),1);
  assert.equal(f.counts.token,1);
  assert.deepEqual(await h.pair('status',b+'; '+fresh),[['status','current']]);
  // Browser delivery/expiry is not trusted time: model a short old B falling
  // out of the cookie jar while the new S remains locally current.
  assert.equal((await h.call('/_auth/login','POST',fresh)).headers.getSetCookie().length,0);
  assert.equal((await h.call('/_auth/recover','POST',fresh)).headers.getSetCookie().length,0);
  assert.deepEqual(await h.pair('status',b+'; '+fresh),[['status','current']]);

  const raceFixture=fixture(),race=await httpFlow(t,raceFixture,false,false,true,true);
  const a=await recover(race,raceFixture),c=await recover(race,raceFixture);
  const winners=await Promise.all([race.call(a.target,'GET',a.jar),race.call(c.target,'GET',c.jar)]);
  assert.deepEqual(winners.map(r=>r.headers.getSetCookie().length).sort(),[0,1]);
  assert.deepEqual(race.counts(),{batches:2,markers:2,issued:1,attempts:2});assert.equal(race.remaining(),1);
  const lostFixture=fixture(),lost=await httpFlow(t,lostFixture,true,false,true,true),intent=await recover(lost,lostFixture);
  assert.equal((await lost.call(intent.target,'GET',intent.jar)).headers.getSetCookie().length,0);
  assert.equal((await lost.call(intent.target,'GET',intent.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(lost.counts(),{batches:2,markers:1,issued:0,attempts:0});assert.equal(lostFixture.counts.token,0);

  const crossFixture=fixture(),cross=await httpFlow(t,crossFixture,false,false,true,true,true);
  const v1Cross=await cross.start(b),v2Cross=await recover(cross,crossFixture);
  for(const {target,jar} of [v1Cross,v2Cross])
    assert.equal((await cross.call(target,'GET',jar)).headers.getSetCookie().length,0);
  assert.deepEqual(cross.counts(),{batches:0,markers:0,issued:0,attempts:0});
  assert.equal(crossFixture.counts.token,0);assert.equal(cross.remaining(),2);
}

async function exerciseLeased(t,fixture) {
  const epoch='leased-fixture', duration=86_720_000;
  const f=fixture();
  const origin=new URL(f.redirect).origin;
  const key=await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  const replayKey=await crypto.subtle.generateKey({name:'HMAC',hash:'SHA-256',length:256},false,['sign']);
  const tx={epoch,current:{id:'fixture',key,from:f.baseline-1,until:f.baseline+duration},replayKey,retentionMs:120};
  const bName='__Host-cassist-lease-browser',sName='__Host-cassist-lease-session',tName='__Host-cassist-lease-login';
  const opaque=n=>new Uint8Array(32).fill(n).toBase64({alphabet:'base64url',omitPadding:true});
  const expires=value=>new Date(Math.floor(value/1000)*1000).toUTCString();
  async function setup(f,attemptSlots=40,issueSlots=2) {
    const db=new DatabaseSync(':memory:');t.after(()=>db.close());
    let offset=0,lost=0;
    let nextCheckpoints;
    const primaryWrites={replayRetire:0,burn:0,issue:0};
    db.function('unixepoch',mode=>{assert.equal(mode,'subsec');return (f.clock()+offset)/1000;});
    function assertPrimary() {
      const {ms}=db.prepare("SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER) AS ms").get();
      assert.equal(ms,f.clock()+offset,'synthetic leased SQL primary clock diverged');
    }
    assertPrimary();
    const guarded={get isTransaction(){return db.isTransaction;},prepare(s){
      const statement=db.prepare(s);
      const kind=s.startsWith('DELETE FROM portal_leased_replay')?'replayRetire':
        s.startsWith('INSERT INTO portal_leased_replay')?'burn':s.startsWith('INSERT INTO portal_session(')?'issue':null;
      if (!kind) return statement;
      return {all(...args){assert.equal(db.isTransaction,true);primaryWrites[kind]++;return statement.all(...args);}};
    },exec(s){
      db.exec(s);
      if (s==='COMMIT' && lost>0 && --lost===0) throw Error('synthetic committed but reply lost');
    }};
    const local={localQualification:true,epoch,environment:'test',group:'group',issuer:new URL(f.authorization).origin,
      clientId:'portal',redirect:f.redirect,authorization:f.authorization,ttlMs:86_400_000,skewMs:10,issueSlots,mintSlots:2,attemptSlots};
    const ports={clock:()=>({epoch,wall:f.clock(),elapsed:f.clock()-f.baseline}),transaction:tx,
      bindOidc(seal,clock){
        const checkpoints=nextCheckpoints;
        nextCheckpoints=undefined;
        if (!checkpoints) return f.request({put:seal.put,take:seal.take,clock});
        const adapter=f.request({put:seal.put,clock,async take(input){
          const receipt=await seal.take(input);
          if (receipt) await checkpoints.burned.pause();
          return receipt;
        }});
        return {begin:adapter.begin,async complete(...args){
          const identity=await adapter.complete(...args);
          if (identity) await checkpoints.verified.pause();
          return identity;
        }};
      }};
    const owner=await provisionLocalLeasedPortal(guarded,local,ports);
    await assert.rejects(provisionLocalLeasedPortal(guarded,local,ports),/virgin database/);
    assert.equal(provisionLocalPortalSessions(db,local),false);
    const legacy=bindLocalPortalSessions(db,local,{clock:ports.clock,prepareCompletion(){assert.fail('unexpected legacy verification');}});
    const legacyContext={signal:new AbortController().signal,deadline:f.clock()+10000,elapsedDeadline:10000};
    assert.equal(await legacy.localStatusOutcome({browser:opaque(8),sessionId:opaque(9)},legacyContext),'unavailable');
    assert.equal(db.prepare("SELECT count(*) n FROM sqlite_schema WHERE name='login_replay'").get().n,0);
    const config={registered:true,localQualification:true,pairActions:true,leaseOwner:owner,origin,redirect:f.redirect,
      authorization:f.authorization,sessionTtlMs:86_400_000,requestTimeoutMs:10_000};
    let handler;
    bindPortalRawRecovery(config,{},fn=>{assert.equal(handler,undefined);handler=fn;});
    assert.throws(()=>bindPortalRawRecovery(config,{},()=>assert.fail('second owner')),/leased owner/);
    const request=(target,method,jar)=>new Request(origin+target,{method,headers:{origin,...(jar?{cookie:jar}:{})}});
    const call=(target,method='POST',jar='')=>handler(request(target,method,jar),target);
    const pair=async(kind,jar)=>{
      const target='/_auth/'+kind, seen=[];
      const r=await handler(request(target,'POST',jar),target,(...args)=>seen.push(args));
      assert.equal(r.status,303);assert.equal(r.headers.getSetCookie().length,0);
      return seen;
    };
    const count=table=>db.prepare('SELECT count(*) n FROM '+table).get().n;
    return {db,call,pair,skew:value=>{offset=value;assertPrimary();},lose:number=>{lost=number;},
      checkpointNext(points){assert.equal(nextCheckpoints,undefined);nextCheckpoints=points;},
      writes:()=>({...primaryWrites}),
      counts:()=>['portal_binding_lease','portal_leased_replay','portal_session'].map(count),
      remaining:()=>db.prepare('SELECT remaining FROM portal_binding_budget').get().remaining,
      issueSlots:()=>db.prepare('SELECT remaining FROM portal_session_profile').get().remaining};
  }
  function set(r,name,value) {
    const cookies=r.headers.getSetCookie();assert.equal(cookies.length,1);
    const parts=cookies[0].split('; ');
    assert.ok(parts[0].startsWith(name+'='));
    assert.deepEqual(parts.slice(1),[value,'Path=/','Secure','HttpOnly','SameSite=Lax']);
    return parts[0];
  }
  const none=async response=>assert.deepEqual((await response).headers.getSetCookie(),[]);
  async function start(h,f,jar,recovery=false) {
    const r=await h.call(recovery?'/_auth/recover':'/_auth/login','POST',jar);
    const T=set(r,tName,'Max-Age=300');
    return {target:f.authorize(r.headers.get('location')).slice(origin.length),jar:jar+'; '+T,T};
  }
  const h=await setup(f), L=f.baseline+duration;
  await none(h.call('/_auth/login'));
  await none(h.call('/_auth/bootstrap','POST','__Host-cassist-browser='+opaque(9)));
  const B=set(await h.call('/_auth/bootstrap'),bName,'Expires='+expires(L));
  assert.deepEqual(h.counts(),[1,0,0]);assert.equal(h.remaining(),1);
  await none(h.call('/_auth/bootstrap','POST',B));
  await none(h.call('/_auth/login','POST',B+'; __Host-cassist-session='+opaque(9)));
  const a=await start(h,f,B), prior=sName+'='+opaque(4);
  await none(h.call(a.target,'GET',a.jar+'; '+prior)); // leased sign-in never becomes recovery
  await none(h.call(a.target,'GET',a.T)); // no detached T
  assert.equal(f.counts.token,0);
  h.skew(11);await none(h.call(a.target,'GET',a.jar));h.skew(0);
  assert.deepEqual(h.counts(),[1,0,0]);assert.equal(f.counts.token,0);
  h.db.prepare('UPDATE portal_binding_lease SET expires_at=?').run(L-1);
  await none(h.call(a.target,'GET',a.jar)); // authentic T, changed authoritative L
  assert.deepEqual(h.counts(),[1,0,0]);assert.equal(f.counts.token,0);
  assert.equal(f.counts.discovery,1);assert.equal(f.counts.jwks,0);
  h.db.prepare('UPDATE portal_binding_lease SET expires_at=?').run(L);
  const finishes=await Promise.all([h.call(a.target,'GET',a.jar),h.call(a.target,'GET',a.jar)]);
  const issued=finishes.filter(r=>r.headers.getSetCookie().length);
  assert.equal(issued.length,1);assert.deepEqual(h.counts(),[1,1,1]);assert.equal(f.counts.token,1);
  const {expires_at:E}=h.db.prepare('SELECT expires_at FROM portal_session').get();
  assert.equal(E,f.baseline-10+86_400_000);
  const S=set(issued[0],sName,'Expires='+expires(E));
  assert.deepEqual(await h.pair('status',B+'; '+S),[['status','current']]);
  const open=await Promise.all([h.call('/_auth/bootstrap'),h.call('/_auth/bootstrap')]);
  assert.deepEqual(open.map(r=>r.headers.getSetCookie().length).sort(),[0,1]);
  assert.equal(h.remaining(),0);
  await none(h.call('/_auth/recover','POST',B+'; '+S));
  assert.deepEqual(await h.pair('logout',B+'; '+S),[['logout','revoked']]);
  assert.deepEqual(await h.pair('status',B+'; '+S),[['status','invalid']]);
  const recovery=await start(h,f,B+'; '+S,true);
  await none(h.call(recovery.target,'GET',B+'; '+recovery.T)); // leased recovery never becomes ordinary
  const result=await h.call(recovery.target,'GET',recovery.jar);
  const R=set(result,sName,'Expires='+expires(E));assert.notEqual(R,S);
  assert.deepEqual(h.counts(),[2,2,2]);assert.equal(f.counts.token,2);
  h.db.exec('DELETE FROM portal_binding_lease'); // deliberate missing-row fault, not an authority path
  assert.deepEqual(await h.pair('status',B+'; '+R),[['status','unavailable']]);
  assert.deepEqual(await h.pair('logout',B+'; '+R),[['logout','revoked']]);
  await none(h.call('/_auth/bootstrap'));assert.equal(h.remaining(),0);

  const edge=fixture(), e=await setup(edge,4), lease=edge.baseline+duration;
  const EB=set(await e.call('/_auth/bootstrap'),bName,'Expires='+expires(lease));
  edge.advance(duration-301_011);
  e.skew(0); // the SQL clock must follow the fixture's large jump too
  const edgeT=await start(e,edge,EB);
  edge.advance(1);
  await none(e.call('/_auth/login','POST',EB)); // full unclipped band exceeds stage cutoff
  edge.advance(portalTransactionTtl);
  await none(e.call(edgeT.target,'GET',edgeT.jar)); // no expiry or attempt-budget reset
  await none(e.call('/_auth/bootstrap'));assert.deepEqual(e.counts(),[1,0,0]);
  assert.equal(edge.counts.discovery,1);assert.equal(edge.counts.token,0);

  const lost=fixture(), l=await setup(lost,4);
  l.lose(1);await none(l.call('/_auth/bootstrap'));
  const LB=set(await l.call('/_auth/bootstrap'),bName,'Expires='+expires(lost.baseline+duration));
  const doomed=await start(l,lost,LB);
  l.lose(1);await none(l.call(doomed.target,'GET',doomed.jar));
  await none(l.call(doomed.target,'GET',doomed.jar));
  assert.deepEqual(l.counts(),[2,1,0]);assert.equal(l.remaining(),0);assert.equal(lost.counts.token,0);

  // Simulate a short remaining lease before staging, keeping the OIDC fixture
  // in token validity. This direct SQL mutation is not an authority operation.
  const capped=fixture(), c=await setup(capped);
  const CB=set(await c.call('/_auth/bootstrap'),bName,'Expires='+expires(capped.baseline+duration));
  c.db.prepare('UPDATE portal_binding_lease SET expires_at=?').run(capped.baseline+401_000);
  const cappedT=await start(c,capped,CB);
  const cappedResponse=await c.call(cappedT.target,'GET',cappedT.jar);
  const cappedE=c.db.prepare('SELECT expires_at E FROM portal_session').get().E;
  assert.equal(cappedE,capped.baseline+400_000);
  const CS=set(cappedResponse,sName,'Expires='+expires(cappedE));
  assert.deepEqual(await c.pair('logout',CB+'; '+CS),[['logout','revoked']]);
  const cappedRecovery=await start(c,capped,CB+'; '+CS,true);
  const cappedR=await c.call(cappedRecovery.target,'GET',cappedRecovery.jar);
  set(cappedR,sName,'Expires='+expires(cappedE));
  assert.deepEqual(c.db.prepare('SELECT expires_at E FROM portal_session ORDER BY E').all().map(r=>r.E),[cappedE,cappedE]);

  const issuedLost=fixture(), i=await setup(issuedLost);
  const IB=set(await i.call('/_auth/bootstrap'),bName,'Expires='+expires(issuedLost.baseline+duration));
  const intent=await start(i,issuedLost,IB);
  i.lose(2);await none(i.call(intent.target,'GET',intent.jar));
  assert.deepEqual(i.counts(),[1,1,1]);assert.equal(issuedLost.counts.token,1);
  await none(i.call(intent.target,'GET',intent.jar));assert.equal(issuedLost.counts.token,1);
  // Owner expiry cannot replenish a remaining mint slot even with no cookies.
  issuedLost.advance(2*duration);
  await none(i.call('/_auth/bootstrap'));assert.equal(i.remaining(),1);

  function barrier() {
    const entered=Promise.withResolvers(), resume=Promise.withResolvers();
    return {pause(){entered.resolve();return resume.promise;},release:resume.resolve,
      wait(result){return Promise.race([entered.promise,result.then(()=>assert.fail('callback ended before checkpoint'))]);}};
  }
  function paused(h,flow) {
    const burned=barrier(),verified=barrier();
    h.checkpointNext({burned,verified});
    const response=h.call(flow.target,'GET',flow.jar);
    return {response,burned,verified,release(){burned.release();verified.release();}};
  }
  const provider=f=>[f.counts.discovery,f.counts.token,f.counts.jwks];
  // SQLite records have a null prototype; compare the same data shape as the
  // expected post-logout projection without changing any field values.
  const sessions=h=>h.db.prepare('SELECT digest, browser, subject, expires_at FROM portal_session ORDER BY digest')
    .all().map(row=>({...row}));
  const markers=h=>h.db.prepare('SELECT hex(tag) AS tag FROM portal_leased_replay ORDER BY tag').all().map(r=>r.tag);
  async function overlap(kind) {
    const f=fixture(),h=await setup(f,40,3),E=f.baseline-10+86_400_000;
    const B=set(await h.call('/_auth/bootstrap'),bName,'Expires='+expires(f.baseline+duration));
    const original=await start(h,f,B);
    const S=set(await h.call(original.target,'GET',original.jar),sName,'Expires='+expires(E));
    const prior=B+'; '+S;
    const [originalTag]=markers(h);
    assert.deepEqual(await h.pair('logout',prior),[['logout','revoked']]);
    const [revoked]=sessions(h);
    assert.equal(revoked.browser,null);assert.equal(revoked.subject,null);
    const recover=await start(h,f,prior,true);
    const contender=await start(h,f,kind==='two-recovery'?prior:B,kind==='two-recovery');
    assert.notEqual(recover.T,contender.T);assert.notEqual(recover.target,contender.target);
    assert.deepEqual(provider(f),[4,1,1]);
    if (kind==='two-recovery') {
      // A different canonical prior S on the same B cannot claim this envelope.
      const presented=S.slice(sName.length+1);
      const wrongS=(presented.startsWith('A')?'E':'A')+presented.slice(1);
      const writes=h.writes();
      await none(h.call(recover.target,'GET',B+'; '+sName+'='+wrongS+'; '+recover.T));
      assert.deepEqual(h.writes(),writes);
      assert.deepEqual(markers(h),[originalTag]);assert.deepEqual(provider(f),[4,1,1]);
    }
    const ordinaryFirst=kind==='ordinary-first';
    const first=paused(h,ordinaryFirst?contender:recover);
    let second;
    try {
      await first.burned.wait(first.response);
      const firstBurn=markers(h);
      assert.equal(firstBurn.length,2);assert.ok(firstBurn.includes(originalTag));
      assert.deepEqual(provider(f),[4,1,1]);
      assert.deepEqual(sessions(h),[revoked]);assert.equal(h.issueSlots(),2);
      assert.deepEqual(await h.pair('status',prior),[['status','invalid']]);
      assert.deepEqual(await h.pair('logout',prior),[['logout','unavailable']]);
      if (!ordinaryFirst) {
        second=paused(h,contender);
        await second.burned.wait(second.response);
        const both=markers(h);
        assert.equal(new Set(both).size,3);assert.ok(firstBurn.every(tag=>both.includes(tag)));
        assert.deepEqual(provider(f),[4,1,1]);
      }
      first.burned.release();
      await first.verified.wait(first.response);
      assert.deepEqual(provider(f),[5,2,2]);
      if (second) {
        second.burned.release();
        await second.verified.wait(second.response);
        assert.deepEqual(provider(f),[6,3,3]);
      }
      assert.deepEqual(sessions(h),[revoked]);assert.equal(h.issueSlots(),2);
      first.verified.release();
      const winner=set(await first.response,sName,'Expires='+expires(E));
      assert.notEqual(winner,S);
      const winningRows=sessions(h);
      assert.equal(winningRows.length,2);assert.ok(winningRows.some(row=>row.browser!==null && row.subject==='synthetic-sub'));
      assert.equal(h.issueSlots(),1); // an available slot cannot bypass the live-B fence
      if (ordinaryFirst) {
        // The exact prior is still revoked; a different live S blocks issue,
        // not the recovery burn or its one provider exchange.
        second=paused(h,recover);
        await second.burned.wait(second.response);
        const both=markers(h);
        assert.equal(new Set(both).size,3);assert.ok(firstBurn.every(tag=>both.includes(tag)));
        assert.deepEqual(provider(f),[5,2,2]);
        second.burned.release();
        await second.verified.wait(second.response);
      }
      assert.deepEqual(provider(f),[6,3,3]);
      const beforeLoser=h.writes();
      second.verified.release();
      await none(second.response);
      assert.deepEqual(h.writes(),{...beforeLoser,issue:beforeLoser.issue+1});
      assert.deepEqual(sessions(h),winningRows);assert.equal(h.issueSlots(),1);
      const settledMarkers=markers(h);
      await none(h.call(recover.target,'GET',recover.jar));
      await none(h.call(contender.target,'GET',contender.jar));
      assert.deepEqual(markers(h),settledMarkers);assert.deepEqual(provider(f),[6,3,3]);
      assert.deepEqual(await h.pair('status',B+'; '+winner),[['status','current']]);
      if (kind==='two-recovery') {
        h.lose(1); // Lose only the next exact logout COMMIT acknowledgement.
        assert.deepEqual(await h.pair('logout',B+'; '+winner),[['logout','unavailable']]);
        assert.deepEqual(sessions(h),winningRows.map(row=>({...row,browser:null,subject:null})));
        assert.equal(h.issueSlots(),1);
        assert.deepEqual(await h.pair('status',B+'; '+winner),[['status','invalid']]);
      }
    } finally {
      first.release();second?.release();
      await Promise.allSettled([first.response,second?.response]);
    }
  }
  for (const order of ['two-recovery','recovery-first','ordinary-first']) await overlap(order);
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
    await exerciseHttp(t,fixture);
    await exerciseBootstrap(t,fixture);
    await exerciseRecovery(t,fixture);
    await exerciseLeased(t,fixture);
  });
});
