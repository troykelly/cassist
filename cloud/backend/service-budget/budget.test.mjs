// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { allocationFor, meters, openBudget, provisionBudget } from './budget.mjs';

const hex = n => n.toString(16).padStart(64,'0');
const v = (fields={}) => ({...Object.fromEntries(meters.map(key=>[key,0])),...fields});
const req = n => v({do_ws_incoming:n});
const manifest = () => ({environment:hex(1),epoch:hex(2),start:100,end:1000,
  total:v({do_ws_incoming:20,r2_a:4,do_rows_written:10}),owners:[
    {owner:hex(3),work:v({do_ws_incoming:10,r2_a:2}),cleanup:v({do_rows_written:5}),
      step:v({do_ws_incoming:4,r2_a:1,do_rows_written:2})},
    {owner:hex(4),work:v({do_ws_incoming:10,r2_a:2}),cleanup:v({do_rows_written:5}),
      step:v({do_ws_incoming:4,r2_a:1,do_rows_written:2})},
  ]});
function fixture(owner=3) {
  const db = new DatabaseSync(':memory:');
  const statements=[]; let fail=false, now=100;
  const storage = {sql:{exec(sql,...args){statements.push(sql);return {toArray:()=>db.prepare(sql).all(...args)};}},
    transactionSync(fn){db.exec('BEGIN');try {const result=fn();if(fail) throw Error('fixture rollback');db.exec('COMMIT');return result;}
    catch(e){db.exec('ROLLBACK');throw e;}}};
  const grant=allocationFor(manifest(),hex(1),hex(owner));
  const open=()=>openBudget(storage,grant,()=>now);
  return {db,storage,grant,open,statements,now:value=>{now=value;},fail:value=>{fail=value;},
    provision:()=>provisionBudget(storage,grant,100)};
}
function mustNotRun(){assert.fail('unexpected work');}
const noop=()=>{};

test('complete bounded manifest conserves every meter across isolated owners and lanes',()=>{
  const m=manifest();
  assert.ok(allocationFor(m,hex(1),hex(3)));
  assert.ok(allocationFor(m,hex(1),hex(4)));
  assert.equal(allocationFor(m,hex(9),hex(3)),null);
  assert.equal(allocationFor(m,hex(1),hex(5)),null);
  for (const damage of [m=>m.total.do_ws_incoming--,m=>m.total.do_rows_written--,
    m=>m.owners[1].owner=m.owners[0].owner,m=>m.owners[0].work.r2_a=-1,
    m=>m.owners[0].step.r2_a=3,m=>m.owners[0].work.r2_a=Infinity,
    m=>delete m.owners[0].cleanup.r2_b,m=>m.owners[0].work.secret=1,
    m=>m.end=Number.MAX_SAFE_INTEGER]) {
    const bad=manifest();damage(bad);assert.equal(allocationFor(bad,hex(1),hex(3)),null);
  }
  const a=fixture(),b=fixture(4);
  for(const f of [a,b]) {assert.ok(f.provision());const service=f.open();assert.ok(service.work(req(10),noop));
    assert.equal(service.work(req(1),mustNotRun),false);assert.ok(service.cleanup(v({do_rows_written:5}),noop));}
});

test('default deny; explicit virgin installation, not refill or adopt wrong binding',()=>{
  const f=fixture(), missing=f.open();
  assert.equal(f.statements.length,0);assert.equal(missing.work(req(1),mustNotRun),false);
  assert.equal(provisionBudget(f.storage,{...f.grant},100),false);
  assert.ok(f.provision());const service=f.open();assert.ok(service.work(req(1),noop));
  assert.equal(f.provision(),false);
  const other=allocationFor(manifest(),hex(1),hex(4));
  assert.equal(openBudget(f.storage,other,()=>100).work(req(1),mustNotRun),false);
  const changed=manifest();changed.epoch=hex(7);
  assert.equal(openBudget(f.storage,allocationFor(changed,hex(1),hex(3)),()=>100).work(req(1),mustNotRun),false);
});

