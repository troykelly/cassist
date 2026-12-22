// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { createTenantRelay, provisionTenantRelay } from './tenant.mjs';
import { syntheticProof } from './synthetic-proof.test-helper.mjs';
import { encodeEngineResult } from './engine-wire.mjs';

const id=x=>`synthetic_opaque_${x}`;
const scope={environment:id('environment'),tenant:id('tenant'),registrations:['a','b'].map(x=>({registration:id(`reg_${x}`),route:id(`route_${x}`)}))};
const {environment,tenant}=scope;
const instance='synthetic_instance';
const engine=()=>({authority:id('engine'),lease:`1_${id('engine')}`,generation:id('binding'),instance,connection:id('connection'),registered:true,attested:true,expires:7000});
const app=(revision=1,key='app',entitlement=1)=>({authority:id(key),lease:`${revision}_${id(key)}`,device:id(`device_${key}`),session:id(`session_${key}`),
  member:true,role:id('reader'),deviceApproved:true,sessionLive:true,entitlement,optedIn:true,canRead:true,expires:4000});

function fixture({allocate=true, opaqueProof=false}={}) {
  const db=new DatabaseSync(':memory:');
  const ops=[], sockets=new Map(), reads=[], sends=[];
  const clock={wall:100,mono:100};
  let rejectUpdate=false, rejectRetirement=false, suppressClose=false, afterBurn;
  const storage={sql:{exec(q,...args){
    const [op]=q.split(' ');
    ops.push(`${op}:${q.includes('browse_tenant')?'tenant':'child'}`);
    if (rejectUpdate && op==='UPDATE' && q.includes('browse_tenant')) throw Error('offline');
    if (rejectRetirement && q.startsWith('UPDATE browse_authority SET consumed') && !q.includes('observed_at')) throw Error('offline');
    return {toArray:()=>{
      const rows=db.prepare(q).all(...args);
      if (q.startsWith('UPDATE browse_authority SET consumed')) afterBurn?.();
      return rows;
    }};
  }},transactionSync(fn){
    db.exec('SAVEPOINT fixture');
    try {const x=fn(); db.exec('RELEASE fixture'); return x;}
    catch(e){db.exec('ROLLBACK TO fixture; RELEASE fixture'); throw e;}
  }};
  const ctx={
    getWebSockets(tag){ reads.push(tag); return [...sockets].filter(([s,t])=>t===tag&&!s.closed).map(([s])=>s); },
    acceptWebSocket(socket,[tag]){ sockets.set(socket,tag); },
    getTags(socket){return sockets.has(socket)?[sockets.get(socket)]:[];},
  };
  const tokens=new WeakMap();
  const verify=async (token,leg)=>{const proof=tokens.get(token); return proof?.leg===leg?proof.claims:null;};
  const deps={storage,scope,wallClock:()=>clock.wall,monotonicClock:()=>clock.mono,
    ...(opaqueProof ? {upgradeProof:true} : {verifyAppUpgrade:x=>verify(x,'app'),verifyEngineUpgrade:x=>verify(x,'engine')}),
    webSocketPair(){
      const s={closed:false,readyState:1,sent:[],send(text){assert.ok(!this.closed); const wire=JSON.parse(text);
        this.beforeSend?.(wire); this.sent.push(wire); sends.push([s,wire]);},
        close(){if (!suppressClose) this.closed=true;}, serializeAttachment(x){
          if (x===null && this.rejectRetire) throw Error('attachment unavailable');
          this.attachment=structuredClone(x);
        },
        deserializeAttachment(){return structuredClone(this.attachment);}};
      return [{server:s},s];
    },upgradeResponse:({server})=>({status:101,server}),
  };
  if (allocate) assert.equal(provisionTenantRelay(storage,scope,clock.wall,'verified-virgin'),true);
  ops.length=0;
  let owner=createTenantRelay(ctx,deps);
  const paid=(revision,live,expires=live?5000:0)=>owner.applyEntitlement({environment,tenant,revision,paid:live,expires});
  const reg=(i,revision,e=engine(),apps=[app()])=>owner.applyRegistration({environment,tenant,...scope.registrations[i],revision,engine:e,apps});
  const upgrade=(i,leg,grant,claimScope=i)=>{
    const token={};
    tokens.set(token,{leg,claims:{environment,tenant,...scope.registrations[claimScope],authority:grant.authority,lease:grant.lease,
      generation:engine().generation,instance,expires:grant.expires,...(leg==='app'?{device:grant.device,session:grant.session}:{connection:grant.connection})}});
    return owner.upgrade(scope.registrations[i].registration,{leg,request:token});
  };
  const open=async (...args)=>{const r=await upgrade(...args); assert.equal(r.status,101); return r.server;};
  const message=(s,m)=>owner.webSocketMessage(s,JSON.stringify(m));
  const read=(s,id)=>message(s,{type:'request',id,op:'engine.capabilities',timeoutMs:1200,body:{}});
  const reply=(s,id)=>owner.webSocketMessage(s,encodeEngineResult(s.attachment,id,{maxSessions:1,maxQueueEntries:1}));
  return {db,ops,sockets,reads,sends,clock,storage,paid,reg,upgrade,open,read,reply,ctx,deps,
    restart(){owner=createTenantRelay(ctx,deps);}, fail(){rejectUpdate=true;}, skipClose(x){suppressClose=x;},
    failRetirement(){rejectRetirement=true;},
    afterBurn(fn){afterBurn=fn;},
    proof(i,leg,value){return owner.upgrade(scope.registrations[i].registration,{leg,request:new Request('https://fixture.invalid/',{
      headers:value===undefined?{}:{authorization:value}})});}};
}

