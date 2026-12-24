// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import * as oidc from 'openid-client';
import { portalTransactionTtl as ttl } from './portal-transaction.mjs';

const limits = Object.freeze({ discovery: 16_384, token: 24_576, jwks: 16_384 });
const entropy = s => typeof s === 'string' && s.length === 43 && !/[^A-Za-z0-9_-]/.test(s);
const opaque = (s,max) => typeof s === 'string' && s.length > 0 && s.length <= max && !/[^!-~]/.test(s);
const errorText = (s,max) => s.length>0 && s.length<=max && !/[^\x20-\x21\x23-\x5b\x5d-\x7e]/.test(s);
const deny = () => null;
function endpoint(value) {
  const u = new URL(value);
  if (u.protocol !== 'https:' || u.username || u.password || u.search || u.hash || u.href !== value || value.length > 1024)
    throw Error('invalid portal endpoint');
  return u;
}

// Resolve supplied ports only after checking activation. No default network or
// storage. A production installer must provide a verified registration and a
// bounded atomic transaction store, not request-derived configuration.
export function createPortalOidc(config, ports) {
  if (config?.registered !== true) return Object.freeze({begin:async()=>deny(),complete:async()=>deny()});
  const {issuer,discovery,authorization,token,jwks,redirect,environment,group,clientId,clientSecret,algorithm,clientAuth} = config;
  const {network,clock,put,take} = ports;
  const iss = endpoint(`${issuer}/`);
  for (const url of [discovery,authorization,token,jwks,redirect]) endpoint(url);
  if (issuer !== iss.origin || discovery !== `${issuer}/.well-known/openid-configuration` ||
      new Set([discovery,authorization,token,jwks,redirect]).size !== 5 ||
      ![environment,group,clientId].every(x=>opaque(x,128)) || !opaque(clientSecret,512) ||
      clientAuth!=='client_secret_basic' || !['ES256','RS256'].includes(algorithm) || ![network,clock,put,take].every(x=>typeof x==='function'))
    throw Error('invalid active portal configuration');
  const scope = Object.freeze({environment,group,issuer,clientId,redirect});
  const fresh = now => Number.isSafeInteger(now) && now > 0 && now <= Number.MAX_SAFE_INTEGER-ttl;

  async function setup() {
    const counts = {discovery:0,token:0,jwks:0};
    const client = await oidc.discovery(iss,clientId,{id_token_signed_response_alg:algorithm},oidc.ClientSecretBasic(clientSecret),{
      timeout:3,execute:[oidc.enableNonRepudiationChecks],
      [oidc.customFetch]:async(url,opts)=>{
        const path = String(url), method = opts.method;
        const type = path===discovery && method==='GET'?'discovery':path===token && method==='POST'?'token':path===jwks && method==='GET'?'jwks':null;
        if (!type || counts[type]++) throw Error('unexpected portal fetch');
        // A redirect is refused below. Cloudflare rejects 'error' here before sending.
        const response = await network(url,{...opts,redirect:'manual'});
        if (response.status !== 200 || response.redirected || (response.url && response.url !== path) ||
            !/^application\/json(?:\s*;|$)/i.test(response.headers.get('content-type') ?? '') || !response.body)
          throw Error('unusable portal response');
        const reader=response.body.getReader(), bytes=new Uint8Array(limits[type]);
        let used=0;
        try {
          while (true) {
            const {done,value}=await reader.read();
            if (done) break;
            if (value.byteLength>bytes.length-used) throw Error('portal response limit');
            bytes.set(value,used);used+=value.byteLength;
          }
        } catch (error) { void reader.cancel().catch(()=>{});throw error; }
        finally {reader.releaseLock();}
        return new Response(bytes.subarray(0,used),{headers:{'content-type':'application/json'}});
      },
    });
    const m=client.serverMetadata();
    if (m.issuer!==issuer || m.authorization_endpoint!==authorization || m.token_endpoint!==token || m.jwks_uri!==jwks ||
        m.mtls_endpoint_aliases || !m.code_challenge_methods_supported?.includes('S256') ||
        !m.id_token_signing_alg_values_supported?.includes(algorithm) ||
        !m.token_endpoint_auth_methods_supported?.includes(clientAuth)) throw Error('unapproved provider metadata');
    return client;
  }

  return Object.freeze({
    async begin(browser) {
      try {
        if (!entropy(browser)) return deny();
        // Only an address is made here, from the approved configuration. Discovery is
        // read and checked in full at the callback, before anything is exchanged.
        const now=clock();
        if (!fresh(now)) return deny();
        const c=new oidc.Configuration({issuer,authorization_endpoint:authorization},clientId,undefined,oidc.None());
        const state=oidc.randomState(),nonce=oidc.randomNonce(),verifier=oidc.randomPKCECodeVerifier();
        const challenge=await oidc.calculatePKCECodeChallenge(verifier);
        const url=oidc.buildAuthorizationUrl(c,{redirect_uri:redirect,response_type:'code',scope:'openid',
          state,nonce,code_challenge:challenge,code_challenge_method:'S256'});
        if (await put(Object.freeze({scope,browser,state,nonce,verifier,until:now+ttl}))!==true) return deny();
        return url.href;
      } catch { return deny(); }
    },
    async complete(value,browser) {
      try {
        if (!entropy(browser) || typeof value!=='string' || value.length>4096 ||
            !value.startsWith(`${redirect}?`) || value.includes('#') || /[\x00-\x20\x7f]/.test(value)) return deny();
        const url=new URL(value), args=url.searchParams, state=args.get('state');
        if (!entropy(state)) return deny();
        for (const name of args.keys()) if (!['state','code','iss','error','error_description','error_uri'].includes(name) || args.getAll(name).length!==1) return deny();
        if (args.has('iss') && args.get('iss')!==issuer) return deny();
        const providerDenial=args.has('error');
        if (providerDenial) {
          if (args.has('code') || !errorText(args.get('error'),128) || !args.get('error').trim() ||
              (args.has('error_description') && !errorText(args.get('error_description'),512)) ||
              (args.has('error_uri') && !opaque(args.get('error_uri'),1024))) return deny();
        } else if (args.has('error_description') || args.has('error_uri') || !opaque(args.get('code'),2048)) return deny();
        const now=clock();
        if (!fresh(now)) return deny();
        // Atomic take must match all binding and expiry fields before removing.
        // An ambiguous take is terminal; do not exchange or retry.
        const tx=await take(Object.freeze({scope,browser,state,now}));
        if (!tx || !Number.isSafeInteger(tx.until) || tx.until<=now || tx.until>now+ttl ||
            !entropy(tx.nonce) || !entropy(tx.verifier) ||
            providerDenial) return deny();
        const admitted=clock();
        if (!fresh(admitted) || admitted<now || admitted>=tx.until) return deny();
        const c=await setup(), current=clock();
        if (!fresh(current) || current<admitted || current>=tx.until) return deny();
        const result=await oidc.authorizationCodeGrant(c,url,{pkceCodeVerifier:tx.verifier,expectedState:state,
          expectedNonce:tx.nonce,idTokenExpected:true});
        const claims=result.claims();
        const end=clock();
        if (!claims || !fresh(end) || end<current || end>=tx.until || claims.iss!==issuer || !opaque(claims.sub,255) ||
            !(claims.aud===clientId || (Array.isArray(claims.aud) && claims.aud.length===1 && claims.aud[0]===clientId)) ||
            (claims.azp!==undefined && claims.azp!==clientId)) return deny();
        return Object.freeze({environment,group,issuer,subject:claims.sub});
      } catch { return deny(); }
    },
  });
}
