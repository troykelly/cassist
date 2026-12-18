// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { createPrivateAppAdmission } from '../remote-browse-wss/app-admission.mjs';

// Loopback-only adapter: substitute https for the lack of TLS in this fixture.
// Do not reconstruct a production Request or infer ingress qualification this way.
export async function observeEdge(request) {
  const calls=[];
  const input={url:request.url.replace(/^http:/,'https:'),method:request.method,headers:request.headers,body:request.body};
  const run=createPrivateAppAdmission({origin:'https://fixture.invalid',wallClock:Date.now,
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
