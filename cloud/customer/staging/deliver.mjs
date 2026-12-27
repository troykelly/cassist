// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Brings the staging Worker to staging.cassist.app. It cannot reach another host or Worker:
// both stand here, and it refuses a token that can see any other Worker or zone.
//
//   green     this commit is the head of main and its checks passed (GH_TOKEN)
//   deliver   uploads, makes it live, and succeeds only if everything reads back as made
//   recover   runs after every deliver, also after a broken-off one, and undoes what was not confirmed
//   off       takes our route away. The Worker stays, without any address
//
// The Cloudflare token comes on standard input. What an answer to a change says proves
// nothing: only what is read afterwards counts, for going back as well.
import {readFile,rename,writeFile} from 'node:fs/promises';
import {resolve4,resolve6} from 'node:dns/promises';
import {isDeepStrictEqual as same} from 'node:util';
import {host,page,policy,transport} from './site.mjs';

export const worker='cassist-portal-staging', zone='cassist.app', pattern=`${host}/*`, repository='troykelly/cassist';
export const compatibility='2026-12-01', bindings=[{type:'plain_text',name:'CASSIST_ENVIRONMENT',text:'staging'}];
export const files=[['staging/worker.mjs','./worker.mjs','application/javascript+module'],['staging/site.mjs','./site.mjs','application/javascript+module'],['static/portal.css','../static/portal.css','text/plain']];
export const settings={logpush:false,tail_consumers:[],observability:{enabled:false,head_sampling_rate:0,redact_query_string:true,
  logs:{enabled:false,head_sampling_rate:0,invocation_logs:false,persist:false},traces:{enabled:false,head_sampling_rate:0,persist:false}}};
const id=/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/, need=(good,reason)=>{if (!good) throw Error(reason);};

// Every push run of Scaffold for this commit must have passed, not only the newest.
export function green({sha,head,runs}) {
  need(/^[0-9a-f]{40,64}$/.test(sha) && head===sha,'this commit is not the head of main');
  const list=runs?.workflow_runs;
  need(Array.isArray(list) && list.length>0 && list.length===runs.total_count,'the checks of this commit cannot be read');
  need(list.every(run=>run.head_sha===sha && run.head_branch==='main' && run.event==='push' && run.path==='.github/workflows/scaffold.yml' && run.status==='completed' && run.conclusion==='success'),'the checks of this commit are not all green');
}

// The whole list. Some of Cloudflare's lists have pages and a count. Others ignore the page and
// give everything each time, without a count. So: read on until a page brings nothing new.
export async function whole(read,path) {
  const all=new Map();let count;
  for (let page=1;page<=50;page++) {
    const {result,result_info:info}=await read(`${path}${path.includes('?')?'&':'?'}per_page=50&page=${page}`);
    need(Array.isArray(result) && result.every(x=>x.id),'a list cannot be read');
    const fresh=result.filter(x=>!all.has(x.id));
    if (fresh.length || !all.size) count=info?.total_count; // After its end the list of zones says 0.
    if (!fresh.length) {need(count===undefined || count===all.size,'a list is not complete');return [...all.values()];}
    need(fresh.length===result.length,'a list changed while it was read');for (const x of fresh) all.set(x.id,x);
  }
  throw Error('a list has no end');
}

// What is not off, or null. A setting that Cloudflare does not show counts as not off. While
// everything is off it does not show our finer settings, but its own defaults, so they are not asked.
export function recording(x) {
  const o=x?.observability;
  if (!o || o.enabled!==false || o.logs?.enabled!==false || o.traces?.enabled!==false || o.issues?.enabled===true) return 'logs or traces are not proven off';
  return x.logpush===false && !x.tail_consumers?.length?null:'logs go somewhere else';
}

