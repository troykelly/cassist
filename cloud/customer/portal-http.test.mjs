// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import test from 'node:test';
import {createPortalHttp,bindPortalEffectiveEdge} from './portal-http.mjs';

const origin='https://portal.invalid', start='/_auth/login', callback='/_auth/callback', authorization='https://issuer.invalid/authorize';
const config={registered:true,origin,redirect:origin+callback,authorization,sessionTtlMs:60_000,requestTimeoutMs:10_000};
const browser='A'.repeat(43), envelope='abc..def.ghi.jkl';
const jar=`__Host-cassist-browser=${browser}; __Host-cassist-login=${envelope}`;
const identity=Object.freeze({environment:'fixture',group:'fixture',issuer:'https://issuer.invalid',subject:'synthetic'});

function setup({grant=true,advance=0,effective=false,query='?code=fixture'}={}) {
  let now=1_800_000_000_000, binds=0, grants=0;
  const ports={clock:()=>now,elapsed:()=>now-1_800_000_000_000,
    bind({stage,read}) {
      binds++;
      return {begin(value) {assert.equal(value.length,43);assert.equal(read(),null);assert.ok(stage(envelope));return authorization+'?synthetic=1';},
        complete(url,value) {assert.equal(url,origin+callback+query);assert.equal(value,browser);assert.equal(read(),envelope);return identity;}};
    },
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
  else handle=createPortalHttp(config,ports);
  return {handle,counts:()=>[binds,grants]};
}
const request=(target,method='GET',headers={},body)=>new Request(origin+target,{method,headers,body});

test('missing registration is inert and OIDC callback registration is exact',async()=>{
  const disabled=createPortalHttp({},new Proxy({},{get(){throw Error('unexpected port read');}}));
  assert.equal((await disabled(request(start),start)).status,404);
  const ports={bind(){},clock(){},elapsed(){},issueSession(){}};
  for (const extra of [{redirect:origin+'/callback'},{origin:origin+'/'},{origin:'http://portal.invalid'},
    {authorization:authorization+'?new=1'},{sessionTtlMs:undefined},{requestTimeoutMs:undefined},{requestTimeoutMs:15_001}])
    assert.throws(()=>createPortalHttp({...config,...extra},ports),TypeError);
});

test('effective-edge installer is separate and does not expose a route or default attachment',async()=>{
  const inert=new Proxy({},{get(){throw Error('unexpected port read');}});
  assert.equal(bindPortalEffectiveEdge(config,inert),undefined);
  assert.equal(bindPortalEffectiveEdge({},inert,()=>assert.fail('unexpected installation')),undefined);
  const ports={bind(){},clock(){},elapsed(){},issueSession(){}};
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
      issueSession(_proposal,context) {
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
