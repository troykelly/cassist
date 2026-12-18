// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { ArtworkIndex, expiryHead } from '../artwork-index/index.mjs';
import { ArtworkStorage, ENVELOPE_OVERHEAD, MAX_CIPHERTEXT } from './storage.mjs';

const hex = number => number.toString(16).padStart(64, '0');
const good = {kind:'committed'};
const absent = {kind:'definitelyAbsent'};
const unknown = {kind:'unknown'};
const verify = () => true; // Storage only; not a signed engine/descriptor proof fixture.
const text = new TextEncoder().encode('synthetic bounded payload');
const digest = async bytes => Buffer.from(await crypto.subtle.digest('SHA-256', bytes)).toString('hex');
const deferred = () => { let resolve; const promise = new Promise(r => { resolve = r; }); return {promise, resolve}; };
const run = () => new Promise(resolve => setImmediate(resolve));

async function fixture({scheduled=false}={}) {
  const db = new DatabaseSync(':memory:');
  const statements = [], executed = [], alarms = [];
  let failArm = false;
  const sql = {sql:{exec:(query,...args) => ({toArray:() => {
    statements.push(query); executed.push([query,args]); return db.prepare(query).all(...args);
  }})}, transactionSync(fn) {
    db.exec('SAVEPOINT owner');
    try { const result = fn(); db.exec('RELEASE owner'); return result; }
    catch (error) { db.exec('ROLLBACK TO owner; RELEASE owner'); throw error; }
  }};
  const alarm = scheduled ? {
    transactionSync:sql.transactionSync,
    peekPending:()=>db.prepare('SELECT due FROM fixture_alarm').get().due,
    peek() { return this.peekPending(); }, // Inspection shorthand for existing assertions, not the port.
    replace(due) {
      db.prepare('UPDATE fixture_alarm SET due=?,version=version+1').run(due); alarms.push(due);
      if (failArm) throw Error('synthetic alarm transaction failure');
    },
  } : null;
  if (alarm) db.exec('CREATE TABLE fixture_alarm(due INTEGER,version INTEGER); INSERT INTO fixture_alarm VALUES(NULL,0)');
  const index = new ArtworkIndex(sql,alarm);
  if (alarm) index.initializeLifecycle();
  else index.initialize();
  statements.length=executed.length=0;
  const cache = new Map(), calls = [];
  const objects = {
    async putOnce(path, bytes, condition) {
      calls.push(['put',path]); assert.equal(condition.ifAbsent,true); assert.ok(condition.signal instanceof AbortSignal); assert.ok(!cache.has(path));
      cache.set(path,new Uint8Array(bytes)); return good;
    },
    async getExact(path) {
      calls.push(['get',path]); const bytes = cache.get(path);
      return bytes ? {kind:'stream',size:bytes.length,body:new ReadableStream({start(c){ c.enqueue(bytes); c.close(); }})} : {kind:'absent'};
    },
    async deleteExact(path) { calls.push(['delete',path]); cache.delete(path); return absent; },
  };
  const key = await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  let nonce = 0;
  const custody = {async key(){ return key; }, async nextIv(){ const bytes = new Uint8Array(12); new DataView(bytes.buffer).setUint32(8,++nonce); return bytes; }};
  const state = {now:100, allow:true, validUntil:10000};
  const fence = (binding, action) => state.allow && binding.generation === index.usage().generation ? action(state) : undefined;
  const binding = {index:hex(1),generation:1,namespace:hex(20),keyGeneration:hex(30),validUntil:10000};
  const descriptor = {index:binding.index,digest:await digest(text),tag:hex(2),createdAt:100,expiresAt:300};
  let owner = true;
  const compose = overrides => new ArtworkStorage({index,objects,namespace:binding.namespace,keyGeneration:binding.keyGeneration,custody,
    expiry:alarm && {fence(namespace,keyGeneration,act) {
      if (owner && namespace===binding.namespace && keyGeneration===binding.keyGeneration) act(state.now);
    }},...overrides});
  const service = compose();
  const stage = extras => service.stage({binding,descriptor,bytes:text,fence,verify,...extras});
  const look = () => service.lookup(binding,fence);
  const pendingWake=()=>db.prepare('SELECT due,version FROM fixture_alarm WHERE due IS NOT NULL').get();
  return {db,index,cache,calls,objects,key,custody,state,fence,binding,descriptor,compose,service,stage,look,statements,alarms,alarm,executed,sql,pendingWake,
    restart:()=>compose({index:new ArtworkIndex(sql,alarm)}), failArm:v=>{failArm=v;}, owner:v=>{owner=v;},
    consumeWake:(event=pendingWake())=>!!event && sql.transactionSync(()=>
      db.prepare('UPDATE fixture_alarm SET due=NULL WHERE version=? AND due<=?').run(event.version,state.now).changes===1)};
}

