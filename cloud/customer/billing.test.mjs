// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {createHmac} from 'node:crypto';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {billingMessage,billingSchema,createBilling as make,createStripeWebhook} from './billing.mjs';
import {billingPage,endPage} from './pages.mjs';
import {createBillingHttp} from './billing-http.mjs';
import {createStripeEventVerifier} from './stripe-event.mjs';

// Draws a page from each view, see draw.
const createBilling=config=>{const billing=make(config);return Object.freeze({...billing,view(login) {const view=billing.view(login);draw(view);return view;}});};
const start=1_800_000_000_000, minute=60_000, hour=60*minute, day=24*hour, origin='https://portal.invalid';
// What a sign-in gives. The customer's own account is random and never the same as this.
const account='A'.repeat(43), other='B'.repeat(43);
const prices={month:['price_month','price_month_old'],year:'price_year'};
// Nothing was ever paid on this one.
const unpaidInvoice=()=>({object:'invoice',id:'in_unpaid',status:'open',billing_reason:'subscription_create'});
const checkoutPage=/^https:\/\/checkout\.stripe\.com\/c\//, customerPage='https://billing.stripe.com/p/';

// A made-up Stripe. It knows exactly the calls, forms and headers that we may
// send, and fails the test for any other. No network.
function setup(t,options={}) {
  const db=new DatabaseSync(':memory:');t.after(()=>db.close());db.exec(billingSchema);
  let ms=start,serial=0,seconds=0;
  const s={calls:[],customers:new Map(),sessions:new Map(),subscriptions:[],charges:new Map(),keys:new Map(),problems:[],
    down:false,before:null,after:null,change:null,fail:null,
    move(value){ms+=value;},ms:()=>ms,row:(who=account)=>db.prepare('SELECT * FROM billing WHERE login=?').get(who),
    count:path=>s.calls.filter(x=>x===path).length,
    open:()=>[...s.sessions.values()].filter(x=>x.status==='open').length,
    subscribe(who=account,plan='month',values={}) {
      const {customer,checkout}=s.row(who), length=plan==='year'?365:30;
      if (checkout) Object.assign(s.sessions.get(checkout),{status:'complete',url:null});
      const item={object:'subscription',id:`sub_${++serial}`,customer,livemode:false,status:'active',cancel_at_period_end:false,cancel_at:null,
        latest_invoice:{object:'invoice',id:`in_${serial}`,status:'paid',billing_reason:'subscription_create'},
        items:{has_more:false,data:[{quantity:1,price:{id:plan==='year'?'price_year':plan==='old'?'price_month_old':'price_month'},
          current_period_start:ms/1000,current_period_end:(ms+length*day)/1000}]},...values};
      s.subscriptions.push(item);s.charge(item);return item;
    },
    // The payment of the newest invoice of a subscription.
    charge(item,values={},disputes=[]) {
      const number=item.latest_invoice.id.slice(3), newest=item.latest_invoice, entry={disputes,charge:{object:'charge',id:`ch_${number}`,livemode:false,customer:item.customer,payment_intent:`pi_${number}`,refunded:false,disputed:disputes.length>0,...values},
        invoice:{object:'invoice',id:newest.id,get status(){return newest.status;},amount_paid:400,livemode:false,customer:item.customer,parent:{type:'subscription_details',subscription_details:{subscription:item.id}},
          lines:s.lines(item)}};
      s.charges.set(entry.charge.id,entry);return entry;
    }};
  const line=item=>item.items.data[0];
  // The lines of an invoice for the period that the subscription is in now.
  s.lines=item=>({has_more:false,data:line(item)?[{amount:400,period:{start:line(item).current_period_start,end:line(item).current_period_end},pricing:{price_details:{price:line(item).price.id}}}]:[]});
  s.renew=(item,invoice)=>{line(item).current_period_start=line(item).current_period_end;line(item).current_period_end+=30*day/1000;
    item.latest_invoice={object:'invoice',id:`in_${++serial}`,status:'draft',billing_reason:'subscription_cycle',...invoice};s.charge(item);};
  const only=(form,expected)=>assert.deepEqual(Object.fromEntries(form),expected);
  function answer(method,path,query,form,key) {
    const [kind,name,action]=path.split('/');
    if (method==='POST' && path==='customers') {
      const who=form.get('metadata[login]'), mine=form.get('metadata[account]');only(form,{'metadata[account]':mine,'metadata[login]':who,'metadata[login_version]':'1'});assert.match(who,/^[A-Za-z0-9_-]{43}$/);assert.match(mine,/^a_[A-Za-z0-9_-]{22}$/);
      assert.equal(s.row(who).account,mine,'stored before Stripe hears of him');
      const value={object:'customer',id:`cus_${++serial}`,livemode:false,metadata:{account:mine,login:who,login_version:'1'}};s.customers.set(value.id,{who,value});return value;
    }
    if (method==='GET' && kind==='customers') return s.customers.get(name).value;
    if (method==='GET' && path==='subscriptions') {
      only(query,{customer:query.get('customer'),status:'all',limit:'100','expand[]':'data.latest_invoice'});
      return {object:'list',has_more:false,data:s.subscriptions.filter(x=>x.customer===query.get('customer')).map(x=>{
        // As Stripe answers: the newest invoice in full, with its own lines.
        const newest=x.latest_invoice, kept=[...s.charges.values()].find(y=>y.invoice?.id===newest?.id)?.invoice;
        return structuredClone({...x,latest_invoice:newest && {customer:x.customer,amount_paid:kept?.amount_paid??400,parent:{subscription_details:{subscription:x.id}},
          lines:kept?.lines??s.lines(x),...newest}});
      })};
    }
    if (method==='GET' && path==='invoices' && query.get('status')==='open') {
      const subscription=query.get('subscription');only(query,{subscription,status:'open',limit:'100'});
      const {latest_invoice:bill}=s.subscriptions.find(x=>x.id===subscription);
      return {object:'list',has_more:false,data:bill?.status==='open'?[{amount_paid:0,...bill}]:[]};
    }
    if (method==='POST' && kind==='invoices' && action==='void') {
      const item=s.subscriptions.find(x=>x.latest_invoice?.id===name);
      if (item.latest_invoice.status!=='open') return 400;
      item.latest_invoice.status='void';if (['past_due','unpaid'].includes(item.status)) item.status='active'; // As Stripe does.
      return {object:'invoice',id:name,livemode:false,status:'void'};
    }
    if (method==='GET' && path==='invoice_payments' && query.get('expand[]')==='data.payment.payment_intent') {
      const invoice=query.get('invoice');only(query,{invoice,limit:'100','expand[]':'data.payment.payment_intent'});
      return {object:'list',has_more:false,data:[{object:'invoice_payment',livemode:false,invoice,payment:{payment_intent:{status:s.paying??'requires_payment_method'}}}]};
    }
    if (method==='DELETE' && kind==='subscriptions') {
      const item=s.subscriptions.find(x=>x.id===name);
      if (item.status==='canceled') return 404;
      item.status='canceled';return structuredClone(item);
    }
    if (method==='POST' && path==='checkout/sessions') {
      const price=form.get('line_items[0][price]'), customer=form.get('customer');
      only(form,{mode:'subscription',customer,'line_items[0][price]':price,'line_items[0][quantity]':'1',success_url:origin+'/billing',cancel_url:origin+'/billing'});
      assert.equal(s.customers.get(customer).value.deleted,undefined);
      const value={object:'checkout.session',id:`cs_test_${++serial}`,customer,status:'open',livemode:false,created:ms/1000,price,url:`https://checkout.stripe.com/c/${serial}`};
      s.sessions.set(value.id,value);return value;
    }
    if (kind==='checkout') {
      const [, ,id,step]=path.split('/'), value=s.sessions.get(id);
      if (method==='GET' && !step) return value;
      assert.deepEqual([method,step],['POST','expire']);
      if (value.status!=='open') return 400;
      value.status='expired';return value;
    }
    if (method==='POST' && path==='billing_portal/sessions') {
      const customer=form.get('customer');only(form,{customer,configuration:'bpc_test',return_url:origin+'/billing'});
      return {object:'billing_portal.session',livemode:false,url:customerPage+customer};
    }
    if (method==='GET' && kind==='charges') return s.charges.get(name).charge;
    if (method==='GET' && path==='invoice_payments') {
      const pi=query.get('payment[payment_intent]'), invoice=query.get('invoice'), all=[...s.charges.values()].filter(x=>x.invoice);
      if (invoice) {
        only(query,{invoice,limit:'100','expand[]':'data.payment.payment_intent.latest_charge'});
        return {object:'list',has_more:false,data:all.filter(x=>x.invoice.id===invoice).map(x=>({object:'invoice_payment',livemode:false,status:'paid',invoice,
          payment:{type:'payment_intent',payment_intent:{object:'payment_intent',id:x.charge.payment_intent,latest_charge:structuredClone(x.charge)}}})).filter((_x,i)=>!all.filter(x=>x.invoice.id===invoice)[i].free)};
      }
      only(query,{'payment[type]':'payment_intent','payment[payment_intent]':pi});
      return {object:'list',has_more:false,data:all.filter(x=>x.charge.payment_intent===pi).map(x=>({object:'invoice_payment',livemode:false,invoice:x.invoice.id}))};
    }
    if (method==='GET' && path==='disputes') {
      const charge=query.get('charge');only(query,{charge,limit:'100'});
      return {object:'list',has_more:false,data:s.charges.get(charge).disputes.map(status=>({object:'dispute',livemode:false,charge,status}))};
    }
    if (method==='GET' && path==='invoices') {
      const subscription=query.get('subscription');only(query,{subscription,status:'paid',limit:'20'});
      return {object:'list',has_more:true,data:[...s.charges.values()].map(x=>x.invoice).filter(x=>x?.parent?.subscription_details.subscription===subscription && x.status==='paid').reverse()};
    }
    if (method==='GET' && kind==='invoices' && action==='lines') {
      only(query,{limit:'100'});const {invoice}=[...s.charges.values()].find(x=>x.invoice?.id===name);return {object:'list',...(invoice.allLines??invoice.lines)};
    }
    if (method==='GET' && kind==='invoices') return [...s.charges.values()].find(x=>x.invoice?.id===name).invoice;
    assert.fail(`unexpected call ${method} ${path} ${action}`);
  }
  async function fetch(url,init) {
    try {
      const {pathname,searchParams,origin:host}=new URL(url), path=pathname.slice('/v1/'.length), key=init.headers['idempotency-key'];
      assert.equal(host,'https://api.stripe.com');assert.equal(init.redirect,'manual');assert.ok(init.signal instanceof AbortSignal);
      assert.equal(init.headers.authorization,'Bearer sk_test_synthetic');assert.equal(init.headers['stripe-version'],'2026-10-28.endive');
      s.calls.push(`${init.method} ${path}`);
      const creates=init.method==='POST' && ['customers','checkout/sessions'].includes(path);
      assert.equal(typeof key,creates?'string':'undefined');
      if (init.body!==undefined) assert.equal(init.headers['content-type'],'application/x-www-form-urlencoded');
      if (s.down) return new Response('private detail',{status:500});
      await s.before?.(path);
      if (key && s.keys.has(key)) {
        const {body,answer:kept}=s.keys.get(key);assert.equal(init.body,body,'the same key with another form');
        return typeof kept==='number'?new Response('private detail',{status:kept}):Response.json(kept);
      }
      let value=s.fail?.(path,init.method) ?? answer(init.method,path,searchParams,new URLSearchParams(init.body),key);
      if (key && value!==409 && value!==429) s.keys.set(key,{body:init.body,answer:value});
      if (typeof value==='number') return new Response('private detail',{status:value});
      if (s.change) {value=structuredClone(value);value=s.change(value,path,init.method)??value;}
      const response=typeof value==='string'?new Response(value):Response.json(value);
      await s.after?.(path);
      return response;
    } catch (error) {if (error instanceof assert.AssertionError) s.problems.push(error);throw error;}
  }
  // The code catches errors of Stripe. A wrong call must fail the test all the same.
  t.after(()=>{if (s.problems.length) throw s.problems[0];});
  s.config={all:(sql,...values)=>db.prepare(sql).all(...values),fetch,now:()=>ms,mode:'sandbox',secret:'sk_test_synthetic',prices,portal:'bpc_test',origin,elapsed:()=>seconds+=1000,...options};
  s.billing=createBilling(s.config);
  s.hint=(who=account)=>({mode:'sandbox',eventId:'evt_1',kind:'invoice.paid',customerId:s.row(who).customer,subscriptionId:'sub_x'});
  s.event=who=>s.billing.event(s.hint(who));
  s.access=(who=account)=>s.billing.access(s.billing.account(who));
  s.state=()=>s.billing.view(account).state;
  s.buyPaid=async(plan='month',values)=>{await s.billing.buy(account,plan==='old'?'month':plan);const item=s.subscribe(account,plan,values);await s.event();return item;};
  return s;
}

