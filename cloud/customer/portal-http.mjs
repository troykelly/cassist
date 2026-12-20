// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import {takeLocalLeasedPortal} from './portal-session.mjs';
const callbackPath='/_auth/callback', loginPath='/_auth/login', recoverPath='/_auth/recover';
const bootstrapPath='/_auth/bootstrap';
const names=Object.freeze({browser:'__Host-cassist-browser',transaction:'__Host-cassist-login',session:'__Host-cassist-session'});
const leasedNames=Object.freeze({browser:'__Host-cassist-lease-browser',transaction:'__Host-cassist-lease-login',session:'__Host-cassist-lease-session'});
const ttl=300_000, maxUrl=4096;
const maxSessionTtlMs=86_400_000, maxRequestTimeoutMs=15_000;
// Maximum session TTL + transaction TTL + request deadline + two seconds
// of qualified clock skew + one whole second of rounding. Browser delivery
// and retention are not guaranteed by this age.
const boundAge=(maxSessionTtlMs+ttl+maxRequestTimeoutMs)/1000+2+1;
const opaque=value=>typeof value==='string' && /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(value) && value.length===43;
const seal=value=>typeof value==='string' && value.length<=3072 && /^[A-Za-z0-9_-]+\.\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(value) && !/[^A-Za-z0-9_.-]/.test(value);
const time=value=>Number.isSafeInteger(value) && value>0;
const elapsedTime=value=>Number.isSafeInteger(value) && value>=0;

function response(status,location,cookies=[]) {
  const headers=new Headers({'cache-control':'no-store','referrer-policy':'no-referrer'});
  if (location) headers.set('location',location);
  for (const cookie of cookies) headers.append('set-cookie',cookie);
  return new Response(null,{status,headers});
}
const cookie=(name,value,age)=>`${name}=${value}; Max-Age=${age}; Path=/; Secure; HttpOnly; SameSite=Lax`;
const expiresCookie=(name,value,deadline)=>`${name}=${value}; Expires=${new Date(Math.floor(deadline/1000)*1000).toUTCString()}; Path=/; Secure; HttpOnly; SameSite=Lax`;
function cookies(header,leased=false) {
  const result=Object.create(null);
  const selected=leased?leasedNames:names;
  if (header===null) return result;
  if (header.length>8192 || /[^\x20-\x7e]|,/.test(header)) return null;
  for (const part of header.split(';')) {
    const match=/^ *([^= ]+)=([^ ]*) *$/.exec(part);
    if (!match) return null;
    const [,name,value]=match;
    if (leased && Object.values(names).includes(name)) return null;
    if (!Object.values(selected).includes(name)) continue;
    if (Object.hasOwn(result,name) || !(name===selected.transaction?seal(value):opaque(value))) return null;
    result[name]=value;
  }
  return result;
}
function endpoint(value) {
  if (typeof value!=='string' || value.length>1024) throw TypeError('invalid portal HTTP configuration');
  const url=new URL(value);
  if (url.protocol!=='https:' || url.username || url.password || url.search || url.hash)
    throw TypeError('invalid portal HTTP configuration');
  return url;
}

async function emptyForm(request,run) {
  const size=request.headers.get('content-length');
  if (size!==null && size!=='0') return false;
  if (request.body===null) return true;
  if (request.headers.get('content-type')!=='application/x-www-form-urlencoded') return false;
  const reader=request.body.getReader();
  try {
    // A browser may represent an empty submission as a zero-byte stream.
    // Bound empty chunks as well as time; never collect or parse a body.
    for (let i=0;i<8;i++) {
      const chunk=await run(()=>reader.read());
      if (chunk.done) return true;
      if (!(chunk.value instanceof Uint8Array) || chunk.value.byteLength!==0) return false;
    }
    return false;
  } finally { void reader.cancel().catch(()=>{}); }
}

// Private installer ports. bind makes freshly scoped OIDC/transaction/replay
// ports; issueSession commits exactly the proposed local session or denies.
// The trusted ingress must preserve exact route spelling and redact all queries.
export function createPortalHttp(config,ports) {
  if (config?.registered!==true) return async()=>response(404);
  const origin=config.origin;
  return createHandler(config,ports,(url,rawTarget)=>typeof rawTarget==='string' &&
    rawTarget.length<=maxUrl && rawTarget.startsWith('/') && url===origin+rawTarget);
}

