// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Synthetic. Uses the runtime's own fetch; every address leads to a stand-in that
// answers with a redirect to itself. Our calls must be sent, and not follow it.
import {createBilling} from './billing.mjs';
import {createPortalOidc} from './portal-oidc.mjs';

const issuer='https://issuer.invalid', portal='https://portal.invalid';
export async function exercisePortalFetch() {
  const seen=[];
  const oidc=createPortalOidc({registered:true,issuer,discovery:issuer+'/.well-known/openid-configuration',authorization:issuer+'/authorize',
    token:issuer+'/token',jwks:issuer+'/keys',redirect:portal+'/_auth/callback',environment:'test',group:'group',clientId:'portal',
    clientSecret:'synthetic-secret',algorithm:'ES256',clientAuth:'client_secret_basic'},{clock:Date.now,put:()=>true,
    take:()=>({nonce:'N'.repeat(43),verifier:'V'.repeat(43),until:Date.now()+60_000}),
    async network(url,options){
      try {const response=await fetch(url,options);seen.push(response.status);return response;}
      catch (error) {seen.push('not sent');throw error;}
    }});
  if (await oidc.begin('A'.repeat(43))===null || seen.length) throw Error('the start of a sign-in needs no request');
  if (await oidc.complete(`${portal}/_auth/callback?state=${'S'.repeat(43)}&code=synthetic`,'A'.repeat(43))!==null) throw Error('a redirect was accepted');
  const asked=[], row={account:'A'.repeat(43),customer:'cus_1',asked:1,plans:'[]',ending:null};
  const billing=createBilling({all:()=>[row],now:Date.now,mode:'sandbox',secret:'sk_test_synthetic',prices:{month:'price_month',year:'price_year'},
    portal:'bpc_1',origin:portal,async fetch(url,options){
      try {const response=await fetch(url,options);asked.push(response.status);return response;}
      catch (error) {asked.push('not sent');throw error;}
    }});
  const refused=await billing.manage(row.account).then(()=>false,error=>error.message==='Stripe answered 302');
  if (!refused) throw Error('a redirect was accepted');
  return {identity:seen,stripe:asked};
}