test('cold reserves before PUT, publishes one exact ciphertext, and warm uses one GET', async () => {
  const f = await fixture();
  assert.equal(f.look().kind,'confirmedAbsent');
  const real = f.objects.putOnce;
  f.objects.putOnce = async (...args) => {
    assert.equal(f.look().kind,'blocked');
    assert.deepEqual({...f.index.usage()},{generation:1,objects:1,bytes:text.length+ENVELOPE_OVERHEAD+1024,fills:1});
    assert.equal(Buffer.from(args[1]).includes(Buffer.from(text)),false);
    assert.equal(args[1].length,text.length+ENVELOPE_OVERHEAD);
    return real(...args);
  };
  assert.deepEqual(await f.stage(),{kind:'published'});
  assert.deepEqual(f.calls.map(x=>x[0]),['put']);
  assert.equal(f.index.usage().fills,0);
  const record = f.look().record;
  let consumed = 0;
  const consume = (bytes,d) => { consumed++; assert.deepEqual(bytes,text); assert.deepEqual(d,f.descriptor); return true; };
  assert.deepEqual(await f.service.read({binding:f.binding,record,fence:f.fence,verify,consume}),{kind:'consumed'});
  assert.equal(consumed,1);
  assert.deepEqual(f.calls.map(x=>x[0]),['put','get']);
  assert.equal(f.calls[0][1],f.calls[1][1]);
  assert.equal((await f.stage()).kind,'unavailable');
  assert.equal(f.calls.length,2);
});

test('same index concurrent staging, revoked completion, and ambiguous cleanup stay charged', async () => {
  const f = await fixture();
  const real = f.objects.putOnce;
  const inFlight = deferred(), started = deferred();
  f.objects.putOnce = async (...args) => { await real(...args); started.resolve(); return inFlight.promise; };
  f.objects.deleteExact = async path => { f.calls.push(['delete',path]); return unknown; };
  const first = f.stage(); await started.promise;
  assert.equal((await f.stage()).kind,'unavailable');
  assert.equal(f.look().kind,'blocked');
  const [handle] = f.index.cleanupPage({generation:1,now:300,type:'due'});
  assert.equal(await f.service.retirePublished(handle),false);
  assert.equal(await f.service.retryDeletion(handle),false);
  assert.deepEqual(f.calls.map(x=>x[0]),['put']);
  f.index.invalidate(1);
  inFlight.resolve(good);
  assert.equal((await first).kind,'unavailable');
  assert.deepEqual(f.calls.map(x=>x[0]),['put','delete']);
  assert.deepEqual({...f.index.usage()},{generation:2,objects:1,bytes:text.length+ENVELOPE_OVERHEAD+1024,fills:0});
  const realPath = f.calls[0][1];
  f.objects.deleteExact = async path => { assert.equal(path, realPath); f.cache.delete(path); return absent; };
  assert.equal(await f.compose().retryDeletion({...handle,generation:2}),false);
  assert.equal(await f.compose().retryDeletion(handle),true);
  assert.equal(await f.compose().retryDeletion(handle),false);
  assert.deepEqual({...f.index.usage()},{generation:2,objects:0,bytes:0,fills:0});
});

test('unknown PUT across restart does not release capacity or invoke DELETE', async () => {
  for (const throwInstead of [false,true]) {
    const f = await fixture();
    f.objects.putOnce = async path => { f.calls.push(['put',path]); if (throwInstead) throw Error('synthetic timeout'); return unknown; };
    assert.equal((await f.stage()).kind,'unavailable');
    const [handle] = f.index.cleanupPage({generation:1,now:300,type:'due'});
    const restarted = f.compose();
    assert.equal(await restarted.retryDeletion(handle),false);
    assert.equal(await restarted.retirePublished(handle),false);
    assert.equal(f.look().kind,'blocked');
    assert.equal((await f.stage()).kind,'unavailable');
    assert.equal(f.index.usage().fills,1);
    assert.equal(f.index.usage().objects,1);
    assert.deepEqual(f.calls.map(x=>x[0]),['put']);
  }
});