// The host against what we made. The first difference, or null.
export async function difference(css,ask) {
  const mark='MARKdeliver5c21', get=(path,proto='https')=>ask(`${proto}://${host}${path}`);
  for (const [path,wanted,type] of [['/',page,'text/html; charset=utf-8'],['/portal.css',css,'text/css; charset=utf-8']]) {
    const answer=await get(path), header=name=>answer.headers.get(name);
    if (answer.status!==200 || await answer.text()!==wanted || header('content-type')!==type) return `${path} is not served as made`;
    if (header('content-security-policy')!==policy || header('cache-control')!=='no-store' || header('x-robots-tag')!=='noindex, nofollow' || header('strict-transport-security')!==transport) return `${path} has other headers`;
    if (header('set-cookie')!==null) return `${path} sets a cookie`;
  }
  for (const path of ['/_auth/login','/_auth/callback','/billing','/_stripe/webhook']) {
    const answer=await get(`${path}?code=${mark}`), text=await answer.text();
    if (answer.status!==404) return `${path} answers`;
    if (text.includes(mark) || JSON.stringify([...answer.headers]).includes(mark) || answer.headers.get('set-cookie')!==null) return `${path} gives something back`;
  }
  const plain=await get(`/_auth/callback?code=${mark}`,'http');await plain.body?.cancel();
  return [301,308].includes(plain.status) && plain.headers.get('location')===`https://${host}/`?null:'HTTP does not lead to HTTPS without the address';
}

