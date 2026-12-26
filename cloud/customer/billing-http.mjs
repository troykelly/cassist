// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// The billing page and its buttons. It decides who asks; billing.mjs does the rest.
import {body} from './billing.mjs';
import {billingPage,brokenPage,endPage,changedPage,oldBrowserPage,pageHeaders} from './pages.mjs';
import {cookies,names,oldBrowser,ownPage} from './portal-http.mjs';

const path='/billing', maxForm=512, maxWaitMs=15_000;
const statuses={wait:429,tomorrow:429,confirming:409,two:409,changed:409};

// Every form carries the mark of the session that made its page. A tab can stay open while
// somebody else signs in, in the same browser. The browser then sends the new cookie with
// the old form, and without the mark the purchase would go to the other account.
// One-way, so a page does not contain its session. Nothing is stored for it.
export async function pageMark(sessionId) {
  const value=new TextEncoder().encode(`cassist:page:v1:${sessionId}`);
  return new Uint8Array(await crypto.subtle.digest('SHA-256',value)).toBase64({alphabet:'base64url',omitPadding:true});
}

// The fields of a form, or null. Each name may come once; no other may come at all.
async function fields(request,allowed) {
  if (request.headers.get('content-type')!=='application/x-www-form-urlencoded') return null;
  const raw=await body(request,maxForm);
  if (!raw) return null;
  const list=[...new URLSearchParams(new TextDecoder().decode(raw))], result=Object.fromEntries(list);
  return list.length===allowed.length && allowed.every(name=>Object.hasOwn(result,name))?result:null;
}

// login({browser,sessionId},context): {login}, or anything else if nobody is signed in.
export function createBillingHttp({origin,identity,requestTimeoutMs},{clock,elapsed,login,billing}) {
  const headers=pageHeaders(identity), plain=pageHeaders();
  if (new URL(origin).origin!==origin || !Number.isSafeInteger(requestTimeoutMs) || requestTimeoutMs<1 || requestTimeoutMs>maxWaitMs ||
      ![clock,elapsed,login,billing?.view,billing?.buy,billing?.manage,billing?.refresh,billing?.end].every(fn=>typeof fn==='function')) throw TypeError('invalid billing pages');
  const to=address=>new Response(null,{status:303,headers:{location:address,'cache-control':'no-store','referrer-policy':'no-referrer'}});
  const show=(text,status=200,own=headers)=>new Response(text,{status,headers:own});
  const endAddress=`${origin}${path}/end`;
  const actions={
    [`${origin}${path}/buy`]:{allowed:['mark','plan'],run:(who,{plan})=>billing.buy(who,plan)},
    [`${origin}${path}/manage`]:{allowed:['mark'],run:who=>billing.manage(who)},
    [`${origin}${path}/refresh`]:{allowed:['mark'],run:async who=>{await billing.refresh(who);return origin+path;}},
    [endAddress]:{allowed:['mark','plans'],run:async (who,{plans})=>{await billing.end(who,plans);return origin+path;}},
  };
  // Who asks, and the form.
  async function admit(request,action,signal) {
    const pair=cookies(request.headers.get('cookie')), sessionId=pair?.[names.session], browser=pair?.[names.browser];
    if (!sessionId || !browser) return {answer:to(origin+'/')};
    const mark=await pageMark(sessionId), form=action?await fields(request,action.allowed):{mark};
    // Before anything is looked up. Mark and login come from the same cookie, so no
    // sign-in can come between the two.
    if (!form) return {answer:show(changedPage(),400,plain)};
    if (form.mark!==mark) return {answer:show(changedPage(),409,plain)};
    const found=await login(Object.freeze({browser,sessionId}),
      Object.freeze({signal,deadline:clock()+requestTimeoutMs,elapsedDeadline:elapsed()+requestTimeoutMs}));
    return typeof found?.login==='string'?{mark,form,who:found.login}:{answer:to(origin+'/')};
  }
  return async request=>{
    // Looking at the question whether to end a plan changes nothing. An address has a colon,
    // so no built-in name fits.
    const question=request.url===endAddress && request.method==='GET', action=question?undefined:actions[request.url];
    if (!action && !question && request.url!==origin+path) return new Response(null,{status:404,headers:{'cache-control':'no-store'}});
    if (request.method!==(action?'POST':'GET')) return new Response(null,{status:405,headers:{'cache-control':'no-store'}});
    if (action && oldBrowser(request,origin)) return show(oldBrowserPage(false),403,plain);
    if (action && !ownPage(request,origin)) return to(origin+path);
    // Only admission has a time limit: a purchase that has begun goes on.
    const control=new AbortController();
    let admitted, timer;
    try {
      const signal=AbortSignal.any([request.signal,control.signal]);
      const late=new Promise((_,reject)=>{signal.addEventListener('abort',()=>reject(Error('too late')),{once:true});});
      timer=setTimeout(()=>control.abort(),requestTimeoutMs);
      signal.throwIfAborted();
      admitted=await Promise.race([admit(request,action,signal),late]);
    } catch {return to(origin+'/');} finally {clearTimeout(timer);}
    const {answer,mark,form,who}=admitted;
    if (answer) return answer;
    let error=null;
    if (action) try {return to(await action.run(who,form));} catch (reason) {error=reason??{};}
    let view;
    // Without the database nobody can tell what this customer has, so no plan is offered.
    try {view=billing.view(who);} catch {return show(brokenPage(),503,plain);}
    if (question) return view.end?show(endPage(view.end,mark)):to(origin+path);
    return show(billingPage(view,mark,error,form.plan),error?statuses[error.code]??503:200);
  };
}
