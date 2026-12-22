// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { createAuthorizedBrowseRelay, provisionRelayAuthority } from './authority.mjs';
import { bindEngineCapabilities, encodeEngineResult, ENGINE_PROTOCOL } from './engine-wire.mjs';

const id = key => `synthetic_opaque_${key}`;
const instance = 'synthetic_engine_instance';
const lease = (rev,key) => `${rev}_${id(key)}`;
const engine = (rev, overrides) => ({authority:id('engine'),lease:lease(rev,'engine'),generation:id(`generation_${rev}`),
  instance,connection:id(`connection_${rev}`),registered:true,attested:true,expires:5000,...overrides});
const app = (rev,key,overrides) => ({authority:id(`principal_${key}`),lease:lease(rev,key),device:id(`device_${key}`),session:id(`session_${key}`),
  member:true,role:id('reader_role'),deviceApproved:true,sessionLive:true,paid:true,optedIn:true,canRead:true,expires:4000,...overrides});
const a=app(1,'a'), b=app(1,'b'), e=engine(1);
const deferred = () => { let resolve; const promise = new Promise(r => { resolve=r; }); return {resolve,promise}; };

function fixture(overrides, {provision = true} = {}) {
  const scope = {environment:id('environment'),tenant:id('tenant'),registration:id('registration'),route:id('route'),...overrides};
  const clock = {wall:100,mono:100};
  const db = new DatabaseSync(':memory:');
  const sockets = new Map(), queries = [], counts = {sent:0, accepted:0};
  const verification = {app:null,engine:null};
  let failWrites=false;
  const storage = {sql:{exec(q,...params) {
    const op=q.split(' ')[0]; queries.push(op);
    if (op==='UPDATE' && failWrites) throw Error('synthetic SQLite I/O fault');
    return {toArray:()=>db.prepare(q).all(...params)};
  }},transactionSync(fn) {
    db.exec('SAVEPOINT authority_fixture');
    try {const value=fn(); db.exec('RELEASE authority_fixture'); return value;}
    catch(error) {db.exec('ROLLBACK TO authority_fixture; RELEASE authority_fixture'); throw error;}
  }};
  const ctx = {
    getWebSockets(tag) { return [...sockets].filter(([s,t])=>t===tag && !s.closed).map(([s])=>s); },
    acceptWebSocket(socket,[tag]) { sockets.set(socket,tag); counts.accepted++; },
    setWebSocketAutoResponse(){ assert.fail('idle timers'); }, waitUntil(){ assert.fail('background work'); },
  };
  const ports={scope,storage,wallClock:()=>clock.wall,monotonicClock:()=>clock.mono,
    verifyAppUpgrade:async claims => claims===verification.app?.token ? verification.app?.claims : null,
    verifyEngineUpgrade:async claims => claims===verification.engine?.token ? verification.engine?.claims : null,
    webSocketPair() {
      const server={sent:[], readyState:1, send(wire){ assert.ok(!this.closed); counts.sent++; this.sent.push(JSON.parse(wire)); },
        close(){ this.closed=true; }, serializeAttachment(value){ this.attachment=structuredClone(value); },
        deserializeAttachment(){ return structuredClone(this.attachment); }};
      return [{server},server];
    },
    upgradeResponse:({server})=>({status:101,server}),
  };
  const provisionOwner = lifecycle => provisionRelayAuthority(storage,scope,clock.wall,lifecycle);
  if (provision) {
    assert.equal(provisionOwner('verified-virgin'),true);
    queries.length=0;
  }
  let owner=createAuthorizedBrowseRelay(ctx,ports);
  const event=(revision,engine,apps)=>({...scope,revision,engine,apps});
  const apply=(...args)=>owner.applyVerified(event(...args));
  async function upgrade(leg,grant,engine=e,extra) {
    const token = {};
    const claims={...scope,authority:grant.authority,lease:grant.lease,generation:engine.generation,instance:engine.instance,expires:grant.expires,
      ...(leg==='app'?{device:grant.device,session:grant.session}:{connection:grant.connection}),...extra};
    verification[leg]={token,claims};
    return owner.relay.fetch({leg,request:token});
  }
  async function open(...args) {const r=await upgrade(...args); assert.equal(r.status,101); return r.server;}
  const read=(s,id,op='engine.capabilities',timeoutMs=1200)=>owner.relay.webSocketMessage(s,JSON.stringify({type:'request',id,op,timeoutMs,body:{}}));
  const reply=(s,id)=>owner.relay.webSocketMessage(s,encodeEngineResult(s.attachment,id,{maxSessions:1,maxQueueEntries:1}));
  return {scope,clock,db,queries,counts,sockets,ctx,ports,open,upgrade,apply,event,read,reply,provisionOwner,
    get owner(){return owner;}, restart(){owner=createAuthorizedBrowseRelay(ctx,ports);}, fail(){failWrites=true;}};
}