// call(method,path,body): {status,body} of Cloudflare's API. ask(url): the host, redirects not
// followed. store: what recover needs, {read,write}. resolves: whether the host has a DNS record.
export async function run(task,{call,ask,store,resolves,load,say,clock=Date.now,pause=ms=>new Promise(done=>setTimeout(done,ms))}) {
  const read=async path=>{const {status,body}=await call('GET',path);need(status===200 && body?.success===true,'Cloudflare cannot be read');return body;};
  const change=async(...args)=>{try {return await call(...args);} catch {return null;}}; // What it did is read afterwards.
  let place=null;
  async function find() {
    const zones=await whole(read,'/zones');
    need(zones.length===1 && zones[0].name===zone && zones[0].account?.id,`this token must see the zone ${zone} and no other`);
    const workers=`/accounts/${zones[0].account.id}/workers`, scripts=`${workers}/scripts`, {status}=await call('GET',scripts);
    need(status===403 || (await whole(read,scripts)).every(x=>x.id===worker),'this token can see other Workers. It must be limited to ours');
    return {self:`${workers}/workers/${worker}`,ours:`${scripts}/${worker}`,routes:`/zones/${zones[0].id}/workers/routes`};
  }
  async function look() {
    const {self,ours,routes}=place??=await find();
    // Not from script-settings: that shows null when logs are off.
    const [{result:set},deployments,list]=await Promise.all([read(self),read(`${ours}/deployments`),whole(read,routes)]);
    need(set?.name===worker && set.tags?.includes(worker),'the Worker does not carry our mark');
    const mine=list.filter(x=>x.script===worker || x.pattern===pattern);
    need(mine.length<2 && mine.every(x=>x.script===worker && x.pattern===pattern),'a route is not as expected');
    // Cloudflare: "The first deployment in the list is the latest deployment actively serving traffic."
    const serving=deployments.result?.deployments?.[0]?.versions;
    need(serving?.length===1 && serving[0].percentage===100 && id.test(serving[0].version_id),'the live version is not clear');
    return {live:serving[0].version_id,route:mine[0]?.id??null,others:list.filter(x=>!mine.includes(x)).map(x=>`${x.id} ${x.pattern} ${x.script}`).sort(),
      open:recording(set)??(set.subdomain?.enabled===false && set.subdomain.previews_enabled===false?null:'the Worker has another address')};
  }
  // Asks until nothing is wrong any more, for a limited time. Returns what is still wrong.
  async function until(limit,wrong) {
    for (const end=clock()+limit;;) {
      let now;try {now=await wrong();} catch (error) {now=error.message;}
      if (now===null || clock()+10_000>=end) return now;
      await pause(10_000);
    }
  }
  const serves=async()=>{const seen=[];for (const path of ['/','/portal.css']) {const answer=await ask(`https://${host}${path}`);seen.push(answer.status,answer.status===200?await answer.text():null);}return seen;};
  const setRoute=async(now,wanted)=>{if (wanted && !now.route) await change('POST',place.routes,{pattern,script:worker});if (!wanted && now.route) await change('DELETE',`${place.routes}/${now.route}`);};
  const makeLive=version=>change('POST',`${place.ours}/deployments`,{strategy:'percentage',versions:[{version_id:version,percentage:100}]});
  const quiet=()=>change('PATCH',`${place.ours}/script-settings`,settings);
  // The way back. It reads, sends again whatever is still missing, and reads again, until all is
  // right. The last round begins after 130 s and takes 130 s at most, because GitHub ends every
  // step five minutes after a cancellation. Returns what is still wrong.
  async function bring({live,allowed,route,others,seen}) {
    let wrong;
    for (const end=clock()+130_000;;) {
      try {
        let now=await look(), sent=false;
        const send=async(missing,action)=>{if (missing) {sent=true;await action();}};
        if (!allowed.includes(now.live)) return 'somebody else made another version live, so it was left alone';
        await send(now.live!==live,()=>makeLive(live));await send(route!==(now.route!==null),()=>setRoute(now,route));await send(now.open!==null,quiet);
        if (sent) now=await look();
        wrong=now.live!==live?'the version before is not live':route!==(now.route!==null)?`our route is ${route?'not':'still'} there`:now.open?now.open:same(now.others,others)?null:'other routes changed';
        if (wrong===null) {
          const answer=await serves().catch(error=>{if (route) throw error;return null;});
          wrong=route?same(answer,seen)?null:'the host does not serve what it served before':answer?.[0]===200?'the host still serves a page':null;
        }
      } catch (error) {wrong=error.message;}
      if (wrong===null || clock()+10_000>=end) return wrong;
      await pause(10_000);
    }
  }

  if (task==='off') {
    // The emergency switch. It needs only the zone and our route, whatever else is unclear.
    let wrong;
    for (const end=clock()+130_000;;) {
      try {
        const at=(await whole(read,'/zones')).filter(x=>x.name===zone);need(at.length===1,'the zone is not clear');
        const routes=`/zones/${at[0].id}/workers/routes`, ours=async()=>(await whole(read,routes)).filter(x=>x.pattern===pattern && x.script===worker), there=await ours();
        for (const route of there) await change('DELETE',`${routes}/${route.id}`);
        wrong=there.length && (await ours()).length?'our route is still there':(await serves().catch(()=>null))?.[0]===200?'the host still serves a page':null;
      } catch (error) {wrong=error.message;}
      if (wrong===null || clock()+10_000>=end) break;
      await pause(10_000);
    }
    need(wrong===null,`NOT taken away: ${wrong}. LOOK AT IT NOW`);say(`Our route is gone and ${host} shows no page any more. The Worker is still there, without this address.`);
    try {const {open}=await look();if (open) say(`WARNING: ${open}`);} catch (error) {say(`WARNING: ${error.message}`);}
    return;
  }
  if (task==='recover') {
    const kept=await store.read();
    if (!kept) {say('Nothing was begun.');return;}
    if (kept.confirmed) {say('The delivery was confirmed. Nothing to undo.');return;}
    const wrong=await bring({live:kept.before,allowed:[kept.before,kept.version],route:kept.route,others:kept.others,seen:kept.seen});
    need(wrong===null,`Going back FAILED: ${wrong}. LOOK AT IT NOW`);
    say(kept.route?`Went back to version ${kept.before}, and the host serves it.`:'There was no page before, and the host shows none again.');return;
  }
  need(task==='deliver','unknown task');
  need(await resolves(),`${host} has no DNS record, so nothing could be compared. Nothing was changed`);
  const code=await load(), css=code.at(-1).text;
  await look();await quiet(); // Before any new code is live.
  const before=await look(), {ours}=place;need(before.open===null,`${before.open}. Nothing was uploaded`);
  const kept={before:before.live,route:before.route!==null,others:before.others,seen:before.route?await serves():null};
  const form=new FormData();form.set('metadata',new Blob([JSON.stringify({main_module:files[0][0],compatibility_date:compatibility,bindings})],{type:'application/json'}));
  for (const {name,text,type} of code) form.set(name,new Blob([text],{type}),name);
  const version=(await change('POST',`${ours}/versions`,form))?.body?.result?.id;
  need(id.test(version??'') && version!==before.live,'the upload was not confirmed');
  await store.write({...kept,version}); // Until here nothing that is live has changed.
  await makeLive(version);await setRoute(before,true);
  const wrong=await until(180_000,async()=>{
    const now=await look();
    if (now.live!==version) return 'our version is not the live one';
    if (now.open) return now.open;
    if (!now.route) return 'our route is not there';
    if (!same(now.others,before.others)) return 'other routes changed';
    const made=(await read(`${ours}/versions/${version}`)).result?.resources;
    if (!same(made?.bindings?.map(({type,name,text,...more})=>({type,name,text,...more})),bindings) || made.script_runtime?.compatibility_date!==compatibility) return 'the version has other settings than ours';
    return difference(css,ask);
  });
  need(wrong===null,`NOT delivered: ${wrong}`);
  await store.write({...kept,version,confirmed:true});say(`${host} serves what we made. Version ${version}, before: ${before.live??'none'}. Logs are off.`);
}