// Separate private ordinary sign-in policy; never co-serve with the legacy
// raw or effective-edge handler. The installer, not HTTP input, chooses it.
export function bindPortalRawBrowserBinding(config,ports,install) {
  if (config?.registered!==true || typeof install!=='function') return;
  const origin=config.origin;
  const handler=createHandler(config,ports,(url,rawTarget)=>typeof rawTarget==='string' &&
    rawTarget.length<=maxUrl && rawTarget.startsWith('/') && url===origin+rawTarget,true);
  install(handler);
}

// Synthetic-only private composition. Exclusive replacement for ordinary raw
// installation; the sealed transaction type is chosen by cookie presence only.
export function bindPortalRawRecovery(config,ports,install) {
  if (config?.registered!==true || config.localQualification!==true || typeof install!=='function') return;
  const origin=config.origin;
  const admit=(url,rawTarget)=>typeof rawTarget==='string' && rawTarget.length<=maxUrl && rawTarget.startsWith('/') && url===origin+rawTarget;
  if (Object.hasOwn(config,'leaseOwner')) {
    if (config.pairActions!==true) throw TypeError('leased ingress requires one pair-action owner');
    const local=takeLocalLeasedPortal(config.leaseOwner,config);
    const auth=createHandler(config,local,admit,true,true,true);
    const pair=createPairActionHandler(config,local,true);
    install((request,rawTarget,report)=>pairKind(rawTarget)?pair(request,rawTarget,report):auth(request,rawTarget));
    return;
  }
  const auth=createHandler(config,ports,admit,true,true);
  if (config.pairActions!==true) { install(auth); return; }
  const pair=createPairActionHandler(config,ports);
  install((request,rawTarget,report)=>pairKind(rawTarget)?pair(request,rawTarget,report):auth(request,rawTarget));
}

// Separate private raw-only installation. No route attachment or outcome is
// returned to the caller; the response never discloses the local result.
export function bindPortalRawPairActions(config,ports,install) {
  if (config?.registered!==true || typeof install!=='function') return;
  install(createPairActionHandler(config,ports));
}

const pairKind=rawTarget=>rawTarget==='/_auth/status'?'status':rawTarget==='/_auth/logout'?'logout':null;

function createPairActionHandler(config,ports,leased=false) {
  const {origin,requestTimeoutMs}=config;
  const {clock,elapsed,status,logout}=ports;
  if (endpoint(origin).origin!==origin || !time(requestTimeoutMs) || requestTimeoutMs>maxRequestTimeoutMs ||
      ![clock,elapsed,status,logout].every(fn=>typeof fn==='function')) throw TypeError('invalid portal pair configuration');
  const done=()=>response(303,origin+'/');
  return async (request,rawTarget,report)=>{
    let controller,timer;
    try {
      const kind=pairKind(rawTarget);
      if (!kind || request.url!==origin+rawTarget || request.method!=='POST' || request.headers.get('origin')!==origin) return done();
      const action=kind==='status'?status:logout;
      // Only the trusted raw installer calls this capability. Its request-local
      // scope cannot be supplied by HTTP fields or reused as a global result.
      if (typeof report!=='function') return done();
      const selected=leased?leasedNames:names;
      const incoming=cookies(request.headers.get('cookie'),leased);
      if (!incoming?.[selected.browser] || !incoming[selected.session]) return done();
      let wall=clock(),tick=elapsed();
      const deadline=wall+requestTimeoutMs,elapsedDeadline=tick+requestTimeoutMs;
      if (!time(wall) || !time(deadline) || !elapsedTime(tick) || !elapsedTime(elapsedDeadline)) return done();
      controller=new AbortController();
      const signal=AbortSignal.any([controller.signal,request.signal]);
      const context=Object.freeze({signal,deadline,elapsedDeadline});
      const stopped=Symbol();
      const canceled=new Promise(resolve=>{
        if (signal.aborted) resolve(stopped);
        else signal.addEventListener('abort',()=>resolve(stopped),{once:true});
      });
      timer=setTimeout(()=>controller.abort(),requestTimeoutMs);
      function check() {
        const now=clock(),next=elapsed();
        if (signal.aborted || !time(now) || now<wall || now>=deadline || !elapsedTime(next) || next<tick || next>=elapsedDeadline) {
          controller.abort(); throw Error('expired portal pair action');
        }
        wall=now;tick=next;
      }
      async function run(action) {
        check();
        const value=await Promise.race([canceled,action()]);
        if (value===stopped) throw Error('expired portal pair action');
        check();
        return value;
      }
      if (!await emptyForm(request,run)) return done();
      // An admitted action has one attempt, one normalized private outcome,
      // and no cookie or response distinction. The observer is a trusted
      // synchronous bounded consumer; it does not receive credentials.
      check();
      if (leased && ports.admit(context)!==true) return done();
      let outcome='unavailable';
      try {
        const result=await run(()=>action(Object.freeze({browser:incoming[selected.browser],sessionId:incoming[selected.session]}),context));
        if (result==='invalid' || result===(kind==='status'?'current':'revoked')) outcome=result;
      } catch { /* A timeout or uncertain result is unavailable, not invalid. */ }
      // Do not await an accidental asynchronous observer, or let its failure
      // escape as an unhandled rejection. It cannot change the response.
      void Promise.resolve(report(kind,outcome)).catch(()=>{});
      return done();
    } catch { return done(); }
    finally {clearTimeout(timer);controller?.abort();}
  };
}

