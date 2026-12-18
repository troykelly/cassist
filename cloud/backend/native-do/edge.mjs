// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { createPrivateAppAdmission } from '../remote-browse-wss/app-admission.mjs';

const origin='https://fixture.invalid';
// Loopback-only adapter: substitute https for the lack of TLS in this fixture.
// Do not reconstruct a production Request or infer ingress qualification this way.
const inputFor = request => ({url:request.url.replace(/^http:/,'https:'),method:request.method,
  headers:request.headers,body:request.body});

// Installed as a distinct HTTP/1 loopback listener, with a private namespace
// binding. No request-derived authority reaches the resolver or selects an ID.
// This finite in-isolate fixture cap is NOT an aggregate production budget.
let pending=0, attempts=4;
export default {fetch(request,env) {
  const run=createPrivateAppAdmission({origin,wallClock:Date.now,qualifyHttp1:()=>true,
    acquire:()=>{
      if (pending>=2 || attempts===0) return null;
      attempts--;
      pending++;
      return ()=>{pending--;};
    },
    resolve:()=>{
      const owner=env.RELAY.getByName('native-relay');
      return ()=>owner.fetch(request);
    }});
  return run(inputFor(request));
}};

export async function observeEdge(request) {
  const calls=[];
  const input=inputFor(request);
  const run=createPrivateAppAdmission({origin,wallClock:Date.now,
    qualifyHttp1:()=>{calls.push('profile');return true;},
    acquire:()=>{calls.push('admit');return ()=>calls.push('release');},
    resolve:()=>{calls.push('resolve');return ()=>{calls.push('dispatch');return {status:403};};}});
  const result=await run(input);
  return Response.json({status:result.status,calls,pathCanonical:new URL(request.url).pathname==='/v1/app',
    // Synthetic raw path evidence only; never echo arbitrary URL or headers.
    rawCanonical:input.url==='https://fixture.invalid/v1/app',
    rawDotSegment:input.url==='https://fixture.invalid/not-app/../v1/app',
    visible:['connection','upgrade','sec-websocket-key','sec-websocket-version','sec-websocket-protocol','origin','cookie',
      'sec-websocket-extensions','content-length','transfer-encoding'].filter(key=>request.headers.has(key)),
    mergedAuth:request.headers.get('authorization')?.includes(',') ?? false});
}
