import assert from 'node:assert/strict';
import {createHmac} from 'node:crypto';
import {test} from 'node:test';
import {createStripeEventVerifier} from './stripe-event.mjs';

const at = 1_800_000_000;
const current = 'whsec_synthetic_current';
const previous = 'whsec_synthetic_previous';
const config = {apiVersion:'2026-10-28.endive',destination:'own-account',mode:'sandbox',secrets:[current],now:()=>at*1000};
const subscription = {object:'subscription',id:'sub_fixture',customer:'cus_fixture',livemode:false,status:'active'};
const invoice = {object:'invoice',id:'in_fixture',customer:'cus_fixture',livemode:false,customer_email:'fixture@example.invalid',
  parent:{type:'subscription_details',subscription_details:{subscription:'sub_fixture'}}};
const event = (type='customer.subscription.updated', item=subscription) => ({
  object:'event',id:'evt_fixture',created:at-86400,api_version:config.apiVersion,livemode:false,type,data:{object:item},
});
const bytes = value => Buffer.from(JSON.stringify(value));
const mac = (body,t=at,key=current) => createHmac('sha256',key).update(`${t}.`).update(body).digest('hex');
const header = (body,t=at,key=current) => `t=${t},v1=${mac(body,t,key)}`;
const result = kind => ({mode:'sandbox',eventId:'evt_fixture',kind,customerId:'cus_fixture',subscriptionId:'sub_fixture'});

test('five exact Endive kinds yield only immutable, non-authoritative identifiers',async()=>{
  const verify = await createStripeEventVerifier(config);
  for (const [type,item] of [
    ['customer.subscription.created',subscription],['customer.subscription.updated',subscription],
    ['customer.subscription.deleted',subscription],['invoice.paid',invoice],['invoice.payment_failed',invoice],
  ]) {
    const raw = Buffer.from(` ${JSON.stringify(event(type,item),null,2)}\n`);
    const hint = await verify(raw,header(raw));
    assert.deepEqual(hint,result(type));
    assert.ok(Object.isFrozen(hint));
    assert.deepEqual(await verify(raw,header(raw)),hint,'authentic duplicate stays a hint, not a grant or dedup receipt');
  }
  const verifyLive = await createStripeEventVerifier({...config,mode:'live'});
  const live = bytes({...event(undefined,{...subscription,livemode:true}),livemode:true});
  assert.deepEqual(await verifyLive(live,header(live)),{...result('customer.subscription.updated'),mode:'live'});
  assert.equal(await verify(live,header(live)),null);
});

test('bounded v1 overlap accepts current or previous only, with one canonical timestamp',async()=>{
  const verify = await createStripeEventVerifier({...config,secrets:[current,previous]});
  const raw = bytes(event());
  const currentMac = mac(raw), oldMac = mac(raw,at,previous), zero = '0'.repeat(64);
  assert.deepEqual(await verify(raw,`t=${at}, v1=${zero},v1=${oldMac},v0=${zero}`),result(event().type));
  assert.deepEqual(await verify(raw,`t=${at},v1=${currentMac}`),result(event().type));
  assert.deepEqual(await verify(raw,`t=${at},payload=debug_suffix,secret=debug-suffix,a=x,b=x,c=x,d=x,v2=unrecognized,v1=${currentMac}`),result(event().type));
  for (const value of [undefined,`t=${at},v0=${currentMac}`,`t=${at},t=${at},v1=${currentMac}`,
    `t=0${at},v1=${currentMac}`,`t=${at},v1=${zero}`,`t=${at},v1=${currentMac}\n`,
    `t=${at},v1=${currentMac.slice(1)}`,`t=${at},v2=${currentMac}`,`t=${at},${`v1=${currentMac},`.repeat(4)}v1=${zero}`,
    `t=${at},v1=${currentMac},secret=`, `t=${at},v1=${currentMac},no-pair`, `t=${at},v1=${currentMac},debug=a b`,
    `t=${at},v1=${currentMac},debug=a\nb`, `t=${at},v1=${'G'.repeat(64)}`, `t=${at},v1=${currentMac},`,
    `t=${at},${' '.repeat(1024)}v1=${currentMac}`,header(raw,at,'whsec_synthetic_unrelated'),
  ]) assert.equal(await verify(raw,value),null);
});