// This is a different admission contract, not an alternative raw target.
// Only a trusted, already-qualified private installer may receive the handler.
// No production installer, routing binding or deployment attestation exists here.
export function bindPortalEffectiveEdge(config,ports,install) {
  if (config?.registered!==true || typeof install!=='function') return;
  const origin=config.origin;
  const handler=createHandler(config,ports,url=>{
    // The platform-visible serialized URL is the entire admission input.
    // Do not accept visible aliases by decoding or reserializing them.
    const parsed=new URL(url);
    return parsed.origin===origin && parsed.href===url && !parsed.username && !parsed.password;
  });
  // Never return the handler or the installer's return value to the caller.
  install(request=>handler(request));
}

function createHandler(config,ports,admit,bootstrap=false,recovery=false,leased=false) {
  const {origin,redirect,authorization,sessionTtlMs,requestTimeoutMs}=config;
  const {bind,clock,elapsed,issueSession}=ports;
  const {bindRecovery,recoveryStatus,issueRecovery}=recovery?ports:{};
  const auth=endpoint(authorization);
  if (endpoint(origin).origin!==origin || auth.href!==authorization || redirect!==origin+callbackPath ||
      !time(sessionTtlMs) || sessionTtlMs<1000 || sessionTtlMs>maxSessionTtlMs ||
      !time(requestTimeoutMs) || requestTimeoutMs>maxRequestTimeoutMs ||
      !(leased?[clock,elapsed,ports.admit,ports.mint,ports.start,ports.complete,ports.release]:[bind,clock,elapsed,issueSession])
        .every(x=>typeof x==='function')) throw TypeError('invalid portal HTTP configuration');
  if (recovery && !leased && ![bindRecovery,recoveryStatus,issueRecovery].every(x=>typeof x==='function')) throw TypeError('invalid recovery ports');
  const done=()=>response(303,origin+'/');
  return async function handle(request,rawTarget) {
    let timer, controller;
    try {
      const url=request.url;
      if (typeof url!=='string' || url.length>maxUrl || /[#\x00-\x20\x7f]/.test(url) || !admit(url,rawTarget)) return response(404);
      const recover=recovery && url===origin+recoverPath;
      const mint=leased && url===origin+bootstrapPath;
      const start=url===origin+loginPath || recover || mint;
      const callback=url===redirect || url.startsWith(redirect+'?');
      if (!start && !callback) return response(404);
      if (request.method!==(start?'POST':'GET')) return recover || leased?done():response(405);
      if (start ? request.headers.get('origin')!==origin : request.body!==null) return recover || leased?done():response(403);
      const selected=leased?leasedNames:names;
      const incoming=cookies(request.headers.get('cookie'),leased);
      const recoveryMode=!!(recovery && (recover || callback && incoming?.[selected.session]));
      if (!incoming) return done();
      if (recoveryMode ? !incoming[selected.browser] || !incoming[selected.session] : !!incoming[selected.session]) return done();
      if (leased && (mint ? Object.keys(incoming).length!==0 : !incoming[selected.browser] || callback && (!incoming[selected.transaction] || url===redirect)))
        return done();
      let wall=clock(), tick=elapsed();
      const deadline=wall+requestTimeoutMs, elapsedDeadline=tick+requestTimeoutMs;
      if (!time(wall) || !time(deadline) || !elapsedTime(tick) || !elapsedTime(elapsedDeadline)) return done();
      controller=new AbortController();
      const signal=AbortSignal.any([controller.signal,request.signal]);
      const context=Object.freeze({signal,deadline,elapsedDeadline});
      const stopped=Symbol();
      const canceled=new Promise(resolve=>{
        if (signal.aborted) resolve(stopped);
        else signal.addEventListener('abort',()=>resolve(stopped),{once:true});
      });
      timer=setTimeout(()=>controller.abort(),requestTimeoutMs);
      function check() {
        const now=clock(), next=elapsed();
        if (signal.aborted || !time(now) || now<wall || now>=deadline || !elapsedTime(next) || next<tick || next>=elapsedDeadline) {
          controller.abort(); throw Error('expired portal operation');
        }
        wall=now;tick=next;
      }
      async function run(action) {
        check();
        const value=await Promise.race([canceled,action()]);
        if (value===stopped) throw Error('expired portal operation');
        check();
        return value;
      }
      if (leased) {
        if (start && !await emptyForm(request,run)) return done();
        if (!ports.admit(context)) return done();
        const fresh=()=>crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true});
        if (mint) {
          const browser=fresh(), expiry=await run(()=>ports.mint(browser,context));
          if (!ports.release(context,expiry)) return done();
          return response(303,origin+'/',[expiresCookie(selected.browser,browser,expiry)]);
        }
        const browser=incoming[selected.browser], prior=incoming[selected.session]??null;
        if (start) {
          let staged;
          const result=await run(()=>ports.start(browser,prior,context,value=>{
            if (staged!==undefined || !seal(value)) return false;
            staged=value;return true;
          }));
          const location=result?.location;
          if (!staged || typeof location!=='string' || location.length>maxUrl || !location.startsWith(authorization+'?') ||
              /[#\x00-\x20\x7f]/.test(location) || !result.ready()) return done();
          return response(303,location,[cookie(selected.transaction,staged,ttl/1000)]);
        }
        const issue=await run(()=>ports.complete(browser,prior,url,()=>{check();return incoming[selected.transaction];},context));
        if (!issue) return done();
        const sessionId=fresh(), receipt=await run(()=>issue(sessionId));
        if (!receipt || !ports.release(context,receipt.expiresAt,receipt.cutoff)) return done();
        return response(303,origin+'/',[expiresCookie(selected.session,sessionId,receipt.expiresAt)]);
      }
      if (start) {
        if (!await emptyForm(request,run)) return recover?done():response(403);
        if (recover && await run(()=>recoveryStatus(Object.freeze({browser:incoming[names.browser],sessionId:incoming[names.session]}),context))!=='invalid') return done();
        const browser=incoming[names.browser] ?? crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true});
        if (bootstrap && !incoming[names.browser]) {
          check();
          return response(303,origin+'/',[cookie(names.browser,browser,ttl/1000)]);
        }
        let staged;
        const scope={stage(value) {
          check();
          if (staged!==undefined || !seal(value)) return false;
          staged=value; return true;
        },read:()=>null};
        const adapter=await run(()=>recover?bindRecovery(scope,context,incoming[names.session]):bind(scope,context));
        const result=await run(()=>adapter.begin(browser));
        if (!staged || typeof result!=='string' || result.length>maxUrl || !result.startsWith(authorization+'?') ||
            /[#\x00-\x20\x7f]/.test(result)) return done();
        return response(303,result,[...(recover?[]:[cookie(names.browser,browser,bootstrap?boundAge:ttl/1000)]),cookie(names.transaction,staged,ttl/1000)]);
      }
      const browser=incoming[names.browser], transaction=incoming[names.transaction];
      if (!browser || !transaction || url===redirect) return done();
      const scope={stage:()=>false,read(){check();return transaction;}};
      const adapter=await run(()=>recoveryMode?bindRecovery(scope,context,incoming[names.session]):bind(scope,context));
      const identity=await run(()=>adapter.complete(url,browser));
      if (!identity) return done();
      const now=wall, expiresAt=now+sessionTtlMs;
      if (!time(expiresAt)) return done();
      const sessionId=crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true});
      // No raw cookies or provider response are forwarded. The owner must fence
      // concurrent/superseded sessions independently before confirming issuance.
      if (await run(()=>recoveryMode?issueRecovery(identity,Object.freeze({sessionId,expiresAt}),context):
        issueSession(Object.freeze({identity,browser,sessionId,expiresAt}),context))!==true) return done();
      if (expiresAt-wall<1000) return done();
      return response(303,origin+'/',[cookie(names.session,sessionId,Math.floor((expiresAt-wall)/1000))]);
    } catch { return done(); }
    finally { clearTimeout(timer);controller?.abort(); }
  };
}