test('pre-PUT denial or proved no-write refunds with no fake deletion receipt', async () => {
  const f = await fixture();
  f.custody.nextIv = async () => { f.state.allow=false; return new Uint8Array(12); };
  assert.equal((await f.stage()).kind,'unavailable');
  assert.deepEqual(f.calls,[]);
  assert.equal(f.index.usage().bytes,0);
  f.state.allow=true;
  f.custody.nextIv = async () => new Uint8Array(12);
  f.objects.putOnce = async path => { f.calls.push(['put',path]); return {kind:'provablyNoWrite'}; };
  assert.equal((await f.stage()).kind,'unavailable');
  assert.deepEqual(f.calls.map(x=>x[0]),['put']);
  assert.equal(f.index.usage().bytes,0);
});

test('earlier publish and failed invalidate/claim are atomic; no late alarm moves earlier work', async () => {
  const f=await fixture({scheduled:true});
  const h=f.index.reserve({index:f.binding.index,generation:1,now:100,rightsUntil:450,maxStoredBytes:30});
  assert.equal(f.alarm.peek(),450);
  f.failArm(true);
  assert.throws(()=>f.index.publish(h,f.descriptor,30,100));
  assert.equal(f.alarm.peek(),450); assert.equal(f.index.usage().fills,1);
  f.failArm(false);
  assert.equal(f.index.publish(h,f.descriptor,30,100),true);
  assert.equal(f.alarm.peek(),300);
  f.failArm(true);
  assert.throws(()=>f.index.invalidate(1,110));
  assert.equal(f.index.usage().generation,1); assert.equal(f.alarm.peek(),300);
  f.state.now=300; f.consumeWake();
  await assert.rejects(f.restart().expire());
  assert.equal(f.index.attemptState(h),1); assert.equal(f.alarm.peek(),null); assert.deepEqual(f.calls,[]);
  f.failArm(false); // Explicit replay by the modeled alarm runtime after handler failure.
  assert.equal((await f.restart().expire()).deleted,1);
  assert.equal(f.alarm.peek(),null);
});

test('warm rejects absent, tampered, too large and falsely announced streams without refill', async () => {
  const f = await fixture(); await f.stage();
  const record = f.look().record;
  const input = {binding:f.binding,record,fence:f.fence,verify,consume(){ assert.fail('no plaintext handoff'); }};
  const sealed = f.cache.get(f.calls[0][1]);
  let cancellations = 0;
  for (const bad of [null, 'absent', 'tamper', 'long', 'short', 'oversize', 'version']) {
    f.objects.getExact = async path => {
      f.calls.push(['get',path]);
      if (!bad || bad === 'absent') return bad ? {kind:'absent'} : null;
      const data = new Uint8Array(bad === 'long' ? sealed.length+1 : bad === 'short' ? sealed.length-1 : sealed.length);
      data.set(sealed.subarray(0,data.length));
      if (bad === 'tamper') data[17] ^= 1;
      if (bad === 'version') data[0] ^= 1;
      return {kind:'stream',size:bad === 'oversize' ? MAX_CIPHERTEXT+1 : sealed.length,body:new ReadableStream({
        start(c){ c.enqueue(data); if (!['long','oversize'].includes(bad)) c.close(); }, cancel(){ cancellations++; },
      })};
    };
    assert.equal((await f.service.read(input)).kind,'unavailable');
  }
  assert.equal(cancellations,2);
  assert.deepEqual(f.calls.map(x=>x[0]),['put',...Array(7).fill('get')]);
  assert.equal(f.index.usage().objects,1);
  assert.equal((await f.service.read({...input,verify:()=>false})).kind,'unavailable');
  assert.equal((await f.service.read({...input,record:{...record,tag:hex(5)}})).kind,'unavailable');
  assert.equal((await f.service.read({...input,binding:{...f.binding,namespace:hex(8)}})).kind,'unavailable');
  assert.equal(f.calls.length,8);
});