test('precharge commits before callback, bounded warm path performs no SQL; restart burns unused tranche',()=>{
  const f=fixture();assert.ok(f.provision());f.statements.length=0;
  let count=0;const service=f.open();assert.equal(f.statements.length,0);
  assert.ok(service.work(req(1),()=>{assert.equal(f.db.isTransaction,false);count++;}));
  assert.equal(f.statements.length,2);
  assert.ok(service.work(req(1),()=>count++));assert.equal(f.statements.length,2);
  const next=f.open();assert.equal(service.work(req(1),mustNotRun),false);
  for(let i=0;i<6;i++) assert.ok(next.work(req(1),()=>count++));
  assert.equal(count,8);assert.equal(f.statements.filter(s=>s.startsWith('UPDATE')).length,3);
  const before=f.statements.length;for(let i=0;i<20;i++) assert.equal(next.work(req(1),mustNotRun),false);
  assert.equal(f.statements.length,before);
});

test('independent vector and cleanup lane; failed debit never spends another meter',()=>{
  const f=fixture();assert.ok(f.provision());const service=f.open();
  assert.equal(service.work(v({do_ws_incoming:1,r2_a:3}),mustNotRun),false);
  assert.equal(service.work(v({do_rows_written:1}),mustNotRun),false);
  assert.ok(service.work(v({do_ws_incoming:10,r2_a:2}),noop));
  assert.ok(service.cleanup(v({do_rows_written:1}),noop));
  assert.ok(service.disableWork());assert.ok(service.disableWork());
  assert.equal(service.work(req(1),mustNotRun),false);
  const next=f.open();assert.equal(next.work(req(1),mustNotRun),false);
  assert.ok(next.cleanup(v({do_rows_written:3}),noop));
  assert.equal(next.cleanup(v({do_rows_written:1}),mustNotRun),false);
});

test('disable burns unused customer funds permanently while cleanup can still run',()=>{
  const f=fixture();assert.ok(f.provision());const service=f.open();
  assert.ok(service.work(req(1),noop));assert.ok(service.disableWork());
  assert.equal(service.work(req(1),mustNotRun),false);
  assert.equal(f.open().work(req(1),mustNotRun),false);
  assert.ok(f.open().cleanup(v({do_rows_written:5}),noop));
});

test('clock rollback, expired window, commit fault, and thrown action fail closed',()=>{
  const f=fixture();assert.ok(f.provision());const service=f.open();
  f.now(99);assert.equal(service.work(req(1),mustNotRun),false);
  f.now(100);assert.ok(service.work(req(1),noop));
  f.now(99);assert.equal(service.work(req(1),mustNotRun),false);
  f.now(100);assert.equal(service.work(req(1),mustNotRun),false);
  const next=f.open();f.fail(true);assert.equal(next.work(req(1),mustNotRun),false);
  f.fail(false);const another=f.open();assert.throws(()=>another.work(req(1),()=>{throw Error('uncertain effect');}),/uncertain effect/);
  assert.equal(another.work(req(1),mustNotRun),false);
  const last=f.open();f.now(1000);assert.equal(last.work(req(1),mustNotRun),false);
  assert.equal(last.cleanup(v({do_rows_written:1}),mustNotRun),false);
  f.now(999);assert.equal(last.work(req(1),mustNotRun),false);
});

test('corrupt ledger or failed disable cannot authorize further work in this instance',()=>{
  const f=fixture();assert.ok(f.provision());const service=f.open();assert.ok(service.work(req(1),noop));
  f.fail(true);assert.equal(service.disableWork(),false);f.fail(false);
  assert.equal(service.work(req(1),mustNotRun),false);
  f.db.exec("UPDATE service_budget SET cleanup='[]'");
  assert.equal(f.open().cleanup(v({do_rows_written:1}),mustNotRun),false);
});