test('verified independent legs, burn-on-upgrade, no credentials in attachments and no hot SQL', async () => {
  const f=fixture(); assert.deepEqual(f.queries,[]);
  assert.equal((await f.owner.relay.fetch({leg:'engine',request:e})).status,403);
  assert.deepEqual(f.queries,[]);
  assert.equal(f.apply(1,e,[a,b]),'applied');
  const server=await f.open('engine',e);
  for (const [leg,grant,modify] of [['app',a,{tenant:id('foreign')}],['app',a,{device:b.device}],['app',a,{session:b.session}],
      ['app',a,{generation:id('wrong_generation')}],['app',a,{expires:a.expires+1}],['app',a,{registration:id('other')}],
      ['app',a,{environment:id('other_environment')}],['app',a,{route:id('wrong_route')}],['app',a,{instance:'other'}]]) {
    assert.equal((await f.upgrade(leg,grant,e,modify)).status,403);
  }
  const client=await f.open('app',a);
  assert.equal((await f.upgrade('app',a)).status,403);
  assert.equal((await f.upgrade('engine',e)).status,403);
  assert.equal(Object.hasOwn(client.attachment,'device'),false);
  assert.equal(Object.hasOwn(client.attachment,'session'),false);
  assert.equal(Object.hasOwn(server.attachment,'connection'),false);
  assert.deepEqual(f.queries,['SELECT','UPDATE','UPDATE','UPDATE']);
  f.queries.length=0;
  await f.read(client,1); await f.reply(server,1);
  assert.equal(client.sent.at(-1).type,'result');
  assert.equal(client.sent.at(-1).body.features.sessionControl,'unsupported');
  const n=server.sent.length;
  await f.read(client,2,'library.children');
  assert.equal(client.sent.at(-1).code,'capability_unsupported');
  assert.equal(server.sent.length,n);
  assert.deepEqual(f.queries,[]);
});

test('revocation commits before close and drops only exact grants; restart cannot revive old grants or spent claims', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a,b]),'applied');
  const server=await f.open('engine',e), client=await f.open('app',a), other=await f.open('app',b);
  await f.read(client,1); await f.read(other,1);
  let closedAfterCommit=false;
  client.close=()=> { closedAfterCommit=f.db.prepare('SELECT revision FROM browse_authority').get().revision===2; client.closed=true; };
  assert.equal(f.apply(2,e,[b]),'applied');
  assert.equal(closedAfterCommit,true); assert.equal(other.closed,undefined); assert.equal(server.closed,undefined);
  const n=client.sent.length;
  await f.reply(server,1); assert.equal(client.sent.length,n);
  await f.reply(server,2); assert.equal(other.sent.at(-1).type,'result');
  f.queries.length=0;
  assert.equal(f.apply(2,e,[b]),'duplicate'); assert.equal(f.apply(1,e,[a,b]),'denied');
  assert.equal(f.apply(2,e,[a,b]),'denied'); assert.equal(f.apply(3,e,[a,b]),'denied'); assert.deepEqual(f.queries,[]);
  f.restart(); assert.deepEqual(f.queries,[]);
  // Pretend a revoked attachment persisted through abrupt eviction.
  client.closed=false;
  await f.read(other,2);
  assert.equal(client.closed,true);
  await f.reply(server,3); assert.equal(other.sent.at(-1).id,2);
  assert.deepEqual(f.queries,['SELECT']);
  assert.equal((await f.upgrade('app',b)).status,403);
  const renewed=app(3,'a'); assert.equal(f.apply(3,e,[renewed,b]),'applied');
  assert.ok(await f.open('app',renewed));
});

test('registration isolation and engine replacement never adopt old apps', async () => {
  const f=fixture(), g=fixture({registration:id('second_registration'),route:id('second_route')});
  assert.equal(f.apply(1,e,[a]),'applied'); assert.equal(g.apply(1,e,[a]),'applied');
  const original=await f.open('engine',e), client=await f.open('app',a);
  const isolated=await g.open('engine',e), isolatedClient=await g.open('app',a);
  assert.equal(f.owner.applyVerified(g.event(2,null,[])),'denied');
  const replacement=engine(2,{generation:e.generation});
  assert.equal(f.apply(2,replacement,[a]),'denied');
  const renewed=app(2,'a'); assert.equal(f.apply(2,replacement,[renewed]),'applied');
  assert.equal(original.closed,true); assert.equal(client.closed,true);
  assert.ok(await f.open('engine',replacement));
  assert.equal((await f.upgrade('app',a,replacement)).status,403);
  assert.ok(await f.open('app',renewed,replacement));
  await g.read(isolatedClient,1); await g.reply(isolated,1);
  assert.equal(isolatedClient.sent.at(-1).type,'result');
});

