// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import test from 'node:test';
import {ownPage,createPortalHttp,bindPortalEffectiveEdge,bindPortalRawPairActions,bindPortalRawBrowserBinding,bindPortalRawRecovery} from './portal-http.mjs';

// A browser adds Sec-Fetch-Site to each request with an Origin. Tests that need another value set it.
class Request extends globalThis.Request {
  constructor(url,init={}) {
    const headers=new Headers(init.headers);
    // The way back from Identity is a navigation from another site.
    if (new URL(url).pathname==='/_auth/callback') headers.set('sec-fetch-site','cross-site');
    else if (headers.has('origin') && !headers.has('sec-fetch-site')) headers.set('sec-fetch-site','same-origin');
    super(url,{...init,headers});
  }
}

const origin='https://portal.invalid', start='/_auth/login', callback='/_auth/callback', authorization='https://issuer.invalid/authorize';
const config={registered:true,origin,redirect:origin+callback,authorization,sessionTtlMs:60_000,requestTimeoutMs:10_000};
const browser='A'.repeat(43), envelope='abc..def.ghi.jkl';
const jar=`__Host-cassist-browser=${browser}; __Host-cassist-login=${envelope}`;
const identity=Object.freeze({environment:'fixture',group:'fixture',issuer:'https://issuer.invalid',subject:'synthetic'});

function setup({grant=true,advance=0,effective=false,bootstrap=false,query='?code=fixture'}={}) {
  let now=1_800_000_000_000, binds=0, grants=0;
  const ports={clock:()=>now,elapsed:()=>now-1_800_000_000_000,
    bind({stage,read}) {
      binds++;
      return {begin(value) {assert.equal(value.length,43);assert.equal(read(),null);assert.ok(stage(envelope));return authorization+'?synthetic=1';},
        complete(url,value) {assert.equal(url,origin+callback+query);assert.equal(value,browser);assert.equal(read(),envelope);return identity;}};
    },
    discard:async()=>false,
    async issueSession(proposal) {
      grants++;
      assert.deepEqual(Object.keys(proposal),['identity','browser','sessionId','expiresAt']);
      assert.equal(proposal.identity,identity); assert.equal(proposal.browser,browser);
      assert.equal(proposal.expiresAt,now+60_000); assert.equal(proposal.sessionId.length,43);
      now+=advance;
      if (grant instanceof Error) throw grant;
      return grant;
    },
  };
  let handle;
  if (effective) assert.equal(bindPortalEffectiveEdge(config,ports,fn=>{handle=fn;return fn;}),undefined);
  else if (bootstrap) assert.equal(bindPortalRawBrowserBinding(config,ports,fn=>{handle=fn;return fn;}),undefined);
  else handle=createPortalHttp(config,ports);
  return {handle,counts:()=>[binds,grants]};
}
const request=(target,method='GET',headers={},body)=>new Request(origin+target,{method,headers,body});

const session='B'.repeat(42)+'A', pairJar=`${jar}; __Host-cassist-session=${session}`;

