// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Subscription for remote control. Stripe is the only source of truth: every
// change is read back from Stripe, never taken from a browser or an event body.
// No timer and no polling: only use asks, and seldom. See billing.md.
const version='2026-10-28.endive', api='https://api.stripe.com/v1/';
const plans=['month','year'];
const id=(value,prefix)=>typeof value==='string' && value.length<=255 && new RegExp(`^${prefix}_[A-Za-z0-9_]+$`).test(value);
// account: our own name of a customer, random and lasting. It is the key of the plan, also at
// Stripe. login: the digest of a sign-in at Identity, see loginOf. It only leads to the
// account, because a customer can come back with another one. They look different, so that
// one can never be taken for the other.
const accountId=value=>typeof value==='string' && /^a_[A-Za-z0-9_-]{21}[AQgw]$/.test(value);
const loginId=value=>typeof value==='string' && /^[A-Za-z0-9_-]{43}$/.test(value);
const newAccount=()=>'a_'+crypto.getRandomValues(new Uint8Array(16)).toBase64({alphabet:'base64url',omitPadding:true});
const time=value=>Number.isSafeInteger(value) && value>0;
// Any of these means that a second purchase could charge the customer twice.
const existing=new Set(['active','trialing','past_due','unpaid','paused']);
const statuses=new Set([...existing,'none','incomplete','incomplete_expired','canceled']);
// In these the customer may have time left that he paid for. Stripe calls the whole
// subscription past_due or unpaid also when only a change of plan was declined.
const holding=new Set(['active','past_due','unpaid']);
const minute=60_000, hour=60*minute, day=24*hour;
// Stripe drafts a renewal invoice and collects it about an hour later. So access goes
// on for two hours after the paid time: that hour and as much again for Stripe's own
// delay. Not after a cancellation.
const renewalGrace=2*hour;
// For one account. An action asks Stripe about five times.
const actionLimit=20, actionWindow=10*minute, dayLimit=30;
// For all accounts together, without events. Stripe allows 25 a second for one
// address, and events use the same one, so some are left to them even when
// two full seconds meet.
const callsPerSecond=10, callsAtOnce=10;
// A state that may become paid is asked about each minute at first, then each hour.
const quickChecks=10;
// Somebody whose time is paid does not wait longer than this for the daily check.
const paidWait=2000;
// The bank has taken the money, or may keep it. An enquiry (warning_...) has not.
const moneyTaken=['needs_response','under_review','lost','appeal_needs_response','appeal_under_review'];

// What to tell the customer when buying, managing or refreshing did not work. None may say
// that nothing was paid: he may have paid on Stripe's page a moment ago.
const messages=Object.freeze({
  two:'You have two plans, and at least one is not paid. So nothing can be bought or changed at Stripe now.',
  changed:'Your plans have changed meanwhile, so nothing was ended. Please look at them again.',
  unsure:'We cannot tell yet whether the plan has ended. Until then, please do not pay or change your card. Look again in a few minutes.',
  wait:'Too many tries in a short time. Please wait ten minutes and try again. If you have just paid, please do not pay again.',
  tomorrow:'Too many tries today. Please try again in about HOURS (after TIME). If you have just paid, please do not pay again.',
  confirming:'Your payment is still being confirmed. Please do not pay again. Look here again in a few minutes.',
  unavailable:'Stripe, our payment service, does not answer right now. If you have just paid, your payment may have gone through: please do not pay again. If you already have a plan, this does not change it. Try again in a few minutes.',
});
const clockTime=new Intl.DateTimeFormat('en-GB',{day:'numeric',month:'long',hour:'2-digit',minute:'2-digit',timeZone:'UTC'});
export const billingMessage=error=>messages[Object.hasOwn(messages,error?.code??'')?error.code:'unavailable'].replace('HOURS',()=>error.hours===1?'an hour':`${error.hours} hours`).replace('TIME',()=>`${clockTime.format(error.after)} UTC`);
const failure=(code,text,more)=>Object.assign(Error(text),{code},more);

export const billingSchema=`CREATE TABLE billing (
  account TEXT PRIMARY KEY CHECK(length(account)=24),
  login TEXT UNIQUE CHECK(length(login)=43), -- NULL: nobody can sign in to it now; the plan goes on
  login_version INTEGER NOT NULL DEFAULT 1, -- one more with each change of the login
  customer TEXT UNIQUE, generation INTEGER NOT NULL DEFAULT 0,
  looked_at INTEGER NOT NULL DEFAULT 0, next_check INTEGER NOT NULL DEFAULT 0, checks INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'none', plan TEXT, paid_until INTEGER,
  ends INTEGER NOT NULL DEFAULT 0,
  plans TEXT NOT NULL DEFAULT '[]', -- each plan that is not over: subscription, name, status, paid until, ends, owed
  ending TEXT, -- the subscriptions that he wants to end, until Stripe has confirmed it
  attempt INTEGER NOT NULL DEFAULT 0, checkout TEXT, checkout_plan TEXT, checkout_at INTEGER NOT NULL DEFAULT 0,
  window_at INTEGER NOT NULL DEFAULT 0, used INTEGER NOT NULL DEFAULT 0,
  day_at INTEGER NOT NULL DEFAULT 0, day_used INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID`;

