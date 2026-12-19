// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { CompactEncrypt } from 'jose/jwe/compact/encrypt';
import { compactDecrypt } from 'jose/jwe/compact/decrypt';

export const portalTransactionTtl = 300_000;
const maxRetention = 300_000;
const maxSeal = 3072;
const maxPlaintext = 2048;
const forbidden = /[^A-Za-z0-9_-]/;
const entropy = s => typeof s === 'string' && s.length === 43 && !forbidden.test(s);
const label = s => typeof s === 'string' && s.length > 0 && s.length <= 32 && !forbidden.test(s);
const time = n => Number.isSafeInteger(n) && n > 0;
const cipher = {alg:'dir',enc:'A256GCM',typ:'cassist-portal-tx-v1'};
const algs = {keyManagementAlgorithms:[cipher.alg],contentEncryptionAlgorithms:[cipher.enc]};
const encode = new TextEncoder();
const decode = new TextDecoder('utf-8',{fatal:true});
const scopeFields = ['environment','group','issuer','clientId','redirect'];
const boundedScope = scope => scopeFields.map(field=>{
  const value=scope[field];
  if (typeof value!=='string' || value.length===0 || value.length>1024) throw TypeError('invalid transaction scope');
  return value;
});
const base64url = bytes => btoa(String.fromCharCode(...new Uint8Array(bytes))).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');

function keyRecord({id,key,from,until}) {
  if (!label(id) || key?.type!=='secret' || key.algorithm.name!=='AES-GCM' || key.algorithm.length!==256 ||
      !key.usages.includes('decrypt') || !time(from) || !time(until) || from>=until) throw TypeError('invalid transaction key');
  return Object.freeze({id,key,from,until});
}

// Construct for one begin or callback request; no global/browser-keyed memory.
// stage/read handle ONLY the opaque envelope (not HTTP cookies themselves).
// claim must conditionally commit a new immutable marker on authoritative time,
// returning true only for this definite winner, never for an existing marker.
// Unknown commit is terminal for this invocation; never retry an uncertain claim.
export function bindPortalTransaction({epoch,current,previous,replayKey,retentionMs},{stage,read,clock,claim}) {
  const active=keyRecord(current), old=previous===undefined?null:keyRecord(previous);
  if (!label(epoch) || !active.key.usages.includes('encrypt') ||
      (old && (active.id===old.id || old.until>active.from)) ||
      replayKey?.type!=='secret' || replayKey.algorithm.name!=='HMAC' || replayKey.algorithm.length!==256 ||
      replayKey.algorithm.hash?.name!=='SHA-256' || !replayKey.usages.includes('sign') ||
      !Number.isSafeInteger(retentionMs) || retentionMs<0 || retentionMs>maxRetention ||
      ![stage,read,clock,claim].every(fn=>typeof fn==='function')) throw TypeError('invalid transaction profile');
  const issuedWith = (key,issued) => time(issued) && issued>=key.from && issued<key.until;

  return Object.freeze({
    async put({scope,browser,state,nonce,verifier,until}) {
      const issued=until-portalTransactionTtl, now=clock(), retireAt=until+retentionMs;
      if (![browser,state,nonce,verifier].every(entropy) || !time(until) || !time(retireAt) || !issuedWith(active,issued) ||
          !time(now) || now<issued || now>=until) return false;
      const tuple=boundedScope(scope);
      const tag=base64url(await crypto.subtle.sign('HMAC',replayKey,encode.encode(JSON.stringify([cipher.typ,epoch,tuple,state]))));
      const payload=encode.encode(JSON.stringify([epoch,tuple,browser,state,nonce,verifier,issued,until,retireAt,tag]));
      if (payload.length>maxPlaintext) return false;
      const seal=await new CompactEncrypt(payload).setProtectedHeader({...cipher,kid:active.id}).encrypt(active.key);
      const end=clock();
      if (seal.length>maxSeal || !time(end) || end<now || end>=until) return false;
      return await stage(seal)===true;
    },

    async take({scope,browser,state,now}) {
      if (!entropy(browser) || !entropy(state) || !time(now)) return null;
      const tuple=boundedScope(scope);
      const seal=await read();
      if (typeof seal!=='string' || seal.length>maxSeal || /[^A-Za-z0-9_.-]/.test(seal) ||
          !/^[A-Za-z0-9_-]+\.\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(seal)) return null;
      let selected;
      let fields;
      try {
        const {plaintext}=await compactDecrypt(seal,header=>{
          if (Object.keys(header).length!==4 || header.alg!==cipher.alg || header.enc!==cipher.enc || header.typ!==cipher.typ)
            throw Error('invalid transaction envelope');
          selected=header.kid===active.id?active:header.kid===old?.id?old:null;
          if (!selected) throw Error('unknown transaction key');
          return selected.key;
        },algs);
        if (plaintext.length>maxPlaintext) return null;
        fields=JSON.parse(decode.decode(plaintext));
      } catch {return null;}
      if (!Array.isArray(fields) || fields.length!==10) return null;
      const [generation,asScope,asBrowser,asState,nonce,verifier,issued,until,retireAt,tag]=fields;
      const checked=clock();
      if (generation!==epoch || !Array.isArray(asScope) || asScope.length!==tuple.length ||
          !tuple.every((value,i)=>value===asScope[i]) || asBrowser!==browser || asState!==state ||
          ![nonce,verifier,tag].every(entropy) || !issuedWith(selected,issued) || !time(until) || until-issued!==portalTransactionTtl ||
          !time(retireAt) || retireAt<until || retireAt-until>maxRetention || !time(checked) || checked<now ||
          now<issued || checked>=until) return null;
      // The authenticated tag and retirement deadline survive key rollovers;
      // do not derive them again from the callback's current configuration.
      if (await claim(Object.freeze({tag,expiresAt:until,retireAt}))!==true) return null;
      return Object.freeze({nonce,verifier,until});
    },
  });
}