test('failed engine attachment invalidation uses one exact durable retirement without refunding any lease',async()=>{
  const f=fixture();
  const e=engine(), a=app(), b=app(1,'other');
  assert.equal(f.paid(1,true),'applied');
  assert.equal(f.reg(0,1,e,[a,b]),'applied');
  const old=await f.open(0,'engine',e), first=await f.open(0,'app',a);
  f.skipClose(true);
  old.rejectRetire=true;
  old.beforeSend=()=>{throw Error('native send failed');};
  f.ops.length=0;
  await f.read(first,1);
  assert.deepEqual(f.ops,['UPDATE:child']);
  const state=()=>JSON.parse(f.db.prepare('SELECT consumed FROM browse_authority WHERE singleton=1').get().consumed);
  const retired=state();
  assert.ok(retired.includes(e.lease)&&retired.includes(a.lease));
  assert.equal(retired.length,3);
  f.restart();
  assert.equal((await f.upgrade(0,'engine',e)).status,403);
  assert.equal((await f.upgrade(0,'app',b)).status,403);
  assert.equal(f.reg(0,2,e,[a,b]),'applied');
  assert.deepEqual(state(),retired,'unrelated revision cannot resurrect a transport');
  const fresh={...e,lease:`3_${id('fresh_engine')}`}, c=app(3,'fresh_app');
  f.skipClose(false);
  assert.equal(f.reg(0,3,fresh,[c]),'applied');
  assert.deepEqual(state(),[]);
  const replacement=await f.open(0,'engine',fresh), current=await f.open(0,'app',c);
  await f.read(current,1);
  await f.reply(replacement,1);
  assert.equal(current.sent.length,2);
});

test('retirement storage failure denies the live owner without refund or retry',async()=>{
  const f=fixture(), e=engine(), a=app(), b=app(1,'other');
  assert.equal(f.paid(1,true),'applied');
  assert.equal(f.reg(0,1,e,[a,b]),'applied');
  const old=await f.open(0,'engine',e), first=await f.open(0,'app',a);
  old.rejectRetire=true; old.beforeSend=()=>{throw Error('native send failed');};
  f.failRetirement();
  await f.read(first,1);
  assert.ok(old.closed&&first.closed);
  assert.equal((await f.upgrade(0,'app',b)).status,403);
  assert.equal(f.reg(0,2,e,[a,b]),'denied');
  f.restart(); // actual close succeeded; no stale runtime socket remains.
  assert.equal((await f.upgrade(0,'engine',e)).status,403);
  assert.equal((await f.upgrade(0,'app',b)).status,403);
});