test('explicit recovery is local opt-in; cookie presence selects only one private mode',async()=>{
  const path='/_auth/recover',target=callback+'?code=fixture';
  const inert=new Proxy({},{get(){assert.fail('inert port');}});
  bindPortalRawRecovery(config,inert,()=>assert.fail('not installed'));
  for(const f of [setup(),setup({bootstrap:true}),setup({effective:true})])
    assert.equal((await f.handle(request(path,'POST',{origin,cookie:pairJar}),path)).status,404);
  await cleanPairResponse(await pairSetup().handle(request(path,'POST',{origin,cookie:pairJar}),path));
  let handle,status='invalid',grant=false;
  const calls=[];
  bindPortalRawRecovery({...config,localQualification:true},{clock:()=>1_800_000_000_000,elapsed:()=>0,
    recoveryStatus(pair){calls.push('status');assert.deepEqual(pair,{browser,sessionId:session});return status;},
    bind(){calls.push('ordinary');return {complete(){return null;}};},
    issueSession(){assert.fail('ordinary issue');},discard:async()=>false,
    bindRecovery(scope,context,prior){calls.push('recovery');assert.equal(prior,session);return {
      begin(b){assert.equal(b,browser);assert.ok(scope.stage(envelope));return authorization+'?synthetic=1';},
      complete(url,b){assert.equal(url,origin+target);assert.equal(b,browser);assert.equal(scope.read(),envelope);return identity;}};},
    issueRecovery(witness,proposal){calls.push('issue');assert.equal(witness,identity);assert.deepEqual(Object.keys(proposal),['sessionId','expiresAt']);return grant;},
  },fn=>{handle=fn;});
  for (const [url,raw,method,source,code] of [[path+'?x=1',path+'?x=1','POST',origin,404],
    [path,undefined,'POST',origin,404],[path,'/_auth/%72ecover','POST',origin,404],
    [path,path,'GET',origin,303],[path,path,'POST','https://other.invalid',303]])
    assert.equal((await handle(request(url,method,{origin:source,cookie:pairJar}),raw)).status,code);
  assert.equal((await handle(request(path,'POST',{origin,cookie:pairJar,
    'content-type':'application/x-www-form-urlencoded','content-length':'0'},'nonempty'),path)).status,303);
  for(const cookie of [jar,`__Host-cassist-session=${session}`,pairJar+'; '+pairJar,pairJar.replace(session,'bad')])
    await cleanPairResponse(await handle(request(path,'POST',{origin,cookie}),path));
  await cleanPairResponse(await handle(request(start,'POST',{origin,cookie:pairJar}),start));
  assert.deepEqual(calls,[]);
  for(const value of ['current','unavailable',true]) {
    status=value;await cleanPairResponse(await handle(request(path,'POST',{origin,cookie:pairJar}),path));
  }
  assert.deepEqual(calls.splice(0),['status','status','status']);status='invalid';
  const response=await handle(request(path,'POST',{origin,cookie:pairJar}),path);
  assert.equal(response.headers.get('location'),authorization+'?synthetic=1');
  assert.deepEqual(response.headers.getSetCookie(),[`__Host-cassist-login=${envelope}; Max-Age=300; Path=/; Secure; HttpOnly; SameSite=Lax`]);
  assert.deepEqual(calls.splice(0),['status','recovery']);
  await cleanPairResponse(await handle(request(target,'GET',{cookie:jar}),target));
  await cleanPairResponse(await handle(request(target,'GET',{cookie:pairJar}),target));
  assert.deepEqual(calls.splice(0),['ordinary','recovery','issue']);
  grant=true;
  const done=await handle(request(target,'GET',{cookie:pairJar}),target);
  assert.equal(done.headers.getSetCookie().length,1);assert.match(done.headers.getSetCookie()[0],/^__Host-cassist-session=/);
});
function pairSetup(options={}) {
  let handle,now=1_800_000_000_000;
  const calls=[],outcomes=[],authCalls=[];
  const port=kind=>async (input,context)=>{
    assert.deepEqual(input,{browser,sessionId:session});assert.ok(Object.isFrozen(input));
    assert.ok(Object.isFrozen(context));assert.ok(!context.signal.aborted);
    calls.push(kind);
    if(options.port) return options.port(kind,context,()=>{now+=10_000;});
    return kind==='status'?'current':'revoked';
  };
  const install=options.unified?bindPortalRawRecovery:bindPortalRawPairActions;
  const recovery=options.unified?{localQualification:true,pairActions:true}:{};
  const auth=options.unified?Object.fromEntries(['bind','issueSession','discard','bindRecovery','recoveryStatus','issueRecovery']
    .map(name=>[name,()=>{authCalls.push(name);throw Error('unexpected authentication port');}])):{};
  assert.equal(install({...config,...recovery,...options.config},{clock:()=>now,elapsed:()=>now-1_800_000_000_000,
    ...auth,status:port('status'),logout:port('logout')},fn=>{assert.equal(handle,undefined);handle=fn;return fn;}),undefined);
  return {handle:(r,target,report=(...args)=>outcomes.push(args))=>handle(r,target,report),calls,outcomes,authCalls};
}
async function cleanPairResponse(r) {
  assert.equal(r.status,303);assert.deepEqual([...r.headers],[['cache-control','no-store'],['location',origin+'/'],['referrer-policy','no-referrer']]);
  assert.equal(await r.text(),'');
}

test('raw pair installer is private, fixed and inert by default',async()=>{
  const inert=new Proxy({},{get(){throw Error('unexpected port read');}});
  assert.equal(bindPortalRawPairActions({},inert,()=>assert.fail('unexpected install')),undefined);
  assert.equal(bindPortalRawPairActions(config,inert),undefined);
  assert.throws(()=>bindPortalRawPairActions(config,{},()=>assert.fail('unexpected install')),TypeError);
  const f=pairSetup();
  const ordinary=setup(),effective=setup({effective:true});
  for(const path of ['/_auth/status','/_auth/logout']) {
    const r=request(path,'POST',{origin,cookie:pairJar});
    assert.equal((await ordinary.handle(r,path)).status,404);
    assert.equal((await effective.handle(r,path)).status,404);
    await cleanPairResponse(await f.handle(request(path,'POST',{origin,cookie:pairJar,'content-type':'application/x-www-form-urlencoded'},''),path));
  }
  assert.deepEqual(f.calls,['status','logout']);assert.deepEqual(f.outcomes,[['status','current'],['logout','revoked']]);
});