// Every view that these tests ever get must make a page, also after a failure.
const drawn=new Set();
function draw(view) {
  const key=JSON.stringify([view.state,view.plan,!!view.failed,view.twice,view.end,!!view.other]);
  if (drawn.has(key)) return;
  drawn.add(key);
  for (const [error,plan] of [[null,null],[{code:'unavailable'},null],[{code:'unavailable'},'year']]) assert.match(billingPage(view,'M'.repeat(43),error,plan),/<\/html>\n$/);
  if (view.end) assert.match(endPage(view.end,'M'.repeat(43)),/<\/html>\n$/);
}

test('buying: only what Stripe confirms gives access, and the right price is sold',async t=>{
  for (const [plan,price,length] of [['month','price_month',30],['year','price_year',365]]) {
    const s=setup(t);
    assert.deepEqual(s.billing.view(account),{state:'none'});assert.equal(await s.access(),false);assert.equal(s.calls.length,0);
    assert.match(await s.billing.buy(account,plan),checkoutPage);
    assert.deepEqual([...s.sessions.values()].map(x=>x.price),[price]);
    assert.equal(s.customers.get(s.row().customer).who,account);
    assert.deepEqual(s.billing.view(account),{state:'started'});assert.equal(await s.access(),false);
    s.subscribe(account,plan);assert.equal(await s.event(),true);
    assert.deepEqual(s.billing.view(account),{state:'active',plan,until:start+length*day});
    const before=s.calls.length;
    for (let i=0;i<50;i++) assert.equal(await s.access(),true);
    assert.equal(s.calls.length,before,'a check of access asks Stripe nothing');
    assert.equal(await s.access(other),false);assert.equal(await s.access('x'),false);
  }
  const old=setup(t);await old.buyPaid('old');assert.equal(await old.access(),true,'an older price keeps its access');
  assert.equal(old.billing.view(account).plan,'month');
});

test('no second purchase: open page is reused, other plan closes it, subscriber goes to the customer page',async t=>{
  const s=setup(t), first=await s.billing.buy(account,'month');
  assert.equal(await s.billing.buy(account,'month'),first);assert.equal(s.open(),1);
  assert.notEqual(await s.billing.buy(account,'year'),first);assert.equal(s.open(),1);
  const item=s.subscribe(account,'year'); // paid; the event has not come yet
  assert.equal(await s.billing.buy(account,'year'),customerPage+s.row().customer);assert.equal(await s.access(),true);
  for (const status of ['past_due','unpaid','paused','trialing']) {
    s.move(minute);Object.assign(item,{status,latest_invoice:{...item.latest_invoice,status:'open'}});
    assert.equal(await s.billing.buy(account,'month'),customerPage+s.row().customer,status);
    assert.equal(await s.access(),false,status);assert.equal(s.state(),'unpaid');
  }
  item.status='canceled';assert.match(await s.billing.buy(account,'month'),checkoutPage,'may subscribe again');
  item.status='active';assert.equal(await s.billing.buy(account,'month'),customerPage+s.row().customer,'also while a page is open');
  assert.equal(s.customers.size,1);
});

test('a declined card: the customer comes back to his open page, with either button; without it he is told to wait',async t=>{
  const s=setup(t), page=await s.billing.buy(account,'month');
  s.subscriptions.push({object:'subscription',id:'sub_i',customer:s.row().customer,livemode:false,status:'incomplete',cancel_at_period_end:false,cancel_at:null,
    latest_invoice:{object:'invoice',id:'in_i',status:'open',billing_reason:'subscription_create'},items:{has_more:false,data:[]}});
  assert.equal(await s.billing.buy(account,'month'),page);assert.equal(await s.billing.buy(account,'year'),page);assert.equal(s.open(),1);
  assert.equal(s.state(),'confirming');
  s.sessions.get(s.row().checkout).status='complete';
  await assert.rejects(s.billing.buy(account,'month'),error=>/do not pay again/.test(billingMessage(error)));
  s.subscriptions[0].status='incomplete_expired';assert.match(await s.billing.buy(account,'month'),checkoutPage);
});

test('two clicks at once work: same plan one page, two plans one open page, other accounts do not wait',async t=>{
  const s=setup(t), [a,b]=await Promise.all([s.billing.buy(account,'month'),s.billing.buy(account,'month')]);
  assert.equal(a,b);assert.equal(s.open(),1);assert.equal(s.customers.size,1);
  const u=setup(t), pages=await Promise.all([u.billing.buy(account,'month'),u.billing.buy(account,'year')]);
  assert.notEqual(pages[0],pages[1]);assert.equal(u.open(),1);assert.equal(u.sessions.get(u.row().checkout).url,pages[1]);
  const w=setup(t), gate=Promise.withResolvers();let held=true;
  w.before=async()=>{if (held) {held=false;await gate.promise;}};
  const slow=w.billing.buy(account,'month');assert.match(await w.billing.buy(other,'month'),checkoutPage);gate.resolve();await slow;
  // Two copies of the program: the slower one closes its own page again.
  const x=setup(t), y=createBilling(x.config);
  const both=await Promise.allSettled([x.billing.buy(account,'month'),y.buy(account,'year')]);
  assert.equal(x.open(),1);assert.equal(x.sessions.get(x.row().checkout).status,'open');assert.ok(both.some(r=>r.status==='fulfilled'));
});

test('cancelling keeps access to the end of the paid time, then ends it without an event',async t=>{
  for (const how of [{cancel_at_period_end:true},{cancel_at:start/1000+30*86400}]) {
    const s=setup(t), item=await s.buyPaid();
    Object.assign(item,how);await s.event();
    assert.deepEqual(s.billing.view(account),{state:'ending',plan:'month',until:start+30*day});
    s.move(30*day-1);assert.equal(await s.access(),true);
    s.move(1);const late=structuredClone(item);assert.equal(await s.access(),false,'no two hours after cancelling');assert.equal(late.status,'active');
    s.move(minute);item.status='canceled';assert.equal(await s.access(),false);assert.equal(s.state(),'none');
    const calls=s.calls.length;s.move(day);assert.equal(await s.access(),false);assert.equal(s.calls.length,calls,'an ended one is not asked about again');
  }
});

test('every lost event is repaired by use: first payment, payment after a failure, end at Stripe',async t=>{
  const a=setup(t);await a.billing.buy(account,'month');a.subscribe();
  assert.equal(await a.access(),true,'first payment');assert.equal(a.count('GET invoice_payments'),0,'a payment that is new needs no second look');
  const late=setup(t);await late.billing.buy(account,'month');assert.equal(await late.access(),false);late.subscribe();
  assert.equal(await late.access(),false);late.move(minute);assert.equal(await late.access(),true);
  const b=setup(t), item=await b.buyPaid('month',{status:'past_due',latest_invoice:unpaidInvoice()});
  for (const status of ['past_due','unpaid','paused']) {item.status=status;item.latest_invoice.status='open';await b.event();assert.equal(await b.access(),false);item.status='active';item.latest_invoice.status='paid';b.move(minute);assert.equal(await b.access(),true,status);}
  const c=setup(t), year=await c.buyPaid('year');
  year.status='canceled';c.move(day-1);assert.equal(await c.access(),true);c.move(1);assert.equal(await c.access(),false,'known within a day of use');
  const d=setup(t);await d.buyPaid('year');d.down=true; // Stripe cannot be reached: paid time goes on
  for (let i=1;i<=364;i++) {d.move(day);assert.equal(await d.access(),true,`day ${i}`);}
  d.move(day);assert.equal(await d.access(),true,'two hours for the renewal');d.move(2*hour-1);assert.equal(await d.access(),true);d.move(1);assert.equal(await d.access(),false);
  const e=setup(t);await e.billing.buy(account,'month');e.move(day);assert.equal(await e.access(),false);
  const calls=e.calls.length;e.move(day);assert.equal(await e.access(),false);assert.equal(e.calls.length,calls,'a purchase page that is over is forgotten');
});

test('many uses at once, or during an outage, ask Stripe once a minute; an event does not block the question',async t=>{
  const s=setup(t), item=await s.buyPaid(), q='GET subscriptions';
  s.move(30*day-30_000);await s.event();s.move(30_000);s.renew(item,{status:'paid'}); // event just before the end
  const before=s.count(q), all=await Promise.all(Array.from({length:200},()=>s.access()));
  assert.ok(all.every(Boolean),'everybody waits for the one answer');assert.equal(s.count(q),before+1);
  s.move(30*day+2*hour);s.down=true;const from=s.count(q);
  for (let i=0;i<200;i++) assert.equal(await s.access(),false);
  assert.equal(s.count(q),from+1);s.move(minute-1);await s.access();assert.equal(s.count(q),from+1);
  s.move(1);await s.access();assert.equal(s.count(q),from+2);
});

test('paid time comes from a paid invoice; a renewal has two hours for it',async t=>{
  const s=setup(t);await s.billing.buy(account,'month');
  const item=s.subscribe(account,'month',{latest_invoice:{object:'invoice',id:'in_x',status:'open',billing_reason:'subscription_create'}});
  await s.event();assert.equal(await s.access(),false,'active, but the first payment is still on its way');assert.equal(s.count('GET invoices'),0,'there cannot be an older one');assert.equal(s.state(),'confirming');
  for (const latest_invoice of [{object:'invoice',id:'in_x',status:'draft',billing_reason:'subscription_create'},{object:'invoice',id:'in_x',status:'open',billing_reason:'subscription_update'},
    {object:'invoice',id:'in_x',status:'void',billing_reason:'subscription_cycle'},{object:'invoice',id:'in_x',status:'uncollectible',billing_reason:'subscription_cycle'},null]) {
    item.latest_invoice=latest_invoice;await s.event();assert.equal(await s.access(),false,JSON.stringify(latest_invoice));
  }
  item.latest_invoice={object:'invoice',id:'in_x',status:'paid',billing_reason:'subscription_create'};s.charge(item);await s.event();assert.equal(await s.access(),true);
  // The renewal: no invoice yet, then a draft, then open. Two hours, whatever Stripe has by then.
  s.move(30*day);assert.equal(await s.access(),true,'no draft yet');assert.equal(s.state(),'renewing');
  s.renew(item);await s.event();assert.equal(await s.access(),true);assert.equal(s.billing.view(account).until,start+30*day);
  item.latest_invoice.status='open';await s.event();s.move(2*hour-1);assert.equal(await s.access(),true);
  s.move(1);assert.equal(await s.access(),false,'active, but the renewal was never paid');
  item.latest_invoice.status='paid';s.move(minute);assert.equal(await s.access(),true);assert.equal(s.billing.view(account).until,start+60*day);
  // In these two hours Stripe is asked as seldom as in any unclear state.
  s.move(30*day-2*hour-minute);const q='GET subscriptions', before=s.count(q);for (let i=0;i<200;i++) assert.equal(await s.access(),true);assert.equal(s.count(q),before+1);
  // A change of plan in these hours starts no new ones.
  const u=setup(t), other=await u.buyPaid();u.move(30*day);u.renew(other);
  for (let i=0;i<4;i++) {u.move(hour);other.items.data[0].current_period_start=u.ms()/1000;await u.event();}
  assert.equal(await u.access(),false);
});

