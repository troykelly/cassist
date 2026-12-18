// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { ArtworkIndex, limits } from '../artwork-index/index.mjs';
import { ENVELOPE_OVERHEAD } from '../artwork-storage/storage.mjs';
import { png } from '../remote-browse/png-fixtures.mjs';
import { createArtworkComposition } from './composition.mjs';
import { createMeteredBrowse } from './metered.mjs';
import { initialize as initializeQuota } from '../browse-quota/quota.mjs';

const wire = x => new TextEncoder().encode(JSON.stringify(x));
const hex = n => n.toString(16).padStart(64,'0');
const ref = k => `${k}_${'1'.repeat(32)}`;
const body = png();
const digest = Buffer.from(await crypto.subtle.digest('SHA-256',body)).toString('hex');
const proof = ({v,nonce,connection,index,phase,expiresAt}, changes) => wire({v,nonce,connection,index,phase,digest,expiresAt,allowed:true,...changes});
const deferred = () => { let resolve; const promise = new Promise(r => { resolve=r; }); return {resolve,promise}; };

async function fixture(metered = false) {
  const clock = {now:10000, generation:1, inFence:false};
  const snapshot = Object.fromEntries('environment tenant viewer device session engine registration connection membership entitlement account library role permission rights revision key item art'.split(' ').map(k=>[k, ref(k)]));
  Object.assign(snapshot,Object.fromEntries('authenticated deviceApproved registered connected paid member canBrowse enabled visible cleared withinQuota canViewImage'.split(' ').map(k=>[k,true])),
    {validUntil:clock.now+60_000,operation:'thumbnail',cursor:null,query:null});
  const input = wire({v:1,op:'thumbnail',library:snapshot.library,item:snapshot.item,art:snapshot.art});
  const calls = [], sql = [], deliveries = [], deliveredViews = [], blobs = new Map();
  const db = new DatabaseSync(':memory:');
  let afterCommit;
  const storage = {sql:{exec(statement,...params) {
    sql.push(statement.trim().split(/\s+/)[0]);
    const rows = () => db.prepare(statement).all(...params.map(p => p instanceof ArrayBuffer ? new Uint8Array(p) : p));
    if (!statement.trim().startsWith('SELECT') && statement.includes('quota')) rows();
    return {toArray:rows, one() { const r = rows(); assert.equal(r.length,1); return r[0]; }};
  }}, transactionSync(fn) {
    db.exec('SAVEPOINT transaction_fixture');
    try { const r = fn(); db.exec('RELEASE transaction_fixture'); afterCommit?.(); return r; }
    catch (error) { db.exec('ROLLBACK TO transaction_fixture; RELEASE transaction_fixture'); throw error; }
  }};
  const index = new ArtworkIndex(storage);
  index.initialize(); sql.length=0;
  if (metered) { initializeQuota(storage); sql.length=0; }
  const hmac = usages => crypto.subtle.generateKey({name:'HMAC',hash:'SHA-256',length:256},false,usages);
  const keys = {indexKey:await hmac(['sign']),descriptorKey:await hmac(['sign','verify'])};
  const key = await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  let nonce = 0;
  const objects = {
    async putOnce(path, bytes, {ifAbsent}) {
      assert.ok(clock.inFence); assert.equal(ifAbsent,true); assert.ok(!blobs.has(path));
      assert.equal(bytes.length,body.length+ENVELOPE_OVERHEAD);
      blobs.set(path,new Uint8Array(bytes)); calls.push('PUT'); return {kind:'committed'};
    },
    async getExact(path) {
      assert.ok(clock.inFence); calls.push('GET');
      const bytes=blobs.get(path);
      if (!bytes) return {kind:'absent'};
      return {kind:'stream',size:bytes.length,body:new ReadableStream({start(c){ c.enqueue(bytes); c.close(); }})};
    },
    async deleteExact(path) { calls.push('DELETE'); blobs.delete(path); return {kind:'definitelyAbsent'}; },
  };
  let fence = action => {
    assert.equal(clock.inFence,false);
    clock.inFence = true;
    try { action({snapshot,now:clock.now,generation:clock.generation}); }
    finally { clock.inFence = false; }
  };
  const options = {index,objects,namespace:hex(2),keyGeneration:hex(3),custody:{key:()=>key,nextIv(){
    const iv=new Uint8Array(12); new DataView(iv.buffer).setUint32(8,++nonce); return iv;
  }}};
  const service = createArtworkComposition(options,keys);
  const open = overrides => service.open({input,fence:act=>fence(act),deliver(bytes){
    assert.ok(clock.inFence); deliveredViews.push(bytes); deliveries.push(new Uint8Array(bytes)); bytes.fill(0); return true;
  },...overrides});
  const result = {index,clock,snapshot,open,calls,sql,deliveries,deliveredViews,objects,blobs,db};
  if (metered) {
    result.aggregate = true;
    result.fences = [];
    const owner = createMeteredBrowse(options,keys, {storage, clock:()=>clock.now, monotonicClock:()=>clock.now,
      withOwner(ctx, act) {
        result.fences.push({phase:ctx.phase,bytes:ctx.bytes});
        if (!result.aggregate || result.deny === ctx.phase) { result.escaped = act; return; }
        fence(sample => { act(sample); act(sample); });
      }, send(binding,id,bytes) {
        assert.ok(clock.inFence);
        assert.equal(binding,snapshot.connection);
        // Observe the committed debit, not just a pending UPDATE statement.
        const {ledger} = db.prepare('SELECT ledger FROM quota WHERE slot=1').get();
        const view = new DataView(ledger.buffer,ledger.byteOffset,ledger.byteLength);
        assert.equal(view.getUint16(ledger.length-2)+1,bytes.byteLength);
        assert.equal(db.isTransaction,false);
        deliveries.push(new Uint8Array(bytes));
        return !result.ambiguous;
      }
    });
    const route = owner.openRoute(snapshot.connection);
    let id=0;
    result.open = overrides => owner.open({route,id:++id,ttlMs:5000,input,...overrides});
    result.owner=owner; result.route=route;
    afterCommit = () => { if (result.advanceAtCommit) clock.now += result.advanceAtCommit; };
  }
  return result;
}

