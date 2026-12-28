// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// What the workflow's key cannot do, because it is limited to one Worker that exists. An agent runs
// this on its own machine, never on GitHub. The rights come on standard input and are never shown.
//
//   short    from the account's own access, {"email","key"}: makes a token for two hours that the
//            other three use as {"token"}, so that the wide access is needed for one moment only
//   worker   once: makes the empty Worker: our mark, no address, no route, logs off, answers 503
//   key      every 30 days: makes the workflow's token and proves that it reaches nothing else
//   end      takes the short token back
//
// short and key write the token to standard output, which must not be a screen.
import {fstatSync} from 'node:fs';
import {isDeepStrictEqual as same} from 'node:util';
import {compatibility,pattern,recording,settings,whole,worker,zone} from './deliver.mjs';

const need=(good,reason)=>{if (!good) throw Error(reason);}, days=30;
export const empty="export default {fetch() {return new Response(null,{status:503,headers:{'cache-control':'no-store'}});}};\n";

// call(method,path,body): {status,body} with the rights given. as(token): the same with another token.
export async function begin(task,{call,as,say,clock=Date.now,pause=ms=>new Promise(done=>setTimeout(done,ms))}) {
  need(['short','worker','key','end'].includes(task),'unknown task');
  const reader=ask=>async path=>{const {status,body}=await ask('GET',path);need(status===200 && body?.success===true,'Cloudflare cannot be read');return body;};
  const full=reader(call), read=async path=>(await full(path)).result, refused=status=>[401,403,404].includes(status);
  const change=async(...args)=>{try {return await call(...args);} catch {return null;}}; // What it did is read afterwards.
  if (task==='end') {
    const mine=(await read('/user/tokens/verify'))?.id;need(mine,'the short token cannot be read');
    for (let i=0;i<6;i++) {if (i) await pause(5000);await change('DELETE',`/user/tokens/${mine}`);try {if (refused((await call('GET','/user/tokens/verify')).status)) {say('The short token is taken back.');return null;}} catch {/* Once more. */}}
    throw Error('the short token could NOT be taken back. It ends by itself two hours after it was made');
  }
  const found=await read(`/zones?name=${zone}`);need(found?.length===1 && found[0].name===zone && found[0].id && found[0].account?.id,'the zone is not clear');
  const account=`/accounts/${found[0].account.id}`, scripts=`${account}/workers/scripts`, ours=`${scripts}/${worker}`, routes=`/zones/${found[0].id}/workers/routes`;
  const names=()=>whole(full,`${account}/workers/workers?order_by=name`), others=list=>list.map(x=>x.name).filter(x=>x!==worker).sort(), self=`${account}/workers/workers/${worker}`, mark=async()=>(await read(self))?.tags?.includes(worker);
  // Makes a token. rights: [name of the right, what it covers].
  async function token(name,ms,rights) {
    const groups=await read('/user/tokens/permission_groups'), until=new Date(clock()+ms).toISOString().replace(/\.\d+Z/,'Z'), title=`${name} until ${until}`;
    const policies=rights.map(([right,resources])=>{const list=groups.filter(x=>x.name===right);need(list.length===1,`Cloudflare has no clear right named ${right}`);return {effect:'allow',resources,permission_groups:[{id:list[0].id}]};});
    const made=(await change('POST','/user/tokens',{name:title,expires_on:until,policies}))?.body?.result;need(made?.id && made.value,`Cloudflare confirmed no token. If there is one named "${title}", delete it`);
    return {...made,title};
  }
  const inAccount=inside=>({[`com.cloudflare.api.account.${found[0].account.id}`]:inside}), inZone={[`com.cloudflare.api.account.zone.${found[0].id}`]:'*'};
  if (task==='short') {
    const user=(await read('/user'))?.id;need(user,'the user cannot be read');
    const made=await token(`${worker} short`,2*3_600_000,[['Workers Admin',inAccount('*')],['Zone Read',inAccount({'com.cloudflare.api.account.zone.*':'*'})],['Workers Routes Write',inZone],['API Tokens Write',{[`com.cloudflare.api.user.${user}`]:'*'}]]);
    say(`Made the token "${made.title}".`);return made.value;
  }

  if (task==='worker') {
    const before=await names(), there=before.some(x=>x.name===worker);
    need((await whole(full,routes)).every(x=>x.script!==worker && x.pattern!==pattern),'our route is already there. This step is only for the beginning');
    if (there) need(await mark(),'a Worker of this name exists without our mark. Nothing was changed');
    else await change('POST',`${account}/workers/workers`,{name:worker,tags:[worker],subdomain:{enabled:false,previews_enabled:false},...settings});
    const past=async()=>{const {status,body}=await call('GET',`${ours}/deployments`);need(status===200 || status===404,'Cloudflare cannot be read');return status===404?[]:body.result?.deployments;};
    let version=null;
    if (!(await past())?.length) {
      const form=new FormData();form.set('metadata',new Blob([JSON.stringify({main_module:'empty.mjs',compatibility_date:compatibility,bindings:[]})],{type:'application/json'}));
      form.set('empty.mjs',new Blob([empty],{type:'application/javascript+module'}),'empty.mjs');
      version=(await change('POST',`${ours}/versions`,form))?.body?.result?.id;need(version,'the empty version was not confirmed. Start this again');
      await change('POST',`${ours}/deployments`,{strategy:'percentage',versions:[{version_id:version,percentage:100}]});
    }
    const set=await read(self), address=set?.subdomain, live=await past();
    need(set?.tags?.includes(worker) && recording(set)===null,'the new Worker is not as expected: mark or logs. LOOK AT IT NOW');
    need(address?.enabled===false && address.previews_enabled===false,'the new Worker has an address. LOOK AT IT NOW');
    need(live?.length && (version===null || live.length===1 && live[0].versions?.[0]?.version_id===version),'the empty version is not live. Start this again');
    need((await whole(full,routes)).every(x=>x.script!==worker),'the new Worker has a route. LOOK AT IT NOW');
    need(same(others(await names()),others(before)),'the list of the other Workers changed meanwhile. LOOK AT IT NOW');
    say(`${there?'The Worker was already there':'Made the Worker'}: ${worker}. Our mark, logs off, no address, no route.`);return null;
  }
  const all=await names(), mine=all.find(x=>x.name===worker), other=others(all)[0], elsewhere=(await whole(full,'/zones')).find(x=>x.name!==zone);
  need(mine && await mark(),'our Worker is not there yet');need(other && elsewhere,'there is nothing to try the limits of a token on');
  const made=await token(worker,days*86_400_000,[['Individual Workers Editor',inAccount({[`com.cloudflare.edge.worker.script.${mine.id}`]:'*'})],['Workers Routes Write',inZone],['Zone Read',inZone]]);
  // First it must work, because a token that is not ready yet is refused everywhere. Then every
  // place that is not ours must refuse it. No answer proves nothing.
  const ask=as(made.value), narrow=reader(ask);let wrong;
  for (let i=0;i<6;i++) {
    if (i) await pause(5000);
    try {
      wrong=null;const live=(await narrow(`${ours}/deployments`)).result?.deployments?.[0]?.versions?.[0]?.version_id;need(live,'our live version cannot be read');
      for (const path of [self,routes,`${ours}/versions/${live}`]) await narrow(path); // All that deliver.mjs reads.
      const zones=await whole(narrow,'/zones');if (zones.length!==1 || zones[0].id!==found[0].id) {wrong='it can see other zones';break;}
      for (const [path,name] of [[scripts,'id'],[`${account}/workers/workers`,'name']]) if (!refused((await ask('GET',path)).status) && !(await whole(narrow,path)).every(x=>x[name]===worker)) wrong='it can see other Workers';
      if (wrong) break;
      for (const [what,path] of [['another Worker',`${account}/workers/workers/${other}`],['the code of another Worker',`${scripts}/${other}`],['the routes of another zone',`/zones/${elsewhere.id}/workers/routes`],['DNS records',`/zones/${found[0].id}/dns_records`],['tokens','/user/tokens']]) {
        const {status}=await ask('GET',path);if (status===200) wrong=`it can read ${what}`;else need(refused(status),`not proven that it cannot read ${what}`);if (wrong) break;
      }
      break;
    } catch (error) {wrong=error.message;}
  }
  if (wrong) {
    let gone=false;
    for (let i=0;i<6 && !gone;i++) {if (i) await pause(5000);await change('DELETE',`/user/tokens/${made.id}`);try {gone=(await call('GET',`/user/tokens/${made.id}`)).status===404;} catch {/* Once more. */}}
    throw Error(`the new token is not as needed: ${wrong}. ${gone?'It was taken back':`It could NOT be taken back. Delete "${made.title}" NOW`}`);
  }
  say(`Made the token "${made.title}". It reaches our Worker and the routes of ${zone}, and nothing else that was tried.`);return made.value;
}

