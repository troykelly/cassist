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
  year:Object.freeze({name:'Annual',price:'US$40',per:'per year',note:'Save US$8 a year',paid:'paid annually'}),
  month:Object.freeze({name:'Monthly',price:'US$4',per:'per month',note:'Billed each month',paid:'paid monthly'}),
});
const day=new Intl.DateTimeFormat('en-GB',{day:'numeric',month:'long',year:'numeric',timeZone:'UTC'});
const date=time=>html`<time datetime="${new Date(time).toISOString()}">${day.format(time)}</time>`;

const shapes={
  brand:'M3 9v6M7.5 5.5v13M12 2.5v19M16.5 5.5v13M21 9v6',
  billing:'M4 5h16a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2ZM2 10h20M5 16h5',
  arrow:'M8 5l7 7-7 7',
  back:'M15 5l-7 7 7 7',
  refresh:'M20 12A8 8 0 1 1 17 6l2 2M20 3v6h-6',
  warn:'M12 3l10 18H2ZM12 9v5M12 17.5v.1',
  clock:'M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20ZM12 6v7l4 2',
  lock:'M6 10h12a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2ZM8 10V7a4 4 0 0 1 8 0v3',
  end:'M6 6l12 12M18 6L6 18',
  leave:'M10 4H5v16h5M9 12h12M17 8l4 4-4 4',
};
// Pictures only repeat what the text beside them says.
const icon=name=>html`<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${shapes[name]}"/></svg>`;

// mark: of the session that made the page, see billing-http.mjs. Every form carries it, but
// not the one for signing out: that must never be refused, and ends only this session.
const field=mark=>html`<input type="hidden" name="mark" value="${mark}">`;
const button=(action,label,{mark,kind='primary',shape='arrow'}={})=>html`<form method="post" action="${action}">${mark?field(mark):''}
<button class="${kind}">${icon(shape)}<span>${label}</span></button></form>`;
const link=(href,label,{kind='outline',shape='arrow'}={})=>html`<a class="button ${kind}" href="${href}">${icon(shape)}<span>${label}</span></a>`;
const note=(kind,title,text,id='note')=>html`<section class="note ${kind}" aria-labelledby="${id}">${icon(kind==='bad'?'warn':'clock')}<div><h2 id="${id}">${title}</h2><p>${text}</p></div></section>`;
const local=html`<p class="quiet">Using Cassist at home needs no plan.</p>`;

// signedIn: with the menu. Without it, nothing on the page tells whether somebody is.
function page({title,signedIn=true,body}) {
  const menu=signedIn?html`<nav aria-label="Portal"><a href="/billing" aria-current="page">${icon('billing')}<span>Billing</span></a>
${button('/_auth/logout','Sign out',{kind:'plain',shape:'leave'})}</nav>`:'';
  return `<!doctype html>\n${html`<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><meta name="color-scheme" content="light"><title>${title} · Cassist</title><link rel="stylesheet" href="/portal.css"></head>
<body><a class="skip" href="#main">Skip to content</a>
<header><a class="brand" href="/"><span>${icon('brand')}</span>Cassist</a><p>Customer portal</p>${menu}</header>
<main id="main" tabindex="-1">${body}</main></body></html>`.text}\n`;
}

// Illustration, not a report of connected devices. No media or external resources.
const route=html`<svg class="route" viewBox="0 0 188 64" aria-hidden="true" focusable="false">
<path d="M45 34h38m34 0h31M61 30l4 4-4 4m66-8 4 4-4 4M5 29l20-9 20 9v11l-20 9-20-9zM5 29l20 9 20-9M25 38v11M83 29l17-8 17 8v12l-17 8-17-8zM83 29l17 8 17-8M100 37v12M93 25l15 7m-9-10 15 7M148 18l11-5 23 7v30l-11 5-23-7zM148 18l23 7 11-5M171 25v30"/>
<ellipse cx="25" cy="29" rx="10" ry="4"/><circle cx="159" cy="30" r="2"/><circle cx="159" cy="40" r="6"/><path d="M88 37l6 3"/></svg>`;
const benefits='Check your system from anywhere. Control speakers, sources, mixes and sessions remotely. Sound stays at home. Local use is free.';

const heading=(title,text)=>html`<div class="title"><h1>${title}</h1>${text?html`<p>${text}</p>`:''}</div>`;

// unsure: a payment may have gone through that is not known here yet. Then the button that
// looks for it stands out, and the one for buying does not.
// Followed in Stripe's sandbox: a new card is not charged at once, but at the next try.
const again='Update your payment method in Stripe. Stripe then tries the payment again; that can take up to a few days. Remote access comes back as soon as it is paid.';
const ending=(kind,count)=>link('/billing/end',count>1?'End both plans':'End the unpaid plan',{kind,shape:'end'});