async function accept(c, name, bytes, changes) {
  const step = c.challenge();
  assert.equal(step?.phase,name);
  return c.accept(proof(step,changes),step.connection,bytes);
}
async function fill(f, bytes = new Uint8Array(body)) {
  const c = await f.open(); assert.ok(c);
  assert.equal(await accept(c,'fill',bytes),true);
  return c;
}
async function publish(f) {
  const c = await fill(f); assert.equal(await accept(c,'publish'),true); return c;
}

test('metered composition admits before index or object access and charges exact bytes in one final owner turn', async () => {
  const f = await fixture(true);
  const cold = await publish(f);
  assert.deepEqual(f.sql.slice(0,2),['SELECT','UPDATE']);
  assert.equal(await accept(cold,'release'),true);
  assert.deepEqual(f.sql.slice(-2),['SELECT','UPDATE']);
  assert.equal(f.sql.filter(x=>x==='SELECT').length,7);
  assert.equal(f.sql.filter(x=>x==='INSERT' || x==='UPDATE').length,6);
  assert.equal(f.deliveries.length,1);
  assert.equal(cold.challenge(),null);
  f.sql.length=0;
  const warm = await f.open();
  assert.ok(warm);
  assert.equal(await accept(warm,'decrypt'),true);
  assert.equal(await accept(warm,'release'),true);
  assert.deepEqual(f.calls,['PUT','GET']);
  assert.deepEqual(f.deliveries,[body,body]);
  assert.deepEqual(f.fences.filter(x=>x.phase==='release'),[{phase:'release',bytes:body.length},{phase:'release',bytes:body.length}]);
  assert.equal(f.sql.filter(x=>x==='SELECT').length,5);
  assert.equal(f.sql.filter(x=>x==='UPDATE').length,2);
});

