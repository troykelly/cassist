// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import {billingPage,brokenPage,endPage,changedPage,deniedPage,oldBrowserPage,pageHeaders} from './pages.mjs';

const mark='M'.repeat(43);
const until=Date.UTC(2027,11,18,23,30);
const states={
  none:{state:'none'},started:{state:'started'},confirming:{state:'confirming'},unpaid:{state:'unpaid'},
  month:{state:'active',plan:'month',until},year:{state:'active',plan:'year',until},ending:{state:'ending',plan:'year',until},renewing:{state:'renewing',plan:'month',until},
  failed:{state:'active',plan:'year',until,failed:true},failedRenewal:{state:'renewing',plan:'month',until,failed:true},twice:{state:'active',plan:'month',until,twice:'renew'},owed:{state:'unpaid',twice:'owed',end:'month,year'},owedBeside:{state:'active',plan:'year',until,twice:'owed',end:'month'},
  stuck:{state:'unpaid',twice:'owed'},lastChance:{state:'renewing',plan:'month',until,failed:true,end:'month'},unsure:{state:'unsure'},endable:{state:'unpaid',end:'month'},other:{state:'active',plan:'month',until,other:Date.UTC(2028,0,2)},
};
const all=()=>[...Object.values(states).map(view=>billingPage(view,mark)),billingPage(states.none,mark,{code:'wait'}),deniedPage(),changedPage(),brokenPage(),endPage('month',mark),endPage('month,year',mark),oldBrowserPage(true),oldBrowserPage(false)];
const text=page=>page.replace(/<[^>]+>/g,' ').replace(/&#(\d+);/g,(_,n)=>String.fromCharCode(n)).replace(/\s+/g,' ');
const forms=page=>[...page.matchAll(/<form[^>]*action="([^"]+)"/g)].map(match=>match[1]).filter(action=>action!=='/_auth/logout');

test('every page is whole, has one heading and carries nothing that could run or load from elsewhere',()=>{
  for (const page of all()) {
    assert.ok(page.startsWith('<!doctype html>\n<html lang="en">'));
    assert.equal(page.match(/<h1>/g).length,1);assert.equal(page.match(/<main /g).length,1);assert.match(page,/<title>[^<]+ · Cassist<\/title>/);
    assert.doesNotMatch(page,/<script|<style| style=| on[a-z]+=|javascript:|undefined|\[object|NaN|Invalid/i);
    assert.deepEqual([...page.matchAll(/(?:src|href)="([^"]+)"/g)].map(match=>match[1]).filter(address=>!/^(\/|#main$)/.test(address) || address.startsWith('//')),[]);
    for (const form of page.match(/<form[^>]*>/g)??[]) assert.match(form,/method="post" action="\/(billing\/(buy|manage|refresh|end)|_auth\/logout)"/);
    // Every label of a section leads to something that exists, once.
    const ids=[...page.matchAll(/ id="([^"]+)"/g)].map(match=>match[1]);
    for (const [,name] of page.matchAll(/aria-labelledby="([^"]+)"/g)) assert.ok(ids.includes(name),name);
    assert.equal(new Set(ids).size,ids.length,ids.join());
    assert.ok(Buffer.byteLength(page)<5000,`${Buffer.byteLength(page)} bytes`);
  }
});

test('skipping to content marks the section without another tab stop',async()=>{
  for (const page of all()) {
    assert.match(page,/<body><a class="skip" href="#main">Skip to content<\/a>/);
    assert.match(page,/<main id="main" tabindex="-1"[^>]*><p class="section">/);
  }
  const css=await readFile(new URL('static/portal.css',import.meta.url),'utf8');
  assert.match(css,/main:focus-visible>\.section\{outline:2px solid /);
});

test('each state says what is true and offers the right button',()=>{
  const expect=(name,words,buttons)=>{const page=billingPage(states[name],mark);for (const word of words) assert.ok(text(page).includes(word),`${name}: ${word}`);assert.deepEqual(forms(page),buttons,name);};
  expect('none',['US$40 per year','US$4 per month','Local use is free'],['/billing/buy']);
  expect('started',['We have not seen a payment yet','you do not pay twice'],['/billing/refresh','/billing/buy']);
  expect('confirming',['Please do not pay again','stays off until'],['/billing/refresh']);
  expect('unpaid',['Payment didn’t go through','Remote access off'],['/billing/manage','/billing/refresh']);
  expect('month',['Active · paid monthly','US$4 per month','Next renewal 18 December 2027'],['/billing/manage']);
  expect('year',['Active · paid annually','US$40 per year'],['/billing/manage']);
  expect('ending',['Active · will not renew','Access stays on until 18 December 2027','was cancelled'],['/billing/manage']);
  expect('renewing',['renewing now','There is nothing to do'],['/billing/manage']);
  expect('twice',['More than one plan renews','In Stripe, cancel each plan you do not want'],['/billing/manage']);
});

test('explain the remote plan and its limits before choosing or paying',()=>{
  for (const view of [states.none,states.started]) {
    const page=billingPage(view,mark,null,'month');
    const before=page.split('action="/billing/buy"')[0];
    assert.match(text(before),/control speakers, sources, mixes and sessions from away.*Local use is free without an account. No remote listening/);
    assert.match(before,/role="img" aria-label="From away, commands reach the Cassist engine at home. Sound goes from the home engine to your speakers, not to your remote device."/);
    assert.match(page,/<legend>Choose your plan<\/legend>/);
    assert.ok(page.indexOf("Cancel anytime")<page.indexOf("Continue to Stripe"));
    assert.match(page,/name="plan" value="month" checked/);
    assert.doesNotMatch(page,/name="plan" value="year" checked/);
    assert.match(text(page),/Remote access starts after Cassist confirms your plan/);
  }
});

test('only show the off heading when paid time and the renewal grace period have ended',()=>{
  for (const [name,view] of Object.entries(states)) {
    const page=billingPage(view,mark);
    assert.equal(page.includes('Remote access off'),['unpaid','endable'].includes(name),name);
    if (view.state==='unpaid' && !view.twice) {
      assert.match(text(page),/Remote access off .*Remote access comes back as soon as it is paid.*Update payment in Stripe/);
    }
  }
});

test('one button stands out on each page, and it is the right one',()=>{
  const main=page=>[...page.matchAll(/class="(?:button )?primary"[^>]*>.*?<span>([^<]+)/g)].map(match=>match[1]);
  const expected={none:'Continue to Stripe',started:'Refresh plan status',confirming:'Refresh plan status',unpaid:'Update payment in Stripe',month:'Manage or cancel in Stripe',
    year:'Manage or cancel in Stripe',ending:'Keep my plan in Stripe',renewing:'Manage or cancel in Stripe',failed:'Manage or cancel in Stripe',failedRenewal:'Update payment in Stripe',twice:'Review plans in Stripe',owed:'End both plans',owedBeside:'End the unpaid plan',stuck:undefined,unsure:'Look again',endable:'Update payment in Stripe',lastChance:'Update payment in Stripe',other:'Manage or cancel in Stripe'};
  for (const [name,view] of Object.entries(states)) assert.deepEqual(main(billingPage(view,mark)),expected[name]?[expected[name]]:[],name);
  // After a failed look-up nobody knows whether something was paid. Buying does not stand
  // out then, and "Try again" never stands on it.
  const failed=(state,...plan)=>billingPage({state},mark,{code:'unavailable'},...plan);
  assert.deepEqual([failed('none'),failed('started'),failed('started','year'),failed('none','year')].map(main),
    Array(4).fill(['Refresh plan status']));
  for (const page of all().filter(page=>page.includes('/billing/buy'))) assert.doesNotMatch(page,/Try again</);
  assert.deepEqual([changedPage(),brokenPage(),deniedPage()].map(main),[['Open the billing page'],['Try again'],['Back to the start']]);
});

test('an uncertain result replaces stale billing choices with one marked status check',()=>{
  assert.match(text(billingPage(states.unsure,mark,{code:'unsure'})),/please do not pay or change your card/);
  const unavailable=/Stripe unavailable .*your payment may have gone through: please do not pay again/;
  const notices={
    confirming:/Confirming payment .*Your payment is still being confirmed\. Please do not pay again/,
    two:/Two plans need attention .*at least one is not paid/,
    unavailable,
    changed:/Plans changed .*nothing was ended/,
    unsure:/Cancellation not confirmed .*please do not pay or change your card/,
    unknown:/Plan status unknown .*your payment may have gone through: please do not pay again/,
  };
  for (const [code,notice] of Object.entries(notices)) {
    assert.match(text(billingPage(states.none,mark,{code})),notice,code);
    for (const [state,view] of Object.entries(states)) for (const chosen of [null,'month','year']) {
      const page=billingPage(view,mark,{code},chosen);
      const label=`${state}/${code}/${chosen??'no plan'}`;
      assert.deepEqual(forms(page),['/billing/refresh'],label);
      assert.equal(page.split('role="alert"').length,2,label);
      assert.equal(page.split('<h1>').length,2,label);
      assert.match(page,/class="primary">.*Refresh plan status/,label);
      assert.doesNotMatch(page,/US\$|Choose your plan|Continue to Stripe|not seen a payment|\/billing\/end|name="plan"|No new purchase/,label);
    }
  }
});

test('plan overlap: review renewals in Stripe; with an open bill end unpaid plans here',()=>{
  const see=name=>{const page=billingPage(states[name],mark);return {page:text(page),forms:forms(page),ends:page.split('href="/billing/end"').length-1};};
  let x=see('twice');assert.deepEqual([x.forms,x.ends],[['/billing/manage'],0]);
  assert.match(x.page,/cancel each plan you do not want.*Nothing is paid back\. Remote access stays on as long as one plan is paid\./);
  assert.doesNotMatch(x.page,/\b(?:two|both)\b/i);
  for (const name of ['owed','owedBeside','stuck']) {x=see(name);assert.deepEqual([x.forms,x.ends],[[],name==='stuck'?0:1],name);assert.doesNotMatch(x.page,/Stripe|US\$|payment method/,name);}
  assert.match(see('owed').page,/Two unpaid plans Remote access is off\. Review both unpaid plans.*cannot be undone\. End both plans/);
  assert.match(see('owedBeside').page,/Plans need attention Remote access stays on until 18 December 2027.*End the unpaid plan/);
  assert.match(see('stuck').page,/Plans need attention Remote access is off/);
  assert.equal(see('endable').ends,1);assert.deepEqual(see('endable').forms,['/billing/manage','/billing/refresh']);
  assert.match(see('other').page,/a plan that was cancelled\. It runs until 2 January 2028 and does not renew/);assert.doesNotMatch(see('other').page,/two plans/);
  x=see('unsure');assert.deepEqual([x.forms,x.ends],[['/billing/refresh'],0]);assert.match(x.page,/not certain yet/);assert.doesNotMatch(x.page,/US\$|has ended|charged/);
});

test('before a plan ends he reads which one, what it costs and that it is final, and the way back stands out',()=>{
  const page=endPage('month,year',mark), words=text(page);
  for (const word of ['End these plans?','Monthly, US$4 per month','Annual, US$40 per year','cannot be undone']) assert.ok(words.includes(word),word);
  assert.deepEqual(forms(page),['/billing/end']);assert.match(page,/name="plans" value="month,year"/);assert.match(page,/class="button primary" href="\/billing"/);assert.match(page,/<button class="outline">/);
});

test('the cancellation review does not assume an open bill exists',()=>{
  const single=text(endPage('month',mark)), multiple=text(endPage('month,year',mark));
  assert.match(single,/If this plan has an open bill, we check and void that bill before the plan can end\. A new card will not be charged for the ended plan\./);
  assert.match(multiple,/If any named plan has an open bill, we check it and void it before the plan can end\. A new card will not be charged for the ended plans\./);
});

test('no page names an address or a person who helps: nobody reads that mail yet',async()=>{
  for (const page of all()) assert.doesNotMatch(page,/support|mailto:|@|write to us|contact us/i);
  for (const code of ['wait','tomorrow','confirming','unavailable','two','changed','unsure']) assert.doesNotMatch(text(billingPage(states.none,mark,{code,after:until})),/support|@|write to/i);
});

test('what a new card does is said as it was followed in the sandbox: not at once',()=>{
  for (const name of ['unpaid','failedRenewal','endable']) {const page=text(billingPage(states[name],mark));assert.match(page,/Stripe then tries the payment again; that can take up to a few days\. Remote access comes back as soon as it is paid/,name);}
  assert.match(text(billingPage(states.failed,mark)),/A change of your plan was not paid .*A new card pays for that change/);
  for (const page of all()) assert.doesNotMatch(text(page),/switch it on again|to keep it after that/);
  assert.match(text(billingPage(states.unsure,mark)),/please do not pay or change your card/);assert.match(text(billingPage(states.twice,mark)),/Nothing is paid back/);
  for (const code of ['wait','tomorrow']) for (const state of ['none','started']) for (const chosen of [null,'year']) assert.doesNotMatch(billingPage({state},mark,{code,after:until,hours:3},chosen),/class="primary"/);
});

test('no text about a problem says that nothing was paid: that can be untrue',()=>{
  for (const code of ['wait','tomorrow','confirming','unavailable']) for (const state of ['none','started']) for (const chosen of [null,'year']) {
    const page=text(billingPage({state},mark,{code,after:until},chosen));
    assert.doesNotMatch(page,/nothing was (bought|charged|paid|changed)/i);assert.match(page,/do not pay again/i);
    assert.equal(page.includes('No new purchase was made'),chosen!==null && ['wait','tomorrow'].includes(code));
  }
});

test('text from elsewhere is shown as text',()=>{
  assert.ok(billingPage(states.none,`"'><b>&`).includes('name="mark" value="&#34;&#39;&#62;&#60;b&#62;&#38;"'));
});

test('every form carries the mark of its session, except signing out, which must never be refused',()=>{
  for (const page of all()) for (const [form,action] of page.matchAll(/<form[^>]*action="([^"]+)"[^]*?<\/form>/g))
    assert.equal(form.split(`<input type="hidden" name="mark" value="${mark}">`).length-1,action==='/_auth/logout'?0:1,action);
});

test('after a declined payment the page names the paid time and not the plan that is not paid',()=>{
  const page=text(billingPage(states.failed,mark));assert.deepEqual(forms(billingPage(states.failed,mark)),['/billing/manage','/billing/refresh']);
  assert.match(page,/Remote access stays on until 18 December 2027 , the end of the time you have paid for/);
  assert.doesNotMatch(page,/US\$|annual|per year|Next renewal/i);
  const renewal=text(billingPage(states.failedRenewal,mark));
  assert.match(renewal,/switched off within two hours/);assert.doesNotMatch(renewal,/US\$|2027/);
});

test('a problem is said in our words, before everything else, and never with a detail of Stripe',()=>{
  const page=billingPage(states.none,mark,Object.assign(Error('cus_private <b>detail</b>'),{code:'wait'}),'month');
  assert.ok(page.includes('</h1><div role="alert">'));assert.match(text(page),/Please wait ten minutes/);assert.doesNotMatch(page,/private|<b>detail/);
  assert.match(page,/value="month" checked/);assert.doesNotMatch(page,/value="year" checked/);
  assert.match(text(billingPage(states.none,mark,Error('x'))),/Plan status unknown .*please do not pay again/);
  assert.match(billingPage(states.none,mark,null,'"><script>'),/value="year" checked/);
});

test('pages for strangers do not tell whether somebody is signed in or whether a thing exists',()=>{
  for (const page of [changedPage(),brokenPage(),oldBrowserPage(true),oldBrowserPage(false)]) assert.doesNotMatch(page,/logout|<nav/);
  assert.doesNotMatch(deniedPage(),/<nav/);
  assert.equal(deniedPage(),deniedPage());assert.match(text(deniedPage()),/It may have moved, or your account may not have access/);
  assert.match(text(oldBrowserPage(true)),/clear the data \(cookies\) of this site/);
});

test('the headers allow our style sheet, our buttons and the two services, and keep the button usable',async()=>{
  const headers=pageHeaders('https://identity.invalid/authorize');
  assert.equal(headers['content-security-policy'],"default-src 'none'; style-src 'self'; form-action 'self' https://identity.invalid https://checkout.stripe.com https://billing.stripe.com; base-uri 'none'; frame-ancestors 'none'");
  assert.deepEqual([headers['referrer-policy'],headers['cache-control'],headers['x-content-type-options']],['same-origin','no-store','nosniff']);
  assert.match(pageHeaders()['content-security-policy'],/form-action 'none'; base-uri 'none'/);
  assert.throws(()=>pageHeaders('x'));
  const css=await readFile(new URL('static/portal.css',import.meta.url),'utf8');
  assert.doesNotMatch(css,/@import|url\(|expression/i);assert.ok(css.length<6000,`${css.length}`);
});

test('limits retain the interval but never highlight another purchase',()=>{
  for (const code of ['wait','tomorrow']) for (const chosen of ['month','year']) {
    const page=billingPage(states.started,mark,{code,after:until,hours:3},chosen);
    assert.deepEqual(forms(page),['/billing/refresh','/billing/buy']);
    assert.ok(page.includes(`value="${chosen}" checked`));
    assert.equal(page.split(' checked').length,2);
    assert.match(page,/<button class="outline"><span>Continue to Stripe/);
    assert.doesNotMatch(page,/autofocus|class="primary"/);
    const limited=billingPage(states.month,mark,{code,after:until,hours:3});
    assert.deepEqual(forms(limited),['/billing/manage']);
    assert.doesNotMatch(limited,/No new purchase/);
  }
});

test('the safe exit comes before and outside the irreversible form',()=>{
  for (const names of ['month','month,year']) {
    const page=endPage(names,mark);
    assert.match(page,/href="\/billing"><span>Go back<\/span><\/a>\s*<form method="post" action="\/billing\/end"/);
    assert.doesNotMatch(page,/autofocus/);
  }
});