test('AEAD rejects wrong attempt/namespace/key-generation even with same key and forged storage', async () => {
  const f = await fixture(); await f.stage();
  const original = f.look().record;
  const input = {fence:f.fence,verify,consume(){ assert.fail('wrong binding'); }};
  // Simulate a valid-looking index entry and intentionally return old ciphertext under wrong routes.
  const oldPath = f.calls[0][1];
  const get = f.objects.getExact;
  f.objects.getExact = () => get(oldPath);
  for (const variation of ['attempt','namespace','keyGeneration','generation','descriptor']) {
    const record = {...original}; const binding = {...f.binding};
    if (variation === 'attempt') record.attempt=hex(100);
    if (variation === 'namespace') binding.namespace=hex(300);
    if (variation === 'keyGeneration') binding.keyGeneration=hex(400);
    if (variation === 'generation') binding.generation=record.generation=2;
    if (variation === 'descriptor') record.tag=hex(500);
    const index = {lookupOutcome:() => ({kind:'hit',record})};
    const service = f.compose({index,namespace:binding.namespace,keyGeneration:binding.keyGeneration});
    assert.equal((await service.read({...input,binding,record,fence:(_,run)=>run(f.state)})).kind,'unavailable');
  }
  assert.equal(f.calls.length,6);
});

test('late fences and invalidations cannot invoke async actions or consume bytes', async () => {
  const f = await fixture();
  const late = (_,op) => { queueMicrotask(() => op(f.state)); return true; };
  assert.equal((await f.stage({fence:late})).kind,'unavailable');
  await run();
  assert.deepEqual(f.calls,[]);
  const source = new Uint8Array(text);
  assert.equal((await f.stage({bytes:source,verify:async()=>{ source.fill(0); return true; }})).kind,'published');
  const record = f.look().record;
  const stop = new AbortController();
  const get = f.objects.getExact;
  f.objects.getExact = async path => { const result = await get(path); stop.abort(); return result; };
  assert.equal((await f.service.read({binding:f.binding,record,fence:f.fence,verify,signal:stop.signal,
    consume(){ assert.fail('cancelled'); }})).kind,'unavailable');
  assert.deepEqual(f.calls.map(x=>x[0]),['put','get']);
});

test('in-flight abort never treats later PUT completion as quiescence', async () => {
  const f = await fixture();
  const abort = new AbortController(), started = deferred(), late = deferred();
  f.objects.putOnce = async (path, _bytes, {signal}) => {
    f.calls.push(['put',path]); started.resolve(signal);
    return late.promise;
  };
  const staging = f.stage({signal:abort.signal});
  const portSignal = await started.promise;
  abort.abort();
  assert.equal((await staging).kind,'unavailable');
  assert.equal(portSignal.aborted,true);
  late.resolve(good);
  await run();
  assert.equal(f.look().kind,'blocked');
  assert.equal(f.index.usage().fills,1);
  assert.deepEqual(f.calls.map(x=>x[0]),['put']);
});

test('wall timeout cancels a stalled actual stream and never consumes partial data', async () => {
  const f = await fixture(); await f.stage();
  let cancelled = false;
  f.objects.getExact = async () => ({kind:'stream',size:64,body:new ReadableStream({cancel(){ cancelled=true; }})});
  const read = await f.compose({wallMs:25}).read({binding:f.binding,record:f.look().record,fence:f.fence,verify,
    consume(){ assert.fail('partial stream'); }});
  assert.equal(read.kind,'unavailable');
  assert.equal(cancelled,true);
});

test('scheduled expiry couples reservation and alarm rollback before any PUT; warm is unchanged', async () => {
  const f=await fixture({scheduled:true});
  assert.equal(f.alarm.peek(),null);
  const failed=f.stage(); f.failArm(true);
  assert.equal((await failed).kind,'unavailable');
  assert.equal(f.alarm.peek(),null);
  assert.equal(f.index.usage().objects,0);
  assert.deepEqual(f.calls,[]);
  f.failArm(false); f.alarms.length=0;
  const put=f.objects.putOnce;
  f.objects.putOnce=(...args)=>{ assert.equal(f.alarm.peek(),300); return put(...args); };
  assert.equal((await f.stage()).kind,'published');
  assert.deepEqual(f.alarms,[300]);
  f.statements.length=0;
  const record=f.look().record;
  assert.equal((await f.service.read({binding:f.binding,record,fence:f.fence,verify,consume:()=>true})).kind,'consumed');
  assert.ok(f.statements.every(q=>!q.includes('cleanup_active') && !q.includes('retry_due')));
  assert.deepEqual(f.alarms,[300]);
  f.state.now=299;
  assert.deepEqual(await f.service.expire(),{examined:0,deleted:0,quarantined:0});
  assert.deepEqual(f.alarms,[300]);
  f.state.now=300;
  assert.equal(f.look().kind,'blocked');
  f.consumeWake();
  assert.deepEqual(await f.restart().expire(),{examined:1,deleted:1,quarantined:0});
  assert.equal(f.alarm.peek(),null);
  assert.deepEqual(f.calls.map(x=>x[0]),['put','get','delete']);
  assert.equal(f.index.usage().bytes,0);
  const changes=f.alarms.length;
  await f.restart().expire(); assert.equal(f.alarms.length,changes);
});