test('qualified recovery can own both exact pair routes without registering a second handler',async()=>{
  const f=pairSetup({unified:true}), path='/_auth/logout', headers={origin,cookie:pairJar};
  const disabled=pairSetup({unified:true,config:{pairActions:false}});
  assert.equal((await disabled.handle(request(path,'POST',headers),path)).status,404);
  assert.deepEqual(disabled.calls,[]);
  for (const alias of [path+'?x=1','/x/..'+path,'/_auth/%6cogout'])
    assert.equal((await f.handle(request(alias,'POST',headers),alias)).status,404);
  for (const r of [request('/_auth/status','POST',headers),request(path,'GET',headers),
    request(path,'POST',{...headers,origin:'https://other.invalid'}),request(path,'POST',{origin,cookie:jar}),
    request(path,'POST',{...headers,'content-type':'application/x-www-form-urlencoded'},'x=1')])
    await cleanPairResponse(await f.handle(r,path));
  await cleanPairResponse(await f.handle(request(path,'POST',headers),path,null));
  const abort=new AbortController();abort.abort();
  await cleanPairResponse(await f.handle(new Request(origin+path,{method:'POST',headers,signal:abort.signal}),path));
  assert.deepEqual(f.calls,[]);assert.deepEqual(f.outcomes,[]);
  await cleanPairResponse(await f.handle(request('/_auth/status','POST',headers),'/_auth/status'));
  let rejected;
  await cleanPairResponse(await f.handle(request(path,'POST',headers),path,(...args)=>{
    rejected=args;
    return Promise.reject(Error('observer fault'));
  }));
  assert.deepEqual(f.calls,['status','logout']);
  assert.deepEqual(f.outcomes,[['status','current']]);assert.deepEqual(rejected,['logout','revoked']);
  const late=pairSetup({unified:true,port:(_kind,_ctx,advance)=>{advance();return 'current';}});
  await cleanPairResponse(await late.handle(request('/_auth/status','POST',headers),'/_auth/status'));
  assert.deepEqual(late.calls,['status']);assert.deepEqual(late.outcomes,[['status','unavailable']]);
  assert.deepEqual([...disabled.authCalls,...f.authCalls,...late.authCalls],[]);
});

test('raw pair actions reject aliases, absent or malformed pair and nonempty form before ports',async()=>{
  const f=pairSetup(),path='/_auth/logout',headers={origin,cookie:pairJar};
  for(const [r,target] of [
    [request(path,'GET',headers),path], [request(path,'POST',{...headers,origin:'https://other.invalid'}),path],
    [request(path,'POST',{cookie:pairJar}),path], [request(path+'?x=1','POST',headers),path+'?x=1'],
    [request(path+'#x','POST',headers),path], [request(path,'POST',headers),undefined],
    [request('/x/..'+path,'POST',headers),'/x/..'+path], [request('/_auth/%6cogout','POST',headers),'/_auth/%6cogout'],
    [request(path,'POST',{...headers,cookie:jar}),path], [request(path,'POST',{...headers,cookie:`__Host-cassist-session=${session}`}),path],
    [request(path,'POST',{...headers,cookie:pairJar+'; '+pairJar}),path],
    [request(path,'POST',{...headers,cookie:pairJar.replace(session,'malformed')}),path],
    [request(path,'POST',{...headers,'content-type':'application/x-www-form-urlencoded','content-length':'0'},'x=1'),path],
    [request(path,'POST',{...headers,'content-type':'text/plain'},''),path],
  ]) await cleanPairResponse(await f.handle(r,target));
  const abort=new AbortController();abort.abort();
  await cleanPairResponse(await f.handle(new Request(origin+path,{method:'POST',headers,signal:abort.signal}),path));
  assert.deepEqual(f.calls,[]);assert.deepEqual(f.outcomes,[]);
});

test('private outcomes normalize wrong, rejected, late and stalled actions without wire distinction or retry',async()=>{
  const path='/_auth/status',headers={origin,cookie:pairJar};
  for (const [port,expected] of [[()=> 'invalid','invalid'],[()=> 'unavailable','unavailable'],[()=> 'revoked','unavailable'],
    [()=> {throw Error('uncertain');},'unavailable'],[(_kind,_ctx,advance)=>{advance();return 'current';},'unavailable'],
    [()=>new Promise(()=>{}),'unavailable']]) {
    const f=pairSetup({port,config:{requestTimeoutMs:20}});
    await cleanPairResponse(await f.handle(request(path,'POST',headers),path));
    assert.deepEqual(f.calls,['status']);assert.deepEqual(f.outcomes,[['status',expected]]);
  }
  const f=pairSetup({config:{requestTimeoutMs:20}});
  const stalled=new Request(origin+path,{method:'POST',headers:{...headers,'content-type':'application/x-www-form-urlencoded'},
    body:new ReadableStream({pull(){}}),duplex:'half'});
  await cleanPairResponse(await f.handle(stalled,path));
  assert.deepEqual(f.calls,[]);assert.deepEqual(f.outcomes,[]);
  let release;
  const late=pairSetup({port:()=>new Promise(resolve=>{release=resolve;}),config:{requestTimeoutMs:20}});
  await cleanPairResponse(await late.handle(request(path,'POST',headers),path));
  release('current');await Promise.resolve();
  assert.deepEqual(late.calls,['status']);assert.deepEqual(late.outcomes,[['status','unavailable']]);
  const throwing=pairSetup();
  await cleanPairResponse(await throwing.handle(request(path,'POST',headers),path,()=>{throw Error('private observer fault');}));
  assert.deepEqual(throwing.calls,['status']);
  const mistaken=pairSetup();
  let rejectObserver,observations=0;
  await cleanPairResponse(await mistaken.handle(request(path,'POST',headers),path,()=>{
    observations++;
    return new Promise((_,reject)=>{rejectObserver=reject;});
  }));
  rejectObserver(Error('asynchronous observer fault'));
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(observations,1);assert.deepEqual(mistaken.calls,['status']);
});

