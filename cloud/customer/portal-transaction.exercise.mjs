// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { bindPortalTransaction, bindPortalRecoveryTransaction, bindLeasedPortalTransaction, portalTransactionTtl } from './portal-transaction.mjs';

function check(ok) {if (!ok) throw Error('sealed portal transaction qualification failed');}
const base=1_800_000_000_000;
const scope=Object.freeze({environment:'synthetic',group:'group',issuer:'https://issuer.invalid',clientId:'portal',redirect:'https://portal.invalid/callback'});
const browser='a'.repeat(43), state='b'.repeat(43), nonce='c'.repeat(43), verifier='d'.repeat(43);
const until=base+portalTransactionTtl;
const options={scope,browser,state,now:base};
const aes=()=>crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
const hmac=()=>crypto.subtle.generateKey({name:'HMAC',hash:'SHA-256',length:256},false,['sign']);

export async function exercisePortalTransaction() {
  const current={id:'first',key:await aes(),from:base-1,until:base+1};
  const profile={epoch:'generation-a',current,replayKey:await hmac(),retentionMs:9000};
  const next={id:'second',key:await aes(),from:base+1,until:until+1};
  const rotated={...profile,current:next,previous:current,replayKey:await hmac(),retentionMs:12000};
  const markers=new Map();
  let clock=base,cookie,claims=0;
  function claim(marker) {
    claims++;
    check(Object.keys(marker).join(',')==='tag,expiresAt,retireAt' && /^[A-Za-z0-9_-]{43}$/.test(marker.tag));
    check(marker.tag!==state && marker.tag!==browser && marker.tag!==verifier && marker.tag!==nonce);
    if (marker.expiresAt<=clock || markers.has(marker.tag)) return false;
    markers.set(marker.tag,marker);
    return true;
  }
  const ports={clock:()=>clock,read:()=>cookie,stage(value){cookie=value;return true;},claim};
  const bind=(config=profile,overrides={})=>bindPortalTransaction(config,{...ports,...overrides});
  const record={scope,browser,state,nonce,verifier,until};
  check(await bind().put(record) && typeof cookie==='string' && cookie.length<=3072 && claims===0);
  check(![state,nonce,verifier,browser,scope.redirect].some(value=>cookie.includes(value)));
  const authentic=cookie;
  const replaceTag=parts=>{parts[4]=(parts[4][0]==='A'?'B':'A')+parts[4].slice(1);return parts.join('.');};
  for (const bad of [undefined,'x'.repeat(3073),replaceTag(authentic.split('.')),`${authentic}\n`]) {
    check(await bind(profile,{read:()=>bad}).take(options)===null && claims===0);
  }
  check(await bind().take({...options,state:'e'.repeat(43)})===null);
  check(await bind().take({...options,browser:'e'.repeat(43)})===null);
  for (const k of Object.keys(scope)) check(await bind().take({...options,scope:{...scope,[k]:'wrong'}})===null);
  check(await bind({...profile,epoch:'generation-b'}).take(options)===null);
  check(await bind({...profile,current:{...current,id:'unknown'}}).take(options)===null);
  check(await bind({...profile,current:{...current,key:next.key}}).take(options)===null);
  check(await bind({...profile,current:{...current,from:base+1,until:base+2}}).take(options)===null);
  check(await bind().take({...options,now:base-1})===null && claims===0);
  clock=until;
  check(await bind().take({...options,now:clock})===null);
  clock=base;
  check(await bind(profile,{read(){clock=until;return authentic;}}).take(options)===null && claims===0);
  clock=base+2;
  const result=await Promise.all([bind(rotated).take({...options,now:clock}),bind(profile).take({...options,now:clock})]);
  const winners=result.filter(Boolean);
  check(winners.length===1 && winners[0].nonce===nonce && winners[0].verifier===verifier && winners[0].until===until && markers.size===1);
  const marker=markers.values().next().value;
  check(marker.expiresAt===until && marker.retireAt===until+9000);
  check(await bind(rotated).take({...options,now:clock})===null && markers.size===1);

  clock=base;
  const other={...record,state:'f'.repeat(43)};
  check(await bind().put(other));
  let uncertain=0;
  // Simulate loss of the response after a successful commit; the caller will
  // catch and deny. A fresh port instance must see the durable marker.
  await bind(profile,{claim(m){uncertain++;check(claim(m));throw Error('synthetic lost acknowledgement');}})
    .take({...options,state:other.state}).then(()=>check(false),()=>{});
  check(uncertain===1 && await bind().take({...options,state:other.state})===null && markers.size===2);
  // Separate synthetic counters: preserve the ordinary exercise's receipt.
  const ordinary=cookie, b='A'.repeat(43), prior='B'.repeat(42)+'A';
  const recoveryRecord={...record,browser:b};
  let burns=0;
  const recover=(config=profile,digest=prior,overrides={})=>bindPortalRecoveryTransaction(config,{...ports,claim(m,descriptor){
    burns++;check(Object.keys(m).join(',')==='tag,expiresAt,retireAt');
    check(descriptor.browser===b && descriptor.priorDigest===prior);return true;
  },...overrides},digest);
  check(await recover().put(recoveryRecord));
  const recovered=cookie;
  const recoveryArgs={...options,browser:b};
  check(!recovered.includes(prior) && !recovered.includes(b));
  check(await bind().take(recoveryArgs)===null);
  check(await recover(profile,prior,{read:()=>ordinary}).take(recoveryArgs)===null);
  check(await recover(profile,'C'.repeat(42)+'A').take(recoveryArgs)===null);
  check(await recover().take({...recoveryArgs,browser:'D'.repeat(42)+'A'})===null);
  check(await recover(profile,prior,{read:()=>replaceTag(recovered.split('.'))}).take(recoveryArgs)===null);
  check(await recover({...profile,epoch:'other'}).take(recoveryArgs)===null && burns===0);
  clock=base+2;
  check((await recover(rotated).take({...recoveryArgs,now:clock}))?.until===until && burns===1);
  clock=until;
  check(await recover(rotated).take({...recoveryArgs,now:clock})===null && burns===1);
  clock=base;
  const L=until+1001;
  let leasedClaims=0;
  const leased=(priorDigest,lease,config=profile)=>bindLeasedPortalTransaction(config,{...ports,
    stage(value,issued,expiry){check(issued===base && expiry===until);cookie=value;return true;},
    claim(m,descriptor){leasedClaims++;check(m.expiresAt===until && descriptor.browser===b &&
      descriptor.lease===L && descriptor.priorDigest===priorDigest);return true;}},{priorDigest,lease});
  check(await leased(null,L).put(recoveryRecord));
  check(await bind().take(recoveryArgs)===null && await recover().take(recoveryArgs)===null);
  check(await leased(prior,null).take(recoveryArgs)===null);
  check(await leased(null,null,{...profile,epoch:'other'}).take(recoveryArgs)===null);
  check((await leased(null,null).take(recoveryArgs))?.until===until && leasedClaims===1);
  check(await leased(prior,L).put(recoveryRecord));
  check(await leased(null,null).take(recoveryArgs)===null);
  check(await leased('C'.repeat(42)+'A',null).take(recoveryArgs)===null);
  check((await leased(prior,null).take(recoveryArgs))?.until===until && leasedClaims===2);
  cookie=recovered;
  check(await leased(prior,null).take(recoveryArgs)===null && leasedClaims===2);
  return {winners:winners.length,markers:markers.size,claimCalls:claims};
}
