// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {createBillingHttp,pageMark} from './billing-http.mjs';
import {billingSchema,createBilling} from './billing.mjs';
import {bindLocalPortalSessions,loginOf,provisionLocalPortalSessions} from './portal-session.mjs';
import {replaySchema} from './login-replay.mjs';

const start=1_800_000_000_000, origin='https://portal.invalid', identity='https://identity.invalid';
const id=n=>Buffer.alloc(32,n).toString('base64url');
const scope={localQualification:true,epoch:'fixture',environment:'test',group:'portal-group',issuer:identity,clientId:'portal',
  redirect:origin+'/_auth/callback',ttlMs:3_600_000,skewMs:2,issueSlots:8};
const json=value=>new Response(JSON.stringify(value));

// Real sessions and real billing in one database; only Stripe is made up, and counted.
function portal(t,{stripeDown=false}={}) {
  const db=new DatabaseSync(':memory:');t.after(()=>db.close());
  let now=start, sessions=0;const calls=[];
  db.function('unixepoch',_mode=>now/1000);db.exec(replaySchema);db.exec(billingSchema);
  assert.ok(provisionLocalPortalSessions(db,scope));
  const clock=()=>now, elapsed=()=>now-start;
  const context=()=>({signal:new AbortController().signal,deadline:now+1000,elapsedDeadline:elapsed()+1000});
  const owner=bindLocalPortalSessions(db,scope,{clock:()=>({epoch:scope.epoch,wall:now,elapsed:elapsed()}),
    prepareCompletion:({marker,subject})=>({claim:async()=>true,verify:async({claim})=>await claim(marker)?{...scope,subject}:null})});
  const fetch=async(url,{method,body})=>{
    const path=url.slice('https://api.stripe.com/v1/'.length), form=new URLSearchParams(body);calls.push([method,path.split('?')[0],form]);
    if (stripeDown) return new Response(null,{status:500});
    if (path==='customers') return json({object:'customer',id:'cus_'+form.get('metadata[account]').replace(/\W/g,'')});
    if (path==='checkout/sessions') return json({object:'checkout.session',id:'cs_1',customer:form.get('customer'),url:'https://checkout.stripe.com/c/1'});
    if (path.startsWith('invoices?')) return json({object:'list',data:[],has_more:false});
    if (path==='billing_portal/sessions') return json({url:'https://billing.stripe.com/p/1'});
    if (path.startsWith('subscriptions?')) return json({object:'list',data:[],has_more:false});
    throw Error('unexpected '+path);
  };
  const billing=createBilling({all:(sql,...values)=>db.prepare(sql).all(...values),fetch,now:clock,mode:'sandbox',secret:'sk_test_fixture',
    prices:{month:'price_month',year:'price_year'},portal:'bpc_1',origin});
  const handle=createBillingHttp({origin,identity:identity+'/oauth/authorize',requestTimeoutMs:1000},{clock,elapsed,login:owner.localLogin,billing});
  return {db,calls,billing,handle,owner,context,move:ms=>{now+=ms;},
    async signIn(subject,browser) {
      const n=++sessions, marker={tag:id(n),expiresAt:now+1000,retireAt:now+2000}, ctx=context(), sessionId=id(100+n);
      db.prepare('INSERT INTO login_replay VALUES (?,?)').run(marker.retireAt,Buffer.from(marker.tag,'base64url'));
      const witness=await owner.bindCompletion(ctx,{marker,subject})(scope.redirect+'?x',browser);
      assert.equal(await owner.issue(witness,{browser,sessionId,expiresAt:now+scope.ttlMs},ctx),true);
      return {browser,sessionId,cookie:`__Host-cassist-browser=${browser}; __Host-cassist-session=${sessionId}`};
    }};
}
const own={origin,'sec-fetch-site':'same-origin','content-type':'application/x-www-form-urlencoded'};
const press=(p,who,action,fields,headers=own)=>p.handle(new Request(`${origin}/billing/${action}`,{method:'POST',
  headers:{...headers,...(who?{cookie:who.cookie}:{})},body:new URLSearchParams(fields).toString()}));