test('ambiguous recovery fences the second recoverable engine even when it cannot be cleared or closed',async()=>{
  const f=fixture(), e=engine(), a=app(), b=app(1,'other');
  assert.equal(f.paid(1,true),'applied');
  assert.equal(f.reg(0,1,e,[a,b]),'applied');
  const first=await f.open(0,'engine',e), peer=await f.open(0,'app',a);
  const [,duplicate]=f.deps.webSocketPair();
  duplicate.serializeAttachment(first.attachment);
  duplicate.rejectRetire=true;
  const getAttachment=duplicate.deserializeAttachment.bind(duplicate);
  let queries=0;
  duplicate.deserializeAttachment=()=>{if (++queries===2) throw Error('transient reread failure'); return getAttachment();};
  f.ctx.acceptWebSocket(duplicate,f.ctx.getTags(first));
  const [,unreadable]=f.deps.webSocketPair();
  unreadable.serializeAttachment(first.attachment);
  unreadable.rejectRetire=true;
  const readUnreadable=unreadable.deserializeAttachment.bind(unreadable);
  let unreadableReads=0;
  unreadable.deserializeAttachment=()=>{if (++unreadableReads===1) throw Error('transient attachment failure'); return readUnreadable();};
  f.ctx.acceptWebSocket(unreadable,f.ctx.getTags(first));
  f.skipClose(true);
  f.restart();
  await f.read(peer,1);
  assert.equal(first.attachment,null);
  assert.ok(duplicate.attachment && !duplicate.closed);
  assert.ok(f.ops.includes('UPDATE:child'));
  f.restart();
  assert.equal((await f.upgrade(0,'app',b)).status,403);
  await f.read(peer,2);
  assert.equal(duplicate.sent.length,0);
  assert.equal(unreadable.sent.length,0);
  const fresh={...e,lease:`2_${id('fresh_engine')}`}, c=app(2,'fresh_app');
  f.skipClose(false);
  assert.equal(f.reg(0,2,fresh,[c]),'applied');
  const replacement=await f.open(0,'engine',fresh), current=await f.open(0,'app',c);
  await f.read(current,1);
  await f.reply(replacement,1);
  assert.equal(current.sent.length,2);
});

test('ambiguous recovery persists exact retirement even if both known attachments clear',async()=>{
  const f=fixture(), e=engine(), a=app(), b=app(1,'other');
  assert.equal(f.paid(1,true),'applied');
  assert.equal(f.reg(0,1,e,[a,b]),'applied');
  const first=await f.open(0,'engine',e), peer=await f.open(0,'app',a);
  const [,duplicate]=f.deps.webSocketPair(), [,hidden]=f.deps.webSocketPair();
  duplicate.serializeAttachment(first.attachment);
  hidden.serializeAttachment(first.attachment);
  const attachment=hidden.deserializeAttachment.bind(hidden);
  let reads=0;
  hidden.deserializeAttachment=()=>{if (++reads===1) throw Error('hidden attachment'); return attachment();};
  f.ctx.acceptWebSocket(duplicate,f.ctx.getTags(first));
  f.ctx.acceptWebSocket(hidden,f.ctx.getTags(first));
  f.skipClose(true);
  f.restart(); f.ops.length=0;
  await f.read(peer,1);
  assert.equal(first.attachment,null);
  assert.equal(duplicate.attachment,null);
  assert.ok(hidden.attachment&&!hidden.closed);
  assert.equal(f.ops.filter(x=>x==='UPDATE:child').length,1);
  f.restart();
  assert.equal((await f.upgrade(0,'app',b)).status,403);
  await f.read(peer,2);
  assert.equal(hidden.sent.length,0);
});