// all(sql,...values) returns rows. The portal's own storage object supplies it.
// prices: for each plan the price that is sold, or a list with it first and older
// prices, whose subscribers keep their access, after it.
// elapsed is only for the limit of calls in a second.
export function createBilling({all,fetch,now,mode,secret,prices,portal,origin,elapsed=()=>performance.now()}) {
  const live=mode==='live', known=Object.fromEntries(plans.map(plan=>[plan,[prices?.[plan]].flat()]));
  const listed=plans.flatMap(plan=>known[plan]);
  if (!live && mode!=='sandbox' || typeof secret!=='string' || !new RegExp(`^(sk|rk)_${live?'live':'test'}_[A-Za-z0-9]+$`).test(secret) ||
      !listed.every(price=>id(price,'price')) || !plans.every(plan=>known[plan].length) || new Set(listed).size!==listed.length ||
      !id(portal,'bpc') || typeof origin!=='string' || !URL.canParse(origin) || new URL(origin).origin!==origin || !origin.startsWith('https://') ||
      ![all,fetch,now,elapsed].every(fn=>typeof fn==='function')) throw TypeError('invalid billing configuration');
  const one=(sql,...values)=>all(sql,...values)[0]??null;
  const row=account=>one('SELECT * FROM billing WHERE account=?',account);
  const rowOf=login=>loginId(login)?one('SELECT * FROM billing WHERE login=?',login):null;

  // Counted in memory, so one object must serve all accounts. See billing.md.
  const load={second:-1,calls:0,open:0};
  async function stripe(method,path,options={}) {
    if (options.event) return send(method,path,options);
    const second=Math.floor(elapsed()/1000);
    if (load.second!==second) Object.assign(load,{second,calls:0});
    if (load.calls>=callsPerSecond || load.open>=callsAtOnce) throw failure('unavailable','too many requests');
    load.calls++;load.open++;
    try {return await send(method,path,options);} finally {load.open--;}
  }
  // Errors name no customer, no key and no part of Stripe's answer.
  async function send(method,path,{form,key}={}) {
    // A redirect is not followed and counts as a failure. Cloudflare refuses 'error' here.
    const response=await fetch(api+path,{method,redirect:'manual',signal:AbortSignal.timeout(10_000),
      headers:{authorization:'Bearer '+secret,'stripe-version':version,
        ...(form?{'content-type':'application/x-www-form-urlencoded'}:{}),...(key?{'idempotency-key':key}:{})},
      ...(form?{body:new URLSearchParams(form).toString()}:{})});
    if (response.status!==200) {
      void response.body?.cancel().catch(()=>{});
      throw Object.assign(Error(`Stripe answered ${response.status}`),{status:response.status});
    }
    let value;
    try {value=await response.json();} catch {throw Error('unreadable answer of Stripe');}
    if (value===null || typeof value!=='object') throw Error('unreadable answer of Stripe');
    if (value.livemode!==undefined && value.livemode!==live) throw Error('Stripe answered for the wrong mode');
    return value;
  }
  // Stripe repeats a stored failure for the same key for a day. So a key whose
  // answer was a failure is used up, unless Stripe only asked us to wait.
  const spent=error=>Number.isInteger(error?.status) && error.status!==409 && error.status!==429;
  function hosted(value,host) {
    if (typeof value!=='string' || value.length>4096 || !URL.canParse(value) || new URL(value).origin!==host) throw Error('unexpected Stripe address');
    return value;
  }

  // What a paid invoice pays for, or null if it is not for time, such as a one-off
  // item. Only its own lines say how long: after a change of plan Stripe can name a
  // longer period that nobody has paid for yet. A credit for a replaced plan is a line
  // with that plan's dates and a negative amount.
  async function covered(item,subscription,customer,event) {
    if (item?.object!=='invoice' || !id(item.id,'in') || item.status!=='paid' || item.customer!==customer || !Number.isSafeInteger(item.amount_paid) ||
        item.parent?.subscription_details?.subscription!==subscription) throw Error('unreadable invoice');
    // Many changes in one period make more lines than Stripe puts into the invoice.
    const lines=item.lines?.has_more===true?await stripe('GET',`invoices/${item.id}/lines?limit=100`,{event}):item.lines;
    if (lines?.has_more!==false || !Array.isArray(lines.data) || !lines.data.every(line=>Number.isSafeInteger(line?.amount) && time(line.period?.end))) throw Error('unreadable invoice');
    const ends=lines.data.filter(line=>line.amount>0 && listed.includes(line.pricing?.price_details?.price)).map(line=>line.period.end);
    return ends.length?{id:item.id,amount:item.amount_paid,periodEnd:Math.max(...ends)*1000}:null;
  }
  // The newest invoice that paid for time, or with least=1 the newest with real money.
  async function newestPaid(subscription,customer,event,least=0) {
    const list=await stripe('GET',`invoices?${new URLSearchParams({subscription,status:'paid',limit:'20'})}`,{event});
    if (list.object!=='list' || !Array.isArray(list.data)) throw Error('unreadable invoices');
    for (const item of list.data) {
      const value=await covered(item,subscription,customer,event);
      if (value && value.amount>=least) return value;
    }
    return null;
  }

  // What a subscription is worth. "active" alone does not mean paid: its newest
  // invoice can still be a draft or be waiting for the bank.
  async function worth(item,customer,event) {
    if (item?.object!=='subscription' || !id(item.id,'sub') || item.customer!==customer || item.livemode!==live || !statuses.has(item.status) || !Array.isArray(item.items?.data))
      throw Error('unreadable subscription');
    const line=item.items.data.length===1 && item.items.has_more===false?item.items.data[0]:null, newest=item.latest_invoice;
    const plan=line?.quantity===1?plans.find(name=>known[name].includes(line.price?.id))??null:null;
    if (newest!==null && (newest?.object!=='invoice' || !id(newest.id,'in'))) throw Error('unreadable invoice');
    let until=null, payment=null;
    if (holding.has(item.status) && plan && time(line.current_period_start) && time(line.current_period_end)) {
      if (newest?.status==='paid') payment=await covered(newest,item.id,customer,event);
      // A newer invoice that is not paid, or not for time, takes away nothing that was
      // paid before, and adds nothing. A first invoice has none before it.
      if (payment===null && newest?.billing_reason!=='subscription_create') payment=await newestPaid(item.id,customer,event);
      if (payment) until=Math.min(payment.periodEnd,line.current_period_end*1000);
    }
    // Its bill was made void, but it was not ended yet: Stripe calls it active then. It is as
    // unpaid as before, and would be charged again at the next date.
    const status=item.status==='active' && newest?.status==='void' && !(until>now())?'unpaid':item.status;
    return {subscription:item.id,payment,rank:until!==null?4:existing.has(item.status)?3:item.status==='incomplete'?2:1,status,plan,until,
      owed:newest?.status==='open' || status==='past_due' || status==='unpaid',
      ends:item.cancel_at_period_end===true || time(item.cancel_at) && until!==null && item.cancel_at*1000<=until?1:0};
  }
  // Which one counts: a paid one of ours first, else any that blocks a new
  // purchase, else an unfinished one, else an ended one.
  async function choose(list,customer,event) {
    if (list.object!=='list' || !Array.isArray(list.data) || list.has_more!==false) throw Error('unreadable subscriptions');
    let best={rank:0,status:'none',plan:null,until:null,ends:0,subscription:null,payment:null};
    const plans=[];
    for (const item of list.data) {
      const value=await worth(item,customer,event);
      // owed: a new card would pay its bill, also after it was cancelled for its end.
      if (existing.has(value.status)) plans.push({id:value.subscription,plan:value.plan,status:value.status,until:value.until,ends:value.ends,owed:value.owed});
      if (value.rank>best.rank || value.rank===best.rank && (value.until??0)>(best.until??0)) best=value;
    }
    return {...best,plans:JSON.stringify(plans)};
  }

  // Events can arrive twice and in any order. For one account one question runs at a
  // time, so answers cannot overtake each other. Whoever comes meanwhile shares the one
  // question after it: that one begins after all of them, so its answer covers them.
  const asking=new Map();
  function refresh(account,event=false) {
    const turn=asking.get(account)??{running:null,next:null,event:false};
    const start=urgent=>{
      const result=question(account,urgent);
      turn.running=result.catch(()=>{}).then(()=>{if (turn.next===null) asking.delete(account);});
      return result;
    };
    if (turn.running===null) {asking.set(account,turn);return start(event);}
    turn.event||=event;
    return turn.next??=turn.running.then(()=>{
      const urgent=turn.event;
      Object.assign(turn,{next:null,event:false});
      return start(urgent);
    });
  }
  // Returns the row, and which subscription and invoice give access, or null.
  async function question(account,event) {
    const customer=row(account)?.customer??null;
    if (customer===null) return null;
    const query=new URLSearchParams({customer,status:'all',limit:'100','expand[]':'data.latest_invoice'});
    const best=await choose(await stripe('GET',`subscriptions?${query}`,{event}),customer,event), before=row(account), at=now();
    if (before.customer!==customer) return {value:before,best:null}; // Replaced meanwhile.
    const {status,until}=best, isPaid=inTime({status,paid_until:until},at);
    // A purchase page lives for a day. A finished or outdated one need not be kept.
    const over=existing.has(status) || before.checkout_at<=at-day;
    const after={...before,status,plan:best.plan,paid_until:until,ends:best.ends,plans:best.plans,
      checkout:over?null:before.checkout,checkout_plan:over?null:before.checkout_plan,
      ...(isPaid?until!==before.paid_until || !inTime(before,at)?{looked_at:at,checks:0,next_check:0}:{}:
        event?{checks:0,next_check:Math.min(before.next_check,at+minute)}:{})};
    // Stripe sends several events for one payment. The same answer again is not written.
    if (Object.keys(after).some(key=>after[key]!==before[key]))
      all(`UPDATE billing SET status=?,plan=?,paid_until=?,ends=?,plans=?,checkout=?,checkout_plan=?,looked_at=?,checks=?,next_check=? WHERE account=?`,
        after.status,after.plan,after.paid_until,after.ends,after.plans,after.checkout,after.checkout_plan,after.looked_at,after.checks,after.next_check,account);
    return {value:after,best};
  }

  // inTime: the time is paid. paid: also lets in for the two hours of a renewal.
  const inTime=(value,at)=>holding.has(value?.status) && value.paid_until!==null && at<value.paid_until;
  const paid=(value,at)=>holding.has(value?.status) && value.paid_until!==null && at<value.paid_until+(value.ends?0:renewalGrace);
  // Whether to ask Stripe when somebody wants access. Events normally bring every
  // change; this repairs a lost one. Paid time and its
  // payment are confirmed once a day; a state that
  // may have become paid is asked about each minute for ten checks, then each hour.
  const due=(value,at)=>inTime(value,at)?at-value.looked_at>=day:
    value.checkout!==null || existing.has(value.status) || value.status==='incomplete';
  const checking=new Map(); // Everybody who asks at the same moment waits for one answer.

  // One purchase step at a time for an account, so that two clicks do not collide.
  const queues=new Map();
  function serial(account,step) {
    const result=(queues.get(account)??Promise.resolve()).then(step), quiet=result.catch(()=>{});
    queues.set(account,quiet);
    void quiet.then(()=>{if (queues.get(account)===quiet) queues.delete(account);});
    return result;
  }
  // No await in here, so nothing comes between reading and writing the row. A new customer
  // gets his account and its login here in one write, before Stripe hears of him. So two
  // tabs, a crash or a lost answer still lead to one customer. Returns the account.
  function admit(login) {
    const value=rowOf(login)??{account:newAccount(),window_at:0,used:0,day_at:0,day_used:0,next_check:0}, at=now(), fresh=at<value.window_at || at-value.window_at>=actionWindow, today=at>=value.day_at && at-value.day_at<day;
    if (today && value.day_used>=dayLimit) throw failure('tomorrow','too many attempts today',{after:value.day_at+day,hours:Math.ceil((value.day_at+day-at)/hour)});
    if (!fresh && value.used>=actionLimit) throw failure('wait','too many attempts');
    all(`INSERT INTO billing(account,login,window_at,used,day_at,day_used,next_check) VALUES(?,?,?,?,?,?,?) ON CONFLICT(account) DO UPDATE SET
      window_at=excluded.window_at,used=excluded.used,day_at=excluded.day_at,day_used=excluded.day_used,checks=0,next_check=excluded.next_check`,
      value.account,login,fresh?at:value.window_at,fresh?1:value.used+1,today?value.day_at:at,today?value.day_used+1:1,Math.min(value.next_check,at+minute));
    return value.account;
  }

  // The customer at Stripe. One that was deleted there is replaced.
  async function customer(account) {
    let value=row(account);
    if (value.ending!==null) {await finishEnding(account);value=row(account);}
    if (value.customer!==null) {
      const found=await stripe('GET',`customers/${value.customer}`);
      if (found.id!==value.customer) throw Error('unreadable customer');
      if (found.deleted!==true) return {value,isNew:false};
      all(`UPDATE billing SET customer=NULL,generation=generation+1,attempt=attempt+1,status='none',plan=NULL,paid_until=NULL,ends=0,plans='[]',
        checkout=NULL,checkout_plan=NULL WHERE account=? AND customer=?`,account,value.customer);
      value=row(account);
    }
    let made;
    try {
      made=await stripe('POST','customers',{form:{'metadata[account]':account,'metadata[login]':value.login,'metadata[login_version]':String(value.login_version)},key:`cassist-customer-${account}-${value.generation}`});
    } catch (error) {
      if (spent(error)) all('UPDATE billing SET generation=generation+1 WHERE account=? AND generation=? AND customer IS NULL',account,value.generation);
      throw error;
    }
    if (made.object!=='customer' || !id(made.id,'cus')) throw Error('unreadable customer');
    all('UPDATE billing SET customer=? WHERE account=? AND customer IS NULL AND generation=?',made.id,account,value.generation);
    value=row(account);
    if (value.customer!==made.id) throw Error('customer not saved');
    return {value,isNew:true};
  }

  // Stripe's page takes a new card, and that pays every open bill, also of a plan that was
  // cancelled there: tried. So with a second plan nobody is sent there while a bill is open.
  const owesOneOfTwo=value=>{const plans=JSON.parse(value.plans);return plans.length>1 && plans.some(item=>item.owed);};
  async function customerPage(value) {
    if (value.ending!==null) throw failure('unsure','a plan is being ended');
    if (owesOneOfTwo(value)) throw failure('two','two plans and an open bill');
    const made=await stripe('POST','billing_portal/sessions',{form:{customer:value.customer,configuration:portal,return_url:origin+'/billing'}});
    return hosted(made.url,'https://billing.stripe.com');
  }

  async function purchase(account,plan) {
    const {value,isNew}=await customer(account);
    let open=null;
    if (value.checkout!==null) {
      const found=await stripe('GET',`checkout/sessions/${value.checkout}`);
      if (found.id!==value.checkout) throw Error('unreadable purchase');
      if (found.status==='open') open=found;
    }
    // Asked after the purchase, so that one paid a moment ago is seen here. A customer
    // who was made just now cannot have bought anything.
    const current=isNew?value:(await refresh(account))?.value;
    if (!current) throw Error('customer not saved');
    if (existing.has(current.status)) return customerPage(current);
    // Also with the other plan while a payment is unfinished: it is finished there.
    if (open && (value.checkout_plan===plan || current.status==='incomplete')) return hosted(open.url,'https://checkout.stripe.com');
    if (current.status==='incomplete') throw failure('confirming','a payment is still being confirmed');
    // Stripe refuses this if the page was paid in the meantime. Then nothing is sold.
    if (open) await stripe('POST',`checkout/sessions/${open.id}/expire`,{form:{}});
    let made;
    try {
      made=await stripe('POST','checkout/sessions',{form:{mode:'subscription',customer:current.customer,
        'line_items[0][price]':known[plan][0],'line_items[0][quantity]':'1',
        success_url:origin+'/billing',cancel_url:origin+'/billing'},key:`cassist-checkout-${account}-${value.attempt}-${plan}`});
    } catch (error) {
      if (spent(error)) all('UPDATE billing SET attempt=attempt+1 WHERE account=? AND attempt=?',account,value.attempt);
      throw error;
    }
    if (made.object!=='checkout.session' || !id(made.id,'cs') || made.customer!==current.customer) throw Error('unreadable purchase');
    const url=hosted(made.url,'https://checkout.stripe.com');
    const saved=all('UPDATE billing SET attempt=attempt+1,checkout=?,checkout_plan=?,checkout_at=? WHERE account=? AND attempt=? RETURNING 1 AS saved',
      made.id,plan,now(),account,value.attempt);
    if (saved.length!==1 && row(account)?.checkout!==made.id) {
      // Only another copy of this program can get here. One page may stay open.
      await stripe('POST',`checkout/sessions/${made.id}/expire`,{form:{}});
      throw Error('another purchase was started');
    }
    return url;
  }

  // Only a plan of ours without any paid time left. Not one whose payment is on its way.
  const endable=(item,at)=>item.plan!==null && ['past_due','unpaid'].includes(item.status) && !(item.until>at);
  const nameEach=list=>list.map(item=>item.plan).sort().join();
  // Ends all unpaid plans of a customer, because he said so. names: what he was shown.
  // Its calls count like those for an event: our own limit must not break it off halfway.
  async function endUnpaid(account,names) {
    const found=await everyPlan(row(account).customer), dead=found.filter(item=>endable(item,now()));
    // A payment that waits for the bank, or anything that cannot be read, stops it before.
    if (nameEach(dead)!==names || found.some(item=>item.status==='incomplete')) {await refresh(account);throw failure('changed','other plans than he was shown');}
    const bills=new Map();
    for (const {subscription} of dead) bills.set(subscription,await openBills(subscription));
    all('UPDATE billing SET ending=? WHERE account=?',JSON.stringify([...bills.keys()]),account);
    await finishEnding(account,found,bills);
  }
  async function everyPlan(customer) {
    const list=await stripe('GET',`subscriptions?${new URLSearchParams({customer,status:'all',limit:'100','expand[]':'data.latest_invoice'})}`,{event:true}), found=[];
    if (list.object!=='list' || !Array.isArray(list.data) || list.has_more!==false) throw Error('unreadable subscriptions');
    for (const item of list.data) found.push(await worth(item,customer,true));
    return found;
  }
  // The open bills of a subscription. Refuses one that is paid in part or being paid now.
  async function openBills(subscription) {
    const bills=await stripe('GET',`invoices?${new URLSearchParams({subscription,status:'open',limit:'100'})}`,{event:true});
    if (bills.object!=='list' || !Array.isArray(bills.data) || bills.has_more!==false || !bills.data.every(bill=>id(bill?.id,'in'))) throw Error('unreadable invoices');
    for (const bill of bills.data) {
      const query=new URLSearchParams({invoice:bill.id,limit:'100','expand[]':'data.payment.payment_intent'}), list=await stripe('GET',`invoice_payments?${query}`,{event:true});
      if (list.object!=='list' || !Array.isArray(list.data) || list.has_more!==false) throw Error('unreadable payments');
      if (bill.amount_paid!==0 || list.data.some(item=>['processing','requires_capture','succeeded'].includes(item?.payment?.payment_intent?.status))) throw failure('confirming','a payment is on its way');
    }
    return bills.data;
  }
  // Goes on where it broke off, and can be repeated. The bills go first: a new card pays an
  // open one even after its plan was cancelled. Until Stripe has confirmed the end, the row
  // says so and nothing is for sale. Stripe's own event about the void bill or the ended
  // plan brings it here again, so nobody has to come back. plans, bills: if just read.
  async function finishEnding(account,plans=null,bills=new Map()) {
    const {customer,ending}=row(account);
    if (ending===null) return;
    const clear=()=>all('UPDATE billing SET ending=NULL WHERE account=? AND ending=?',account,ending), these=JSON.parse(ending);
    try {
      // A customer who was deleted at Stripe has no plan any more. His list is an error then.
      if (plans===null && (await stripe('GET',`customers/${customer}`,{event:true})).deleted===true) {
        all("UPDATE billing SET ending=NULL,status='none',plan=NULL,paid_until=NULL,ends=0,plans='[]' WHERE account=?",account);
        return;
      }
      plans??=await everyPlan(customer);
      for (const subscription of these) {
        const before=plans.find(item=>item.subscription===subscription);
        // Paid in the last moment, such as on Stripe's page in another tab: then it stays.
        if (!before || before.until>now() || !existing.has(before.status)) continue;
        // Stripe refuses to void a bill that was paid meanwhile, and that stops it here.
        for (const bill of bills.get(subscription)??await openBills(subscription))
          if ((await stripe('POST',`invoices/${bill.id}/void`,{form:{},event:true})).status!=='void') throw Error('bill not void');
        // He can have paid since we read it, and then there was no open bill to stop us. Now
        // none of its old bills can be paid any more, so this reading is the one that counts.
        const last=(await everyPlan(customer)).find(item=>item.subscription===subscription);
        if (!last || last.until>now() || !existing.has(last.status)) continue;
        await stripe('DELETE',`subscriptions/${subscription}`,{event:true});
        if ((await openBills(subscription)).length) throw Error('a new bill');
      }
      const {value}=await refresh(account,true);
      if (JSON.parse(value.plans).some(item=>these.includes(item.id) && !(item.until>now()))) throw Error('not ended');
      clear();
    } catch {throw failure('unsure','the end is not confirmed');}
  }

  // Whether the bank took this payment back.
  async function takenBack(charge,event) {
    if (charge.disputed!==true) return false;
    const list=await stripe('GET',`disputes?${new URLSearchParams({charge:charge.id,limit:'100'})}`,{event});
    if (list.object!=='list' || !Array.isArray(list.data) || list.has_more!==false) throw Error('unreadable disputes');
    return list.data.some(item=>item?.object==='dispute' && moneyTaken.includes(item.status));
  }
  // All that was paid on one invoice. null stands for a payment without a charge.
  async function charges(invoice,customer,event) {
    const query=new URLSearchParams({invoice,limit:'100','expand[]':'data.payment.payment_intent.latest_charge'});
    const list=await stripe('GET',`invoice_payments?${query}`,{event});
    if (list.object!=='list' || !Array.isArray(list.data) || list.has_more!==false || list.data.some(item=>item?.invoice!==invoice)) throw Error('unreadable payments');
    return list.data.filter(item=>item.status==='paid').map(item=>{
      const charge=item.payment?.payment_intent?.latest_charge??null;
      if (charge && (charge.object!=='charge' || !id(charge.id,'ch') && !id(charge.id,'py') || charge.customer!==customer)) throw Error('unreadable charge');
      return charge;
    });
  }
  // Ends the subscription that this invoice was for, if it must: the bank took money
  // back, for any period, or we gave back all of the newest payment and its time still
  // runs. That one is asked for at the last moment, because ending cannot be undone.
  async function endIfMoneyBack(invoice,subscription,customer,event) {
    const paidWith=await charges(invoice,customer,event);
    let end=false;
    for (const charge of paidWith) end||=charge!==null && await takenBack(charge,event);
    if (!end) {
      if (!paidWith.length || !paidWith.every(charge=>charge?.refunded===true)) return false;
      const last=await newestPaid(subscription,customer,event,1);
      if (last?.id!==invoice || now()>=last.periodEnd) return false;
    }
    try {await stripe('DELETE',`subscriptions/${subscription}`,{event});}
    catch (error) {if (error.status!==404) throw error;} // Ended before.
    return true;
  }
  // The daily check looks at the payment itself, in case its event was lost. After a
  // change of plan the newest invoice can be one of nothing.
  async function look({subscription,payment},customer) {
    const last=payment?.amount===0?await newestPaid(subscription,customer,false,1):payment;
    return last?endIfMoneyBack(last.id,subscription,customer,false):false;
  }
  // before: the row when somebody wanted access. Without a clear answer the next try
  // waits, unless an event or a button has set a new time meanwhile.
  async function check(account,before,at) {
    const later=()=>all('UPDATE billing SET checks=?,next_check=? WHERE account=? AND checks=? AND next_check=?',
      before.checks+1,at+(before.checks<quickChecks?minute:hour),account,before.checks,before.next_check);
    try {
      const {value,best}=await refresh(account);
      if (!inTime(value,now())) {if (due(value,now())) later();return;}
      if (!inTime(before,at) || !best) return;
      if (await look(best,value.customer)) await refresh(account);
      else all('UPDATE billing SET looked_at=?,checks=0,next_check=0 WHERE account=?',now(),account);
    } catch (error) {later();throw error;}
  }

  // The same for an event. Winning a dispute does not bring the subscription back.
  async function moneyBack({chargeId}) {
    const event=true, charge=await stripe('GET',`charges/${chargeId}`,{event});
    if (charge.id!==chargeId) throw Error('unreadable charge');
    if (!id(charge.customer,'cus') || !id(charge.payment_intent,'pi') || charge.refunded!==true && charge.disputed!==true) return false;
    const known=one('SELECT account FROM billing WHERE customer=?',charge.customer);
    if (!known) return false;
    const query=new URLSearchParams({'payment[type]':'payment_intent','payment[payment_intent]':charge.payment_intent});
    const payments=await stripe('GET',`invoice_payments?${query}`,{event});
    if (payments.object!=='list' || !Array.isArray(payments.data) || payments.has_more!==false) throw Error('unreadable payments');
    let ended=false;
    for (const payment of payments.data) {
      if (!id(payment?.invoice,'in')) throw Error('unreadable payment');
      const invoice=await stripe('GET',`invoices/${payment.invoice}`,{event});
      if (invoice.object!=='invoice' || invoice.id!==payment.invoice || invoice.customer!==charge.customer) throw Error('unreadable invoice');
      const subscription=invoice.parent?.subscription_details?.subscription;
      if (id(subscription,'sub') && await endIfMoneyBack(invoice.id,subscription,charge.customer,event)) ended=true;
    }
    return ended && await refresh(known.account,event)!==null;
  }

  return Object.freeze({
    // The account that this login leads to, or null. All that belongs to a customer, such as
    // his engines, is kept under the account and never under a login.
    account:login=>rowOf(login)?.account??null,
    // Whether remote control is paid for now. Reads one row, and asks Stripe only if
    // due() says so. Without an answer, paid time that is known goes on and nothing
    // else is given. Local use never asks.
    async access(account) {
      const value=accountId(account)?row(account):null, at=now();
      if (!value) return false;
      if (!due(value,at)) return paid(value,at);
      let running=checking.get(account);
      // More than an hour ahead means that the clock was set back.
      if (!running && (value.next_check<=at || value.next_check>at+hour)) {
        running=check(account,value,at).catch(()=>{}).finally(()=>checking.delete(account));
        checking.set(account,running);
      }
      if (paid(value,at)) {
        let limit;
        await Promise.race([running,new Promise(resolve=>{limit=setTimeout(resolve,paidWait);})]);
        clearTimeout(limit);
      } else await running;
      return paid(row(account),now());
    },
    // What the billing page shows. No Stripe identifiers. twice: 'renew' if two plans will
    // both be charged again, 'owed' if there are two and a bill is open. other: until when a
    // second plan runs that does not renew. end: the unpaid plans that he can end here.
    view(login) {
      const value=rowOf(login);
      if (!value) return Object.freeze({state:'none'});
      if (value.ending!==null) return Object.freeze({state:'unsure'});
      const plans=JSON.parse(value.plans), going=plans.filter(item=>!item.ends), at=now();
      const dead=plans.filter(item=>endable(item,at));
      const more={...(owesOneOfTwo(value)?{twice:'owed'}:going.length>1?{twice:'renew'}:{}),...(dead.length?{end:nameEach(dead)}:{})};
      // renewing: the paid time is over and the next payment is on its way. failed: a
      // payment was declined; what was paid before still counts until the end.
      if (paid(value,at)) {
        // The longest paid one gives access. If only another one renews, that one is shown.
        const shown=plans.length>1 && going.length===1 && going[0].until>at && value.ends && !more.twice?{...value,plan:going[0].plan,paid_until:going[0].until,ends:0}:value;
        const second=plans.length>1 && !more.twice?plans.filter(item=>item.ends && (item.until!==shown.paid_until || item.plan!==shown.plan)).map(item=>item.until):[];
        return Object.freeze({state:!inTime(shown,at)?'renewing':shown.ends?'ending':'active',plan:shown.plan,until:shown.paid_until,
          ...(value.status==='active'?{}:{failed:true}),...more,...(second.length?{other:Math.max(...second)}:{})});
      }
      if (existing.has(value.status)) return Object.freeze({state:value.status==='active'?'confirming':'unpaid',...more});
      // started: the customer went to the payment page. He may have paid or left; buying
      // again is safe, because buy looks at Stripe first.
      return Object.freeze({state:value.status==='incomplete'?'confirming':value.checkout!==null?'started':'none'});
    },
    // For the button "Refresh plan status".
    async refresh(login) {
      if (!loginId(login)) throw TypeError('invalid login');
      if (rowOf(login)) {
        const account=admit(login);
        if (row(account).ending===null) await refresh(account);
        else await serial(account,()=>finishEnding(account));
      }
      return this.view(login);
    },
    // Returns the address to send the customer to. A purchase that is still open is
    // used again, and an existing subscription leads to Stripe's customer page.
    async buy(login,plan) {
      if (!loginId(login) || !plans.includes(plan)) throw TypeError('invalid purchase');
      const account=admit(login);
      return serial(account,()=>purchase(account,plan));
    },
    async manage(login) {
      const value=rowOf(login);
      if (!value?.customer) throw TypeError('no customer');
      admit(login);
      return customerPage(value);
    },
    // names: the unpaid plans that he was shown and wants to end, as view().end says them.
    async end(login,names) {
      const value=rowOf(login);
      if (!value?.customer || typeof names!=='string' || !/^(month|year)(,(month|year))*$/.test(names)) throw TypeError('nothing to end');
      admit(login);
      await serial(value.account,()=>endUnpaid(value.account,names));
      return this.view(login);
    },
    // hint comes from the verified event. It only says whom to ask Stripe about.
    // A thrown error must become a 5xx, so that Stripe sends the event again.
    async event(hint) {
      if (hint?.mode!==mode) return false;
      if (hint.chargeId!==undefined) return moneyBack(hint);
      if (!id(hint.customerId,'cus')) return false;
      const value=one('SELECT account,ending FROM billing WHERE customer=?',hint.customerId);
      if (value===null) return false;
      const done=await refresh(value.account,true)!==null;
      if (value.ending!==null) await serial(value.account,()=>finishEnding(value.account));
      return done;
    },
  });
}

const maxBody=128*1024;
export async function body(request,most=maxBody) {
  if (!request.body || Number(request.headers.get('content-length')??0)>most) return null;
  const reader=request.body.getReader(), parts=[];
  let size=0;
  for (;;) {
    const {done,value}=await reader.read();
    if (done) break;
    size+=value.byteLength;
    if (size>most) {void reader.cancel().catch(()=>{});return null;}
    parts.push(value);
  }
  const bytes=new Uint8Array(size);
  let at=0;
  for (const part of parts) {bytes.set(part,at);at+=part.byteLength;}
  return bytes;
}

// The one address that Stripe calls. 200: done, or genuine but not about a
// subscription. 400: not genuine, or a wrong set-up. 503: send it again.
export function createStripeWebhook(verify,billing) {
  const answer=status=>new Response(null,{status,headers:{'cache-control':'no-store'}});
  return async request=>{
    if (request.method!=='POST') return answer(405);
    try {
      const raw=await body(request), header=request.headers.get('stripe-signature');
      const hint=raw && header?await verify(raw,header):null;
      if (!hint) return answer(400);
      if (!hint.ignored) await billing.event(hint);
      return answer(200);
    } catch {return answer(503);}
  };
}