if (import.meta.main) {
  try {
    const [task,...rest]=process.argv.slice(2);need(!rest.length && ['short','worker','key','end'].includes(task),'usage: begin.mjs short|worker|key|end');
    need(!['short','key'].includes(task) || !fstatSync(1).isCharacterDevice(),'the token must go into a pipe, not to a screen');
    let text='';for await (const part of process.stdin) text+=part;
    let login;try {login=JSON.parse(text);} catch {/* Refused below. */}
    need(task==='short'?login?.email && login.key:login?.token,`the rights are missing on standard input`);
    const client=headers=>async(method,path,body)=>{const form=body instanceof FormData, answer=await fetch(`https://api.cloudflare.com/client/v4${path}`,{method,redirect:'error',signal:AbortSignal.timeout(20_000),headers:{...headers,...(body && !form?{'content-type':'application/json'}:{})},body:body && !form?JSON.stringify(body):body});return {status:answer.status,body:await answer.json().catch(()=>null)};};
    const as=value=>client({authorization:`Bearer ${value}`}), made=await begin(task,{say:console.error,call:task==='short'?client({'x-auth-email':login.email,'x-auth-key':login.key}):as(login.token),as});
    if (made) process.stdout.write(made);
  } catch (error) {console.error(error.message);process.exitCode=1;}
}