test('integrated sparse lifecycle uses three fewer logical row mutations without rewriting expiry indexes at equal publish', async () => {
  const f=await fixture({scheduled:true});
  assert.equal((await f.stage()).kind,'published');
  const tables=f.db.prepare(`SELECT name,rootpage FROM sqlite_schema WHERE name GLOB 'art_*'`).all();
  assert.equal(tables.some(x=>x.name==='art_work'),false);
  const indexes=tables.filter(x=>x.name.startsWith('art_scheduled_') && ['cleanup','active','retry'].some(k=>x.name.endsWith(k)));
  const tableWrites = () => f.executed.filter(([s])=>/^\s*(INSERT|UPDATE|DELETE) /.test(s));
  function indexChanges(query,args) {
    const ops=f.db.prepare(`EXPLAIN ${query}`).all(...args);
    const cursors=new Map(ops.filter(x=>x.opcode==='OpenWrite').map(x=>[x.p1,indexes.find(i=>i.rootpage===x.p2)?.name]));
    return ops.filter(x=>['IdxDelete','IdxInsert','Delete','Insert'].includes(x.opcode) && cursors.get(x.p1)).map(x=>[x.opcode,cursors.get(x.p1)]);
  }
  const publish=tableWrites().find(([s])=>s.includes('state = 1'));
  assert.ok(publish);
  assert.deepEqual(indexChanges(...publish),[]);
  assert.equal(tableWrites().length,4); // reserve + publish descriptor/budget only
  f.state.now=300; f.consumeWake(); await f.restart().expire();
  assert.equal(tableWrites().length,7); // retire + exact refund descriptor/budget
  const retire=tableWrites().find(([s])=>s.includes('retry_due=?+6000'));
  const retireMods=indexChanges(...retire);
  assert.deepEqual(new Set(retireMods.map(x=>x[1])),new Set(['art_scheduled_active','art_scheduled_retry']));
  assert.ok(retireMods.some(([op,name])=>op==='IdxDelete' && name==='art_scheduled_active'));
  assert.ok(retireMods.some(([op,name])=>op==='IdxInsert' && name==='art_scheduled_retry'));
  // VDBE includes conditional retry removal/active insertion branches; runtime
  // state constraints determine which actually execute, not opcode count.
  const refund=tableWrites().find(([s])=>s.includes('DELETE FROM art_scheduled_descriptor'));
  assert.ok(indexChanges(...refund).some(([op,name])=>op==='IdxDelete' && name==='art_scheduled_retry'));
});

test('scheduled schema is virgin-only and all-state keyset diagnostics still enumerate quarantine and retired attempts', async () => {
  const f=await fixture({scheduled:true});
  assert.throws(()=>f.index.initialize());
  assert.throws(()=>f.index.initializeLifecycle());
  const legacy=new ArtworkIndex(f.sql);
  assert.throws(()=>legacy.initialize());
  assert.throws(()=>legacy.reserve({index:hex(10),generation:1,now:100,rightsUntil:300,maxStoredBytes:30}));
  const old=await fixture();
  assert.throws(()=>new ArtworkIndex(old.sql,{transactionSync:old.sql.transactionSync,peek:()=>null,replace(){}}),/pending atomic alarm port/);
  const scheduled=new ArtworkIndex(old.sql,{transactionSync:old.sql.transactionSync,peekPending:()=>null,replace(){assert.fail('no alarm');}});
  assert.throws(()=>scheduled.initializeLifecycle());
  assert.throws(()=>scheduled.usage());
  const pending=f.index.reserve({index:hex(10),generation:1,now:100,rightsUntil:300,maxStoredBytes:30});
  const committed=f.index.reserve({index:hex(11),generation:1,now:100,rightsUntil:300,maxStoredBytes:30});
  assert.ok(f.index.publish(committed,{...f.descriptor,index:hex(11)},30,100));
  assert.ok(f.index.retireQuiesced(committed,150));
  f.state.now=300;
  f.objects.deleteExact=async()=>unknown;
  await f.restart().expire();
  assert.equal(f.index.usage().fills,1);
  const rows=f.index.cleanupPage({type:'due',generation:1,now:300});
  assert.deepEqual(new Set(rows.map(r=>r.attempt)),new Set([pending.attempt,committed.attempt]));
  assert.equal(f.index.nextExpiry(1),300);
  assert.equal(f.index.publish(pending,{...f.descriptor,index:hex(10)},30,100),false);
});

