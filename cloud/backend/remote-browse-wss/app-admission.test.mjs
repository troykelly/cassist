// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import test from 'node:test';
import { createPrivateAppAdmission } from './app-admission.mjs';
import { syntheticProof } from './synthetic-proof.test-helper.mjs';

const origin='https://fixture.invalid';
const {token}=await syntheticProof({environment:'test',tenant:'test',registration:'test',route:'test'},'app',1,110);
const base={connection:'Upgrade',upgrade:'websocket','sec-websocket-key':'dGhlIHNhbXBsZSBub25jZQ==',
  'sec-websocket-version':'13','sec-websocket-protocol':'cassist.app.v1',authorization:`Bearer ${token}`};
const request=(path='/v1/app',headers=base)=>new Request(origin+path,{headers});
function fixture({qualified=true,admit=true,route=true,expire=false,fail=false,status=101}={}) {
  let now=100;
  const calls=[];
  const run=createPrivateAppAdmission({origin,wallClock:()=>now,
    qualifyHttp1(...args){assert.deepEqual(args,[]);calls.push('profile');return qualified;},
    acquire(...args){assert.deepEqual(args,[]);calls.push('budget');return admit?()=>calls.push('release'):null;},
    async resolve(...args){assert.deepEqual(args,[]);calls.push('route');if (expire) now=110;
      return route?req=>{assert.equal(req.url,`${origin}/v1/app`);calls.push('dispatch');if (fail) throw Error('synthetic');return {status};}:null;}});
  return {run,calls};
}

test('malformed observable inputs do not even contact admission or resolver',async()=>{
  const {run,calls}=fixture();
  for (const [header,value] of Object.entries({origin:'https://fixture.invalid',cookie:'x=y','sec-websocket-extensions':'permessage-deflate',
    'content-length':'0','transfer-encoding':'chunked','sec-websocket-version':'12','sec-websocket-key':'not-a-key',
    'sec-websocket-protocol':'cassist.app.v1, cassist.app.v1',connection:'keep-alive, Upgrade',upgrade:'websocket, websocket',authorization:`Bearer ${token}, Bearer ${token}`}))
    assert.equal((await run(request('/v1/app',{...base,[header]:value}))).status,403);
  for (const path of ['/v1/app?','/v1/app?x=1','/v1/%61pp','/v1/app/','/v1/app#','/v1/app#fragment']) assert.equal((await run(request(path))).status,403);
  for (const url of ['https://wrong.invalid/v1/app','http://fixture.invalid/v1/app','https://fixture.invalid:444/v1/app'])
    assert.equal((await run(new Request(url,{headers:base}))).status,403);
  assert.equal((await run(new Request(origin+'/v1/app',{method:'POST',headers:base,body:'x'}))).status,403);
  assert.deepEqual(calls,[]);
});

test('qualified ingress admits budget before trusted route and releases exactly once',async()=>{
  for (const [opts, trail] of [[{qualified:false},['profile']],[{admit:false},['profile','budget']],
    [{route:false},['profile','budget','route','release']],[{expire:true},['profile','budget','route','release']],
    [{fail:true},['profile','budget','route','dispatch','release']],[{status:302},['profile','budget','route','dispatch','release']],
    [{},['profile','budget','route','dispatch','release']]]) {
    const {run,calls}=fixture(opts);
    const response=await run(request());
    assert.equal(response.status,Object.keys(opts).length?403:101);
    assert.deepEqual(calls,trail);
    if (response.status!==101) assert.equal(response.headers.get('cache-control'),'no-store');
  }
});