// blocked: too many tries, so no button stands out: each would be refused.
function choose(state,mark,chosen,blocked) {
  const waiting=state==='started', unsure=waiting || blocked;
  return html`${waiting && !blocked?note('wait','We have not seen a payment yet','Already paid? Press “Refresh plan status”. Not paid? Choose a plan below. We ask Stripe first, so you do not pay twice.'):''}
${unsure?button('/billing/refresh','Refresh plan status',{mark,kind:blocked?'outline':'primary',shape:'refresh'}):''}
<form class="card" method="post" action="/billing/buy">${field(mark)}<fieldset><legend>Choose your plan</legend>
${Object.entries(plans).map(([value,plan])=>html`<label class="plan"><input type="radio" name="plan" value="${value}"${value===chosen?html` checked`:''}><span><b>${plan.name}</b><em>${plan.note}</em></span>
<strong>${plan.price} <small>${plan.per}</small></strong></label>`)}</fieldset>
<button class="${unsure?'outline':'primary'}">${icon('arrow')}<span>Continue to Stripe</span></button>
<p class="quiet">Review and pay in Stripe. Remote access starts when Cassist has confirmed your plan. Cancel anytime and keep access through the paid period.</p></form>`;
}

const both=(...buttons)=>html`<div class="actions">${buttons}</div>`;
const manage=(mark,label='Manage or cancel in Stripe')=>button('/billing/manage',label,{mark});
const retry=mark=>button('/billing/refresh','Refresh plan status',{mark,kind:'outline',shape:'refresh'});

function running({state,plan,until,failed,other,end},mark) {
  const {price,per,paid}=plans[plan];
  // After a declined payment Stripe can name a plan that is not paid. Show no price then.
  if (failed && state==='renewing') return html`${note('bad','Payment didn’t go through',`Your last paid time has ended. Remote access will be switched off within two hours. ${again}`)}
${both(manage(mark,'Update payment in Stripe'),retry(mark),end?ending('outline',1):'')}${local}`;
  // Only a change of plan can do this. He may not want it any more, so there is no advice.
  if (failed) return html`${note('bad','A change of your plan was not paid',html`Remote access stays on until ${date(until)}, the end of the time you have paid for. A new card pays for that change.`)}
${both(manage(mark),retry(mark))}${local}`;
  const leaving=state==='ending', renewing=state==='renewing';
  return html`<section class="card" aria-labelledby="plan"><h2 id="plan">${icon('billing')}Remote access</h2>
<p class="state ${leaving?'':'good'}">${leaving?html`Active until ${date(until)} · will not renew`:renewing?'Active · renewing now':`Active · ${paid}`}</p>
<p class="price">${price} <small>${per}</small></p>
${leaving?'':html`<dl><dt>${renewing?'Paid until':'Next renewal'}</dt><dd>${date(until)}</dd></dl>`}
${leaving?html`<p>This plan was cancelled and will not renew. Changed your mind? You can still keep it.</p>`:
  renewing?html`<p>Your next payment is due now. There is nothing to do.</p>`:''}
${other?html`<p>You also have a plan that was cancelled. It runs until ${date(other)} and does not renew.</p>`:''}
${leaving?manage(mark,'Keep my plan in Stripe'):manage(mark)}<p class="quiet">Opens Stripe’s secure billing page.</p></section>
<p class="quiet">${benefits}</p>`;
}

const waiting=mark=>html`${note('wait','Confirming your plan','We are waiting for Stripe to confirm the payment. Please do not pay again. This can take a few minutes, with some banks longer.')}
${button('/billing/refresh','Refresh plan status',{mark,shape:'refresh'})}
<p>Remote access stays off until your plan is confirmed.</p>${local}`;

const unpaid=(mark,end)=>html`${note('bad','Remote access off',`Payment didn’t go through. ${again}`)}
${both(manage(mark,'Update payment in Stripe'),retry(mark),end?ending('outline',1):'')}${local}`;

// view: what billing.view() says. error: what went wrong with the last button, or null.
// chosen: the plan, if that button was the one for buying.
export function billingPage(view,mark,error=null,chosen=null) {
  // A rate limit leaves the previous choices intact. Otherwise the last view may be
  // stale: check the status before offering another payment or plan change.
  const blocked=['wait','tomorrow'].includes(error?.code);
  if (error && !blocked) {
    const title=error.code==='confirming'?'Confirming payment':error.code==='two'?'Two plans need attention':
      error.code==='changed'?'Plans changed':error.code==='unsure'?'Cancellation not confirmed':'Stripe unavailable';
    return page({title,body:html`${heading('Billing')}
<div role="alert">${note('bad',title,billingMessage(error),'problem')}</div>
${button('/billing/refresh','Refresh plan status',{mark,shape:'refresh'})}${local}`});
  }
  const {state,twice}=view, end=view.end?.split(',').length??0, selling=state==='none' || state==='started', paid=['active','ending','renewing'].includes(state);
  let body=paid?running(view,mark):state==='confirming'?waiting(mark):state==='unpaid'?unpaid(mark,view.end):
    choose(state,mark,chosen==='month'?'month':'year',blocked);
  // Two plans can only come about by hand at Stripe. With an open bill there is no advice and
  // no way to Stripe: a new card would pay for both plans, also for one just cancelled.
  if (state==='unsure') body=html`${note('wait','We are not certain yet','You asked us to end a plan, and Stripe has not confirmed it yet. Until then, please do not pay or change your card. Look again in a few minutes.')}
${button('/billing/refresh','Look again',{mark,shape:'refresh'})}${local}`;
  else if (twice==='owed') body=html`${note('bad',paid?'You have two plans, and one is not paid':'You have two plans that are not paid',paid?html`Remote access stays on until ${date(view.until)}. ${end?'End the unpaid one here, so that your card is not charged for it.':''}`:`Remote access is off. ${end===2?'Neither has paid time left. End both here, then choose one new plan.':''}`)}${end?ending('primary',end):''}${local}`;
  else if (twice) body=html`${note('wait','You have two plans',html`Both renew. Stripe’s page shows both, with price and date. Cancel the one that you do not want there. It then runs to the end of its paid time and is not charged again. Nothing is paid back. Remote access stays on as long as one plan is paid.`)}
${manage(mark,'See both plans in Stripe')}${local}`;
  return page({title:selling?'Remote access':'Billing',body:html`${selling && !twice?html`<div class="title">${route}<h1>Remote access</h1><p>${benefits}</p></div>`:heading('Billing','Your plan for remote access.')}
${error?html`<div role="alert">${note('bad',chosen===null?'That did not work':'No new purchase was made',billingMessage(error),'problem')}</div>`:''}
${body}`});
}

