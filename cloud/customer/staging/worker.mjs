// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// What Cloudflare runs at staging.cassist.app. See README.md.
import css from '../static/portal.css';
import {createSite} from './site.mjs';

let site;
export default {fetch(request,env) {
  // An error must not reach Cloudflare's own handling: its report would name the address.
  try {return (site??=createSite({environment:env.CASSIST_ENVIRONMENT,css}))(request);}
  catch {return new Response(null,{status:503,headers:{'cache-control':'no-store'}});}
}};
