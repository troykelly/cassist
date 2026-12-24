// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Synthetic issuer only. No network, real accounts, or persistent storage.
import { createPortalOidc } from './portal-oidc.mjs';
import { exercisePortalTransaction } from './portal-transaction.exercise.mjs';

function check(ok) { if (!ok) throw Error('portal qualification failed'); }
const issuer='https://issuer.invalid', redirect='https://portal.invalid/_auth/callback';
const config=Object.freeze({registered:true,issuer,discovery:issuer+'/.well-known/openid-configuration',
  authorization:issuer+'/authorize',token:issuer+'/token',jwks:issuer+'/keys',redirect,
  environment:'test',group:'group',clientId:'portal',clientSecret:'synthetic-secret',algorithm:'ES256',clientAuth:'client_secret_basic'});
const encode = value => btoa(String.fromCharCode(...new TextEncoder().encode(JSON.stringify(value))))
  .replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
const bytes64 = bytes=>btoa(String.fromCharCode(...new Uint8Array(bytes))).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
const browser='A'.repeat(43), otherBrowser='B'.repeat(43);

export async function exercisePortalOidc(compose) {
  const key = await crypto.subtle.generateKey({name:'ECDSA',namedCurve:'P-256'},true,['sign','verify']);
  const jwk = {...await crypto.subtle.exportKey('jwk',key.publicKey),kid:'synthetic',alg:'ES256',use:'sig'};
  const baseline=Date.now();
  function fixture(mode='valid') {
    let now=baseline, nextCode=0;
    const records=new Map(), issued=new Map(), counts={discovery:0,token:0,jwks:0,put:0,take:0};
    const equalScope = (a,b)=>JSON.stringify(a)===JSON.stringify(b);
    const ports={clock:()=>now,
      put(tx) {counts.put++;if (records.has(tx.state)) return false;records.set(tx.state,tx);return true;},
      take({scope,browser,state,now:checked}) {
        counts.take++;
        const tx=records.get(state);
        if (!tx || tx.browser!==browser || !equalScope(tx.scope,scope) || tx.until<=checked) return null;
        records.delete(state);
        if (mode==='ambiguous') throw Error('synthetic lost commit response');
        if (mode==='elapsed-at-take') now=tx.until;
        return tx;
      },
      async network(url,opts) {
        check(opts.redirect==='manual'); // Cloudflare refuses 'error' before it sends anything
        if (String(url)===config.discovery) {
          counts.discovery++;
          check(opts.method==='GET');
          const metadata={issuer,authorization_endpoint:config.authorization,token_endpoint:config.token,jwks_uri:config.jwks,
            response_types_supported:['code'],grant_types_supported:['authorization_code'],subject_types_supported:['pairwise'],
            code_challenge_methods_supported:['S256'],id_token_signing_alg_values_supported:['ES256'],token_endpoint_auth_methods_supported:['client_secret_basic']};
          if (mode==='endpoint') metadata.token_endpoint='https://other.invalid/token';
          if (mode==='large') return new Response(' '.repeat(16385),{headers:{'content-type':'application/json'}});
          if (mode==='redirect') return Response.redirect('https://other.invalid/',302);
          // A redirect is refused even if it carries a good answer.
          return Response.json(metadata,{status:mode==='redirect-json'?302:200});
        }
        if (String(url)===config.jwks) {
          counts.jwks++;
          if (mode==='key') return Response.json({keys:[]});
          return Response.json({keys:[jwk]});
        }
        check(String(url)===config.token && opts.method==='POST');
        counts.token++;
        const body=new URLSearchParams(opts.body);
        const tx=issued.get(body.get('code'));
        check(body.get('redirect_uri')===redirect && body.get('grant_type')==='authorization_code' &&
          !!tx && body.get('code_verifier')?.length===43);
        check(bytes64(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(body.get('code_verifier'))))===tx.challenge);
        issued.delete(body.get('code'));
        const claims={iss:issuer,sub:'synthetic-sub',aud:'portal',iat:Math.floor(baseline/1000),exp:Math.floor(baseline/1000)+120,nonce:tx.nonce};
        if (mode==='nonce') claims.nonce='wrong';
        if (mode==='aud') claims.aud='other-client';
        if (mode==='azp') claims.azp='other-client';
        if (mode==='issuer') claims.iss='https://other.invalid';
        if (mode==='expired') claims.exp=claims.iat-60;
        const input=`${encode({alg:'ES256',kid:'synthetic'})}.${encode(claims)}`;
        const signature = new Uint8Array(await crypto.subtle.sign({name:'ECDSA',hash:'SHA-256'},key.privateKey,new TextEncoder().encode(input)));
        if (mode==='signature') signature[0]^=1;
        const valid = await crypto.subtle.verify({name:'ECDSA',hash:'SHA-256'},key.publicKey,signature,new TextEncoder().encode(input));
        check(valid===(mode!=='signature'));
        return Response.json({access_token:'synthetic-access-token',token_type:'Bearer',id_token:`${input}.${bytes64(signature)}`});
      }};
    const request = overrides => createPortalOidc(config,{...ports,...overrides});
    const adapter=request();
    function authorize(url) {
      if (url===null) return null;
      const u=new URL(url),nonce=u.searchParams.get('nonce'),challenge=u.searchParams.get('code_challenge');
      check(u.origin+u.pathname===config.authorization && u.searchParams.get('scope')==='openid' &&
        u.searchParams.get('client_id')==='portal' && u.searchParams.get('code_challenge_method')==='S256' &&
        u.searchParams.get('redirect_uri')===redirect && u.searchParams.get('response_type')==='code');
      const state=u.searchParams.get('state');
      check(state?.length===43 && nonce?.length===43 && u.searchParams.get('code_challenge')?.length===43);
      const code=`synthetic-code-${++nextCode}`;
      issued.set(code,{nonce,challenge});
      return `${redirect}?state=${state}&code=${code}`;
    }
    return {adapter,request,counts,records,baseline,advance(ms=300001){now+=ms;},clock:ports.clock,
      authorization:config.authorization,redirect,authorize,async initiate(client=adapter){return authorize(await client.begin(browser));}};
  }
  if (compose !== undefined) return compose({fixture,browser,otherBrowser});
  const disabled=createPortalOidc({},new Proxy({}, {get(){throw Error('disabled touched ports');}}));
  check(await disabled.begin(browser)===null && await disabled.complete('',browser)===null);
  const good=fixture(), callback=await good.initiate();
  check(callback!==null);
  check(await good.adapter.complete(callback,otherBrowser)===null);
  check(await good.adapter.complete(callback+'&state=duplicate',browser)===null);
  check(good.counts.token===0 && good.records.size===1);
  const results=await Promise.all([good.adapter.complete(callback,browser),good.adapter.complete(callback,browser)]);
  const accepted=results.filter(Boolean);
  check(accepted.length===1 && accepted[0].subject==='synthetic-sub' && Object.keys(accepted[0]).length===4 &&
    good.counts.discovery===1 && good.counts.token===1 && good.counts.jwks===1 && good.records.size===0);
  check(await good.adapter.complete(callback,browser)===null && good.counts.token===1);
  let denied=0;
  for (const mode of ['signature','nonce','aud','azp','issuer','expired','key','ambiguous']) {
    const f=fixture(mode), cb=await f.initiate();
    check(cb!==null && await f.adapter.complete(cb,browser)===null && f.records.size===0);
    check(f.counts.token===(mode==='ambiguous'?0:1));
    check(await f.adapter.complete(cb,browser)===null);
    denied++;
  }
  for (const mode of ['endpoint','redirect','redirect-json','large']) {
    const f=fixture(mode), cb=await f.initiate();
    check(cb!==null && f.counts.discovery===0 && await f.adapter.complete(cb,browser)===null && f.counts.discovery===1 && f.counts.token===0 && f.records.size===0);denied++;
  }
  const elapsed=fixture(), expired=await elapsed.initiate();elapsed.advance();
  check(await elapsed.adapter.complete(expired,browser)===null && elapsed.counts.token===0);
  const late=fixture('elapsed-at-take'), lateCallback=await late.initiate();
  check(await late.adapter.complete(lateCallback,browser)===null && late.counts.discovery===0 && late.counts.token===0 && late.records.size===0);
  const refusal=fixture(), refusalCallback=await refusal.initiate();
  const stateOnly=refusalCallback.split('&code=')[0];
  for (const suffix of ['', '&code=', '&code='+ 'x'.repeat(2049), '&error_description=reason', '&code=abc&error=access_denied', '&error=']) {
    check(await refusal.adapter.complete(stateOnly+suffix,browser)===null && refusal.counts.take===0);
  }
  check(await refusal.adapter.complete(stateOnly+'&error=access_denied&error_description=not+granted',browser)===null);
  check(refusal.counts.take===1 && refusal.records.size===0 && refusal.counts.discovery===0 && refusal.counts.token===0);
  check(await refusal.adapter.complete(refusalCallback,browser)===null && refusal.counts.token===0);
  return {accepted:accepted.length,negativeCases:denied+9,acceptedNetwork:{discovery:good.counts.discovery,token:good.counts.token,jwks:good.counts.jwks},sealed:await exercisePortalTransaction()};
}