test('metered pre-admission denial or malformed input never touches private cache; denied final release does not debit', async () => {
  const f = await fixture(true);
  f.aggregate=false;
  assert.equal(await f.open(),null);
  f.escaped({snapshot:f.snapshot,now:f.clock.now,generation:1});
  assert.deepEqual(f.sql,[]);
  f.aggregate=true;
  assert.equal(await f.open({input:new Uint8Array(1)}),null);
  assert.deepEqual(f.sql,[]);
  f.snapshot.visible=false;
  assert.equal(await f.open(),null);
  assert.deepEqual(f.sql,[]);
  f.snapshot.visible=true;
  const cold=await publish(f);
  const before=f.db.prepare('SELECT ledger FROM quota').get().ledger;
  const challenge=cold.challenge();
  f.deny='release';
  assert.equal(await cold.accept(proof(challenge),challenge.connection),false);
  assert.deepEqual(f.db.prepare('SELECT ledger FROM quota').get().ledger,before);
  assert.deepEqual(f.deliveries,[]);
  assert.deepEqual(f.calls,['PUT']);
});

test('metered original deadline and unknown send never allow another delivery', async () => {
  const f=await fixture(true);
  const cold=await publish(f);
  f.ambiguous=true;
  assert.equal(await accept(cold,'release'),false);
  assert.equal(cold.challenge(),null);
  assert.equal(f.deliveries.length,1);
  const before=f.db.prepare('SELECT ledger FROM quota').get().ledger;
  assert.equal(before[3],1);
  f.ambiguous=false;
  const warm=await f.open({ttlMs:50});
  assert.ok(warm);
  assert.equal(await accept(warm,'decrypt'),true);
  const challenge=warm.challenge();
  f.clock.now+=50;
  assert.equal(await warm.accept(proof(challenge),challenge.connection),false);
  assert.equal(f.db.prepare('SELECT ledger FROM quota').get().ledger[3],1);
  assert.equal(f.deliveries.length,1);
});

test('metered expiry during durable debit suppresses send and never refunds', async () => {
  const f=await fixture(true);
  const c=await f.open({ttlMs:20});
  assert.ok(c);
  assert.equal(await accept(c,'fill',new Uint8Array(body)),true);
  assert.equal(await accept(c,'publish'),true);
  const challenge=c.challenge();
  f.advanceAtCommit=20;
  assert.equal(await c.accept(proof(challenge),challenge.connection),false);
  assert.equal(f.db.prepare('SELECT ledger FROM quota').get().ledger[3],1);
  assert.equal(f.deliveries.length,0);
});

test('exact SQL and crypto counts with one conditional cold PUT and one warm GET', async t => {
  const f = await fixture();
  const counts = [];
  const digestViews = [], encryptionViews = [], plaintextBuffers = [];
  const inflate = t.mock.method(ReadableStream.prototype,'pipeThrough');
  for (const name of ['digest','sign','verify','encrypt','decrypt']) {
    const original = crypto.subtle[name].bind(crypto.subtle);
    t.mock.method(crypto.subtle,name,async(...args)=> {
      counts.push(name);
      if (name === 'digest') digestViews.push(args[1]);
      if (name === 'encrypt') encryptionViews.push(args[2]);
      const result = await original(...args);
      if (name === 'decrypt') plaintextBuffers.push(result);
      return result;
    });
  }
  const input = new Uint8Array(body);
  const cold = await fill(f,input); input.fill(0); // gate's sole owned copy is unchanged
  assert.equal(await accept(cold,'publish'),true);
  assert.deepEqual(f.calls,['PUT']);
  assert.deepEqual(f.sql,['SELECT','SELECT','SELECT','INSERT','UPDATE','SELECT','UPDATE','UPDATE']);
  assert.equal(f.deliveries.length,0);
  assert.equal(await accept(cold,'release'),true);
  assert.deepEqual(f.sql.slice(-1),['SELECT']);
  assert.deepEqual(f.deliveries,[body]);
  assert.deepEqual(counts,['sign','digest','sign','encrypt']);
  assert.equal(inflate.mock.callCount(),1);
  assert.notEqual(digestViews[0],input);
  assert.equal(digestViews[0],encryptionViews[0]);
  assert.equal(digestViews[0],f.deliveredViews[0]);
  f.sql.length=counts.length=0;
  const warm = await f.open();
  assert.equal(await accept(warm,'decrypt'),true);
  assert.deepEqual(counts,['sign','verify','decrypt']);
  assert.deepEqual(f.sql,['SELECT','SELECT']);
  assert.equal(await accept(warm,'release'),true);
  assert.equal(warm.challenge(),null);
  assert.deepEqual(f.sql,Array(3).fill('SELECT'));
  assert.deepEqual(counts,['sign','verify','decrypt','digest']);
  assert.equal(inflate.mock.callCount(),2);
  assert.equal(plaintextBuffers[0],digestViews[1].buffer);
  assert.equal(digestViews[1],f.deliveredViews[1]);
  assert.deepEqual(f.deliveries,[body,body]);
  assert.deepEqual(f.calls,['PUT','GET']);
  assert.equal(f.index.usage().bytes,body.length+ENVELOPE_OVERHEAD+limits.descriptorCharge);
});