if (import.meta.main) {
  const [task,state,...rest]=process.argv.slice(2), signal=()=>AbortSignal.timeout(10_000);
  try {
    need(['green','deliver','recover','off'].includes(task) && !rest.length && (state!==undefined)===['deliver','recover'].includes(task),'usage: deliver.mjs green|off, or deliver|recover STATE_FILE');
    if (task==='green') {
      const sha=process.env.GITHUB_SHA, get=async path=>{const answer=await fetch(`https://api.github.com/repos/${repository}/${path}`,{headers:{authorization:`Bearer ${process.env.GH_TOKEN}`,accept:'application/vnd.github+json'},signal:signal()});need(answer.status===200,'GitHub cannot be read');return answer.json();};
      green({sha,head:(await get('git/ref/heads/main')).object?.sha,runs:await get(`actions/workflows/scaffold.yml/runs?head_sha=${sha}&branch=main&event=push&per_page=100`)});
      console.log('This commit is the head of main, and Scaffold passed.');
    } else {
      let token='';for await (const part of process.stdin) token+=part;
      token=token.trim();need(/^[\w-]{20,200}$/.test(token),'the Cloudflare token is missing');
      await run(task,{say:console.log,
        call:async(method,path,body)=>{const form=body instanceof FormData, answer=await fetch(`https://api.cloudflare.com/client/v4${path}`,{method,redirect:'error',signal:signal(),headers:{authorization:`Bearer ${token}`,...(body && !form?{'content-type':'application/json'}:{})},body:body && !form?JSON.stringify(body):body});return {status:answer.status,body:await answer.json().catch(()=>null)};},
        ask:url=>fetch(url,{redirect:'manual',cache:'no-store',signal:signal()}),
        resolves:async()=>(await Promise.allSettled([resolve4(host),resolve6(host)])).some(x=>x.status==='fulfilled' && x.value.length>0),
        load:()=>Promise.all(files.map(async([name,path,type])=>({name,type,text:await readFile(new URL(path,import.meta.url),'utf8')}))),
        store:{read:async()=>{try {return JSON.parse(await readFile(state,'utf8'));} catch (error) {if (error.code==='ENOENT') return null;throw Error('the state of the delivery cannot be read. LOOK AT IT NOW');}},
          write:async value=>{await writeFile(state+'.new',JSON.stringify(value));await rename(state+'.new',state);}}});
    }
  } catch (error) {console.error(error.message);process.exitCode=1;}
}