test('private observers belong to each request despite reversed completion',async()=>{
  let release,entered;
  const started=new Promise(resolve=>{entered=resolve;});
  const f=pairSetup({port:kind=>kind==='status'?new Promise(resolve=>{release=resolve;entered();}):'revoked'});
  const seenA=[],seenB=[],headers={origin,cookie:pairJar};
  const pending=f.handle(request('/_auth/status','POST',headers),'/_auth/status',(...args)=>seenA.push(args));
  await started;
  await cleanPairResponse(await f.handle(request('/_auth/logout','POST',headers),'/_auth/logout',(...args)=>seenB.push(args)));
  assert.deepEqual(seenA,[]);assert.deepEqual(seenB,[['logout','revoked']]);
  release('invalid');await cleanPairResponse(await pending);
  assert.deepEqual(seenA,[['status','invalid']]);assert.deepEqual(f.outcomes,[]);
});

test('missing registration is inert and OIDC callback registration is exact',async()=>{
  const disabled=createPortalHttp({},new Proxy({},{get(){throw Error('unexpected port read');}}));
  assert.equal((await disabled(request(start),start)).status,404);
  const ports={bind(){},clock(){},elapsed(){},issueSession(){},discard(){}};
  for (const extra of [{redirect:origin+'/callback'},{origin:origin+'/'},{origin:'http://portal.invalid'},
    {authorization:authorization+'?new=1'},{sessionTtlMs:undefined},{requestTimeoutMs:undefined},{requestTimeoutMs:15_001}])
    assert.throws(()=>createPortalHttp({...config,...extra},ports),TypeError);
});

test('effective-edge installer is separate and does not expose a route or default attachment',async()=>{
  const inert=new Proxy({},{get(){throw Error('unexpected port read');}});
  assert.equal(bindPortalEffectiveEdge(config,inert),undefined);
  assert.equal(bindPortalEffectiveEdge({},inert,()=>assert.fail('unexpected installation')),undefined);
  const ports={bind(){},clock(){},elapsed(){},issueSession(){},discard(){}};
  assert.throws(()=>bindPortalEffectiveEdge({...config,redirect:origin+'/callback'},ports,()=>assert.fail('unexpected installation')),TypeError);
  const raw=setup();
  assert.equal((await raw.handle(request(start,'POST',{origin}))).status,404);
  assert.deepEqual(raw.counts(),[0,0]);
});

test('effective-edge admission rejects visible path/origin aliases without header or raw-target fallback',async()=>{
  const f=setup({effective:true}), url=callback+'?code=fixture';
  const spoof={host:'portal.invalid',forwarded:'host=portal.invalid;proto=https','x-forwarded-host':'portal.invalid',
    'x-forwarded-proto':'https','x-original-url':origin+url,cookie:jar};
  for (const [input,status] of [
    [new Request('https://other.invalid'+url,{headers:spoof}),404],
    [new Request('https://portal.invalid:444'+url,{headers:spoof}),404],
    [new Request('http://portal.invalid'+url,{headers:spoof}),404],
    [request('/_auth/%63allback?code=fixture','GET',spoof),404],
    [request('//_auth/callback?code=fixture','GET',spoof),404],
    [request('/_auth/callback/?code=fixture','GET',spoof),404],
    [request('/_AUTH/callback?code=fixture','GET',spoof),404],
    [request(start+'?next=anything','POST',{origin}),404],
    [request(url+'#fixture','GET',spoof),404],
    [request(url+'a'.repeat(4096),'GET',spoof),404],
    [request(url,'POST',spoof),405],
    [request(start,'POST',{...spoof,origin:'https://other.invalid'}),403],
    [request(url,'GET',{cookie:jar+'; '+jar}),303],
    [request(url,'GET',{cookie:`${jar}; __Host-cassist-session=${browser}`}),303],
  ]) {
    const r=await f.handle(input, url); // second argument cannot substitute for effective admission
    assert.equal(r.status,status);assert.equal(r.headers.getSetCookie().length,0);
    assert.equal(r.headers.get('cache-control'),'no-store');assert.equal(r.headers.get('referrer-policy'),'no-referrer');
  }
  assert.deepEqual(f.counts(),[0,0]);
});