test('opaque upgrades commit only installed scoped leases, with no alias fallback or socket lifetime coupling',async()=>{
  const f=fixture({opaqueProof:true});
  const proof=(i,leg,rev=1,until=110)=>syntheticProof({environment,tenant,...scope.registrations[i]},leg,rev,until);
  const [e,a,p] = await Promise.all([proof(0,'engine'),proof(0,'app'),proof(0,'app')]);
  const eGrant={...engine(),lease:e.lease};
  assert.equal(f.paid(1,true),'applied');
  assert.equal(f.reg(0,1,eGrant,[{...app(),lease:a.lease},{...app(1,'extra'),lease:p.lease}]),'applied');
  f.ops.length=0;
  const connect=(i,leg,token)=>f.proof(i,leg,`Bearer ${token}`);
  for (const [i,leg,token] of [[1,'engine',e.token],[0,'app',e.token],[0,'engine',e.lease],
    [0,'engine',e.token+', Bearer '+e.token],[0,'engine',e.token.replace('.110.','.111.')]]) {
    assert.equal((await connect(i,leg,token)).status,403);
  }
  assert.equal(f.ops.filter(x=>x.startsWith('UPDATE')).length,0);
  const en=await connect(0,'engine',e.token); assert.equal(en.status,101);
  const race=await Promise.all([connect(0,'app',a.token),connect(0,'app',a.token)]);
  assert.deepEqual(race.map(x=>x.status).sort(),[101,403]);
  const client=race.find(x=>x.status===101).server;
  assert.equal(client.attachment.expires,4000);
  assert.ok(!JSON.stringify(client.attachment).includes(a.token));
  assert.equal(f.ops.filter(x=>x.startsWith('UPDATE')).length,2);
  f.afterBurn(()=>{f.clock.wall=110;});
  assert.equal((await connect(0,'app',p.token)).status,403); // Expiry during write, no pair. Burn stays spent.
  f.afterBurn(undefined);
  assert.ok(JSON.parse(f.db.prepare('SELECT consumed FROM browse_authority WHERE singleton=1').get().consumed).includes(p.lease));
  assert.equal((await connect(0,'app',p.token)).status,403);
  f.restart(); f.ops.length=0;
  await f.read(client,1); await f.reply(en.server,1);
  assert.equal(client.sent.at(-1).type,'result'); // Grant still live after bearer cutoff and reconstruction.
  assert.deepEqual(f.ops,['SELECT:child','SELECT:tenant']);
  assert.equal(f.paid(2,false),'applied');
  assert.equal(client.closed,true);
  const fresh = await proof(0,'app',3,120);
  assert.equal(f.paid(3,true),'applied');
  assert.equal(f.reg(0,3,eGrant,[{...app(3,'fresh',3),lease:fresh.lease}]),'applied');
  const pending=connect(0,'app',fresh.token);
  assert.equal(f.paid(4,false),'applied'); // WebCrypto has not settled; same-owner update wins.
  assert.equal((await pending).status,403);
  assert.ok(!JSON.parse(f.db.prepare('SELECT consumed FROM browse_authority WHERE singleton=1').get().consumed).includes(fresh.lease));
});

async function connected(f) {
  assert.equal(f.paid(1,true),'applied');
  const peers=[];
  for (const i of [0,1]) {
    assert.equal(f.reg(i,1),'applied');
    peers.push([await f.open(i,'engine',engine()),await f.open(i,'app',app())]);
  }
  return peers;
}

test('lazy hibernation, same synthetic identities still isolate scoped tickets and hot SQL', async()=>{
  const f=fixture();
  assert.deepEqual([f.ops,f.reads],[[],[]]);
  const [[ea,a],[eb,b]]=await connected(f);
  assert.equal((await f.upgrade(0,'app',app(),1)).status,403);
  f.ops.length=f.reads.length=0; f.restart();
  assert.deepEqual([f.ops,f.reads],[[],[]]);
  await f.read(a,1);
  assert.deepEqual(f.ops,['SELECT:child','SELECT:tenant']);
  assert.deepEqual(f.reads,['r1:engine','r1:app']);
  await f.reply(eb,1); // Same ticket number, wrong socket and shard.
  assert.equal(b.sent.at(-1).type,'hello');
  assert.deepEqual(f.ops,['SELECT:child','SELECT:tenant','SELECT:child']);
  f.ops.length=0;
  await f.reply(ea,1); assert.equal(a.sent.at(-1).type,'result');
  await f.read(b,1); await f.reply(eb,1); assert.equal(b.sent.at(-1).type,'result');
  assert.equal(ea.sent.length,1); assert.equal(eb.sent.length,1);
  assert.deepEqual(f.ops,[]);
});

test('cold paid revocation commits once, replay finishes closure and regrant never revives an old lease', async()=>{
  const f=fixture(); const [[ea,a],[eb,b]]=await connected(f);
  assert.equal(f.reg(0,2,engine(),[app(),app(2,'unspent')]),'applied');
  await f.read(a,1);
  f.ops.length=0; f.restart(); f.skipClose(true);
  assert.equal(f.paid(2,false),'applied'); // Simulate physical closes lost after SQL commit.
  assert.deepEqual(f.ops,['SELECT:tenant','UPDATE:tenant','SELECT:child','SELECT:child']);
  assert.equal(f.db.prepare('SELECT paid FROM browse_tenant').get().paid,0);
  f.skipClose(false); f.restart(); f.ops.length=0;
  assert.equal(f.paid(2,false),'duplicate');
  assert.deepEqual(f.ops,['SELECT:tenant','SELECT:child','SELECT:child']);
  assert.deepEqual([ea.closed,a.closed,eb.closed,b.closed],[false,true,false,true]);
  const sent=f.sends.length; await f.reply(ea,1); assert.equal(f.sends.length,sent);
  assert.equal(f.paid(3,true),'applied');
  assert.equal((await f.upgrade(0,'app',app(2,'unspent'))).status,403);
  assert.equal(f.reg(0,3,engine(),[app(3,'future',4)]),'denied');
  assert.equal(f.reg(0,3,engine(),[app(3,'fresh',3)]),'applied');
  const fresh=await f.open(0,'app',app(3,'fresh',3));
  assert.equal(f.paid(2,false),'denied'); // Stale revoke cannot roll back the regrant.
  await f.read(fresh,1); await f.reply(ea,2); assert.equal(fresh.sent.at(-1).type,'result');
  const sentAfterRegrant=f.sends.length;
  assert.equal(f.paid(4,false),'applied'); assert.equal(fresh.closed,true);
  await f.read(fresh,2); assert.equal(f.sends.length,sentAfterRegrant);
});