const open=(p,who)=>p.handle(new Request(origin+'/billing',{headers:who?{cookie:who.cookie}:{}}));
const markIn=page=>/name="mark" value="([^"]+)"/.exec(page)[1];
const nameOf=subject=>loginOf({...scope,subject});

test('a page that the old account opened cannot buy, manage or refresh for the new one',async t=>{
  const p=portal(t), browser=id(90), a=await p.signIn('a',browser), oldTab=markIn(await (await open(p,a)).text());
  assert.equal(await p.owner.localLogout(a,p.context()),true);
  const b=await p.signIn('b',browser);
  const rows=()=>p.db.prepare('SELECT * FROM billing').all();
  for (const [action,more] of [['buy',{plan:'year'}],['manage',{}],['refresh',{}]]) {
    const answer=await press(p,b,action,{mark:oldTab,...more});
    assert.equal(answer.status,409,action);assert.equal(answer.headers.get('location'),null);
    const page=await answer.text();assert.match(page,/Nothing was changed or bought/);assert.match(page,/href="\/billing"/);assert.doesNotMatch(page,/<form/);
  }
  assert.deepEqual([p.calls,rows()],[[],[]],'no question to Stripe and nothing stored');
  // The new page of the new account buys, and for the new account.
  const bought=await press(p,b,'buy',{mark:markIn(await (await open(p,b)).text()),plan:'year'});
  assert.deepEqual([bought.status,bought.headers.get('location')],[303,'https://checkout.stripe.com/c/1']);
  assert.deepEqual(rows().map(row=>row.login),[await nameOf('b')]);
  assert.equal(p.calls.find(([,path])=>path==='customers')[2].get('metadata[login]'),await nameOf('b'));
});

test('the page of the same account from an earlier session is refused, too',async t=>{
  const p=portal(t), browser=id(90), first=await p.signIn('a',browser), mark=markIn(await (await open(p,first)).text());
  await p.owner.localLogout(first,p.context());const second=await p.signIn('a',browser);
  assert.equal((await press(p,second,'buy',{mark,plan:'year'})).status,409);assert.equal(p.calls.length,0);
});

test('an ended session that is still stored for this browser gives its login to nobody',async t=>{
  for (let i=0;i<6;i++) {
    // The rows are sorted by a digest, so other numbers put them in another order. Over by
    // one millisecond only: the next sign-in cannot know yet that it may delete the row.
    const p=portal(t), browser=id(90);for (let j=0;j<i;j++) await p.signIn('x',id(j+1));
    await p.signIn('old',browser);p.move(scope.ttlMs+1);
    const b=await p.signIn('b',browser);
    assert.equal((await p.owner.localLogin(b,p.context())).login,await nameOf('b'));
    assert.equal(p.db.prepare('SELECT count(*) AS n FROM portal_session WHERE subject=?').get('old').n,1);
  }
});

test('ending a plan: a question first, then the button of the same session, for the plans that he saw',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90)), asked=[], billing={...p.billing,view:()=>({state:'unpaid',end:'month'}),async end(...value) {asked.push(value);}};
  const handle=createBillingHttp({origin,identity,requestTimeoutMs:1000},{clock:()=>start,elapsed:()=>0,login:p.owner.localLogin,billing}), q={...p,handle};
  const ask=await handle(new Request(origin+'/billing/end',{headers:{cookie:a.cookie}})), page=await ask.text();
  assert.equal(ask.status,200);assert.match(page,/End this plan\?/);
  assert.match(page,/If this plan has an open bill, we check and void that bill before the plan can end\./);
  assert.deepEqual([asked,p.calls,p.db.prepare('SELECT count(*) AS n FROM billing').get().n],[[],[],0],
    'reviewing neither ends a plan nor contacts Stripe nor creates a billing row');
  assert.equal((await press(q,a,'end',{mark:id(3),plans:'month'})).status,409);assert.equal((await press(q,a,'end',{mark:markIn(page)})).status,400);assert.deepEqual(asked,[]);
  assert.equal((await press(q,a,'end',{mark:markIn(page),plans:'month'})).headers.get('location'),origin+'/billing');assert.deepEqual(asked,[[await nameOf('a'),'month']]);
  assert.equal((await handle(new Request(origin+'/billing/end'))).headers.get('location'),origin+'/','a stranger');
  assert.equal((await p.handle(new Request(origin+'/billing/end',{headers:{cookie:a.cookie}}))).headers.get('location'),origin+'/billing','nothing to end');
});

