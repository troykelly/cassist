// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { ArtworkIndex } from '../artwork-index/index.mjs';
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

async function fixture() {
  const db = new DatabaseSync(':memory:');
  const sql = {sql:{exec:(query,...args) => ({toArray:() => db.prepare(query).all(...args)})}, transactionSync(fn) {
    db.exec('SAVEPOINT owner');
    try { const result = fn(); db.exec('RELEASE owner'); return result; }
    catch (error) { db.exec('ROLLBACK TO owner; RELEASE owner'); throw error; }
  }};
  const index = new ArtworkIndex(sql); index.initialize();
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
  const compose = overrides => new ArtworkStorage({index,objects,namespace:binding.namespace,keyGeneration:binding.keyGeneration,custody,...overrides});
  const service = compose();
  const stage = extras => service.stage({binding,descriptor,bytes:text,fence,verify,...extras});
  const look = () => service.lookup(binding,fence);
  return {db,index,cache,calls,objects,key,custody,state,fence,binding,descriptor,compose,service,stage,look};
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
