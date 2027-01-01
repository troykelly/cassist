// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// The portal's pages: plain HTML, made here, without any script. Every button is a form
// or a link. The one style sheet is a static file, which needs no Worker.
import {billingMessage} from './billing.mjs';

const escape=text=>String(text).replace(/[&<>"']/g,char=>`&#${char.charCodeAt(0)};`);
// Markup that is made here. Anything else in a template is escaped.
class Markup {constructor(text) {this.text=text;}}
const html=(parts,...values)=>new Markup(parts.reduce((out,part,i)=>{
  const value=values[i-1];
  return out+[value].flat().map(item=>item instanceof Markup?item.text:item===null || item===undefined || item===false?'':escape(item)).join('')+part;
}));

const plans=Object.freeze({
  year:Object.freeze({name:'Annual',price:'US$40',per:'per year',paid:'paid annually'}),
  month:Object.freeze({name:'Monthly',price:'US$4',per:'per month',paid:'paid monthly'}),
});
const day=new Intl.DateTimeFormat('en-GB',{day:'numeric',month:'long',year:'numeric',timeZone:'UTC'});
const date=time=>html`<time datetime="${new Date(time).toISOString()}">${day.format(time)}</time>`;

const field=mark=>html`<input type="hidden" name="mark" value="${mark}">`;
const submit=(label,kind)=>html`<button class="${kind}"><span>${label}</span></button>`;
const post=(action,label,mark,kind='primary')=>html`<form method="post" action="${action}">${mark?field(mark):''}${submit(label,kind)}</form>`;
const link=(href,label,kind='primary')=>html`<a class="button ${kind}" href="${href}"><span>${label}</span></a>`;
const refresh=(mark,kind,label='Refresh plan status')=>post('/billing/refresh',label,mark,kind);
const manage=(mark,label='Manage or cancel in Stripe')=>post('/billing/manage',label,mark);
const endLink=(count,kind)=>count?link('/billing/end',count>2?`Review ${count} unpaid plans`:count===2?'End both plans':'End the unpaid plan',kind):'';
const local=html`<p class="local">Local use is free without an account.</p>`;

function page({title,body,signedIn=true,section='Customer portal',notice='',sheet=false,tone='bad'}) {
  const menu=signedIn?html`<nav aria-label="Portal"><a href="/billing" aria-current="page">Billing</a>${post('/_auth/logout','Sign out',null,'plain')}</nav>`:'';
  return `<!doctype html>\n${html`<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><meta name="color-scheme" content="light"><title>${title} · Cassist</title><link rel="stylesheet" href="/portal.css"></head>
<body><a class="skip" href="#main">Skip to content</a>
<header><a class="brand" href="/">Cassist</a><p>Customer portal</p>${menu}</header>
<main id="main" tabindex="-1" class="${sheet?'sheet':tone}"><p class="section">${section}</p><h1>${title}</h1>${notice}${body}</main>
<footer><b>Cassist</b> Customer portal</footer></body></html>`.text}\n`;
}

// One equivalent for the two paths. Text labels reflow independently of the lines.
const boundary=html`<div class="boundary" role="img" aria-label="From away, commands reach the Cassist engine at home. Sound goes from the home engine to your speakers, not to your remote device.">
<div aria-hidden="true"><small>Away</small><b>You</b><strong>Commands</strong></div>
<div aria-hidden="true"><small>At home</small><b>Cassist engine</b><strong>Sound → speakers</strong>No audio sent back</div></div>`;

function subscription(state,mark,chosen,notice) {
  const started=state==='started', secondary=started || notice;
  return page({sheet:true,section:'Subscription',title:'Remote access',notice,body:html`
${started && !notice?html`<h2 class="flag">We have not seen a payment yet</h2><p>Already paid? Refresh first. Not paid? Choose a plan below. Cassist checks with Stripe first so you do not pay twice.</p>`:''}
${secondary?refresh(mark,notice?'outline':'primary'):''}
<div class="spread"><div><h2>Control from away.<br>Listen at home.</h2>
<p>Check your system and control speakers, sources, mixes and sessions from away.</p>${boundary}
<p class="limits">Local use is free without an account. No remote listening.</p></div>
<form method="post" action="/billing/buy" autocomplete="off">${field(mark)}<fieldset><legend>Choose your plan</legend>
${Object.entries(plans).map(([value,plan])=>html`<label><input type="radio" name="plan" value="${value}"${value===chosen?html` checked`:''}>${plan.name}<strong>${plan.price} ${plan.per}</strong></label>`)}</fieldset>
<p>Review and pay in Stripe. Remote access starts after Cassist confirms your plan. Cancel anytime and keep access through the paid period.</p>
${submit('Continue to Stripe',secondary?'outline':'primary')}</form></div>`});
}

const again='Update your payment method in Stripe. Stripe then tries the payment again; that can take up to a few days. Remote access comes back as soon as it is paid.';
function ledger(view,mark,notice) {
  const {state,twice,until,failed,other}=view, count=view.end?.split(',').length??0;
  const entry=(title,body,category='Payment',tone='bad')=>page({title,section:`Billing / ${category}`,notice,tone,body:html`${body}${local}`});
  const retry=refresh(mark,'outline');
  if (state==='unsure') return entry('We are not certain yet',html`<p><b>You asked us to end a plan, and Stripe has not confirmed it yet. Until then, please do not pay or change your card. Look again in a few minutes.</b></p>${refresh(mark,'primary','Look again')}`,'Cancellation');
  // A new card could pay open bills across subscriptions. Never offer Stripe or buying here.
  if (twice==='owed') {
    const paid=state==='active' || state==='ending';
    const access=paid?html`Remote access stays on until ${date(until)}.`:state==='renewing'?
      'Your last paid time has ended. Remote access will be switched off within two hours.':'Remote access is off.';
    const heading=count>2?`${count} unpaid plans`:count===2?'Two unpaid plans':'Plans need attention';
    const scope=count>2?`these ${count} plans`:count===2?'both plans':'this plan';
    return entry(heading,html`<p><b>${access}</b></p>
${count?html`<p>${count>2?'Review each eligible unpaid plan.':count===2?'Review both unpaid plans before ending them.':'Review the unpaid plan eligible to end before ending it.'} Ending ${scope} is immediate and cannot be undone.</p>`:''}
${endLink(count,'primary')}`,'Plan overlap');
  }
  if (twice) return entry('More than one plan renews',html`<p>Stripe shows the prices and dates. In Stripe, cancel each plan you do not want. A cancelled plan runs to the end of its paid time and won’t charge again. Nothing is paid back.</p><p>Remote access stays on as long as one plan is paid.</p>${manage(mark,'Review plans in Stripe')}`,'Plan overlap','pending');
  if (state==='confirming') return entry('Confirming your plan',html`<p>Stripe is still confirming payment. Please do not pay again. This can take a few minutes, or longer with some banks.</p><p>Remote access stays off until your plan is confirmed.</p>${refresh(mark)}`,'Payment','pending');
  // Never name or price a declined change, or call renewal grace paid time.
  if (state==='unpaid' || (failed && state==='renewing')) {
    const off=state==='unpaid';
    return entry(off?'Remote access off':'Payment didn’t go through',html`<p><b>${off?'Payment didn’t go through.':'Your last paid time has ended. Remote access will be switched off within two hours.'}</b></p><p>${again}</p>${manage(mark,'Update payment in Stripe')}${retry}${endLink(count,'outline')}`);
  }
  if (failed) return entry('A change of your plan was not paid',html`<p><b>Remote access stays on until ${date(until)}, the end of the time you have paid for.</b></p><p>A new card pays for that change.</p>${manage(mark)}${retry}`);
  const {price,per,paid}=plans[view.plan], leaving=state==='ending', renewing=state==='renewing';
  return entry(`Active · ${leaving?'will not renew':renewing?'renewing now':paid}`,html`<h2>${price} ${per}</h2>
<p>${leaving?html`Access stays on until ${date(until)}. This plan was cancelled and will not renew. You can still keep it in Stripe.`:
    renewing?html`Paid until ${date(until)}. Your next payment is due now. There is nothing to do.`:html`Next renewal ${date(until)}.`}</p>
${other?html`<p>You also have a plan that was cancelled. It runs until ${date(other)} and does not renew.</p>`:''}
<p>Opens Stripe’s secure billing page.</p>${manage(mark,leaving?'Keep my plan in Stripe':undefined)}`,'Remote access',leaving?'pending':'good');
}

export function billingPage(view,mark,error=null,chosen=null) {
  let notice='';
  if (error) {
    const message=billingMessage(error);
    if (!['wait','tomorrow'].includes(error.code)) {
      const title=new Map([['confirming','Confirming payment'],['two','Two plans need attention'],['changed','Plans changed'],['unsure','Cancellation not confirmed'],['unavailable','Stripe unavailable']]).get(error.code)??'Plan status unknown';
      const category=['changed','unsure'].includes(error.code)?'Cancellation':error.code==='confirming'?'Payment':'Check';
      return page({title,section:`Billing / ${category}`,body:html`<div role="alert"><p><b>${title==='Plan status unknown'?'We cannot confirm your plan status. If you just paid, your payment may have gone through: please do not pay again. Check again in a few minutes.':message}</b></p></div>${refresh(mark)}${local}`});
    }
    notice=html`<div role="alert"><h2 class="flag danger">${chosen===null?'Too many tries':'No new purchase was made'}</h2><p>${message}</p></div>`;
  }
  if (!view.twice && ['none','started'].includes(view.state)) return subscription(view.state,mark,chosen==='month'?'month':'year',notice);
  return ledger(view,mark,notice);
}

export function endPage(names,mark) {
  const list=names.split(','), many=list.length>1;
  const action=list.length>2?`End these ${list.length} plans`:many?'End these plans':'End this plan';
  return page({section:'Billing / Review',tone:'review',title:`${action}?`,body:html`<p class="flag danger">Unpaid · ends immediately</p>
${list.map(name=>html`<p><b>${plans[name].name}, ${plans[name].price} ${plans[name].per}</b></p>`)}
<p>${many?'If any named plan has an open bill, we check it and void it before the plan can end.':'If this plan has an open bill, we check and void that bill before the plan can end.'} A new card will not be charged for ${many?'the ended plans':'the ended plan'}.</p>
<p class="danger"><b>This cannot be undone.</b></p>${link('/billing','Go back')}
<form method="post" action="/billing/end">${field(mark)}<input type="hidden" name="plans" value="${names}">${submit(action,'outline')}</form>`});
}

const entry=(title,warning,actions)=>page({title,signedIn:false,body:html`<p><b>${warning}</b></p>${actions}`});
const back=link('/','Back to the start');
export const deniedPage=()=>entry('We can’t open this page','It may have moved, or your account may not have access to it. If you have more than one account, sign out and sign in with the one you paid with.',html`${back}${post('/_auth/logout','Sign out',null,'outline')}`);
export const changedPage=()=>entry('Please check your account','Nothing was changed or bought by this request. That page was out of date: someone signed in again, possibly with another account. Open the billing page and check it before continuing.',link('/billing','Open the billing page'));
export const brokenPage=()=>entry('Not available right now','We cannot show your plan. This is a fault on our side. If you have just paid, please do not pay again. Try again in a few minutes.',html`${link('/billing','Try again')}${local}`);
export const oldBrowserPage=signingOut=>signingOut?entry('You have not been signed out','This browser is too old to sign out safely here. If you were signed in, you still are. The session ends within 24 hours of signing in.',html`<p>On a shared computer, clear the data (cookies) of this site in browser settings now, or update the browser and sign out again. Your plan is not affected.</p>${back}`):
  entry('This browser is too old','Update this browser and try again. Cassist at home works without the portal.',back);

// Buttons send people on to Stripe and Identity, and browsers check that address, too.
// same-origin: with no-referrer a browser hides where a button is, and it is refused.
// Without identity: for a page that has no button.
export const pageHeaders=identity=>Object.freeze({'content-type':'text/html; charset=utf-8','cache-control':'no-store','referrer-policy':'same-origin','x-content-type-options':'nosniff',
  'content-security-policy':`default-src 'none'; style-src 'self'; form-action ${identity===undefined?"'none'":`'self' ${new URL(identity).origin} https://checkout.stripe.com https://billing.stripe.com`}; base-uri 'none'; frame-ancestors 'none'`});