test('events twice, out of order or many at once end with the newest state and share one question',async t=>{
  const s=setup(t), item=await s.buyPaid(), q='GET subscriptions';await s.event();assert.equal(await s.access(),true);
  const gate=Promise.withResolvers();let hold=true;
  s.after=async path=>{if (path==='subscriptions' && hold) {hold=false;await gate.promise;}};
  const before=s.count(q), old=s.event();await new Promise(setImmediate); // read "active", answer delayed
  item.status='past_due';item.latest_invoice.status='open';const later=Array.from({length:20},()=>s.event());
  await new Promise(setImmediate);assert.equal(s.count(q),before+1,'nobody overtakes');
  gate.resolve();assert.deepEqual(await Promise.all([old,...later]),Array(21).fill(true));
  assert.equal(s.count(q),before+2,'twenty events, one question');assert.equal(s.row().status,'past_due');assert.equal(await s.access(),false);
  // Every one of them gets the failure, so Stripe sends each again.
  const wait=Promise.withResolvers();s.after=async()=>{await wait.promise;};
  const first=s.event();await new Promise(setImmediate);const rest=[s.event(),s.event()];s.down=true;wait.resolve();
  assert.equal(await first,true);for (const event of rest) await assert.rejects(event,/500/);
  s.down=false;s.after=null;item.status='active';item.latest_invoice.status='paid';await s.event();assert.equal(await s.access(),true);
  // One that comes while the shared question runs waits for it, too.
  const x=setup(t), sub=await x.buyPaid(), doors=[Promise.withResolvers(),Promise.withResolvers()];let n=0;
  x.after=path=>path==='subscriptions'?doors[n++]?.promise:undefined;
  const a=x.event();await new Promise(setImmediate);const b=x.event();doors[0].resolve();await a;await new Promise(setImmediate);await new Promise(setImmediate);
  assert.equal(n,2);sub.status='past_due';const c=x.event();await new Promise(setImmediate);assert.equal(n,2,'the third waits');
  doors[1].resolve();await Promise.all([b,c]);assert.equal(x.row().status,'past_due');
  // A question of an event goes out although a crowd waits before it.
  let clock=0;const u=setup(t,{elapsed:()=>clock});await u.buyPaid();clock=1000;
  const full=Array.from({length:12},()=>u.billing.manage(account).catch(()=>{}));const one=u.billing.refresh(account).catch(()=>'limited'), two=u.event();
  await Promise.all(full);assert.equal(await one,'limited');assert.equal(await two,true);
});

test('of several subscriptions the paid one of ours counts, the longest first, and two running are reported',async t=>{
  const s=setup(t), item=await s.buyPaid();
  const more=(values,plan)=>s.subscribe(account,plan??'month',values);
  const foreign=more({status:'past_due',latest_invoice:unpaidInvoice()}), ended=more({status:'canceled'},'year');
  for (const order of [[item,foreign,ended],[ended,foreign,item],[foreign,item,ended]]) {
    s.subscriptions.splice(0,9,...order);await s.event();
    assert.deepEqual(s.billing.view(account),{state:'active',plan:'month',until:start+30*day,twice:'owed',end:'month'});
  }
  foreign.status='incomplete';
  for (const order of [[ended,foreign],[foreign,ended]]) {s.subscriptions.splice(0,9,...order);await s.event();assert.equal(s.state(),'confirming');}
  foreign.status='unpaid';
  for (const order of [[ended,foreign],[foreign,ended]]) {s.subscriptions.splice(0,9,...order);await s.event();assert.deepEqual(s.billing.view(account),{state:'unpaid',end:'month'});}
  ended.status='active';foreign.status='active';foreign.latest_invoice.status='paid';
  for (const order of [[ended,foreign],[foreign,ended]]) {s.subscriptions.splice(0,9,...order);await s.event();assert.equal(s.billing.view(account).until,start+365*day);}
});

test('overlapping open bills never turn renewal grace into paid access',async t=>{
  for (const end of ['month,year','month',undefined]) {
    const s=setup(t), month=await s.buyPaid();
    s.subscribe(account,'year',{status:end==='month,year'?'past_due':'active',latest_invoice:unpaidInvoice()});
    s.move(30*day+hour);s.renew(month,{status:'open'});
    if (end) month.status='past_due';
    await s.event();
    const view=s.billing.view(account);
    assert.equal(view.state,'renewing');assert.equal(view.twice,'owed');assert.equal(view.end,end);
    assert.equal(view.until,start+30*day);
    const page=billingPage(view,'M'.repeat(43));
    assert.match(page,/Your last paid time has ended\. Remote access will be switched off within two hours\./);
    assert.doesNotMatch(page,/<time|\/billing\/(buy|manage)|Stripe/);
    assert.match(page,end==='month,year'?/<h1>Two unpaid plans<\/h1>/ : /<h1>Plans need attention<\/h1>/);
    assert.equal(page.includes('href="/billing/end"'),!!end);
    assert.equal(page.includes('End both plans'),end==='month,year');
    assert.equal(page.includes('End the unpaid plan'),end==='month');
    assert.equal(page.includes('cannot be undone'),!!end);
  }
});

test('duplicate intervals retain every eligible subscription in the ledger and confirmation',async t=>{
  const s=setup(t);await s.billing.buy(account,'month');
  const debts=['month','year','month'].map(plan=>s.subscribe(account,plan,{status:'past_due',latest_invoice:unpaidInvoice()}));
  for (const debt of debts) debt.latest_invoice.id=`in_unpaid_${debt.id}`;
  await s.event();
  const view=s.billing.view(account), mark='M'.repeat(43);
  assert.equal(view.twice,'owed');assert.equal(view.end,'month,month,year');
  const ledger=billingPage(view,mark), confirmation=endPage(view.end,mark);
  assert.match(ledger,/<h1>3 unpaid plans<\/h1>/);
  assert.match(ledger,/Ending these 3 plans is immediate and cannot be undone/);
  assert.match(ledger,/href="\/billing\/end"><span>Review 3 unpaid plans/);
  assert.doesNotMatch(ledger,/Stripe|\/billing\/(buy|manage)/);
  assert.match(confirmation,/<h1>End these 3 plans\?<\/h1>/);
  assert.match(confirmation,/<button class="outline"><span>End these 3 plans<\/span>/);
  assert.equal(confirmation.split('Monthly, US$4 per month').length-1,2);
  assert.equal(confirmation.split('Annual, US$40 per year').length-1,1);
  assert.match(confirmation,/name="plans" value="month,month,year"/);
  await s.billing.end(account,view.end);
  assert.ok(debts.every(debt=>debt.status==='canceled'));
});

test('foreign prices, amounts and unreadable answers give no access and change nothing',async t=>{
  const s=setup(t), item=await s.buyPaid(), good=structuredClone(item);
  for (const change of [x=>{x.items.data[0].price.id='price_other';},x=>{x.items.data[0].quantity=2;},x=>{x.items.has_more=true;},
    x=>{x.items.data.push(structuredClone(x.items.data[0]));},x=>{x.items.data[0].current_period_end=null;}]) {
    Object.assign(item,structuredClone(good));change(item);await s.event();assert.equal(await s.access(),false,String(change));
  }
  Object.assign(item,structuredClone(good));await s.event();const kept={...s.row(),asked:0};
  for (const change of [x=>{x.data[0].livemode=true;},x=>{x.data[0].status='surprise';},x=>{x.data[0].object='other';},x=>{x.data[0].customer='cus_other';},x=>{x.data[0].id='evil';},x=>{x.data[0].latest_invoice.id='evil';},
    x=>{x.data[0].latest_invoice='in_1';},x=>{x.has_more=true;},x=>{delete x.has_more;},x=>{x.object='other';},x=>{x.data=null;},x=>{x.livemode=true;},()=>'not json at all',()=>'null']) {
    s.change=change;await assert.rejects(s.event(),error=>!/other|evil|surprise|json|token/i.test(error.message) && error.input===undefined,String(change));
    assert.deepEqual({...s.row(),asked:0},kept);
  }
  s.change=null;
  assert.equal(await s.billing.event({...s.hint(),mode:'live'}),false);assert.equal(await s.billing.event({...s.hint(),customerId:'cus_unknown'}),false);
});

test('answers for another customer, purchase or address are never handed out',async t=>{
  const bad=async(path,change,act,prepare)=>{
    const s=setup(t);await prepare?.(s);
    s.change=(value,at,method)=>`${method} ${at}`.startsWith(path)?change(value)??value:value;
    await assert.rejects(act(s),error=>!/evil|cus_|cs_/.test(error.message) && error.input===undefined,`${path} ${change}`);
    return s;
  };
  const buy=s=>s.billing.buy(account,'month'), bought=s=>s.buyPaid();
  for (const change of [x=>{x.customer='cus_other';},x=>{x.object='other';},x=>{x.id='evil';},x=>{x.url='https://evil.invalid/';},x=>{x.url='https://billing.stripe.com/p/1';},
    x=>{x.url='evil';},x=>{x.url=null;},x=>{x.livemode=true;}]) assert.equal((await bad('POST checkout/sessions',change,buy)).row().checkout,null);
  for (const change of [x=>{x.object='other';},x=>{x.id='evil';}]) assert.equal((await bad('POST customers',change,buy)).row().customer,null);
  for (const change of [x=>{x.id='cs_other';},x=>{x.url='https://evil.invalid/';}]) await bad('GET checkout/sessions/',change,buy,buy);
  await bad('GET customers/',x=>{x.id='cus_other';},buy,buy);
  for (const change of [x=>{x.url='https://evil.invalid/';},x=>{x.url='https://checkout.stripe.com/c/1';},x=>{x.livemode=true;}])
    for (const act of [s=>s.billing.manage(account),buy]) await bad('POST billing_portal/sessions',change,act,bought);
});

test('a failure that Stripe repeats for a day does not block the next try; a lost answer is not bought twice',async t=>{
  for (const at of ['customers','checkout/sessions']) for (const status of [500,400,402]) {
    const s=setup(t);let once=true;
    s.fail=(path,method)=>method==='POST' && path===at && once?(once=false,status):undefined;
    await assert.rejects(s.billing.buy(account,'month'),error=>/not answer right now/.test(billingMessage(error)));
    assert.match(await s.billing.buy(account,'month'),checkoutPage,`${at} ${status}`);assert.equal(s.open(),1);
  }
  for (const at of ['customers','checkout/sessions']) {
    const s=setup(t);let once=true;
    s.after=async path=>{if (path===at && once) {once=false;throw TypeError('connection lost');}};
    await assert.rejects(s.billing.buy(account,'month'));
    assert.match(await s.billing.buy(account,'month'),checkoutPage);assert.equal(s.customers.size,1);assert.equal(s.sessions.size,1);
  }
  for (const status of [409,429]) { // only "wait": the key must stay
    const s=setup(t);let once=true;
    s.fail=(path,method)=>method==='POST' && path==='checkout/sessions' && once?(once=false,status):undefined;
    await assert.rejects(s.billing.buy(account,'month'));assert.equal(s.row().attempt,0);await s.billing.buy(account,'month');
  }
});