test('selective revocation and busy child never consume the other registration budget', async()=>{
  const f=fixture(); const [[ea,a],[eb,b]]=await connected(f);
  const extra=Array.from({length:15},(_,i)=>app(2,`extra_${i}`));
  assert.equal(f.reg(0,2,engine(),[app(),...extra,app(2,'over')]),'denied');
  assert.equal(f.reg(0,2,engine(),[app(),...extra]),'applied');
  await Promise.all(extra.map(g=>f.open(0,'app',g)));
  assert.equal((await f.upgrade(0,'engine',engine())).status,403);
  assert.equal((await f.upgrade(0,'app',app())).status,403);
  await f.read(a,1); await f.read(a,2);
  await f.read(b,1); await f.reply(eb,1);
  assert.equal(b.sent.at(-1).type,'result'); assert.equal(ea.sent.length,1);
  f.restart(); f.ops.length=0;
  assert.equal(f.reg(0,3,null,[]),'applied');
  assert.deepEqual(f.ops,['SELECT:tenant','SELECT:child','UPDATE:child']);
  assert.deepEqual([ea.closed,a.closed,eb.closed,b.closed],[true,true,false,false]);
  await f.read(b,2); await f.reply(eb,2); assert.equal(b.sent.at(-1).type,'result');
});

test('cold tag and attachment corruption cannot cross registration or allocate new state', async()=>{
  const f=fixture(); const [[ea,a],[eb,b]]=await connected(f);
  const sent=f.sends.length;
  f.sockets.set(a,'r2:app'); // Runtime-routing hint contradicts immutable attachment route.
  f.restart(); await f.read(a,1);
  assert.equal(a.closed,true); assert.equal(f.sends.length,sent);
  assert.deepEqual([ea.closed,eb.closed,b.closed],[false,false,false]);
  const x={closed:false,close(){this.closed=true;}};
  f.sockets.set(x,'r5:app'); f.ops.length=0;
  await f.read(x,1); assert.equal(x.closed,true); assert.deepEqual(f.ops,[]);
  b.attachment={...b.attachment,high:[]}; f.restart();
  await f.read(b,1); assert.equal(b.closed,true);
});

test('expired, offline, wrong roster, and missing cold owner fail closed without provisioning', async()=>{
  const f=fixture(); const [[ea,a],[eb,b]]=await connected(f);
  await f.read(a,1); f.clock.wall=5000; await f.reply(ea,1);
  assert.notEqual(a.sent.at(-1).type,'result');
  f.restart(); f.fail(); assert.equal(f.paid(2,false),'denied');
  assert.deepEqual([ea.closed,eb.closed,b.closed],[true,true,true]);
  const g=fixture({allocate:false});
  assert.equal(g.paid(1,true),'denied');
  assert.deepEqual(g.ops,['SELECT:tenant']);
  assert.equal(provisionTenantRelay(g.storage,scope,100,'existing'),false);
  const h=fixture();
  const reversed={...scope,registrations:[...scope.registrations].reverse()};
  assert.equal(provisionTenantRelay(h.storage,reversed,100,'existing'),false);
  assert.throws(()=>createTenantRelay(h.ctx,{...h.deps,scope:{...scope,registrations:[...scope.registrations,...scope.registrations,...scope.registrations]}}));
  h.db.exec('DELETE FROM browse_authority WHERE singleton=2');
  assert.equal(provisionTenantRelay(h.storage,scope,100,'existing'),false);
});
