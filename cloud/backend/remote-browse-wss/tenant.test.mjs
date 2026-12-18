// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { createTenantRelay, provisionTenantRelay } from './tenant.mjs';

const id=x=>`synthetic_opaque_${x}`;
const scope={environment:id('environment'),tenant:id('tenant'),registrations:['a','b'].map(x=>({registration:id(`reg_${x}`),route:id(`route_${x}`)}))};
const {environment,tenant}=scope;
const instance='synthetic_instance';
const engine=()=>({authority:id('engine'),lease:`1_${id('engine')}`,generation:id('binding'),instance,connection:id('connection'),registered:true,attested:true,expires:7000});
const app=(revision=1,key='app',entitlement=1)=>({authority:id(key),lease:`${revision}_${id(key)}`,device:id(`device_${key}`),session:id(`session_${key}`),
  member:true,role:id('reader'),deviceApproved:true,sessionLive:true,entitlement,optedIn:true,canRead:true,expires:4000});

function fixture({allocate=true}={}) {
  const db=new DatabaseSync(':memory:');
  const ops=[], sockets=new Map(), reads=[], sends=[];
  const clock={wall:100,mono:100};
  let rejectUpdate=false, suppressClose=false;
  const storage={sql:{exec(q,...args){
    const [op]=q.split(' ');
    ops.push(`${op}:${q.includes('browse_tenant')?'tenant':'child'}`);
    if (rejectUpdate && op==='UPDATE' && q.includes('browse_tenant')) throw Error('offline');
    return {toArray:()=>db.prepare(q).all(...args)};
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
    verifyAppUpgrade:x=>verify(x,'app'),verifyEngineUpgrade:x=>verify(x,'engine'),
    webSocketPair(){
      const s={closed:false,sent:[],send(text){assert.ok(!this.closed); const wire=JSON.parse(text); this.sent.push(wire); sends.push([s,wire]);},
        close(){if (!suppressClose) this.closed=true;}, serializeAttachment(x){this.attachment=structuredClone(x);},
        deserializeAttachment(){return structuredClone(this.attachment);}};
      return [{server:s},s];
    },upgradeResponse:({server})=>({status:101,server}),
    encodeEngineRequest:({id,op})=>JSON.stringify({id,op}),decodeEngine:JSON.parse,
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
  const reply=(s,id)=>message(s,{type:'private-result',id,body:{engineInstance:instance,permission:'read',
    features:{sessionControl:'available',queueEditing:'available',seek:'available',presentationEvidence:'available',graphEditing:'available'},
    targetSetIds:[],maxSessions:1,maxQueueEntries:1,graphIds:[]}});
  return {db,ops,sockets,reads,sends,clock,storage,paid,reg,upgrade,open,read,reply,ctx,deps,
    restart(){owner=createTenantRelay(ctx,deps);}, fail(){rejectUpdate=true;}, skipClose(x){suppressClose=x;}};
}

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