test('a customer who was deleted at Stripe can buy again and gets nothing of the old one',async t=>{
  const s=setup(t);await s.buyPaid();const gone=s.row().customer;
  s.customers.get(gone).value={object:'customer',id:gone,deleted:true};s.subscriptions.length=0;
  assert.match(await s.billing.buy(account,'month'),checkoutPage);
  assert.notEqual(s.row().customer,gone);assert.equal(await s.access(),false);assert.equal(s.customers.size,2);
  s.subscribe();await s.event();assert.equal(await s.access(),true);
});

test('a longer period that nobody has paid for gives no access: a month changed to a year stays a month',async t=>{
  const s=setup(t), item=await s.buyPaid();
  item.items.data[0]={quantity:1,price:{id:'price_year'},current_period_start:start/1000,current_period_end:start/1000+365*86400};await s.event();
  assert.deepEqual(s.billing.view(account),{state:'active',plan:'year',until:start+30*day});
  s.move(30*day+2*hour);assert.equal(await s.access(),false);
  item.latest_invoice={object:'invoice',id:'in_95',status:'paid',billing_reason:'subscription_update'};s.charge(item);s.move(minute);
  assert.equal(await s.access(),true);assert.equal(s.billing.view(account).until,start+365*day);
});

test('a newer invoice that is not paid takes away nothing that was paid, and adds nothing',async t=>{
  for (const invoice of [{status:'open',billing_reason:'subscription_update'},{status:'draft',billing_reason:'subscription_update'},{status:'void',billing_reason:'subscription_update'},
    {status:'open',billing_reason:'manual'},{status:'uncollectible',billing_reason:'subscription_update'}]) {
    const s=setup(t), item=await s.buyPaid('year'), line=item.items.data[0];
    item.latest_invoice={object:'invoice',id:'in_9',...invoice};line.current_period_end+=365*86400;await s.event();
    assert.equal(await s.access(),true,JSON.stringify(invoice));assert.equal(s.billing.view(account).until,start+365*day,'not the new period');
    line.current_period_end=(start+100*day)/1000;await s.event();assert.equal(s.billing.view(account).until,start+100*day,'never beyond what Stripe names');
    line.current_period_end=(start+730*day)/1000;await s.event();s.move(365*day+2*hour);assert.equal(await s.access(),false,'the paid time is over');
    item.latest_invoice.status='paid';await s.event();assert.equal(await s.access(),true);
  }
  // An invoice of somebody or something else, or one that cannot be read, is refused.
  for (const change of [x=>{x.customer='cus_other';},x=>{x.parent.subscription_details.subscription='sub_other';},x=>{x.status='open';},x=>{x.lines.data=null;},x=>{x.lines.data[0].amount=null;},
    x=>{x.lines.data[0].period=null;},x=>{x.id='evil';},x=>{x.amount_paid=null;}]) {
    const s=setup(t), item=await s.buyPaid('year');item.latest_invoice={object:'invoice',id:'in_9',status:'open',billing_reason:'subscription_update'};
    s.change=(value,path)=>{if (path==='invoices') change(value.data[0]);};
    await assert.rejects(s.event(),/unreadable invoice/);assert.equal(await s.access(),true,'what is known goes on');
  }
  // Another subscription does not inherit it.
  const s=setup(t), item=await s.buyPaid('year');item.status='canceled';
  s.subscribe(account,'year',{latest_invoice:{object:'invoice',id:'in_9',status:'open',billing_reason:'subscription_create'}});
  await s.event();assert.equal(await s.access(),false);
});

test('a refund or a dispute whose event is lost is found by the daily check; an enquiry or a won dispute is not one',async t=>{
  for (const [values,disputes,ends] of [[{refunded:true},[],true],[{},['needs_response'],true],[{},['under_review'],true],[{},['lost'],true],[{},['won','lost'],true],[{},['appeal_needs_response'],true],[{},['appeal_under_review'],true],
    [{},['warning_needs_response'],false],[{},['warning_under_review'],false],[{},['warning_closed'],false],[{},['won'],false],[{},[],false]]) {
    const s=setup(t), item=await s.buyPaid('year'), label=JSON.stringify([values,disputes]);
    s.charge(item,values,disputes);s.move(day-1);assert.equal(await s.access(),true);
    s.move(1);assert.equal(await s.access(),!ends,label);assert.equal(item.status,ends?'canceled':'active',label);
  }
  for (const change of [x=>{x.has_more=true;},x=>{x.data=null;},x=>{x.object='other';}]) {
    const s=setup(t), item=await s.buyPaid('year');s.charge(item,{},['lost']);s.change=(value,path)=>{if (path==='disputes') change(value);};
    s.move(day);assert.equal(await s.access(),true);assert.equal(item.status,'active',String(change));
  }
  // A button pressed every 23 hours does not put off the look at the payment.
  const b=setup(t), pressed=await b.buyPaid('year');b.charge(pressed,{refunded:true});
  for (let i=0;i<2;i++) {b.move(23*hour);await b.billing.refresh(account);await b.access();}
  assert.equal(pressed.status,'canceled');
  // A failed look is repeated each minute at first, not by every use.
  const f=setup(t);await f.buyPaid('year');f.move(day);f.fail=at=>at==='invoice_payments'?500:undefined;
  for (let i=0;i<50;i++) assert.equal(await f.access(),true);
  assert.equal(f.count('GET invoice_payments'),1);f.move(minute);await f.access();assert.equal(f.count('GET invoice_payments'),2);
  // The look at the payment fails: the state of the subscription is still brought up to date.
  for (const [path,answer] of [['invoice_payments',500],['disputes',500]]) {
    const s=setup(t), item=await s.buyPaid('year');s.charge(item,{},['lost']);s.fail=at=>at===path?answer:undefined;
    s.move(day);assert.equal(await s.access(),true);assert.ok(s.row().looked_at<s.ms());
    s.fail=null;s.move(minute);assert.equal(await s.access(),false,'tried again soon');
  }
  for (const change of [x=>{x.has_more=true;},x=>{x.data[0].invoice='in_other';},x=>{x.data[0].payment.payment_intent.latest_charge.customer='cus_other';},
    x=>{x.data[0].payment.payment_intent.latest_charge.object='other';},x=>{x.data[0].payment.payment_intent.latest_charge.id='evil';}]) {
    const s=setup(t), item=await s.buyPaid('year');s.charge(item,{refunded:true});
    s.change=(value,path)=>{if (path==='invoice_payments') change(value);};
    s.move(day);assert.equal(await s.access(),true,String(change));assert.equal(item.status,'active','an unreadable answer ends nothing');
  }
});

test('a full refund of a finished period changes nothing; a dispute about it ends the subscription',async t=>{
  const event=(s,entry,kind='charge.refunded')=>s.billing.event({mode:'sandbox',eventId:'evt_2',kind,chargeId:entry.charge.id});
  for (const [values,disputes,ends] of [[{refunded:true},[],false],[{refunded:true},['warning_needs_response'],false],[{},['needs_response'],true],[{refunded:true},['lost'],true]]) {
    const s=setup(t), item=await s.buyPaid(), old=s.charge(item);
    s.move(30*day);s.renew(item,{status:'paid'});await s.event();
    Object.assign(old.charge,values,{disputed:disputes.length>0});old.disputes.push(...disputes);
    assert.equal(await event(s,old),ends,JSON.stringify([values,disputes]));assert.equal(item.status,ends?'canceled':'active');assert.equal(await s.access(),!ends);
  }
  // To the moment: the period runs until its end, and a year that is paid runs all year.
  for (const [plan,length] of [['month',30],['year',365]]) for (const [when,ends] of [[length*day-1,true],[length*day,false]]) {
    const s=setup(t), item=await s.buyPaid(plan), entry=s.charge(item,{refunded:true});s.move(when);
    assert.equal(await event(s,entry),ends,`${plan} ${when}`);assert.equal(item.status,ends?'canceled':'active');
  }
  // Just after a renewal the newest paid invoice is still that of the finished period.
  const s=setup(t), item=await s.buyPaid(), old=s.charge(item);s.move(30*day);s.renew(item);await s.event();
  old.charge.refunded=true;s.config.all('UPDATE billing SET looked_at=0');
  assert.equal(await s.access(),true);assert.equal(item.status,'active');
  // A month that was replaced by a paid year: its refund leaves the year alone, that of the year does not.
  const w=setup(t), changed=await w.buyPaid(), month=w.charge(changed);w.move(day);
  changed.items.data[0]={quantity:1,price:{id:'price_year'},current_period_start:w.ms()/1000,current_period_end:w.ms()/1000+365*86400};
  changed.latest_invoice={object:'invoice',id:'in_77',status:'paid',billing_reason:'subscription_update'};const year=w.charge(changed);
  month.charge.refunded=true;assert.equal(await event(w,month),false,'also when the event about the change was lost');
  assert.equal(changed.status,'active');assert.equal(await w.access(),true);assert.equal(w.billing.view(account).plan,'year');
  year.charge.refunded=true;assert.equal(await event(w,year),true);assert.equal(changed.status,'canceled');assert.equal(await w.access(),false);
  // The other way round: a year replaced by a paid month.
  const y=setup(t), other=await y.buyPaid('year'), first=y.charge(other);y.move(5*day);
  other.items.data[0]={quantity:1,price:{id:'price_month'},current_period_start:y.ms()/1000,current_period_end:y.ms()/1000+30*86400};
  other.latest_invoice={object:'invoice',id:'in_78',status:'paid',billing_reason:'subscription_update'};y.charge(other);await y.event();
  first.charge.refunded=true;assert.equal(await event(y,first),false);assert.equal(other.status,'active');assert.equal(await y.access(),true);
  // Paid again while the refund is being looked at: the last question before the end decides.
  for (const how of ['event','daily']) {
    const z=setup(t), up=await z.buyPaid(), low=z.charge(up,{refunded:true});if (how==='daily') z.move(day);
    z.before=path=>{if (path==='invoice_payments') {z.before=null;up.items.data[0]={quantity:1,price:{id:'price_year'},current_period_start:z.ms()/1000,current_period_end:z.ms()/1000+365*86400};
      up.latest_invoice={object:'invoice',id:'in_79',status:'paid',billing_reason:'subscription_update'};z.charge(up);}};
    if (how==='event') assert.equal(await event(z,low),false);assert.equal(await z.access(),true,how);assert.equal(up.status,'active',how);
  }
  // An invoice of nothing does not count as the payment for the period.
  const n=setup(t), free=await n.buyPaid(), real=n.charge(free,{refunded:true});
  free.latest_invoice={object:'invoice',id:'in_80',status:'paid',billing_reason:'subscription_update'};n.charge(free).invoice.amount_paid=0;
  assert.equal(await event(n,real),true);assert.equal(free.status,'canceled');
  // Bought twice: giving back the extra one ends that one only, whichever it is.
  for (const extra of ['month','year']) {
    const x=setup(t), keep=await x.buyPaid(extra==='month'?'year':'month'), twice=x.subscribe(account,extra);
    const paidTwice=x.charge(twice,{refunded:true});await x.event();assert.equal(x.billing.view(account).twice,'renew');
    assert.equal(await event(x,paidTwice),true,extra);assert.equal(twice.status,'canceled');assert.equal(keep.status,'active');
    assert.equal(await x.access(),true);assert.equal(x.billing.view(account).twice,undefined);
  }
  // An invoice with an old line and one that still runs counts as running.
  const u=setup(t), mixed=await u.buyPaid(), entry=u.charge(mixed,{refunded:true});
  entry.invoice.lines.data.unshift({...entry.invoice.lines.data[0],period:{start:1,end:start/1000}});assert.equal(await event(u,entry),true);assert.equal(mixed.status,'canceled');
  for (const lines of [undefined,{has_more:false,data:null},{has_more:false,data:[{}]},{has_more:true,data:[{amount:400,period:{start:1,end:start/1000}}]}]) {
    const v=setup(t), kept=await v.buyPaid(), bad=v.charge(kept,{refunded:true});bad.invoice.lines=lines;
    await assert.rejects(event(v,bad),/unreadable invoice/);assert.equal(kept.status,'active');
  }
});