test('rejects bounded input and shape errors without leaking provider data',async()=>{
  const verify = await createStripeEventVerifier(config);
  const original = bytes(event());
  assert.equal(await verify(Buffer.concat([original,Buffer.from(' ')]),header(original)),null);
  for (const raw of [Buffer.alloc(0),Buffer.alloc(128*1024+1),Buffer.from([0xff]),Buffer.from('{'),Buffer.from([0xef,0xbb,0xbf,...original])])
    assert.equal(await verify(raw,header(raw)),null);
  assert.equal(await verify(new Uint8Array(new SharedArrayBuffer(original.length)),header(original)),null);
  const impostor = new Uint16Array(original);
  Object.setPrototypeOf(impostor,Uint8Array.prototype);
  assert.equal(await verify(impostor,header(original)),null);
  assert.equal(await verify('not bytes',header(original)),null);
  for (const bad of [null,[],{...event(),object:'v2.core.event'},{...event(),id:'evt_bad\n'},
    {...event(),created:0},{...event(),api_version:'2025-03-31.basil'},{...event(),api_version:null},
    {...event(),account:'acct_fixture'},{...event(),context:'acct_fixture'},
    {...event(),type:null},{...event(),livemode:0},event('invoice.paid',subscription),
    event(undefined,{...subscription,customer:{id:'cus_fixture'}}),event(undefined,{...subscription,livemode:true}),
    event('invoice.paid',{...invoice,parent:{type:'subscription_details',subscription_details:{subscription:{id:'sub_expanded'}}}}),
  ]) { const raw = bytes(bad); assert.equal(await verify(raw,header(raw)),null); }
  // Genuine, but not about a subscription: known as such, so that Stripe is not asked to send it again.
  for (const other of [event('invoice.payment_succeeded',invoice),event('customer.created',{object:'customer',id:'cus_fixture',livemode:false}),
    event('charge.dispute.created',{object:'dispute',id:'dp_fixture',charge:'ch_fixture',livemode:false}),
    event('invoice.paid',{...invoice,parent:null,subscription:'sub_legacy'}),event('invoice.paid',{...invoice,parent:{type:'quote_details'}})]) {
    const raw = bytes(other); assert.deepEqual(await verify(raw,header(raw)),{ignored:true});assert.equal(await verify(raw,header(raw,at,previous)),null);
  }
  const nulls = bytes({...event(),account:null,context:null});
  assert.deepEqual(await verify(nulls,header(nulls)),result(event().type),'Stripe may send both as null');
});

test('takes ownership before yielding and uses fresh nonregressing time for the result',async()=>{
  const verify = await createStripeEventVerifier(config);
  const raw = bytes(event());
  const pending = verify(raw,header(raw));
  raw.fill(0);
  assert.deepEqual(await pending,result(event().type));
  const saved = bytes(event());
  for (const [before,after,accepted] of [[at*1000-300_000,at*1000-300_000,true],
    [at*1000+300_000,at*1000+300_000,true],[at*1000-300_001,at*1000,false],
    [at*1000+300_001,at*1000+300_001,false],[at*1000,at*1000+300_001,false],
    [at*1000,at*1000-1,false],[at*1000,NaN,false],[NaN,at*1000,false],
  ]) {
    const times = [before,after];
    const check = await createStripeEventVerifier({...config,now:()=>times.shift()});
    assert.equal(!!await check(saved,header(saved)),accepted);
  }
});

test('no implicit deployment mode, API version, destination, signing key or clock',async()=>{
  for (const change of [{mode:undefined},{mode:'test'},{destination:'connect'},{destination:undefined},
    {apiVersion:undefined},{apiVersion:'2026-09-30.endive'},{now:undefined},{secrets:undefined},{secrets:[]},
    {secrets:[current,current]},{secrets:[current,previous,current]},{secrets:['sk_test_not_a_signing_secret']},
    {secrets:[`${current}\n`]},{secrets:['whsec_short']},
  ]) await assert.rejects(createStripeEventVerifier({...config,...change}),{name:'TypeError',message:'invalid Stripe verifier configuration'});
  await assert.rejects(createStripeEventVerifier(),TypeError);
});
