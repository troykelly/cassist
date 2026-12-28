// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// The first version of the portal on its staging host: one page that says what it is.
// Sign-in and billing are not in it. Nothing here is logged, stored or sent elsewhere,
// and no answer repeats anything of the request.
export const host='staging.cassist.app';
const origin=`https://${host}`;
export const policy="default-src 'none'; style-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";
export const transport='max-age=86400';
const common=Object.freeze({'cache-control':'no-store','referrer-policy':'no-referrer','x-content-type-options':'nosniff',
  'x-robots-tag':'noindex, nofollow','content-security-policy':policy,'strict-transport-security':transport});
export const page=`<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><meta name="color-scheme" content="dark"><title>STAGING · Cassist customer portal</title><link rel="stylesheet" href="/portal.css"></head>
<body><a class="skip" href="#main">Skip to content</a>
<header><a class="brand" href="/">Cassist</a><p>Customer portal · STAGING</p></header>
<main id="main" tabindex="-1"><div class="title"><h1>Cassist customer portal</h1><p>STAGING: a test site, not the real portal.</p></div>
<section class="note" aria-labelledby="note"><div><h2 id="note">Sign-in is not open yet</h2><p>We try new versions here. You cannot sign in, buy or pay anything on this site.</p></div></section>
<p class="quiet">Using Cassist at home needs no plan and no account.</p></main></body></html>
`;

// environment: must be exactly "staging", so that a wrong set-up serves nothing.
export function createSite({environment,css}) {
  if (environment!=='staging' || typeof css!=='string' || !css) throw TypeError('invalid staging set-up');
  const files=new Map([['/',[page,'text/html; charset=utf-8']],['/portal.css',[css,'text/css; charset=utf-8']]]);
  const answer=(status,body=null,more={})=>new Response(body,{status,headers:{...common,...more}});
  return request=>{
    const url=new URL(request.url), reading=request.method==='GET' || request.method==='HEAD';
    if (url.host!==host) return answer(404);
    // Without the path and the query: they can hold something that must not go on.
    if (url.protocol!=='https:') return reading?answer(308,null,{location:origin+'/'}):answer(403);
    const file=files.get(url.pathname);
    if (!file) return answer(404);
    if (!reading) return answer(405,null,{allow:'GET, HEAD'});
    return answer(200,request.method==='HEAD'?null:file[0],{'content-type':file[1]});
  };
}