test('an answer about a customer who was replaced meanwhile is thrown away',async t=>{
  const s=setup(t);await s.buyPaid('year');const gone=s.row().customer, gate=Promise.withResolvers();let hold=true;
  s.after=async path=>{if (path==='subscriptions' && hold) {hold=false;await gate.promise;}};
  const late=s.event();await new Promise(setImmediate); // read "active" for the old customer
  s.customers.get(gone).value={object:'customer',id:gone,deleted:true};
  await s.billing.buy(account,'month');assert.notEqual(s.row().customer,gone);
  gate.resolve();await late;
  assert.equal(await s.access(),false);assert.equal(s.billing.view(account).state,'started');
});

// The invoices that Stripe's sandbox made for these changes on 24 December 2026.
const invoiceLine=(amount,price,from,to)=>({amount,period:{start:from/1000,end:to/1000},pricing:{price_details:{price}}});
function change(s,item,plan,lines,invoice={}) {
  const number=++change.serial, price=plan==='year'?'price_year':'price_month', at=s.ms(), length=plan==='year'?365:30;
  item.items.data[0]={quantity:1,price:{id:price},current_period_start:at/1000,current_period_end:(at+length*day)/1000};
  const {amount_paid=400,...rest}=invoice;
  item.latest_invoice={object:'invoice',id:`in_9${number}`,status:'paid',billing_reason:'subscription_update',...rest};
  const entry=s.charge(item);Object.assign(entry.invoice,{amount_paid,lines:{has_more:false,data:lines}});
  if (amount_paid===0) s.charges.delete(entry.charge.id),s.charges.set('free'+number,{...entry,charge:{...entry.charge,customer:null},free:true});
  return entry;
}
change.serial=0;
const refunded=(s,entry)=>s.billing.event({mode:'sandbox',eventId:'evt_2',kind:'charge.refunded',chargeId:entry.charge.id});

test('a credit line is not paid time, and an invoice that is not for time changes nothing',async t=>{
  // Year to month: the credit has the dates of the old year.
  const s=setup(t), item=await s.buyPaid('year');s.move(5*day);
  const month=change(s,item,'month',[invoiceLine(-3945,'price_year',s.ms(),start+365*day),invoiceLine(400,'price_month',s.ms(),s.ms()+30*day)]);
  await s.event();assert.equal(s.billing.view(account).until,start+35*day);
  s.move(30*day+2*hour);assert.equal(await s.access(),false,'the credit gives no year');
  // The finished month is given back in the draft hour of the renewal.
  const u=setup(t), up=await u.buyPaid('year');u.move(330*day);
  const last=change(u,up,'month',[invoiceLine(-383,'price_year',u.ms(),start+365*day),invoiceLine(400,'price_month',u.ms(),u.ms()+30*day)]);
  u.move(30*day);u.renew(up);await u.event();last.charge.refunded=true;
  assert.equal(await refunded(u,last),false);assert.equal(up.status,'active');
  assert.ok(month);
  // A one-off item, and one with nothing but credits: the paid year stays what it was.
  for (const lines of [[invoiceLine(500,'price_other',start,start)],[invoiceLine(-100,'price_year',start,start+365*day)],[]]) {
    const w=setup(t), year=await w.buyPaid('year'), old=structuredClone(year.items.data[0]);
    change(w,year,'year',lines,{billing_reason:'manual'});year.items.data[0]=old;await w.event();
    assert.equal(w.billing.view(account).until,start+365*day,JSON.stringify(lines));assert.equal(await w.access(),true);
  }
});

test('a declined change of plan leaves the paid time alone; a declined renewal ends access after two hours',async t=>{
  for (const status of ['past_due','unpaid']) {
    // Month to year, card declined: Stripe names the unpaid year, the month is paid.
    const s=setup(t), item=await s.buyPaid();s.move(10*day);
    const entry=change(s,item,'year',[invoiceLine(-267,'price_month',s.ms(),start+30*day),invoiceLine(4000,'price_year',s.ms(),s.ms()+365*day)],{status:'open',amount_paid:0});
    entry.charge.paid=false;item.status=status;await s.event();
    assert.equal(await s.access(),true,status);
    assert.deepEqual(s.billing.view(account),{state:'active',plan:'year',until:start+30*day,failed:true});
    assert.equal(await s.billing.buy(account,'month'),customerPage+s.row().customer,'he can put it right there');
    s.move(20*day+2*hour-1);assert.equal(await s.access(),true);s.move(1);assert.equal(await s.access(),false,'only what was paid');
    assert.equal(s.state(),'unpaid');
    item.status='active';item.latest_invoice.status='paid';await s.event();assert.equal(await s.access(),true,'paid after all');
    assert.equal(s.billing.view(account).failed,undefined);
    // The renewal is declined: nothing is paid for the new month.
    const u=setup(t), month=await u.buyPaid();u.move(30*day);u.renew(month,{status:'open'});month.status=status;await u.event();
    assert.equal(await u.access(),true);assert.deepEqual(u.billing.view(account),{state:'renewing',plan:'month',until:start+30*day,failed:true,end:'month'});
    u.move(2*hour);assert.equal(await u.access(),false);assert.equal(u.state(),'unpaid');
    // Money back counts here as well.
    const w=setup(t), kept=await w.buyPaid('year'), first=w.charge(kept,{refunded:true});kept.status=status;
    kept.latest_invoice={object:'invoice',id:'in_98',status:'open',billing_reason:'subscription_update'};
    assert.equal(await refunded(w,first),true);assert.equal(await w.access(),false);
  }
  // Paused or on trial is nothing that was paid.
  for (const status of ['paused','trialing','incomplete_expired','canceled']) {
    const s=setup(t), item=await s.buyPaid();item.status=status;await s.event();assert.equal(await s.access(),false,status);
  }
});

test('a paid renewal with more lines than fit into the invoice counts; an end that is months away is not the end now',async t=>{
  const s=setup(t), item=await s.buyPaid();s.move(30*day);s.renew(item,{status:'paid'});
  const {invoice}=[...s.charges.values()].at(-1);invoice.allLines=invoice.lines;invoice.lines={has_more:true,data:[invoiceLine(-1,'price_month',start,start+day)]};
  await s.event();assert.equal(s.billing.view(account).until,start+60*day);assert.equal(s.count(`GET invoices/${invoice.id}/lines`),1);
  invoice.allLines={has_more:true,data:invoice.allLines.data};await assert.rejects(s.event(),/unreadable invoice/);assert.equal(await s.access(),true);
  const u=setup(t), later=await u.buyPaid();later.cancel_at=(start+300*day)/1000;await u.event();
  assert.equal(u.state(),'active');u.move(30*day);assert.equal(await u.access(),true,'two hours for the renewal');assert.equal(u.state(),'renewing');
  // It ends with the next period: this renewal still has its two hours.
  const w=setup(t), next=await w.buyPaid();next.cancel_at=(start+60*day)/1000;w.move(30*day);w.renew(next);await w.event();
  assert.equal(await w.access(),true);next.latest_invoice.status='paid';await w.event();assert.equal(w.state(),'ending');
  w.move(30*day);assert.equal(await w.access(),false);
});

test('after a declined payment: renewal date, second failure, money back, and nothing for a cancelled one',async t=>{
  const declined=(s,item)=>{change(s,item,'year',[invoiceLine(4000,'price_year',s.ms(),s.ms()+365*day)],{status:'open',amount_paid:0});item.status='past_due';};
  // A change that is declined after a failed renewal opens nothing again.
  const s=setup(t), item=await s.buyPaid();s.move(30*day);s.renew(item,{status:'open'});item.status='past_due';await s.event();
  s.move(3*hour);assert.equal(await s.access(),false);declined(s,item);await s.event();assert.equal(await s.access(),false);assert.equal(s.state(),'unpaid');
  // Money back is found by the daily check in this state as well.
  for (const [values,disputes] of [[{refunded:true},[]],[{},['lost']]]) for (const status of ['past_due','unpaid']) {
    const u=setup(t), year=await u.buyPaid('year'), first=u.charge(year,values,disputes);
    year.latest_invoice={object:'invoice',id:'in_97',status:'open',billing_reason:'subscription_update'};year.status=status;await u.event();
    assert.equal(await u.access(),true);u.move(day);assert.equal(await u.access(),false,`${status} ${disputes}`);assert.equal(year.status,'canceled');assert.ok(first);
  }
  // Cancelled and declined: until the end of the paid time, without the two hours.
  const w=setup(t), gone=await w.buyPaid();declined(w,gone);gone.cancel_at_period_end=true;await w.event();
  w.move(30*day-1);assert.equal(await w.access(),true);w.move(1);assert.equal(await w.access(),false);
  // Without any paid invoice every state gives nothing.
  for (const status of ['active','past_due','unpaid','paused','trialing','incomplete']) {
    const x=setup(t);await x.billing.buy(account,'month');x.subscribe(account,'month',{status,latest_invoice:unpaidInvoice()});
    await x.event();assert.equal(await x.access(),false,status);
  }
});

test('money back is judged by all payments of the newest invoice with money in it',async t=>{
  // One invoice paid in two parts: one part back is a partial refund.
  const s=setup(t), item=await s.buyPaid('year'), one=s.charge(item,{refunded:true});
  const two={disputes:[],invoice:one.invoice,charge:{...one.charge,id:'ch_second',payment_intent:'pi_second',refunded:false}};s.charges.set('ch_second',two);
  assert.equal(await refunded(s,one),false);assert.equal(item.status,'active');
  two.charge.refunded=true;assert.equal(await refunded(s,two),true);assert.equal(item.status,'canceled');
  // A try that failed is no payment and does not stand in the way; no payment at all ends nothing.
  const y=setup(t), tried=await y.buyPaid('year'), good=y.charge(tried,{refunded:true});
  y.change=(value,path)=>{if (path==='invoice_payments' && value.data[0]?.payment) value.data.push({...value.data[0],status:'canceled',payment:{type:'payment_intent',payment_intent:{object:'payment_intent',id:'pi_x',latest_charge:null}}});};
  assert.equal(await refunded(y,good),true);assert.equal(tried.status,'canceled');
  const z=setup(t), none=await z.buyPaid('year'), odd=z.charge(none,{refunded:true});
  z.change=(value,path)=>{if (path==='invoice_payments' && value.data[0]?.payment) value.data=[];};
  assert.equal(await refunded(z,odd),false);assert.equal(none.status,'active');
  // A change that cost nothing lies in front of the payment: the daily check looks behind it.
  for (const [values,disputes,ends] of [[{refunded:true},[],true],[{},['lost'],true],[{},[],false]]) {
    const u=setup(t), year=await u.buyPaid('year');u.charge(year,values,disputes);u.move(hour);
    change(u,year,'year',[invoiceLine(-4000,'price_year',start,start+365*day),invoiceLine(4000,'price_year',u.ms(),u.ms()+365*day)],{amount_paid:0});await u.event();
    u.move(day);assert.equal(await u.access(),!ends,JSON.stringify([values,disputes]));assert.equal(year.status,ends?'canceled':'active');
  }
  // One payment for two subscriptions' invoices: each is looked at.
  const w=setup(t), low=await w.buyPaid(), entry=w.charge(low);
  w.charges.set('ch_x',{disputes:entry.disputes,charge:entry.charge,invoice:{...entry.invoice,id:'in_x',parent:null}});w.charges.delete(entry.charge.id);
  w.charges.set(entry.charge.id,{disputes:entry.disputes,charge:entry.charge,invoice:entry.invoice});entry.charge.refunded=true;
  assert.equal(await refunded(w,entry),true);assert.equal(low.status,'canceled');
  // An older invoice that cannot be read does not disturb the newest one.
  const x=setup(t), renewed=await x.buyPaid(), old=x.charge(renewed);old.invoice.lines={has_more:true,data:[]};x.move(30*day);x.renew(renewed,{status:'paid'});await x.event();
  const fresh=[...x.charges.values()].at(-1);fresh.charge.refunded=true;assert.equal(await refunded(x,fresh),true);
});