test('effective-edge uses the same form and session boundary, preserves effective serialized query without decoding',async()=>{
  const query='?code=fixture%2Bvalue&state=%41%42';
  const f=setup({effective:true,query});
  const login=await f.handle(request(start,'POST',{origin,'content-type':'application/x-www-form-urlencoded'},''));
  assert.equal(login.headers.get('location'),authorization+'?synthetic=1');
  assert.equal(login.headers.getSetCookie().length,2);
  const effective=request('/x/../'+callback.slice(1)+query,'GET',{cookie:jar});
  assert.equal(effective.url,origin+callback+query); // Fetch has already collapsed the dot segment.
  const result=await f.handle(effective);
  assert.equal(result.headers.get('location'),origin+'/');assert.equal(result.headers.getSetCookie().length,1);
  assert.deepEqual(f.counts(),[2,1]);
  const denied=setup({effective:true,query,grant:false});
  assert.equal((await denied.handle(effective)).headers.getSetCookie().length,0);
  assert.deepEqual(denied.counts(),[1,1]);
});

test('exact trusted request target, origin, method, and bounded cookies before touching ports',async()=>{
  const f=setup();
  const url=callback+'?code=fixture';
  for (const [input,target,status] of [
    [request(start),start,405],[request(url,'POST'),url,405],[request(start,'POST'),start,403],
    [request(start,'POST',{origin},'unneeded'),start,403],[request(start,'POST',{origin:'https://other.invalid'}),start,403],
    [new Request('https://other.invalid'+url,{headers:{host:'portal.invalid','x-forwarded-host':'portal.invalid',cookie:jar}}),url,404],
    [request('/x/../'+url.slice(1)),'/x/../'+url.slice(1),404],
    [request('/_auth/%63allback?code=fixture'),'/_auth/%63allback?code=fixture',404],
    [request(url),undefined,404],[request(url+'#secret'),url+'#secret',404],
    [request(url+'a'.repeat(4096)),url+'a'.repeat(4096),404],
    [request(url,'GET',{cookie:jar+'; '+jar}),url,303],
    [request(url,'GET',{cookie:jar+', '+jar}),url,303],
    [request(url,'GET',{cookie:jar+'; overflow='+ 'a'.repeat(8192)}),url,303],
    [request(url,'GET',{cookie:`__Host-cassist-browser=${'B'.repeat(43)}; __Host-cassist-login=${envelope}`}),url,303],
    [request(url,'GET',{cookie:`${jar}; __Host-cassist-session=${browser}`}),url,303],
    [request(start,'POST',{origin,cookie:`__Host-cassist-session=${browser}`}),start,303],
  ]) {
    const r=await f.handle(input,target);
    assert.equal(r.status,status);
    assert.ok(!r.headers.has('set-cookie'));
    assert.equal(r.headers.get('cache-control'),'no-store');
    assert.equal(r.headers.get('referrer-policy'),'no-referrer');
  }
  assert.deepEqual(f.counts(),[0,0]);
});