// names: as billing.view() says them, and as they come back with the button.
export function endPage(names,mark) {
  const list=names.split(','), many=list.length>1;
  return page({title:many?'End these plans?':'End this plan?',body:html`${heading(many?'End these plans?':'End this plan?','')}
<section class="card" aria-labelledby="end"><h2 id="end">${icon('billing')}Not paid</h2>
<ul>${list.map(name=>html`<li>${plans[name].name}, ${plans[name].price} ${plans[name].per}</li>`)}</ul>
<p>${many?'They end':'It ends'} at once, and the open bill for ${many?'each':'it'} is cancelled, so a new card is not charged for ${many?'them':'it'}. This cannot be undone.</p>
<form method="post" action="/billing/end">${field(mark)}<input type="hidden" name="plans" value="${names}">
<div class="actions">${link('/billing','Go back',{kind:'primary',shape:'back'})}<button class="outline">${icon('end')}<span>${many?'End these plans':'End this plan'}</span></button></div></form></section>`});
}

// Says the same whether the thing does not exist or belongs to somebody else.
export const deniedPage=()=>page({title:'Not available',signedIn:false,body:html`${heading('Not available','')}
<section class="card" aria-labelledby="denied"><h2 id="denied">${icon('lock')}We can’t open this page</h2>
<p>It may have moved, or your account may not have access to it.</p><p>If you have more than one account, sign out and sign in with the one that you paid with.</p>
${both(link('/','Back to the start',{kind:'primary',shape:'back'}),button('/_auth/logout','Sign out',{kind:'outline',shape:'leave'}))}</section>`});

// For a button on a page that another session made, such as a tab that stayed open while
// somebody else signed in. The new page then shows whose plan it is about.
export const changedPage=()=>page({title:'Please check your account',signedIn:false,body:html`${heading('Please check your account','')}
${note('bad','Nothing was changed or bought','That page was out of date: you, or someone else who uses this browser, signed in again after it was opened, maybe with another account. Open the billing page again and check it before you go on.')}
${link('/billing','Open the billing page',{kind:'primary',shape:'arrow'})}`});

export const brokenPage=()=>page({title:'Not available right now',signedIn:false,body:html`${heading('Not available right now','')}
${note('bad','We cannot show your plan','This is a fault on our side. If you have just paid, please do not pay again. Try again in a few minutes.')}
${link('/billing','Try again',{kind:'primary',shape:'refresh'})}${local}`});

export const oldBrowserPage=signingOut=>page({title:signingOut?'You have not been signed out':'This browser is too old',signedIn:false,
  body:html`${heading(signingOut?'You have not been signed out':'This browser is too old','')}
${signingOut?note('bad','This browser is too old to sign out safely here','If you were signed in, you still are. That ends by itself within 24 hours after you signed in. On a shared computer do not wait: clear the data (cookies) of this site in the settings of the browser. Or update the browser and sign out again. Your plan is not affected.'):
  note('bad','The portal needs a newer browser','Update this browser and try again. Cassist at home works without the portal.')}
${link('/','Back to the start',{kind:'primary',shape:'back'})}`});

// Buttons send people on to Stripe and Identity, and browsers check that address, too.
// same-origin: with no-referrer a browser hides where a button is, and it is refused.
// Without identity: for a page that has no button.
export const pageHeaders=identity=>Object.freeze({'content-type':'text/html; charset=utf-8','cache-control':'no-store','referrer-policy':'same-origin','x-content-type-options':'nosniff',
  'content-security-policy':`default-src 'none'; style-src 'self'; form-action ${identity===undefined?"'none'":`'self' ${new URL(identity).origin} https://checkout.stripe.com https://billing.stripe.com`}; base-uri 'none'; frame-ancestors 'none'`});