test('restart quarantines ambiguous late PUT and exact known no-write can abandon without DELETE', async () => {
  const f=await fixture({scheduled:true});
  f.objects.putOnce=async path=>{f.calls.push(['put',path]);return unknown;};
  assert.equal((await f.stage()).kind,'unavailable');
  f.state.now=300; f.consumeWake();
  assert.deepEqual(await f.restart().expire(),{examined:1,deleted:0,quarantined:1});
  assert.equal(f.alarm.peek(),null);
  const charged=f.index.usage();
  f.cache.set(f.calls[0][1],text); // synthetic late completion after quarantine
  await f.restart().expire();
  assert.deepEqual(f.index.usage(),charged);
  assert.equal(charged.fills,1);
  assert.deepEqual(f.calls.map(x=>x[0]),['put']);
  const another={...f.binding,index:hex(42)};
  f.objects.putOnce=async()=>({kind:'provablyNoWrite'});
  assert.equal((await f.stage({binding:another,descriptor:{...f.descriptor,index:another.index,createdAt:300,expiresAt:500}})).kind,'unavailable');
  assert.deepEqual(f.index.usage(),charged);
  assert.equal(f.alarm.peek(),null);
});

test('bounded stale and current work makes progress alongside persistently failing deletions', async () => {
  const f=await fixture({scheduled:true});
  const plans=f.db.prepare(`EXPLAIN QUERY PLAN ${expiryHead}`).all(2,2,250).map(r=>r.detail);
  assert.equal(plans.filter(x=>x.includes('SEARCH art_scheduled_descriptor USING COVERING INDEX art_scheduled_active')).length,2);
  assert.ok(plans.some(x=>x.includes('art_scheduled_descriptor USING COVERING INDEX art_scheduled_retry')),plans.join('\n'));
  function fill(n,g,expiry) {
    const descriptor={...f.descriptor,index:hex(n),expiresAt:expiry};
    const handle=f.index.reserve({index:descriptor.index,generation:g,now:100,rightsUntil:expiry,maxStoredBytes:30});
    assert.ok(handle); assert.equal(f.index.publish(handle,descriptor,30,100),true); return handle;
  }
  const first=fill(100,1,250);
  for (let n=101;n<136;n++) fill(n,1,250);
  assert.deepEqual(f.alarms,[250]); // equal earliest is not re-armed
  f.state.now=110;
  assert.equal(f.index.invalidate(1,110),true);
  assert.equal(f.alarm.peek(),110);
  fill(200,2,240);
  f.state.now=250;
  const calls=[];
  f.objects.deleteExact=async path=>{calls.push(path);return path.endsWith(first.attempt)?unknown:absent;};
  for (let n=0;n<5;n++) {
    f.consumeWake();
    const r=await f.restart().expire(); assert.ok(r.examined<=8);
  }
  assert.equal(new Set(calls).size,37);
  assert.equal(calls.length,37);
  assert.equal(f.index.usage().objects,1);
  assert.equal(f.alarm.peek(),6250);
  f.state.now=6250; f.consumeWake(); await f.restart().expire();
  assert.equal(f.alarm.peek(),18250);
  assert.equal(f.index.usage().objects,1);
});

test('retry is durable before provider await; cancellation or stale owner cannot refund', async () => {
  for (const kind of ['cancel','owner','clock','generation']) {
    const f=await fixture({scheduled:true}); assert.equal((await f.stage()).kind,'published');
    f.state.now=300; f.consumeWake();
    const stop=new AbortController(), late=deferred(), called=deferred();
    f.objects.deleteExact=path=>{called.resolve(path); return late.promise;};
    const current=f.restart(), cleaning=current.expire(stop.signal);
    const path=await called.promise;
    assert.equal(f.alarm.peek(),6300);
    if (kind==='cancel') stop.abort();
    if (kind==='owner') f.owner(false);
    if (kind==='clock') f.state.now=299;
    if (kind==='generation') assert.equal(f.index.invalidate(1,300),true);
    late.resolve(absent);
    const r=await cleaning;
    assert.equal(r.deleted,kind==='generation'?1:0); // immutable exact old path, not replacement
    if (kind!=='generation') {
      assert.equal(f.index.usage().objects,1);
      f.owner(true); f.state.now=6300; f.consumeWake();
      f.objects.deleteExact=async candidate=>{assert.equal(candidate,path);return absent;};
      assert.equal((await f.restart().expire()).deleted,1);
    }
    assert.equal(f.index.usage().objects,0);
  }
});