test('a button, a purchase and a check never take the answer of a question that began before them',async t=>{
  for (const act of [s=>s.billing.refresh(account),s=>s.billing.buy(account,'month')]) {
    const s=setup(t), item=await s.buyPaid(), door=Promise.withResolvers();let hold=true;
    s.after=path=>path==='subscriptions' && hold?(hold=false,door.promise):undefined;
    const old=s.event();await new Promise(setImmediate);item.status='past_due';
    const mine=act(s);await new Promise(resolve=>setTimeout(resolve,5));door.resolve();await old;await mine;
    assert.equal(s.row().status,'past_due');
  }
  // The mark of an event is used up: the question after it is limited again.
  let tick=0;const s=setup(t,{elapsed:()=>tick});await s.buyPaid();tick=1000;for (let i=0;i<12;i++) await s.billing.manage(account).catch(()=>{});
  const door=Promise.withResolvers();let n=0;s.after=path=>path==='subscriptions' && n++===0?door.promise:undefined;
  const a=s.event();await new Promise(setImmediate);const b=s.event();door.resolve();await a;await b;
  await assert.rejects(s.billing.refresh(account),/too many requests/);
  const doors=[Promise.withResolvers(),Promise.withResolvers()];n=0;s.after=path=>path==='subscriptions'?doors[n++]?.promise:undefined;
  const c=s.event();await new Promise(setImmediate);const d=s.event();doors[0].resolve();await c;await new Promise(setImmediate);await new Promise(setImmediate);
  assert.equal(n,2,'the second question runs');const e=s.billing.refresh(account).then(()=>'let through',()=>'limited');doors[1].resolve();await d;assert.equal(await e,'limited');
  // A clock that was set back does not keep a customer who has paid outside.
  const w=setup(t);await w.billing.buy(account,'month');await w.access();w.move(-6*hour);w.subscribe();assert.equal(await w.access(),true);
});

test('one customer, one account: also with two tabs, a crash or a lost answer',async t=>{
  const s=setup(t);await Promise.allSettled([s.billing.buy(account,'month'),s.billing.buy(account,'year')]);
  assert.equal(s.customers.size,1);assert.equal(s.config.all('SELECT count(*) AS n FROM billing')[0].n,1);
  const x=setup(t);x.after=path=>{if (path==='customers') throw Error('lost answer');};
  await assert.rejects(x.billing.buy(account,'month'));const mine=x.billing.account(account);assert.match(mine,/^a_/);assert.equal(x.customers.size,1);
  x.after=null;x.billing=createBilling(x.config); // as after a crash
  await x.billing.buy(account,'month');assert.equal(x.customers.size,1);assert.equal(x.billing.account(account),mine);
  await x.billing.buy(other,'month');assert.notEqual(x.billing.account(other),mine);
  // A login is no account, and an account is no login.
  assert.equal(await x.billing.access(account),false);assert.deepEqual(x.billing.view(mine),{state:'none'});
  await assert.rejects(x.billing.buy(mine,'month'),TypeError);await assert.rejects(x.billing.manage(mine),TypeError);await assert.rejects(x.billing.refresh(mine),TypeError);
});

// A new card at Stripe's page pays every open bill, also of a plan cancelled for its end.
const newCard=s=>s.subscriptions.filter(x=>x.latest_invoice?.status==='open').map(x=>{x.latest_invoice.status='paid';if (x.status!=='canceled') x.status='active';return x.id;});
async function unpaid(t,...names) {
  const s=setup(t);await s.billing.buy(account,'month');
  const items=names.map(name=>{const item=s.subscribe(account,name.replace('+',''));if (name.endsWith('+')) return item;
    item.items.data[0].current_period_end=(start+30*day)/1000;s.charge(item); // All with a month, so that both are over.
    s.move(31*day);s.renew(item,{status:'open'});item.status='past_due';s.charge(item);s.move(-31*day);return item;});
  if (!names.some(name=>name.endsWith('+'))) s.move(31*day);
  await s.event();return {s,items};
}

test('unpaid plans end because he said so: the bill first, and no card pays for them after it',async t=>{
  for (const [names,end,after] of [[['month'],'month',{state:'none'}],[['month','year'],'month,year',{state:'none'}],[['month','month'],'month,month',{state:'none'}]]) {
    const {s,items}=await unpaid(t,...names);
    const before=s.billing.view(account);assert.equal(before.state,'unpaid');assert.equal(before.end,end);assert.equal(before.twice,names.length>1?'owed':undefined);
    if (names.length>1) {const calls=s.calls.length;await assert.rejects(s.billing.manage(account),{code:'two'});await assert.rejects(s.billing.buy(account,'month'),{code:'two'});assert.ok(!s.calls.slice(calls).some(x=>/billing_portal|POST checkout/.test(x)));}
    assert.deepEqual(await s.billing.end(account,end),after);
    assert.deepEqual(items.map(x=>[x.status,x.latest_invoice.status]),items.map(()=>['canceled','void']));assert.deepEqual(newCard(s),[]);assert.equal(await s.access(),false);
    const made=s.calls.filter(x=>/void|DELETE/.test(x));assert.deepEqual(made.map(x=>/void/.test(x)),names.flatMap(()=>[true,false]),'void, then end, for each');
    assert.match(await s.billing.buy(account,'month'),checkoutPage);
  }
});

test('beside a paid plan only the unpaid one ends',async t=>{
  const {s,items:[good,bad]}=await unpaid(t,'year+','month');bad.items.data[0].current_period_start=1;bad.items.data[0].current_period_end=s.ms()/1000-1;s.charges.clear();s.charge(good);
  await s.event();const view=s.billing.view(account);assert.deepEqual([view.state,view.plan,view.twice,view.end],['active','year','owed','month']);assert.equal(view.failed,undefined);
  assert.equal(await s.access(),true);const next=await s.billing.end(account,'month');assert.deepEqual([next.state,next.twice,next.end],['active',undefined,undefined]);
  assert.deepEqual([good.status,bad.status],['active','canceled']);assert.equal(await s.access(),true);
});

test('nothing ends that he was not shown, that is paid, or that is being paid',async t=>{
  const quiet=async(s,items,names,code)=>{const was=items.map(x=>[x.status,x.latest_invoice.status]), calls=s.calls.length;
    await assert.rejects(s.billing.end(account,names),code);assert.deepEqual(items.map(x=>[x.status,x.latest_invoice.status]),was);assert.ok(!s.calls.slice(calls).some(x=>/void|DELETE/.test(x)));};
  { const {s,items}=await unpaid(t,'month','month');await quiet(s,items,'month',{code:'changed'});await quiet(s,items,'month,year',{code:'changed'});
    for (const bad of ['','week','month,','month month',null]) await quiet(s,items,bad,TypeError);await assert.rejects(s.billing.end(other,'month'),TypeError); }
  { const {s,items}=await unpaid(t,'month');newCard(s);await quiet(s,items,'month',{code:'changed'});assert.equal(s.state(),'active','paid meanwhile: he sees it'); }
  for (const paying of ['processing','requires_capture','succeeded']) {const {s,items}=await unpaid(t,'month');s.paying=paying;await quiet(s,items,'month',{code:'confirming'});assert.equal(s.state(),'unpaid');}
  { const {s,items}=await unpaid(t,'month');items[0].latest_invoice.amount_paid=100;await quiet(s,items,'month',{code:'confirming'}); }
  { const {s,items}=await unpaid(t,'month');items[0].items=null;await quiet(s,items,'month',/unreadable/); }
  { const {s,items}=await unpaid(t,'month','month');items[1].status='incomplete';await quiet(s,items,'month',{code:'changed'}); }
  { // Not one of our prices: he must not end here what he cannot see here.
    const {s,items}=await unpaid(t,'month');items[0].items.data[0].price.id='price_other';await s.event();assert.equal(s.billing.view(account).end,undefined);await quiet(s,items,'month',{code:'changed'}); }
  { // A declined change of plan: what was paid before still runs, so it cannot be ended here.
    const s=setup(t);const item=await s.buyPaid();item.status='past_due';item.latest_invoice={object:'invoice',id:'in_change',status:'open',billing_reason:'subscription_update'};await s.event();
    assert.deepEqual([s.state(),s.billing.view(account).end],['active',undefined]);await quiet(s,[item],'month',{code:'changed'}); }
  { const s=setup(t);const item=await s.buyPaid();await quiet(s,[item],'month',{code:'changed'});assert.equal(s.billing.view(account).end,undefined); }
});

test('after a failure between bill and plan nothing is for sale, and Stripe finishes it without him',async t=>{
  for (const [kind,fail] of Object.entries({
    void:s=>{s.fail=path=>path.endsWith('/void')?500:undefined;}, lostVoid:s=>{s.after=path=>{if (path.endsWith('/void')) throw Error('lost');};},
    end:s=>{s.fail=(path,method)=>method==='DELETE'?500:undefined;}, lostEnd:s=>{let n=0;s.fail=(path,method)=>path==='subscriptions' && n++>0?500:undefined;}})) {
    const {s,items:[item]}=await unpaid(t,'month');fail(s);await assert.rejects(s.billing.end(account,'month'),{code:'unsure'},kind);
    assert.deepEqual(s.billing.view(account),{state:'unsure'});assert.equal(await s.access(),false,kind);
    // A lost answer is made good by the next step itself; so only the others must refuse it.
    for (const act of [()=>s.billing.manage(account),...(kind.startsWith('lost')?[]:[()=>s.billing.buy(account,'year')])]) await assert.rejects(act(),{code:'unsure'},kind);
    assert.equal(s.open(),0);Object.assign(s,{fail:null,after:null});s.billing=createBilling(s.config); // As after a crash.
    if (kind==='end') {await s.billing.refresh(account);} else await s.event();
    assert.equal(item.status,'canceled',kind);assert.deepEqual(s.billing.view(account),{state:'none'},kind);assert.deepEqual(newCard(s),[]);
  }
  { // Buying again finishes the end first. Stripe says yes, but the plan is still there: not certain.
    const {s,items:[item]}=await unpaid(t,'month');s.fail=(path,method)=>method==='DELETE'?500:undefined;await assert.rejects(s.billing.end(account,'month'),{code:'unsure'});
    s.fail=(path,method)=>method==='DELETE'?{object:'subscription',livemode:false,status:'canceled'}:undefined;await assert.rejects(s.billing.buy(account,'year'),{code:'unsure'});assert.equal(s.state(),'unsure');
    s.fail=null;assert.match(await s.billing.buy(account,'year'),checkoutPage);assert.equal(item.status,'canceled');assert.equal(s.open(),1);
  }
  // Paid on Stripe's page between our reading and our void: that plan stays, and he sees it.
  const {s,items:[item]}=await unpaid(t,'month');s.before=path=>{if (path.endsWith('/void')) newCard(s);};
  await assert.rejects(s.billing.end(account,'month'),{code:'unsure'});s.before=null;await s.billing.refresh(account);assert.equal(item.status,'active');assert.equal(s.state(),'active');assert.equal(await s.access(),true);
});

