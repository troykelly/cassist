// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {bindLoginReplay,bindLoginRecoveryReplay,replaySchema,recoveryBurnSql,burnSql,reclaimSql} from './login-replay.mjs';
import {createPortalHttp,bindPortalRawPairActions,bindPortalRawBrowserBinding,bindPortalRawRecovery} from './portal-http.mjs';
import {exercisePortalOidc} from './portal-oidc.exercise.mjs';
import {bindPortalTransaction,bindPortalRecoveryTransaction,portalTransactionTtl} from './portal-transaction.mjs';
import {bindLocalPortalSessions,provisionLocalPortalSessions} from './portal-session.mjs';

// A browser adds Sec-Fetch-Site to each request with an Origin. Tests that need another value set it.
class Request extends globalThis.Request {
  constructor(url,init={}) {
    const headers=new Headers(init.headers);
    // The way back from Identity is a navigation from another site.
    if (new URL(url).pathname==='/_auth/callback') headers.set('sec-fetch-site','cross-site');
    else if (headers.has('origin') && !headers.has('sec-fetch-site')) headers.set('sec-fetch-site','same-origin');
    super(url,{...init,headers});
  }
}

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
    if (issuedAt!==null) assert.equal(expiry,issuedAt+portalTransactionTtl);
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
  return {db,sql,sessions,recoveryReplay,anyIssueTime(){issuedAt=null;},primarySkew(ms){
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
  assert.ok(provisionLocalPortalSessions(s.sql,local));
  if (denySession) s.sql.exec("CREATE TRIGGER deny BEFORE INSERT ON portal_session BEGIN SELECT RAISE(ABORT,'fixture'); END;");
  const replayProfile={epoch,clockSkewMs:10,arrivalMs:100,replyMs:200,minRetentionMs:retentionMs,maxRowsRead:64,maxBytes:1_048_576};
  const replayPorts={clock,reserve:()=>true};
  const replay=()=>bindLoginReplay(s.db,replayProfile,replayPorts);
  const recoveryReplay=()=>s.recoveryReplay(replayProfile,replayPorts);
  // The seal of the login cookie carries how often the clock has stepped back.
  const sealed=context=>({...profile,epoch:sessions.transactionEpoch(context)});
  const sessions=s.sessions(local,{clock,prepareCompletion({stage,read},context) {
    return {claim:crossed?recoveryReplay():replay(),verify({target,browser,claim}) {
          return f.request(bindPortalTransaction(sealed(context),{clock:f.clock,claim,stage,read})).complete(target,browser);
    }};
  },...(recovery?{prepareRecovery({stage,read},context,priorDigest){
    const ordinary=crossed?replay():null;
    return {claim:ordinary?marker=>ordinary(marker):recoveryReplay(),verify({target,browser,claim}){
      return f.request(bindPortalRecoveryTransaction(sealed(context),{clock:f.clock,claim,stage,read},priorDigest)).complete(target,browser);
    }};
  }}:{})});
  const config={registered:true,origin,redirect:f.redirect,authorization:f.authorization,sessionTtlMs:60_000,requestTimeoutMs:10_000};
  const ports={
    clock:f.clock,elapsed:()=>f.clock()-f.baseline,
    bind(scope,context) {
      return {
        begin:f.request(bindPortalTransaction(sealed(context),{clock:f.clock,claim:replay(),...scope})).begin,
        complete:sessions.bindCompletion(context,scope),
      };
    },
    discard:sessions.discard,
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
        return priorDigest?f.request(bindPortalRecoveryTransaction(sealed(context),{clock:f.clock,claim:()=>false,...scope},priorDigest)).begin(browser):null;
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
  return {call,start,pair,origin,sessions,context,primarySkew:s.primarySkew,anyIssueTime:s.anyIssueTime,sql:s.sql,
    remaining:()=>s.sql.prepare('SELECT remaining FROM portal_session_profile').get().remaining,
    counts:()=>({...s.counts(),
    issued:s.sql.prepare('SELECT count(*) AS n FROM portal_session').get().n,attempts})};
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
  assert.deepEqual(f.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
  for (const jar of [transaction,`${a}; ${transaction}`,b]) {
    const r=await http.call(intent.target,'GET',jar);
    assert.equal(r.headers.getSetCookie().length,0);
  }
  assert.deepEqual(http.counts(),{batches:0,markers:0,issued:0,attempts:0});
  assert.deepEqual(f.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
  // Dropping only the renewal preserves the earlier same-value B. If still
  // present it correlates; its remaining life is not visible to the server.
  const newer=await http.start(b);
  assert.equal(newer.jar.split('; ')[0],b);
  assert.equal((await http.call(intent.target,'GET',newer.jar)).headers.getSetCookie().length,0);
  assert.equal((await http.call(newer.target,'GET',intent.jar)).headers.getSetCookie().length,0);
  assert.deepEqual(f.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
  const competing=await Promise.all([http.call(intent.target,'GET',intent.jar),http.call(newer.target,'GET',newer.jar)]);
  assert.deepEqual(competing.map(r=>r.headers.getSetCookie().length).sort(),[0,1]);
  const [session]=competing.flatMap(r=>r.headers.getSetCookie());
  assert.match(session,/^__Host-cassist-session=[A-Za-z0-9_-]{43}; Max-Age=60; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  assert.deepEqual(http.counts(),{batches:2,markers:2,issued:1,attempts:2});
  assert.deepEqual(f.counts,{discovery:2,token:2,jwks:2,put:0,take:0});
  assert.equal(http.remaining(),1);
  for (const jar of [`${b}; ${session.split(';')[0]}`,`${a}; ${session.split(';')[0]}`,session.split(';')[0]]) {
    assert.equal((await http.call('/_auth/login','POST',jar)).headers.getSetCookie().length,0);
    assert.equal((await http.call(intent.target,'GET',jar)).headers.getSetCookie().length,0);
  }
  assert.deepEqual(http.counts(),{batches:2,markers:2,issued:1,attempts:2});
  assert.deepEqual(f.counts,{discovery:2,token:2,jwks:2,put:0,take:0});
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
  assert.deepEqual(f.counts,{discovery:1,token:1,jwks:1,put:0,take:0});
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

// A login cookie that was used, and whose marker is gone, does not work again when
// the clock steps back four minutes.
async function exerciseStepBack(t,fixture) {
  const f=fixture(), http=await httpFlow(t,f);http.anyIssueTime();
  const first=await http.start();
  const used=await http.call(first.target,'GET',first.jar);assert.equal(used.headers.getSetCookie().length,1);
  f.advance(240_000);http.sql.exec('DELETE FROM login_replay');
  const waiting=await http.start();
  f.advance(-240_000);assert.equal((await http.call(first.target,'GET',first.jar)).headers.getSetCookie().length,0);
  f.advance(30_000);const tokens=f.counts.token;
  for (const old of [first,waiting]) assert.equal((await http.call(old.target,'GET',old.jar)).headers.getSetCookie().length,0);
  assert.equal(f.counts.token,tokens,'Identity is not even asked');
  const fresh=await http.start();assert.equal((await http.call(fresh.target,'GET',fresh.jar)).headers.getSetCookie().length,1);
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
    assert.deepEqual(f.counts,{discovery:1,token:1,jwks:1,put:0,take:0});
    assert.equal(await f.complete(f.callback,browser),null);
    assert.equal(f.counts.token,1);

    const expired=await browserFlow(t,fixture);
    expired.advance(portalTransactionTtl);
    assert.equal(await expired.complete(expired.callback,browser),null);
    assert.deepEqual(expired.state(),{batches:0,markers:0,reservations:0});
    assert.deepEqual(expired.counts,{discovery:0,token:0,jwks:0,put:0,take:0});

    const lost=await browserFlow(t,fixture,true);
    assert.equal(await lost.complete(lost.callback,browser),null);
    assert.deepEqual(lost.state(),{batches:1,markers:1,reservations:1});
    assert.equal(await lost.complete(lost.callback,browser),null);
    assert.deepEqual(lost.state(),{batches:2,markers:1,reservations:2});
    assert.deepEqual(lost.counts,{discovery:0,token:0,jwks:0,put:0,take:0});
    await exerciseHttp(t,fixture);
    await exerciseBootstrap(t,fixture);
    await exerciseStepBack(t,fixture);
    await exerciseRecovery(t,fixture);
  });
});