test('only claim preserves a durable unconsumed due wake; advancing clock does not postpone it', async () => {
  for (const [deadlines,expected] of [
    [[300,301,302],[301,301,6302]], // Previously 301, 302, 6302; one write saved.
    [[300,300,300],[300,300,6300]], // Equal deadlines were already a no-op.
    [[300],[6300]], // No other due work: must arm the retry.
  ]) {
    const f=await fixture({scheduled:true});
    for (const [k,expiresAt] of deadlines.entries()) {
      const descriptor={...f.descriptor,index:hex(201+k),expiresAt};
      const h=f.index.reserve({index:descriptor.index,generation:1,now:100,rightsUntil:expiresAt,maxStoredBytes:30});
      assert.ok(f.index.publish(h,descriptor,30,100));
    }
    f.state.now=deadlines.at(-1);
    const first=f.pendingWake(); assert.ok(f.consumeWake(first));
    assert.equal(f.alarm.peek(),null);
    const seen=[];
    f.objects.deleteExact=async()=>{
      seen.push(f.alarm.peek());
      assert.equal(f.consumeWake(first),false); // duplicate/stale delivery cannot clear the new wake
      if (deadlines.length===3 && deadlines[2]===302) f.state.now++;
      return unknown;
    };
    const before=f.alarms.length, firstRetry=f.state.now+6000;
    assert.equal((await f.restart().expire()).examined,deadlines.length);
    assert.deepEqual(seen,expected);
    assert.deepEqual(f.alarms.slice(before),[...new Set(expected)]);
    assert.equal(f.alarm.peek(),firstRetry);
    assert.equal(f.consumeWake(),false); // attempts to deliver the future guard cannot consume it
  }
});

test('a future pending wake is replaced by overdue work and an empty queue clears a due wake', async () => {
  const f=await fixture({scheduled:true});
  for (const index of [hex(250),hex(251)]) {
    assert.ok(f.index.reserve({index,generation:1,now:100,rightsUntil:300,maxStoredBytes:30}));
  }
  f.state.now=300;
  f.alarm.transactionSync(()=>f.alarm.replace(400)); // Synthetic displaced wake, e.g. an early unrelated replay.
  f.alarms.length=0;
  assert.deepEqual(f.index.claimExpiry(300),{kind:'quarantined'});
  assert.deepEqual(f.alarms,[300]);
  assert.deepEqual(f.index.claimExpiry(300),{kind:'quarantined'});
  assert.deepEqual(f.alarms,[300,null]);
  assert.equal(f.index.usage().fills,2);
  assert.deepEqual(f.calls,[]);
});

test('mandatory re-arm failure rolls back; failed deliveries replay without consuming a newer wake', async () => {
  const f=await fixture({scheduled:true});
  const h=f.index.reserve({index:f.binding.index,generation:1,now:100,rightsUntil:300,maxStoredBytes:30});
  assert.ok(f.index.publish(h,f.descriptor,30,100));
  f.state.now=300;
  const delivery=f.pendingWake(); assert.ok(f.consumeWake(delivery));
  f.failArm(true);
  await assert.rejects(f.restart().expire(),/transaction failure/);
  assert.equal(f.index.attemptState(h),1);
  assert.equal(f.alarm.peek(),null);
  assert.deepEqual(f.calls,[]);
  f.failArm(false);
  f.objects.deleteExact=async()=>{
    assert.equal(f.alarm.peek(),6300);
    assert.equal(f.consumeWake(delivery),false);
    return unknown;
  };
  assert.equal((await f.restart().expire()).examined,1);
  assert.equal(f.alarm.peek(),6300);
  f.state.now=6300; assert.ok(f.consumeWake());
  f.objects.deleteExact=async()=>absent;
  assert.equal((await f.restart().expire()).deleted,1);
  assert.equal(f.alarm.peek(),null);
});