test('whoever is not signed in is sent to the start and reaches neither Stripe nor a row',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90));
  const strangers={none:null,browser:{cookie:`__Host-cassist-browser=${a.browser}`},session:{cookie:`__Host-cassist-session=${a.sessionId}`},
    other:{cookie:a.cookie.replace(a.browser,id(91))},broken:{cookie:a.cookie+'x'},twice:{cookie:`${a.cookie}; __Host-cassist-session=${id(7)}`}};
  const refused=async (name,by=a)=>{for (const answer of [await open(p,strangers[name]),await press(p,strangers[name],'buy',{mark:await pageMark(by.sessionId),plan:'year'})])
    assert.deepEqual([answer.status,answer.headers.get('location'),await answer.text()],[303,origin+'/',''],name);};
  for (const name of Object.keys(strangers)) await refused(name);
  strangers.over=a;p.move(scope.ttlMs+10);await refused('over');
  const again=await p.signIn('a',id(92));strangers.out=again;await p.owner.localLogout(again,p.context());await refused('out',again);
  assert.equal(p.calls.length,0);assert.equal(p.db.prepare('SELECT count(*) AS n FROM billing').get().n,0);
});

test('a form must be exactly ours: from our own page, with these fields once and nothing else',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90)), mark=await pageMark(a.sessionId), good=`mark=${mark}&plan=year`;
  const send=(body,headers=own)=>p.handle(new Request(origin+'/billing/buy',{method:'POST',headers:{...headers,cookie:a.cookie},body}));
  for (const body of ['','plan=year',`mark=${mark}`,good+'&plan=month',good+'&mark='+mark,good+'&x=1',good+'&__proto__=1',`mark=${mark}&x=year`,`mark=${mark}&plan=${'x'.repeat(600)}`])
    assert.equal((await send(body)).status,400,body.slice(0,30));
  assert.equal((await send(good,{...own,'content-type':'text/plain'})).status,400);
  assert.equal((await send(`mark=${id(3)}&plan=year`)).status,409);
  for (const headers of [{...own,origin:'https://other.invalid'},{...own,'sec-fetch-site':'cross-site'},{...own,origin:'null'}])
    assert.equal((await send(good,headers)).headers.get('location'),origin+'/billing');
  const {'sec-fetch-site':_,...old}=own;assert.equal((await send(good,old)).status,403);
  assert.equal(p.calls.length,0);
  assert.equal((await send(`mark=${mark}&plan=week`)).status,503);assert.equal(p.calls.length,0,'no such plan');
  assert.equal((await send(good)).status,303);assert.ok(p.calls.length>0,'the right form works');
});

test('only these addresses and methods exist',async t=>{
  const p=portal(t), status=async(path,method)=>(await p.handle(new Request(path,{method}))).status;
  assert.deepEqual(await Promise.all([['/billing','POST'],['/billing/buy','GET'],['/billing/buy?x','POST'],['/billing?x','GET'],['/billing/','GET'],['/constructor','GET'],['/billing/constructor','POST']]
    .map(([path,method])=>status(origin+path,method))),[405,405,404,404,404,404,404]);
  assert.equal(await status('https://other.invalid/billing/buy','POST'),404);assert.equal(await status('constructor:','POST'),404);
});

