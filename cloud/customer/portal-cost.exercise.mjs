// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Synthetic. Counts what Cloudflare bills for each step: rows read and written, as
// the Durable Object's own SQLite reports them, and calls to Stripe. Counts, not times.
import {billingSchema,createBilling} from './billing.mjs';
import {bindLoginReplay,replaySchema} from './login-replay.mjs';
import {bindLocalPortalSessions,provisionLocalPortalSessions} from './portal-session.mjs';
import {databaseClock,durableReplayStorage,durableStorage,objectBytes,sessionEraser} from './portal-storage.mjs';

const fresh=()=>crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true});
const day=86_400_000;

export async function exercisePortalCost(storage,object) {
  const total={read:0,written:0,statements:0,stripe:0};
  const counted={transactionSync:action=>storage.transactionSync(action),sql:{get databaseSize(){return storage.sql.databaseSize;},exec(text,...values){
    const cursor=storage.sql.exec(text,...values);
    return {get rowsRead(){return cursor.rowsRead;},get rowsWritten(){return cursor.rowsWritten;},toArray(){
      const rows=cursor.toArray();
      total.read+=cursor.rowsRead;total.written+=cursor.rowsWritten;total.statements++;
      return rows;
    }};
  }}};
  const db=durableStorage(counted), result={};
  async function step(name,action) {
    const before={...total}, value=await action();
    result[name]=Object.fromEntries(Object.keys(total).map(key=>[key,total[key]-before[key]]));
    return value;
  }
  function check(ok,what) {if (!ok) throw Error('portal cost: '+what);}

  storage.sql.exec(replaySchema);
  const epoch='fixture', origin='https://portal.invalid', scope={environment:'test',group:'group',issuer:'https://issuer.invalid'};
  // Wide limits of time: a busy test machine can stand still between reading the clock and
  // the statement after it. The narrow limits have tests with a made-up clock.
  const profile={localQualification:true,epoch,...scope,clientId:'portal',redirect:origin+'/_auth/callback',ttlMs:60_000,skewMs:500,issueSlots:1024};
  check(provisionLocalPortalSessions(db,profile),'set-up');
  const clock=databaseClock(db,epoch), at=()=>Date.now();
  const context=()=>({signal:new AbortController().signal,deadline:at()+5000,elapsedDeadline:at()+5000});
  let alarms=0;
  const eraser=sessionEraser(object,{getAlarm:()=>storage.getAlarm(),setAlarm(at){alarms++;return storage.setAlarm(at);}});
  const owner=bindLocalPortalSessions(db,profile,{clock,eraser,prepareCompletion:marker=>({
    claim:bindLoginReplay(durableReplayStorage(counted),{epoch,clockSkewMs:500,arrivalMs:3000,replyMs:3000,minRetentionMs:4000,maxRowsRead:64,maxBytes:objectBytes},{clock,reserve:()=>true}),
    verify:async({claim})=>await claim(marker)?{...scope,subject:'synthetic'}:null})});
  async function signIn(browser) {
    const ctx=context(), sessionId=fresh(), marker={tag:fresh(),expiresAt:Date.now()+60_000,retireAt:Date.now()+65_000};
    const witness=await owner.bindCompletion(ctx,marker)(profile.redirect+'?synthetic',browser);
    check(witness && await owner.issue(witness,{browser,sessionId,expiresAt:Date.now()+30_000},ctx),'sign-in');
    return {browser,sessionId};
  }
  // Other customers first: a step must cost the same with many rows as with few.
  for (let i=0;i<200;i++) await signIn(fresh());
  const me=await step('sign-in',()=>signIn(fresh()));
  await step('page view: session',async()=>check(await owner.localStatusOutcome(me,context())==='current','status'));
  await step('sign-out',async()=>check(await owner.localLogoutOutcome(me,context())==='revoked','sign-out'));
  const bytes=n=>new Uint8Array(32).fill(n);
  for (let i=1;i<=4;i++) storage.sql.exec('INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)',bytes(i),bytes(i+10),'synthetic',i,bytes(i+20),i,i);
  await step('sign-in that removes four expired sessions',()=>signIn(fresh()));

  storage.sql.exec(billingSchema);
  let now=Date.now(), paid=false;
  const second=Math.floor(now/1000); // Read once: the same subscription must stay the same.
  const item=customer=>({object:'subscription',id:'sub_1',customer,livemode:false,status:'active',cancel_at_period_end:false,cancel_at:null,
    latest_invoice:{object:'invoice',id:'in_1',status:'paid',billing_reason:'subscription_create',customer,amount_paid:400,
      parent:{subscription_details:{subscription:'sub_1'}},lines:{has_more:false,data:[{amount:400,pricing:{price_details:{price:'price_month'}},period:{end:second+30*86_400}}]}},
    items:{has_more:false,data:[{quantity:1,price:{id:'price_month'},current_period_start:second,current_period_end:second+30*86_400}]}});
  let serial=0,elapsed=0;
  const network=async(url,{method})=>{
    total.stripe++;
    const {pathname,searchParams}=new URL(url), path=pathname.slice('/v1/'.length), customer=searchParams.get('customer');
    if (method==='POST' && path==='customers') return Response.json({object:'customer',id:`cus_${++serial}`,livemode:false});
    if (path==='subscriptions') return Response.json({object:'list',has_more:false,data:paid?[item(customer)]:[]});
    if (path==='invoice_payments') return Response.json({object:'list',has_more:false,data:[]});
    check(method==='POST' && path==='checkout/sessions','unexpected call '+path);
    return Response.json({object:'checkout.session',id:`cs_${++serial}`,customer:`cus_${serial-1}`,livemode:false,status:'open',url:'https://checkout.stripe.com/c/1'});
  };
  const billing=createBilling({all:db.all,fetch:network,now:()=>now,mode:'sandbox',secret:'sk_test_synthetic',
    prices:{month:'price_month',year:'price_year'},portal:'bpc_1',origin,elapsed:()=>elapsed+=1000});
  for (let i=0;i<200;i++) await billing.buy(fresh(),'month');
  const login=fresh();
  await step('buy',()=>billing.buy(login,'month'));
  const account=billing.account(login);
  paid=true;
  const hint={mode:'sandbox',kind:'invoice.paid',customerId:db.all('SELECT customer FROM billing WHERE account=?',account)[0].customer};
  await step('event that changes something',()=>billing.event(hint));
  await step('event that changes nothing',()=>billing.event(hint));
  await step('access, paid',async()=>check(await billing.access(account),'access'));
  await step('page view: billing',async()=>check(billing.view(login).state==='active','view'));
  now+=day;
  await step('access, once a day',async()=>check(await billing.access(account),'daily access'));
  await step('access, unknown account',async()=>check(!await billing.access('a_'+'A'.repeat(22)),'stranger'));
  const rows=storage.sql.exec('SELECT (SELECT count(*) FROM portal_session)+(SELECT count(*) FROM login_replay)+(SELECT count(*) FROM billing) AS n').toArray()[0].n;
  return {steps:result,alarms,stored:{rows,bytes:storage.sql.databaseSize}};
}