test('absolute/monotonic expiry, storage fault and verified control-plane ordering deny sends', async () => {
  for (const kind of ['wall','mono','rollback','monoRollback','storage']) {
    const f=fixture(); assert.equal(f.apply(1,e,[a]),'applied');
    const server=await f.open('engine',e), client=await f.open('app',a);
    await f.read(client,1); const sends=client.sent.length;
    if (kind==='wall') f.clock.wall=a.expires;
    if (kind==='mono') f.clock.mono+=1200;
    if (kind==='rollback') f.clock.wall--;
    if (kind==='monoRollback') f.clock.mono--;
    if (kind==='storage') { f.fail(); assert.equal(f.apply(2,null,[]),'denied'); assert.equal(f.db.prepare('SELECT revision FROM browse_authority').get().revision,1); }
    await f.reply(server,1);
    assert.deepEqual(client.sent.slice(sends),kind==='mono' ? [{type:'error',id:1,code:'deadline_exceeded'}] : []);
    if (kind==='mono') assert.ok(!client.closed && !server.closed);
  }
});

test('a verifier suspended across committed revocation cannot allocate new sockets', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a]),'applied'); await f.open('engine',e);
  const reached=deferred(), release=deferred();
  const verify=f.ports.verifyAppUpgrade;
  f.ports.verifyAppUpgrade=async token=>{const claims=await verify(token); reached.resolve(); await release.promise; return claims;};
  f.restart();
  const pending=f.upgrade('app',a); await reached.promise;
  assert.equal(f.apply(2,e,[]),'applied');
  release.resolve(); assert.equal((await pending).status,403);
  assert.equal(f.counts.accepted,1);
});

test('off-path lifecycle only: never recover a missing or corrupt owner by inserting a new highwater', async () => {
  const f=fixture(undefined,{provision:false});
  assert.deepEqual(f.queries,[]);
  assert.equal(f.apply(1,e,[a]),'denied'); // Missing schema; no DDL.
  assert.deepEqual(f.queries,['SELECT']);
  assert.equal(f.provisionOwner('existing'),false);
  assert.equal(f.provisionOwner('verified-virgin'),true);
  assert.equal(f.apply(1,e,[a]),'denied'); // Fault latched until explicit new owner.
  f.restart();
  assert.equal(f.apply(1,e,[a]),'applied');
  const server=await f.open('engine',e);
  const client=await f.open('app',a);
  const state=f.db.prepare('SELECT * FROM browse_authority').get();
  assert.equal(f.provisionOwner('existing'),true);
  assert.equal(f.provisionOwner('verified-virgin'),false);
  assert.deepEqual(f.db.prepare('SELECT * FROM browse_authority').get(),state);
  f.restart(); f.queries.length=0;
  assert.equal((await f.upgrade('app',a)).status,403); // Spent survives.
  assert.deepEqual(f.queries,['SELECT']);
  await f.read(client,1); await f.reply(server,1);
  assert.equal(client.sent.at(-1).id,1);
  assert.deepEqual(f.queries,['SELECT']);
  // Destroy singleton without dropping table: neither lifecycle path can reset it.
  f.db.exec('DELETE FROM browse_authority');
  f.restart(); f.queries.length=0;
  assert.equal(f.apply(2,e,[a]),'denied');
  assert.deepEqual(f.queries,['SELECT']);
  assert.equal(f.provisionOwner('existing'),false);
  assert.equal(f.provisionOwner('verified-virgin'),false);
  assert.equal(f.db.prepare('SELECT count(*) AS n FROM browse_authority').get().n,0);
  const corrupt=fixture(); assert.equal(corrupt.apply(1,e,[a]),'applied');
  corrupt.db.exec("UPDATE browse_authority SET projection = 'not-json'");
  corrupt.restart(); corrupt.queries.length=0;
  assert.equal(corrupt.apply(2,e,[]),'denied');
  assert.deepEqual(corrupt.queries,['SELECT']);
  assert.equal(corrupt.provisionOwner('existing'),false);
});