test('the page is private, holds no session and says in our words when Stripe does not answer',async t=>{
  const p=portal(t,{stripeDown:true}), a=await p.signIn('a',id(90)), answer=await open(p,a), page=await answer.text();
  assert.equal(answer.status,200);assert.equal(answer.headers.get('cache-control'),'no-store');
  assert.match(answer.headers.get('content-security-policy'),/form-action 'self' https:\/\/identity\.invalid https:\/\/checkout/);
  assert.equal(markIn(page),createHash('sha256').update('cassist:page:v1:'+a.sessionId).digest('base64url'),'one way');
  assert.ok(!page.includes(a.sessionId) && !page.includes(a.browser) && !page.includes(await nameOf('a')));
  assert.equal(p.calls.length,0,'looking at the page asks nobody');
  const failed=await press(p,a,'buy',{mark:markIn(page),plan:'month'}), text=await failed.text();
  assert.equal(failed.status,503);assert.match(text,/Plan status unknown .*please do not pay again/s);assert.doesNotMatch(text,/\/billing\/buy|name="plan"/);
  assert.equal(markIn(text),markIn(page),'refresh carries the session mark');
  assert.match(text,/action="\/billing\/refresh".*class="primary">.*Refresh plan status/s);
  assert.match(await (await press(p,a,'manage',{mark:markIn(page)})).text(),/class="primary">.*Refresh plan status/);
  for (let i=0;i<19;i++) await press(p,a,'buy',{mark:markIn(page),plan:'month'});
  assert.equal((await press(p,a,'buy',{mark:markIn(page),plan:'month'})).status,429);
});

test('a form that never ends is given up, and a look-up that comes too late buys nothing',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90)), mark=await pageMark(a.sessionId);
  const bought=[], billing={...p.billing,buy:async who=>{bought.push(who);return origin;}};
  const make=account=>createBillingHttp({origin,identity,requestTimeoutMs:20},{clock:()=>start,elapsed:()=>0,login:account,billing});
  const send=(handle,body)=>handle(new Request(origin+'/billing/buy',{method:'POST',headers:{...own,cookie:a.cookie},body,duplex:'half'}));
  assert.equal((await send(make(()=>assert.fail('looked up')),new ReadableStream({}))).headers.get('location'),origin+'/');
  let release;const late=send(make(()=>new Promise(resolve=>{release=resolve;})),`mark=${mark}&plan=year`);
  assert.equal((await late).headers.get('location'),origin+'/');release({login:id(5)});await new Promise(setImmediate);
  assert.deepEqual(bought,[]);
});

test('a customer who leaves before the purchase begins has bought nothing',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90)), mark=await pageMark(a.sessionId), control=new AbortController();
  const handle=createBillingHttp({origin,identity,requestTimeoutMs:1000},{clock:()=>start,elapsed:()=>0,
    login:async(...asked)=>{const found=await p.owner.localLogin(...asked);control.abort();return found;},billing:p.billing});
  await handle(new Request(origin+'/billing/buy',{method:'POST',headers:{...own,cookie:a.cookie},body:`mark=${mark}&plan=year`,signal:control.signal}));
  await new Promise(setImmediate);assert.equal(p.calls.length,0);
});

test('without the database the customer gets a page that offers no plan',async t=>{
  const p=portal(t), a=await p.signIn('a',id(90)), mark=await pageMark(a.sessionId);p.db.exec('DROP TABLE billing');
  for (const answer of [await open(p,a),await press(p,a,'buy',{mark,plan:'year'})]) {
    const page=await answer.text();assert.equal(answer.status,503);assert.match(page,/We cannot show your plan/);assert.doesNotMatch(page,/<form|US\$/);
  }
  assert.equal(p.calls.length,0);
});

test('a login has one lasting name, different for each customer, group and environment',async()=>{
  // Stored at Stripe. If this value changes, every customer loses the plan.
  assert.equal(await nameOf('synthetic'),'X0-OJYWdp1rAHxULcnVuslekB-FGzq4Fr1OZfqyx3Fo');
  for (const part of ['environment','group','issuer','subject']) for (const value of [undefined,null,'',7])
    await assert.rejects(loginOf({...scope,subject:'a',[part]:value}),TypeError);
  const names=await Promise.all([{},{subject:'b'},{group:'x'},{environment:'x'},{issuer:'https://x.invalid'}].map(more=>loginOf({...scope,subject:'a',...more})));
  assert.equal(new Set(names).size,5);assert.equal(await loginOf({...scope,subject:'a',clientId:'android'}),names[0],'the app and the website are one customer');
});