test('whenever he pays while we end his plans, a plan that he paid for is never ended',async t=>{
  let tried=0, stayed=0;
  for (const names of [['month'],['month','month'],['month','year']]) for (let which=0;which<names.length;which++) for (let at=1;;at++) {
    const {s,items}=await unpaid(t,...names), item=items[which];let calls=0, paid=false;
    s.before=()=>{if (++calls===at && item.latest_invoice.status==='open') {item.latest_invoice.status='paid';if (item.status!=='canceled') item.status='active';paid=true;}};
    await s.billing.end(account,s.billing.view(account).end).catch(()=>{});s.before=null;
    if (calls<at) break;
    if (!paid) continue;
    tried++;assert.equal(item.status,'active',`${names} plan ${which} paid at call ${at}`);
    for (let i=0;i<2;i++) await s.billing.refresh(account);
    assert.notEqual(s.state(),'unsure');assert.equal(item.status,'active');assert.equal(await s.access(),true);stayed++;
  }
  assert.ok(tried>10 && stayed===tried,`${tried} moments`);
});

test('our own limit of calls does not break the end off halfway, and nothing is read twice for nothing',async t=>{
  const {s,items}=await unpaid(t,'month','month');s.billing=createBilling({...s.config,elapsed:()=>0});
  // Others have used up this second.
  for (let i=0;i<10;i++) await s.billing.buy(String.fromCharCode(97+i).repeat(43),'month').catch(error=>assert.equal(error.code,'unavailable'));
  await assert.rejects(s.billing.buy('z'.repeat(43),'month'),{code:'unavailable'});const calls=s.calls.length;
  assert.deepEqual(await s.billing.end(account,'month,month'),{state:'none'});assert.ok(items.every(x=>x.status==='canceled'));
  assert.ok(s.calls.length-calls<=20,s.calls.slice(calls).join(' '));
});

test('a void that Stripe does not confirm, or a new bill after the end, leaves it uncertain',async t=>{
  const {s,items:[item]}=await unpaid(t,'month');s.change=(value,path)=>{if (path.endsWith('/void')) value.status='open';};
  await assert.rejects(s.billing.end(account,'month'),{code:'unsure'});assert.ok(!s.calls.some(x=>x.startsWith('DELETE')));assert.equal(s.state(),'unsure');
  s.change=null;await s.billing.refresh(account);assert.equal(item.status,'canceled');assert.equal(s.state(),'none');
  const x=await unpaid(t,'month');x.s.after=path=>{if (path.startsWith('subscriptions/') && x.items[0].status==='canceled') x.items[0].latest_invoice={...x.items[0].latest_invoice,id:'in_new',status:'open'};};
  await assert.rejects(x.s.billing.end(account,'month'),{code:'unsure'});assert.equal(x.s.state(),'unsure');
});

test('a customer deleted at Stripe while his plan is ending comes to an end, too',async t=>{
  const {s}=await unpaid(t,'month');s.fail=(path,method)=>method==='DELETE'?500:undefined;await assert.rejects(s.billing.end(account,'month'),{code:'unsure'});
  s.customers.get(s.row().customer).value.deleted=true;s.fail=path=>path==='subscriptions'?404:undefined;
  await s.billing.refresh(account);assert.deepEqual(s.billing.view(account),{state:'none'});s.fail=null;assert.match(await s.billing.buy(account,'month'),checkoutPage);assert.equal(s.customers.size,2);
});

test('a paid plan with a price that is not ours is not called unpaid, and Stripe’s page stays open to him',async t=>{
  const s=setup(t);await s.buyPaid('year');const item=s.subscribe(account,'month');item.items.data[0].price.id='price_other';await s.event();
  const view=s.billing.view(account);assert.deepEqual([view.state,view.plan,view.twice,view.end],['active','year','renew',undefined]);assert.match(await s.billing.manage(account),/billing\.stripe\.com/);
  item.latest_invoice.status='open';item.status='past_due';await s.event();assert.equal(s.billing.view(account).twice,'owed','with an open bill it is');
});

test('two tabs end the same plans once, and a plan with a void bill gives no access',async t=>{
  const {s}=await unpaid(t,'month','month');const both=await Promise.allSettled([s.billing.end(account,'month,month'),s.billing.end(account,'month,month')]);
  assert.deepEqual(both.map(x=>x.status),['fulfilled','rejected']);assert.equal(both[1].reason.code,'changed');assert.equal(s.calls.filter(x=>x.startsWith('DELETE')).length,2);
  const y=await unpaid(t,'month');y.items[0].latest_invoice.status='void';y.items[0].status='active';await y.s.event();
  assert.equal(y.s.state(),'unpaid');assert.equal(await y.s.access(),false);assert.equal(y.s.billing.view(account).end,'month');
});