test('first event after eviction can be revocation and fences hibernated peers before acknowledgement', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a,b]),'applied');
  const server=await f.open('engine',e), client=await f.open('app',a), other=await f.open('app',b);
  f.restart(); f.queries.length=0;
  assert.equal(f.apply(2,e,[b]),'applied');
  assert.equal(client.closed,true);
  assert.equal(other.closed,undefined);
  assert.equal(server.closed,undefined);
  assert.deepEqual(f.queries,['SELECT','UPDATE']);
  await f.read(other,1); await f.reply(server,1);
  assert.equal(other.sent.at(-1).type,'result');
  assert.deepEqual(f.queries,['SELECT','UPDATE']);
  f.restart();
  assert.equal(f.apply(3,null,[]),'applied');
  assert.equal(server.closed,true); assert.equal(other.closed,true);
});

test('duplicate after commit but before socket close completes local revocation', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a,b]),'applied');
  const server=await f.open('engine',e), client=await f.open('app',a), other=await f.open('app',b);
  assert.equal(f.apply(2,e,[b]),'applied');
  // Model an already committed update and pre-close hibernation metadata.
  client.closed=false;
  f.restart(); f.queries.length=0;
  assert.equal(f.apply(2,e,[b]),'duplicate');
  assert.equal(client.closed,true); assert.equal(other.closed,undefined); assert.equal(server.closed,undefined);
  assert.deepEqual(f.queries,['SELECT']);
});

test('both real peers: one app expires, the next is served on the same leg, with no authority SQL', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a,b]),'applied');
  const server=await f.open('engine',e), first=await f.open('app',a), second=await f.open('app',b);
  let pause=0; const replies=[], closes=[];
  const peer=bindEngineCapabilities({binding:server.attachment,wallClock:()=>f.clock.wall,monotonicClock:()=>f.clock.mono,
    socket:{protocol:ENGINE_PROTOCOL,readyState:1,send:text=>replies.push(text),close:code=>closes.push(code)},
    withCapabilities:(_,release)=>{f.clock.mono+=pause; return release({maxSessions:1,maxQueueEntries:1});}});
  const pump=()=>peer.receive(JSON.stringify(server.sent.at(-1)));
  f.queries.length=0;
  for (let n=1;n<=3;n++) {
    pause=1; await f.read(first,n,undefined,1); assert.equal(pump(),false);
    pause=0; await f.read(second,n); assert.equal(pump(),true);
    await f.owner.relay.webSocketMessage(server,replies.at(-1));
    assert.deepEqual(first.sent.at(-1),{type:'error',id:n,code:'deadline_exceeded'});
    assert.deepEqual([second.sent.at(-1).type,second.sent.at(-1).id],['result',n]);
  }
  assert.deepEqual([first.sent.length,second.sent.length,replies.length,closes,f.queries],[4,4,3,[],[]]);
  // Revocation while a read is expired still ends the leg, without a reply.
  await f.read(first,4,undefined,1); f.clock.mono+=1;
  assert.equal(f.apply(2,null,[]),'applied');
  assert.ok(server.closed && first.closed && second.closed);
  assert.equal(first.sent.length,4);
});

test('a deadline that passes before the owner is asked is reported, not a disconnect', async () => {
  const f=fixture(); assert.equal(f.apply(1,e,[a]),'applied');
  const server=await f.open('engine',e), client=await f.open('app',a);
  let ticks=0; const steady=f.ports.monotonicClock;
  f.ports.monotonicClock=()=>f.clock.mono+ticks++;
  f.restart();
  await f.read(client,1,undefined,1);
  assert.deepEqual(client.sent.slice(1),[{type:'error',id:1,code:'deadline_exceeded'}]);
  assert.deepEqual([server.sent,client.attachment.pending],[[],false]);
  f.clock.mono+=ticks; f.ports.monotonicClock=steady; f.restart();
  await f.read(client,2); await f.reply(server,1);
  assert.equal(client.sent.at(-1).type,'result');
});

test('an expired read is not reported to an app whose grant is not current', async () => {
  for (const stale of [{lease:lease(1,'withdrawn')},{lease:b.lease},{authority:b.authority}]) {
    const f=fixture(); assert.equal(f.apply(1,e,[a,b]),'applied');
    const server=await f.open('engine',e), client=await f.open('app',a);
    await f.read(client,1,undefined,1);
    // Route, engine lease and expiry still match: only the owner can refuse.
    client.attachment={...client.attachment,...stale};
    f.clock.mono+=1;
    await f.reply(server,1);
    assert.deepEqual([client.sent.length,client.closed,server.closed],[1,true,undefined]);
  }
});