test('login sets transient host-only cookies; only definite fresh session commit sets a callback cookie',async()=>{
  const f=setup();
  const started=await f.handle(request(start,'POST',{origin}),start);
  assert.equal(started.status,303);
  assert.equal(started.headers.get('location'),authorization+'?synthetic=1');
  const set=started.headers.getSetCookie();
  assert.equal(set.length,2);
  assert.ok(set.every(x=>x.endsWith('Max-Age=300; Path=/; Secure; HttpOnly; SameSite=Lax')));
  const url=callback+'?code=fixture';
  const complete=()=>request(url,'GET',{cookie:jar});
  const r=await f.handle(complete(),url);
  assert.equal(r.headers.get('location'),origin+'/');
  assert.equal(r.headers.getSetCookie().length,1);
  assert.match(r.headers.getSetCookie()[0],/^__Host-cassist-session=[A-Za-z0-9_-]{43}; Max-Age=60; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  for (const options of [{grant:false},{grant:{ok:true}},{grant:Error('ambiguous')},{advance:60_000},{advance:-1}]) {
    const fixture=setup(options), denied=await fixture.handle(complete(),url);
    assert.equal(denied.headers.get('location'),origin+'/');
    assert.equal(denied.headers.getSetCookie().length,0);
    assert.deepEqual(fixture.counts(),[1,1]);
  }
});

test('private raw ordinary bootstrap is opt-in, inert before a bound deliberate start',async()=>{
  const inert=new Proxy({},{get(){throw Error('unexpected port read');}});
  assert.equal(bindPortalRawBrowserBinding({},inert,()=>assert.fail('unexpected install')),undefined);
  assert.equal(bindPortalRawBrowserBinding(config,inert),undefined);
  assert.throws(()=>bindPortalRawBrowserBinding(config,{},()=>assert.fail('unexpected install')),TypeError);
  const f=setup({bootstrap:true});
  const url=callback+'?code=fixture';
  const login=(cookie)=>f.handle(request(start,'POST',{origin,...(cookie?{cookie}:{})}),start);
  const initial=await login();
  assert.equal(initial.status,303);assert.equal(initial.headers.get('location'),origin+'/');
  assert.equal(initial.headers.get('cache-control'),'no-store');assert.equal(initial.headers.get('referrer-policy'),'no-referrer');
  const first=initial.headers.getSetCookie();assert.equal(first.length,1);
  assert.match(first[0],/^__Host-cassist-browser=[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]; Max-Age=300; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  assert.deepEqual(f.counts(),[0,0]);
  const competing=await login(); // another first action, or browser dropped/expired the cookie
  assert.notEqual(competing.headers.getSetCookie()[0],first[0]);
  const partial=await login(`__Host-cassist-login=${envelope}`);
  assert.equal(partial.headers.get('location'),origin+'/');
  assert.equal(partial.headers.getSetCookie().length,1);
  assert.match(partial.headers.getSetCookie()[0],/^__Host-cassist-browser=.*; Max-Age=300; Path=\/; Secure; HttpOnly; SameSite=Lax$/);
  assert.deepEqual(f.counts(),[0,0]);
  const binder=first[0].split(';')[0];
  for (const [input,target] of [[request(start),start],[request(start,'POST'),start],
    [request(start,'POST',{origin},'x'),start],[request('/x/..'+start,'POST',{origin}),'/x/..'+start],
    [request(start,'POST',{origin}),undefined],[request(url,'GET',{}),url],
    [request(url,'GET',{cookie:binder}),url],
    [request(url,'GET',{cookie:`__Host-cassist-login=${envelope}`}),url]]) {
    assert.equal((await f.handle(input,target)).headers.getSetCookie().length,0);
  }
  for(const cookie of [`__Host-cassist-session=${session}`,`${binder}; __Host-cassist-session=${session}`,
    `${binder}; __Host-cassist-session=malformed`,`${binder}; ${binder}`,'__Host-cassist-browser=malformed']) {
    await cleanPairResponse(await login(cookie));
  }
  assert.deepEqual(f.counts(),[0,0]);
  for (const cookie of [binder,`${binder}; __Host-cassist-login=${envelope}`]) {
    const started=await login(cookie);
    assert.equal(started.headers.get('location'),authorization+'?synthetic=1');
    assert.deepEqual(started.headers.getSetCookie(),[
      `${binder}; Max-Age=86718; Path=/; Secure; HttpOnly; SameSite=Lax`,
      `__Host-cassist-login=${envelope}; Max-Age=300; Path=/; Secure; HttpOnly; SameSite=Lax`]);
  }
  assert.deepEqual(f.counts(),[2,0]);
  assert.equal((await f.handle(request(url,'GET',{cookie:`${jar}; __Host-cassist-session=${session}`}),url)).headers.getSetCookie().length,0);
  assert.deepEqual(f.counts(),[2,0]);
  const complete=await f.handle(request(url,'GET',{cookie:jar}),url);
  assert.equal(complete.headers.getSetCookie().length,1);
  assert.match(complete.headers.getSetCookie()[0],/^__Host-cassist-session=/);
  assert.deepEqual(f.counts(),[3,1]);
});

test('private ordinary bootstrap and bound stage refuse abort, late or invalid initiation',async()=>{
  for (const mode of ['abort','wall','elapsed','late','invalid','unstaged']) {
    const abort=new AbortController();let now=1_800_000_000_000,tick=0,calls=0,finish;
    const pending=new Promise(resolve=>{finish=resolve;});
    let handle;
    bindPortalRawBrowserBinding({...config,requestTimeoutMs:20},{clock:()=>now,elapsed:()=>tick,
      bind({stage}) {calls++;return {begin(){
        if(mode!=='unstaged') assert.ok(stage(envelope));
        if(mode==='wall') now--;
        if(mode==='elapsed') tick+=20;
        if(mode==='late') return pending;
        return mode==='invalid'?origin+'/':authorization+'?synthetic=1';
      }};},issueSession(){assert.fail('unexpected issue');},discard(){assert.fail('unexpected discard');}},fn=>{handle=fn;});
    if(mode==='abort') abort.abort();
    const headers={origin,...(mode==='abort'?{}:{cookie:`__Host-cassist-browser=${browser}`})};
    const response=await handle(new Request(origin+start,{method:'POST',headers,signal:abort.signal}),start);
    assert.equal(response.headers.getSetCookie().length,0);
    finish(authorization+'?synthetic=1');
    assert.equal(calls,mode==='abort'?0:1);
  }
  for (const mode of ['wall','elapsed']) {
    let reads=0,handle;
    const now=1_800_000_000_000;
    bindPortalRawBrowserBinding({...config,requestTimeoutMs:20},{
      clock:()=>now-(mode==='wall'&&reads>0?1:0),
      elapsed:()=>{reads++;return mode==='elapsed'&&reads>1?20:0;},
      bind(){assert.fail('unexpected bind');},issueSession(){assert.fail('unexpected issue');},discard(){assert.fail('unexpected discard');},
    },fn=>{handle=fn;});
    await cleanPairResponse(await handle(request(start,'POST',{origin}),start));
  }
});

test('top-level empty form accepts a zero-byte stream, rejects bytes despite claimed length zero',async()=>{
  const f=setup(), headers={origin,'content-type':'application/x-www-form-urlencoded','content-length':'0'};
  const ok=await f.handle(request(start,'POST',headers,''),start);
  assert.equal(ok.headers.get('location'),authorization+'?synthetic=1');
  assert.equal(ok.headers.getSetCookie().length,2);
  const bad=await f.handle(request(start,'POST',headers,'x'),start);
  assert.equal(bad.status,403);
  assert.equal(bad.headers.getSetCookie().length,0);
  assert.deepEqual(f.counts(),[1,0]);
});

test('late, canceled or nonmonotonic ports never emit a cookie or retry issuance',async()=>{
  const url=callback+'?code=fixture';
  for (const kind of ['late-bind','late-issue','elapsed','regress','abort']) {
    const control=new AbortController();
    let now=1_800_000_000_000, tick=0, attempts=0, finish;
    const pending=new Promise(resolve=>{finish=resolve;});
    const adapter={complete:()=>identity};
    let seen;
    const handle=createPortalHttp({...config,requestTimeoutMs:25},{clock:()=>now,elapsed:()=>tick,
      bind(_ports,context) {
        seen=context;
        assert.deepEqual([context.deadline,context.elapsedDeadline],[now+25,25]);
        return kind==='late-bind'?pending:adapter;
      },
      discard:async()=>false,issueSession(_proposal,context) {
        attempts++;assert.equal(context,seen);
        if (kind==='late-issue') return pending;
        if (kind==='elapsed') tick=25;
        if (kind==='regress') now--;
        if (kind==='abort') control.abort();
        return true;
      },
    });
    const r=await handle(new Request(origin+url,{headers:{cookie:jar},signal:control.signal}),url);
    assert.ok(seen.signal.aborted);
    assert.equal(r.headers.getSetCookie().length,0);
    assert.equal(r.headers.get('location'),origin+'/');
    finish(kind==='late-bind'?adapter:true); // a committed-but-late result cannot revise the returned response
    await Promise.resolve();
    assert.equal(attempts,kind==='late-bind'?0:1);
    assert.equal(r.headers.getSetCookie().length,0);
  }
});

test('every changing request must come from the portal\'s own pages: exact Origin and same-origin fetch site',async()=>{
  const foreign=[{origin,'sec-fetch-site':''},{origin,'sec-fetch-site':'same-site'},{origin,'sec-fetch-site':'cross-site'},{origin,'sec-fetch-site':'none'},
    {origin,'sec-fetch-site':'Same-Origin'},{origin,'sec-fetch-site':'same-origin, same-origin'},
    {'sec-fetch-site':'same-origin'},{origin:'null','sec-fetch-site':'same-origin'},{origin:'https://cast.portal.invalid','sec-fetch-site':'same-origin'}];
  // Built without the test default, exactly as listed.
  const raw=(path,headers)=>new globalThis.Request(origin+path,{method:'POST',headers});
  let work=0;
  const touch=()=>{work++;return 'unavailable';};
  const time={clock:()=>1_800_000_000_000,elapsed:()=>0};
  const portal=createPortalHttp(config,{...time,bind:touch,issueSession:touch,discard:touch});
  let pair;bindPortalRawPairActions(config,{...time,status:touch,logout:touch},handler=>{pair=handler;});
  for (const headers of foreign) {
    assert.equal((await portal(raw(start,headers),start)).status,403,JSON.stringify(headers));
    for (const path of ['/_auth/status','/_auth/logout'])
      await cleanPairResponse(await pair(raw(path,{...headers,cookie:pairJar}),path,()=>assert.fail('foreign request reported')));
  }
  // The other installers: first binding, recovery, and one handler for all.
  let first,all;
  bindPortalRawBrowserBinding(config,{...time,bind:touch,issueSession:touch,discard:touch},handler=>{first=handler;});
  bindPortalRawRecovery({...config,localQualification:true,pairActions:true},{...time,bind:touch,issueSession:touch,discard:touch,
    bindRecovery:touch,recoveryStatus:touch,issueRecovery:touch,status:touch,logout:touch},handler=>{all=handler;});
  for (const headers of foreign) {
    const refused=await first(raw(start,headers),start);
    assert.equal(refused.status,403);assert.equal(refused.headers.getSetCookie().length,0);
    assert.equal((await all(raw(start,{...headers,cookie:pairJar}),start)).status,403);
    for (const path of ['/_auth/recover','/_auth/status','/_auth/logout'])
      await cleanPairResponse(await all(raw(path,{...headers,cookie:pairJar}),path,()=>assert.fail('foreign request reported')));
  }
  // An old browser sends no Sec-Fetch-Site: refused too, with a page that says so.
  for (const [handle,path,title] of [[portal,start,'This browser is too old'],[first,start,'This browser is too old'],
    [all,'/_auth/recover','This browser is too old'],[all,'/_auth/status','This browser is too old'],
    [pair,'/_auth/logout','You have not been signed out'],[all,'/_auth/logout','You have not been signed out']]) {
    const texts=[];
    for (const cookie of [pairJar,undefined]) {
      const page=await handle(raw(path,{origin,...(cookie?{cookie}:{})}),path,()=>assert.fail('refused request reported'));
      assert.equal(page.status,403);assert.equal(page.headers.getSetCookie().length,0);
      assert.equal(page.headers.get('cache-control'),'no-store');assert.match(page.headers.get('content-security-policy'),/^default-src 'none'/);
      texts.push(await page.text());
    }
    assert.ok(texts[0].includes(`<h1>${title}</h1>`));assert.equal(texts[0],texts[1],'the same with and without cookies');
    assert.ok(!texts[0].includes(session) && !/<script|<style| on[a-z]+=/i.test(texts[0]));
  }
  assert.equal(work,0);
  const own={origin,'sec-fetch-site':'same-origin'};
  await portal(raw(start,own),start);assert.equal(work,1);
  await pair(raw('/_auth/logout',{...own,cookie:pairJar}),'/_auth/logout',()=>{});assert.equal(work,2);
});

test('a session is either sent as a cookie or discarded, never both and never neither',async()=>{
  const url=callback+'?code=fixture', t0=1_800_000_000_000;
  const cases={sent:true,refused:false,unclear:Error('lost answer'),late:true,elapsed:true,backwards:true,cancelled:true,short:true};
  for (const mode of ['ordinary','recovery']) for (const [kind,result] of Object.entries(cases)) {
    let now=t0,tick=0,proposed,handle;const discarded=[],control=new AbortController();
    const issue=proposal=>{
      proposed=proposal.sessionId;
      if (kind==='late') now+=10_000;
      if (kind==='elapsed') tick+=10_000;
      if (kind==='backwards') now--;
      if (kind==='cancelled') control.abort();
      if (kind==='short') now+=9_999; // still in time, but less than a second of the session is left
      if (result instanceof Error) throw result;
      return result;
    };
    const ports={clock:()=>now,elapsed:()=>tick,bind:()=>({complete:()=>identity}),bindRecovery:()=>({complete:()=>identity}),
      recoveryStatus(){},issueSession:issue,issueRecovery:(_identity,proposal)=>issue(proposal),
      async discard(sessionId){discarded.push(sessionId);if (kind==='refused') throw Error('storage');return true;}};
    const own={...config,...(kind==='short'?{sessionTtlMs:10_500}:{})};
    if (mode==='recovery') bindPortalRawRecovery({...own,localQualification:true},ports,fn=>{handle=fn;});
    else handle=createPortalHttp(own,ports);
    const response=await handle(new Request(origin+url,{headers:{cookie:mode==='recovery'?pairJar:jar},signal:control.signal}),url);
    const sent=response.headers.getSetCookie().map(x=>x.split(';')[0].split('=')[1]);
    assert.equal(response.status,303);assert.match(proposed,/^[A-Za-z0-9_-]{43}$/);
    assert.deepEqual([sent,discarded],kind==='sent'?[[proposed],[]]:[[],[proposed]],`${mode} ${kind}`);
  }
});

test('the same-page check stands alone: only the exact Origin with same-origin passes',()=>{
  const own=headers=>ownPage(new globalThis.Request(origin+'/billing',{method:'POST',headers}),origin);
  assert.equal(own({origin,'sec-fetch-site':'same-origin'}),true);
  for (const headers of [{},{origin},{'sec-fetch-site':'same-origin'},{origin:'null','sec-fetch-site':'same-origin'},
    {origin:'https://other.invalid','sec-fetch-site':'same-origin'},...['','none','same-site','cross-site','Same-Origin'].map(site=>({origin,'sec-fetch-site':site}))])
    assert.equal(own(headers),false,JSON.stringify(headers));
});

test('a revocation that does not answer holds the response back for one second, not longer',async()=>{
  const url=callback+'?code=fixture';let asked=0;
  const handle=createPortalHttp(config,{clock:()=>1_800_000_000_000,elapsed:()=>0,bind:()=>({complete:()=>identity}),
    issueSession:()=>false,discard(){asked++;return new Promise(()=>{});}});
  // Instead of waiting: the limit is asked for once and then let go at once.
  const real=globalThis.setTimeout, limits=[];globalThis.setTimeout=(act,ms)=>{limits.push(ms);return real(act,ms===1000?0:ms);};
  let response;
  try {response=await handle(request(url,'GET',{cookie:jar}),url);} finally {globalThis.setTimeout=real;}
  assert.equal(asked,1);assert.equal(response.status,303);assert.equal(response.headers.getSetCookie().length,0);
  assert.deepEqual(limits,[config.requestTimeoutMs,1000]);
});