test('reviewing an already void bill changes nothing and ending the plan does not void it again',async t=>{
  const {s,items:[item]}=await unpaid(t,'month');
  item.latest_invoice.status='void';item.status='active';await s.event();
  const handle=createBillingHttp({origin,identity:'https://identity.invalid',requestTimeoutMs:1000},
    {clock:s.ms,elapsed:()=>0,login:async()=>({login:account}),billing:s.billing});
  const url=origin+'/billing/end', cookie=`__Host-cassist-browser=${'C'.repeat(42)}A; __Host-cassist-session=${'D'.repeat(42)}A`;
  const before=s.row(), calls=s.calls.length;
  const review=await handle(new Request(url,{headers:{cookie}})), page=await review.text();
  assert.equal(review.status,200);assert.match(page,/If this plan has an open bill,/);
  assert.deepEqual(s.row(),before);assert.equal(s.calls.length,calls);
  const body=new URLSearchParams([...page.matchAll(/<input type="hidden" name="(mark|plans)" value="([^"]+)"/g)].map(([,key,value])=>[key,value]));
  const answer=await handle(new Request(url,{method:'POST',headers:{cookie,origin,'sec-fetch-site':'same-origin',
    'content-type':'application/x-www-form-urlencoded'},body:body.toString()}));
  assert.equal(answer.status,303);assert.equal(answer.headers.get('location'),origin+'/billing');
  assert.deepEqual(s.calls.slice(calls).filter(call=>!call.startsWith('GET ')),[`DELETE subscriptions/${item.id}`]);
  assert.equal(item.status,'canceled');assert.equal(item.latest_invoice.status,'void');assert.deepEqual(s.billing.view(account),{state:'none'});
});

test('two plans that renew are named until one is cancelled; then the one that goes on is shown',async t=>{
  const s=setup(t);const month=await s.buyPaid('month'), year=s.subscribe(account,'year');await s.event();const view=()=>s.billing.view(account);
  assert.equal(view().twice,'renew');year.cancel_at_period_end=true;await s.event();
  assert.deepEqual(view(),{state:'active',plan:'month',until:start+30*day,other:start+365*day});assert.equal(await s.access(),true);
  month.cancel_at_period_end=true;await s.event();assert.deepEqual(view(),{state:'ending',plan:'year',until:start+365*day,other:start+30*day});
  year.cancel_at_period_end=false;await s.event();assert.deepEqual(view(),{state:'active',plan:'year',until:start+365*day,other:start+30*day});
  assert.equal(await s.billing.buy(account,'month'),customerPage+s.row().customer,'no third one');
});

test('three renewing plans show count-neutral guidance and only the Stripe review action',async t=>{
  const s=setup(t);await s.buyPaid('month');s.subscribe(account,'year');s.subscribe(account,'month');await s.event();
  assert.equal(JSON.parse(s.row().plans).length,3);
  const view=s.billing.view(account);assert.equal(view.twice,'renew');
  const page=billingPage(view,'M'.repeat(43));
  assert.match(page,/<h1>More than one plan renews<\/h1>/);
  assert.match(page,/Review plans in Stripe/);
  assert.doesNotMatch(page,/\b(?:two|both)\b/i);
  assert.deepEqual([...page.matchAll(/<form[^>]*action="(\/billing\/[^"]+)"/g)].map(match=>match[1]),['/billing/manage']);
});

test('limits for one account: ten minutes, a day, and fewer questions the longer nothing changes',async t=>{
  const s=setup(t);let refused=0;
  const buy=i=>s.billing.buy(account,i%2?'month':'year');
  for (let i=0;i<100;i++) try {await buy(i);} catch (error) {refused++;assert.match(billingMessage(error),/wait ten minutes/);}
  assert.equal(refused,80);assert.ok(s.calls.length<=100,`${s.calls.length}`);
  for (const act of [()=>s.billing.manage(account),()=>s.billing.refresh(account)]) await assert.rejects(act(),/too many attempts/);
  assert.match(await s.billing.buy(other,'month'),checkoutPage);
  s.move(10*minute);for (let i=0;i<10;i++) await buy(i);
  s.move(10*minute);await assert.rejects(buy(0),error=>error.after>s.ms() && error.after<=s.ms()+day && /again in about (an hour|\d+ hours) \(after \d+ \w+ at \d\d:\d\d UTC/.test(billingMessage(error)));
  s.move(day-20*minute-1);await assert.rejects(buy(0));s.move(1);assert.match(await buy(0),checkoutPage);
  // Unpaid and in use the whole day, once a minute.
  const u=setup(t), item=await u.buyPaid('month',{status:'unpaid',latest_invoice:unpaidInvoice()}), q='GET subscriptions';let before=u.count(q);
  for (let i=0;i<24*60;i++) {await u.access();u.move(minute);}
  assert.ok(u.count(q)-before<=34,`${u.count(q)-before}`);assert.ok(u.count(q)-before>=30);
  // An event and the button start the quick checks again.
  for (const again of [()=>u.event(),()=>u.billing.refresh(account)]) {
    await again();u.move(minute);before=u.count(q);
    for (let i=0;i<10;i++) {await u.access();u.move(minute);}
    assert.ok(u.count(q)-before>=9,`${u.count(q)-before}`);u.move(5*hour);for (let i=0;i<30;i++) {await u.access();u.move(minute);}
  }
  u.move(hour);item.status='active';item.latest_invoice.status='paid';assert.equal(await u.access(),true);
  // The button wins over an old check that fails late.
  const b=setup(t);await b.buyPaid('month',{status:'unpaid',latest_invoice:unpaidInvoice()});for (let i=0;i<15;i++) {b.move(hour);await b.access();}
  b.move(hour);const gate=Promise.withResolvers();b.before=()=>gate.promise;b.fail=()=>500;
  const old=b.access();await new Promise(setImmediate);const press=b.billing.refresh(account).catch(()=>{});gate.resolve();await Promise.all([old,press]);
  assert.equal(b.row().checks,0);assert.ok(b.row().next_check<=b.ms()+minute);
  // A clock that was set back does not make the block longer.
  const c=setup(t);for (let i=0;i<20;i++) await c.billing.buy(account,'month');c.move(-6*hour);assert.match(await c.billing.buy(account,'month'),checkoutPage);
  const d=setup(t);for (let i=0;i<30;i++) {await d.billing.buy(account,'month');if (i===15) d.move(10*minute);}
  d.move(11*minute);await assert.rejects(d.billing.buy(account,'month'),/today/);d.move(-6*hour);assert.match(await d.billing.buy(account,'month'),checkoutPage);
});

test('limits for all accounts: ten calls a second and ten at once; events always get through',async t=>{
  let clock=0;
  const s=setup(t,{elapsed:()=>clock}), names=Array.from({length:50},(_,i)=>i.toString().padStart(43,'A'));
  await s.buyPaid();clock=1000;s.calls.length=0;
  const crowd=()=>Promise.all(names.map(name=>s.billing.buy(name,'month').catch(error=>assert.match(billingMessage(error),/not answer right now/))));
  await crowd();assert.equal(s.calls.length,10);await crowd();assert.equal(s.calls.length,10,'no more in this second');
  for (let i=0;i<40;i++) assert.equal(await s.event(),true);
  assert.equal(s.calls.length,50);assert.equal(await s.access(),true);
  clock=2000;await crowd();assert.equal(s.calls.length,60);
  // Stripe hangs: ten wait, the others are told at once, events still go out.
  const u=setup(t), gate=Promise.withResolvers();await u.buyPaid();u.calls.length=0;
  u.before=path=>path==='customers'?gate.promise:undefined;
  const waiting=names.map(name=>u.billing.buy(name,'month').then(()=>'page',()=>'refused'));
  await new Promise(setImmediate);assert.equal(u.calls.length,10);assert.equal(await u.event(),true);
  u.before=null;gate.resolve();const ended=await Promise.all(waiting);assert.equal(ended.filter(x=>x==='refused').length,40);
  assert.match(await u.billing.buy(other,'month'),checkoutPage,'the places are free again');
  const v=setup(t);v.down=true;for (const name of names) await v.billing.buy(name,'month').catch(()=>{});
  v.down=false;assert.match(await v.billing.buy(other,'month'),checkoutPage,'also after failures');
  // Every call that an event needs goes out while the others have used up the second.
  for (const [kind,values,disputes] of [['charge.refunded',{refunded:true},[]],['charge.dispute.funds_withdrawn',{},['lost']]]) {
    let tick=0;const w=setup(t,{elapsed:()=>tick}), item=await w.buyPaid(), entry=w.charge(item,values,disputes);tick=1000;
    for (let i=0;i<12;i++) await w.billing.manage(account).catch(()=>{});
    assert.equal(await w.billing.event({mode:'sandbox',kind,chargeId:entry.charge.id}),true,kind);assert.equal(item.status,'canceled');
  }
  // Also the question for older invoices.
  let tick=0;const x=setup(t,{elapsed:()=>tick}), item=await x.buyPaid();tick=1000;
  item.latest_invoice={object:'invoice',id:'in_90',status:'open',billing_reason:'subscription_update'};
  for (let i=0;i<12;i++) await x.billing.manage(account).catch(()=>{});
  assert.equal(await x.event(),true);assert.equal(await x.access(),true);
  // And the one for the lines that did not fit into the invoice.
  item.latest_invoice={object:'invoice',id:'in_99',status:'paid',billing_reason:'subscription_update'};const {invoice}=x.charge(item);
  invoice.allLines=invoice.lines;invoice.lines={has_more:true,data:[]};assert.equal(await x.event(),true);
});

test('rows: reading access and the page writes nothing, and the same answer again is not written',async t=>{
  const s=setup(t);let writes=0;const {all}=s.config;
  s.billing=createBilling({...s.config,all:(sql,...values)=>{if (!sql.startsWith('SELECT')) writes++;return all(sql,...values);}});
  const cost=async act=>{const before=writes;await act();return writes-before;};
  assert.equal(await cost(()=>s.billing.buy(account,'month')),3);s.subscribe();
  assert.equal(await cost(()=>s.event()),1);
  for (const act of [()=>s.event(),()=>s.access(),()=>s.billing.view(account)]) assert.equal(await cost(act),0);
  s.move(day);assert.equal(await cost(()=>s.access()),1);assert.equal(await cost(()=>s.access()),0);
  s.move(hour);assert.equal(await cost(()=>s.event()),0);
});

test('while Stripe hangs, somebody who has paid is let in after two seconds',async t=>{
  const s=setup(t), item=await s.buyPaid('year'), gate=Promise.withResolvers();s.move(day);item.status='canceled';
  s.before=()=>gate.promise;
  const before=performance.now();assert.equal(await s.access(),true);const took=performance.now()-before;
  assert.ok(took>=1900 && took<3300,`${took} ms`);
  gate.resolve();await new Promise(resolve=>setTimeout(resolve,20));assert.equal(await s.access(),false,'the late answer counts');
  // Who has not paid yet waits for the answer, because it may open the door.
  const u=setup(t);await u.billing.buy(account,'month');u.subscribe();u.before=()=>new Promise(resolve=>setTimeout(resolve,2300));
  assert.equal(await u.access(),true);
});

test('money back: a full refund or a dispute ends the subscription it paid for, anything less does not',async t=>{
  const send=(s,{charge},kind='charge.refunded')=>s.billing.event({mode:'sandbox',eventId:'evt_2',kind,chargeId:charge.id});
  for (const [kind,values,disputes] of [['charge.refunded',{refunded:true},[]],['charge.dispute.funds_withdrawn',{},['needs_response']]]) {
    const s=setup(t), item=await s.buyPaid('year'), entry=s.charge(item,values,disputes);
    assert.equal(await send(s,entry,kind),true);assert.equal(item.status,'canceled');assert.equal(await s.access(),false);assert.equal(s.state(),'none');
    await send(s,entry,kind);assert.equal(await s.access(),false,'the same event again');assert.match(await s.billing.buy(account,'month'),checkoutPage);
    const next=s.subscribe();await s.event();await send(s,entry,kind);
    assert.equal(next.status,'active','a later subscription is not touched');assert.equal(await s.access(),true);
  }
  const kept=async(values,disputes,invoice)=>{
    const s=setup(t), item=await s.buyPaid(), entry=s.charge(item,values,disputes);
    if (invoice!==undefined) entry.invoice=invoice && {...entry.invoice,...invoice};
    assert.equal(await send(s,entry),false,JSON.stringify([values,disputes,invoice]));assert.equal(item.status,'active');assert.equal(await s.access(),true);
  };
  await kept({},[]);await kept({},['warning_needs_response']);await kept({},['won']);
  await kept({refunded:true},[],null);await kept({refunded:true},[],{parent:null});
  for (const values of [{customer:null},{payment_intent:null},{customer:'cus_unknown'}]) await kept({refunded:true,...values},[]);
  const s=setup(t), item=await s.buyPaid(), entry=s.charge(item,{refunded:true});
  for (const change of [(x,path)=>{if (path.startsWith('charges')) x.id='ch_other';},(x,path)=>{if (path==='invoice_payments') x.has_more=true;},
    (x,path)=>{if (path.startsWith('invoices')) x.id='in_other';},(x,path)=>{if (path.startsWith('invoices')) x.customer='cus_other';}]) {
    s.change=change;await assert.rejects(send(s,entry),String(change));assert.equal(item.status,'active');
  }
  s.change=null;s.fail=(_path,method)=>method==='DELETE'?500:undefined;await assert.rejects(send(s,entry),/500/);
  s.fail=null;assert.equal(await send(s,entry),true);assert.equal(await s.access(),false);
});

test('errors and messages tell nothing of Stripe; wrong set-up and wrong input are refused',async t=>{
  const s=setup(t);s.down=true;
  await assert.rejects(s.billing.buy(account,'month'),error=>error.message==='Stripe answered 500');
  for (const value of [undefined,null,Error('x'),{code:'toString'}]) assert.match(billingMessage(value),/not answer right now/);
  for (const bad of [{mode:'live'},{mode:'test'},{secret:'rk_live_x'},{secret:'sk_test_x\n'},{prices:{month:'price_a'}},{prices:{month:'price_a',year:'price_a'}},{prices:{month:[],year:'price_a'}},
    {prices:{month:['price_a','x'],year:'price_b'}},{portal:'x'},{origin:origin+'/'},{origin:'http://portal.invalid'},{origin:'x'},{fetch:null},{elapsed:null}])
    assert.throws(()=>createBilling({...s.config,...bad}),{name:'TypeError',message:'invalid billing configuration'});
  await assert.rejects(s.billing.buy('short','month'),TypeError);await assert.rejects(s.billing.buy(account,'week'),TypeError);
  await assert.rejects(s.billing.manage(other),TypeError);await assert.rejects(s.billing.refresh('x'),TypeError);
  assert.deepEqual(await s.billing.refresh(other),{state:'none'});
});

test('the time limit of a call to Stripe is ten seconds',async t=>{
  const asked=[], real=AbortSignal.timeout;t.after(()=>{AbortSignal.timeout=real;});
  AbortSignal.timeout=ms=>{asked.push(ms);return real.call(AbortSignal,ms);};
  const s=setup(t);await s.billing.buy(account,'month');
  assert.equal(asked.length,s.calls.length);assert.ok(asked.every(ms=>ms===10_000));
});

test('webhook: signed events are applied, forged ones refused, failure asks Stripe to send again',async t=>{
  const s=setup(t), item=await s.buyPaid();item.status='past_due';item.latest_invoice.status='open';await s.event();
  const key='whsec_synthetic_current_key', at=()=>Math.floor(s.ms()/1000);
  const hook=createStripeWebhook(await createStripeEventVerifier({apiVersion:'2026-10-28.endive',destination:'own-account',mode:'sandbox',secrets:[key],now:s.ms}),s.billing);
  const text=(type,object,more={})=>JSON.stringify({object:'event',id:'evt_1',created:at(),api_version:'2026-10-28.endive',livemode:false,type,data:{object:{livemode:false,...object}},...more});
  const send=async(value,secret=key,method='POST',more={})=>(await hook(new Request(origin+'/_stripe/webhook',{method,...(method==='POST'?{body:value}:{}),
    headers:{'stripe-signature':`t=${at()},v1=${createHmac('sha256',secret).update(`${at()}.${value}`).digest('hex')}`,...more}}))).status;
  const good=text('customer.subscription.updated',{object:'subscription',id:item.id,customer:item.customer});
  assert.equal(await send(good,'whsec_wrong'),400);assert.equal(await send(good,key,'GET'),405);assert.equal(await s.access(),false);item.status='active';item.latest_invoice.status='paid';
  s.down=true;assert.equal(await send(good),503);s.down=false;
  assert.equal(await send(good),200);assert.equal(await s.access(),true);
  const calls=s.calls.length;
  for (const [type,object] of [['invoice.paid',{object:'invoice',id:'in_9',customer:item.customer,parent:null}],['customer.created',{object:'customer',id:'cus_9'}],
    ['charge.refunded',{object:'charge',id:'ch_9',refunded:false}],['charge.dispute.created',{object:'dispute',id:'dp_1',charge:'ch_9'}]]) assert.equal(await send(text(type,object)),200,type);
  assert.equal(s.calls.length,calls,'genuine, but nothing to do');
  assert.equal(await send(text('charge.refunded',{object:'charge',id:'evil',refunded:true})),400);
  const {charge}=s.charge(item,{},['needs_response']);
  assert.equal(await send(text('charge.dispute.funds_withdrawn',{object:'dispute',id:'dp_1',charge:charge.id},{account:null,context:null})),200);
  assert.equal(item.status,'canceled');assert.equal(await s.access(),false);
  // The size is limited while reading, before the signature is looked at.
  let pulled=0;const big=new ReadableStream({pull(control){pulled++;control.enqueue(new Uint8Array(64*1024));if (pulled===8) control.close();}},{highWaterMark:0});
  assert.equal((await hook(new Request(origin,{method:'POST',body:big,duplex:'half',headers:{'stripe-signature':'x'}}))).status,400);assert.ok(pulled<=4,`${pulled}`);
});