test('revocation after PUT denies publication, then retires and deletes exact bytes', async () => {
  const f = await fixture(); const c = await fill(f);
  const put = f.objects.putOnce;
  f.objects.putOnce = async (...args) => { const r = await put(...args); f.snapshot.visible=false; return r; };
  assert.equal(await accept(c,'publish'),false);
  assert.deepEqual(f.calls,['PUT','DELETE']);
  assert.equal(f.index.usage().objects,0);
  assert.equal(c.challenge(),null);
});

test('in-flight publication cannot issue release; ambiguous late PUT retains charges', async () => {
  const f=await fixture(); const c=await fill(f);
  const started=deferred(), late=deferred();
  f.objects.putOnce=async () => { f.calls.push('PUT'); started.resolve(); return late.promise; };
  const result = accept(c,'publish'); await started.promise;
  assert.equal(c.challenge(),null);
  assert.equal(await result,false);
  late.resolve({kind:'committed'});
  assert.equal(f.index.usage().fills,1);
  assert.deepEqual(f.calls,['PUT']);
  assert.deepEqual(f.deliveries,[]);
});

test('warm final release rejects expiry or same-generation replacement during async validation', async t => {
  const original = crypto.subtle.digest.bind(crypto.subtle);
  let between;
  t.mock.method(crypto.subtle,'digest',async(...args) => { const result = await original(...args); between?.(); return result; });
  for (const kind of ['deadline','withdrawn','replaced','revoked']) {
    between=undefined;
    const f = await fixture(); (await publish(f)).cancel();
    const c = await f.open();
    const ch = c.challenge();
    assert.equal(await c.accept(proof(ch),ch.connection),true);
    const release=c.challenge();
    between = () => {
      if (kind === 'deadline') f.clock.now = release.expiresAt;
      else if (kind === 'revoked') f.snapshot.withinQuota=false;
      else {
        const {record} = f.index.lookupOutcome(ch.index,1,f.clock.now);
        assert.equal(f.index.retireQuiesced(record),true);
        if (kind === 'replaced') {
          assert.equal(f.index.confirmDeletion(record),true);
          const replacement = f.index.reserve({index:ch.index,generation:1,now:f.clock.now,rightsUntil:record.expiresAt,
            maxStoredBytes:body.length+ENVELOPE_OVERHEAD});
          assert.equal(f.index.publish(replacement,record,body.length+ENVELOPE_OVERHEAD,f.clock.now),true);
        }
      }
    };
    assert.equal(await c.accept(proof(release),release.connection),false);
    assert.deepEqual(f.deliveries,[]);
    assert.deepEqual(f.calls,['PUT','GET']);
  }
});

test('scopes, proofs, mutable warm inputs and bounded local slots fail closed', async () => {
  const f=await fixture();
  const a=await f.open(), b=await f.open(); assert.ok(a && b);
  assert.equal(await f.open(),null);
  const ch=a.challenge(); const other=b.challenge();
  assert.notEqual(ch.nonce,other.nonce);
  assert.equal(await b.accept(proof(ch),ch.connection,body),false); a.cancel();
  assert.deepEqual(f.calls,[]);
  (await publish(f)).cancel();
  const c=await f.open(); assert.equal(await accept(c,'decrypt'),true);
  assert.equal(await accept(c,'release',body),false);
  assert.deepEqual(f.deliveries,[]);
  const denied = await f.open({fence(act) { queueMicrotask(()=>act({snapshot:f.snapshot,now:f.clock.now,generation:1})); }});
  assert.equal(denied,null);
});
