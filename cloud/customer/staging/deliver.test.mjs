// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// No network: a made-up Cloudflare that knows exactly our calls, and that lies when told to.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import {bindings,compatibility,difference,files,green,pattern,recording,run,settings,whole,worker,zone} from './deliver.mjs';
import {createSite,host} from './site.mjs';

const css=await readFile(new URL('../static/portal.css',import.meta.url),'utf8'), good=createSite({environment:'staging',css}), id=n=>`${String(n).repeat(8)}-1111-4111-8111-111111111111`;
const code=files.map(([name,,type])=>({name,type,text:name.endsWith('.css')?css:'code'})), old=request=>new Response('old '+new URL(request.url).pathname), alien={id:'r9',pattern:'other.invalid/*',script:'other'};
const base='/accounts/A/workers/scripts', ours=`${base}/${worker}`, self=`/accounts/A/workers/workers/${worker}`, routes='/zones/Z/workers/routes';

// Read at the real one on 26 December 2026: all off is shown as its defaults, a page after the end counts 0.
const shown=s=>({name:worker,tags:s.settings.tags,logpush:s.settings.logpush,tail_consumers:s.settings.tail_consumers??[],subdomain:s.subdomain,
  observability:recording(s.settings)===null?{enabled:false,head_sampling_rate:1,redact_query_string:false,logs:{enabled:false,head_sampling_rate:1,invocation_logs:true,persist:true},traces:{enabled:false,head_sampling_rate:1,persist:true}}:s.settings.observability});
// lie(what,state): 'lost' does it and breaks off, 'refused' does not do it, 'pretends' says yes and does not do it.
function cloud({live=true,...more}={}) {
  const s={past:[id(1)],routes:live?[{id:'r1',pattern,script:worker},alien]:[alien],code:new Map([[id(1),old]]),settings:{...structuredClone(settings),tags:[worker]},subdomain:{enabled:false,previews_enabled:false},workers:[worker],
    next:2,time:0,dns:true,kept:null,said:[],changes:[],lie:()=>null,newCode:good,...more};
  const ok=(result,rest={})=>({status:200,body:{success:true,result,...rest}}), no={status:500,body:{success:false,errors:[{message:'account A private'}]}};
  const read=full=>{const path=full.replace(/\?per_page=50&page=\d+$/,''), page=Number(/page=(\d+)$/.exec(full)?.[1]??1);return ({'/zones':()=>s.zones?ok(s.zones):ok(page>1?[]:[{id:'Z',name:zone,account:{id:'A'}}],{result_info:{total_count:page>1?0:1}}),[base]:()=>s.workers?ok(s.workers.map(id=>({id}))):{status:403,body:null},[self]:()=>ok(shown(s)),
    [routes]:()=>ok(s.routes,s.count?{result_info:{total_count:s.count}}:{}),[`${ours}/deployments`]:()=>ok({deployments:s.past.map((version_id,i)=>({created_on:new Date(i*1000).toISOString(),versions:s.split?[{version_id,percentage:50},{version_id:id(8),percentage:50}]:[{version_id,percentage:100}]})).reverse()})}[path]
    ??(path.startsWith(`${ours}/versions/`)?()=>ok({resources:{bindings:s.bindings??bindings,script_runtime:{compatibility_date:s.date??compatibility}}}):null));};
  s.call=async(method,path,body)=>{
    if (method==='GET') {const answer=read(path);assert.ok(answer,`unknown address ${path}`);s.reads=(s.reads??0)+1;if (s.dead || s.blind?.(path,s)) throw Error('timeout');const got=answer();return s.odd500?{...got,status:500}:got;}
    const what=path===`${ours}/versions`?'upload':path===`${ours}/deployments`?'live':path===`${ours}/script-settings`?'settings':path===routes?'route':path===`${routes}/${s.routes.find(x=>x.script===worker && x.pattern===pattern)?.id}`?'unroute':assert.fail(`unknown change ${method} ${path}`);
    if (s.dead) throw Error('timeout');assert.equal(method,{upload:'POST',live:'POST',settings:'PATCH',route:'POST',unroute:'DELETE'}[what]);s.changes.push(what);
    const lie=s.lie(what,s);if (lie==='refused') return no;let result={};
    if (what==='upload') {const version=id(s.next++);if (lie!=='pretends') s.code.set(version,s.newCode);result={id:version};const meta=JSON.parse(await body.get('metadata').text());assert.deepEqual(meta,{main_module:'staging/worker.mjs',compatibility_date:compatibility,bindings});assert.deepEqual([...body.keys()],['metadata',...files.map(x=>x[0])]);}
    if (lie!=='pretends') {
      if (what==='live') {assert.equal(body.versions.length,1);s.past.push(body.versions[0].version_id);s.after?.(s);}
      if (what==='settings') s.settings={...s.settings,...structuredClone(body)};
      if (what==='route') {assert.deepEqual(body,{pattern,script:worker});s.routes.push({id:'r2',...body});}
      if (what==='unroute') s.routes=s.routes.filter(x=>!path.endsWith(`/${x.id}`));
    }
    if (lie==='lost') throw Error('timeout');return ok(result);
  };
  s.go=task=>run(task,{call:s.call,ask:async url=>{if (s.mute || !s.always && !s.routes.some(x=>x.pattern===pattern)) throw Error('no answer');return s.code.get(s.past.at(-1))(new Request(url));},store:{read:async()=>s.kept,write:async x=>{if (s.dead) throw Error('ended');s.kept=structuredClone(x);}},resolves:async()=>s.dns,load:async()=>code,say:x=>s.said.push(x),clock:()=>s.time,pause:async ms=>{s.time+=ms;}});
  return s;
}
const isBack=(s,live)=>{assert.equal(s.past.at(-1),id(1));assert.equal(s.routes.some(x=>x.script===worker),live);assert.ok(s.routes.includes(alien));assert.equal(recording(s.settings),null);};

test('it delivers over an old page and for the first time, and recover then changes nothing',async()=>{
  for (const live of [true,false]) {
    const s=cloud({live});await s.go('deliver');assert.equal(s.past.at(-1),id(2));assert.equal(s.kept.confirmed,true);assert.match(s.said.at(-1),/serves what we made/);assert.deepEqual(s.changes,['settings','upload','live',...(live?[]:['route'])]);
    const count=s.changes.length;await s.go('recover');assert.equal(s.changes.length,count);
  }
  const s=cloud();await s.go('recover');assert.deepEqual(s.changes,[]);
});
test('a change that was done but broke off counts by what is read; one that was only claimed never does',async()=>{
  for (const what of ['live','route','settings']) {const s=cloud({live:false,lie:w=>w===what?'lost':null});await s.go('deliver');assert.equal(s.kept.confirmed,true,what);}
  for (const lie of ['refused','pretends']) for (const what of ['live','route']) {const s=cloud({live:false,lie:w=>w===what?lie:null});await assert.rejects(s.go('deliver'),/NOT delivered/,`${lie} ${what}`);assert.ok(!s.kept.confirmed);s.lie=()=>null;await s.go('recover');isBack(s,false);}
  for (const lie of ['refused','lost']) {const s=cloud({lie:w=>w==='upload'?lie:null});await assert.rejects(s.go('deliver'),/upload was not confirmed/);await s.go('recover');isBack(s,true);}
});
test('whatever differs is never a success, and recover brings back what was served before',async()=>{
  const other=change=>request=>change(good(request),new URL(request.url)), head=(a,f)=>{const h=new Headers(a.headers);f(h);return new Response(a.body,{status:a.status,headers:h});};
  const wrongs={page:other((a,u)=>u.pathname==='/'?new Response('x',a):a),style:other((a,u)=>u.pathname==='/portal.css'?new Response('x',a):a),policy:other(a=>head(a,h=>h.delete('content-security-policy'))),'other hosts':other(a=>head(a,h=>h.set('strict-transport-security','max-age=86400; includeSubDomains'))),cookie:other(a=>head(a,h=>h.set('set-cookie','a=b'))),
    'sign-in':other((a,u)=>u.pathname.startsWith('/_auth') && u.protocol==='https:'?new Response(''):a),echo:other((a,u)=>u.pathname==='/billing'?new Response(u.search,{status:404}):a),'echo in a header':other((a,u)=>u.pathname==='/billing'?head(a,h=>h.set('x-a',u.search)):a),address:other((a,u)=>u.protocol==='http:'?new Response(null,{status:308,headers:{location:`https://${host}${u.pathname}${u.search}`}}):a)};
  for (const [name,newCode] of Object.entries(wrongs)) for (const live of [true,false]) {const s=cloud({newCode,live});await assert.rejects(s.go('deliver'),/NOT delivered/,name);assert.ok(s.time<=180_000);await s.go('recover');isBack(s,live);assert.match(s.said.at(-1),live?/Went back/:/shows none again/);await s.go('recover');isBack(s,live);}
  const on={logs:x=>{x.settings.observability.logs.enabled=true;},traces:x=>{x.settings.observability.traces.enabled=true;},all:x=>{x.settings.observability.enabled=true;},hidden:x=>{x.settings.observability=null;},shared:x=>{x.split=true;},date:x=>{x.date='2020-01-01';},issues:x=>{x.settings.observability.issues={enabled:true};},logpush:x=>{x.settings.logpush=true;},tail:x=>{x.settings.tail_consumers=[{service:'x'}];},address:x=>{x.subdomain.enabled=true;},preview:x=>{x.subdomain.previews_enabled=true;},
    binding:x=>{x.bindings=[...bindings,{type:'secret_text',name:'MORE'}];},value:x=>{x.bindings=[{...bindings[0],text:'production'}];},neighbour:x=>{x.routes=x.routes.map(r=>r===alien?{...alien,script:'changed'}:r);}};
  for (const [name,after] of Object.entries(on)) {const s=cloud({after});await assert.rejects(s.go('deliver'),/NOT delivered/,name);assert.ok(!s.kept.confirmed,name);}
});
test('the host alone, or Cloudflare alone, is not enough',async()=>{
  // The same page was already there, or something else answers: only the version, the route and the settings show it.
  const same=cloud({lie:w=>w==='live'?'pretends':null});same.code.set(id(1),good);await assert.rejects(same.go('deliver'),/our version is not the live one/);
  const route=cloud({live:false,always:true,lie:w=>w==='route'?'pretends':null});await assert.rejects(route.go('deliver'),/our route is not there/);
  const back=cloud({newCode:old});await assert.rejects(back.go('deliver'));back.lie=w=>w==='live'?'pretends':null;await assert.rejects(back.go('recover'),/the version before is not live/);
  const logs=cloud({after:x=>{x.settings.observability.enabled=true;}});await assert.rejects(logs.go('deliver'));logs.lie=w=>w==='settings'?'pretends':null;await assert.rejects(logs.go('recover'),/not proven off/);
  const neighbour=x=>{x.routes=x.routes.map(r=>r===alien?{...alien,script:'changed'}:r);};
  const moved=cloud({newCode:old,after:neighbour});await assert.rejects(moved.go('deliver'));await assert.rejects(moved.go('recover'),/other routes changed/);
  const stays=cloud({live:false,newCode:old});await assert.rejects(stays.go('deliver'));stays.always=true;stays.code.set(id(1),good);await assert.rejects(stays.go('recover'),/still serves a page/);
  const mute=cloud({newCode:old});await assert.rejects(mute.go('deliver'));mute.mute=true;await assert.rejects(mute.go('recover'),/Going back FAILED: no answer/);
  await assert.rejects(cloud({always:true}).go('off'),/still serves a page/);
});
test('recover never says that it went back when it did not, and leaves a version of somebody else alone',async()=>{
  for (const lie of ['refused','pretends']) {const s=cloud({newCode:old,lie:()=>null});s.code.set(id(1),good);await assert.rejects(s.go('deliver'));s.lie=w=>w==='live'?lie:null;await assert.rejects(s.go('recover'),/Going back FAILED/);assert.doesNotMatch(s.said.join(),/Went back/);}
  const first=cloud({live:false,newCode:old});await assert.rejects(first.go('deliver'));first.lie=w=>w==='unroute'?'pretends':null;await assert.rejects(first.go('recover'),/Going back FAILED: our route is still there/);
  const page=cloud({newCode:old});await assert.rejects(page.go('deliver'));page.code.set(id(1),()=>new Response('else'));await assert.rejects(page.go('recover'),/does not serve what it served before/);
  const s=cloud({after:x=>{x.past.push(id(9));x.code.set(id(9),old);}});await assert.rejects(s.go('deliver'),/NOT delivered/);const count=s.changes.length;await assert.rejects(s.go('recover'),/somebody else/);assert.equal(s.changes.length,count);
  // Ended at every single change, as by a time limit: recover finishes, twice as well as once.
  for (const what of ['upload','live','route']) {const x=cloud({live:false});x.lie=w=>{if (w===what) x.dead=true;return null;};await assert.rejects(x.go('deliver'),undefined,what);x.dead=false;x.lie=()=>null;await x.go('recover');await x.go('recover');isBack(x,false);}
});
test('the way back is patient: one lost read, one refused change or a silent minute does not end it',async()=>{
  const spoiled=async live=>{const s=cloud({live,newCode:old});if (live) s.code.set(id(1),good);s.after=x=>{x.settings.observability.enabled=true;};await assert.rejects(s.go('deliver'));s.after=null;s.reads=0;return s;};
  for (const live of [true,false]) {
    const plain=await spoiled(live);await plain.go('recover');const count=plain.reads;assert.ok(count>8);
    for (let n=1;n<=count;n++) {const s=await spoiled(live);s.blind=()=>s.reads===n;await s.go('recover');isBack(s,live);}
    for (const what of ['live','settings',...(live?[]:['unroute'])]) for (const lie of ['refused','pretends','lost']) {const s=await spoiled(live);let once=true;s.lie=w=>w===what && once?(once=false,lie):null;await s.go('recover');isBack(s,live);}
    const silent=await spoiled(live), from=silent.time;silent.blind=()=>silent.time<from+60_000;await silent.go('recover');isBack(silent,live);
    const dead=await spoiled(live), start=dead.time;dead.blind=()=>true;await assert.rejects(dead.go('recover'),/Going back FAILED: timeout/);assert.ok(dead.time-start<=130_000);
  }
  for (let n=1;n<=8;n++) {const s=cloud();s.blind=()=>s.reads===n;await s.go('off');assert.deepEqual(s.routes,[alien]);}
  let once=true;const s=cloud({lie:()=>once?(once=false,'refused'):null});await s.go('off');assert.deepEqual(s.routes,[alien]);
});
test('a list counts only when it is whole',async()=>{
  const rows=Array.from({length:120},(_,i)=>({id:i+1})), paged=(count,more=x=>x)=>async path=>{const n=Number(/page=(\d+)$/.exec(path)[1]);return more({result:rows.slice(50*(n-1),50*n),result_info:{total_count:n>3?0:count}},n);};
  assert.equal((await whole(paged(120),'/x')).length,120);assert.equal((await whole(paged(),'/x?a=b')).length,120);assert.equal((await whole(async()=>({result:rows}),'/x')).length,120);assert.deepEqual(await whole(async()=>({result:[]}),'/x'),[]);
  await assert.rejects(whole(paged(121),'/x'),/not complete/);await assert.rejects(whole(async()=>({}),'/x'),/cannot be read/);await assert.rejects(whole(paged(120,(x,n)=>n===2?{...x,result:[rows[0],...x.result]}:x),'/x'),/changed/);
  await assert.rejects(whole(async()=>({result:[],result_info:{total_count:3}}),'/x'),/not complete/);
  let n=0;await assert.rejects(whole(async()=>({result:[{id:++n}]}),'/x'),/no end/);
});
test('it stops before any change if something is not clear',async()=>{
  for (const [name,more,reason] of [['token',{workers:[worker,'other']},/can see other Workers/],['mark',{settings:{...settings,tags:[]}},/our mark/],['count',{count:9},/not complete/],['zones',{zones:[{id:'Z',name:zone,account:{id:'A'}},{id:'Y',name:'other.invalid',account:{id:'A'}}]},/no other/],['status',{odd500:true},/cannot be read/],['shared',{split:true},/not clear/],['blind',{blind:path=>path.startsWith(routes)},/timeout/],
    ['our route elsewhere',{routes:[{id:'r1',pattern,script:'other'}]},/not as expected/],['another route of ours',{routes:[{id:'r1',pattern:`${zone}/*`,script:worker}]},/not as expected/],['no record',{dns:false},/no DNS record/]]) {
    const s=cloud(more);await assert.rejects(s.go('deliver'),reason,name);assert.deepEqual(s.changes.filter(x=>x!=='settings'),[],name);assert.equal(s.kept,null,name);
  }
  const s=cloud({lie:w=>w==='settings'?'pretends':null});s.settings.logpush=true;await assert.rejects(s.go('deliver'),/Nothing was uploaded/);assert.deepEqual(s.changes,['settings']);
  await cloud({workers:null}).go('deliver'); // A token that may not list Workers at all.
});
test('off takes only our route away, and says it only when it is so',async()=>{
  const s=cloud();await s.go('off');assert.deepEqual(s.routes,[alien]);assert.deepEqual(s.changes,['unroute']);await s.go('off');assert.equal(s.changes.length,1);
  for (const lie of ['refused','pretends']) {const x=cloud({lie:()=>lie});await assert.rejects(x.go('off'),/NOT taken away/);assert.deepEqual(x.said,[]);}
  // Unclear things must not hold it up. They are named afterwards.
  const unclear={split:{split:true},'no mark':{settings:{...settings,tags:[]}},'nothing live':{past:[]},'second route':{routes:[{id:'r1',pattern,script:worker},{id:'r3',pattern:`${zone}/x`,script:worker},alien]},'more zones':{zones:[{id:'Z',name:zone,account:{id:'A'}},{id:'Y',name:'other.invalid',account:{id:'A'}}]},'more Workers':{workers:[worker,'other']},'settings silent':{blind:path=>path===self},'logs on':{settings:{logpush:true,tags:[worker]}}};
  for (const [name,more] of Object.entries(unclear)) {const x=cloud(more);await x.go('off');assert.ok(!x.routes.some(r=>r.pattern===pattern),name);assert.deepEqual(x.changes,['unroute'],name);assert.ok(x.routes.includes(alien) && x.routes.length===(name==='second route'?2:1),name);assert.match(x.said[0],/Our route is gone/);assert.match(x.said[1],/^WARNING: /,name);}
  const quiet=cloud({mute:true,lie:()=>'pretends'});await assert.rejects(quiet.go('off'),/our route is still there/); // A silent host alone proves nothing.
  const foreign=cloud({routes:[{id:'r1',pattern,script:'other'}],always:true});await assert.rejects(foreign.go('off'),/still serves a page/);assert.deepEqual(foreign.changes,[]);
});
test('green means the head of main with every Scaffold run passed',()=>{
  const sha='a'.repeat(64), one={head_sha:sha,head_branch:'main',event:'push',path:'.github/workflows/scaffold.yml',status:'completed',conclusion:'success'}, all=(...list)=>({sha,head:sha,runs:{total_count:list.length,workflow_runs:list}});
  green(all(one));green(all(one,one));
  for (const bad of [all(),all(one,{...one,conclusion:'failure'}),all({...one,status:'in_progress',conclusion:null},one),all({...one,head_sha:'b'.repeat(64)}),all({...one,event:'pull_request'}),all({...one,head_branch:'x'}),all({...one,path:'.github/workflows/other.yml'}),{...all(one),head:'b'.repeat(64)},{...all(one),runs:{total_count:2,workflow_runs:[one]}},{...all(one),runs:null},{...all(one),sha:undefined,head:undefined}]) assert.throws(()=>green(bad));
});
test('host, Worker and settings are the approved ones, and nothing else is in reach',async()=>{
  assert.deepEqual([host,worker,zone,pattern,bindings],['staging.cassist.app','cassist-portal-staging','cassist.app','staging.cassist.app/*',[{type:'plain_text',name:'CASSIST_ENVIRONMENT',text:'staging'}]]);assert.deepEqual(settings,{logpush:false,tail_consumers:[],observability:{enabled:false,head_sampling_rate:0,redact_query_string:true,logs:{enabled:false,head_sampling_rate:0,invocation_logs:false,persist:false},traces:{enabled:false,head_sampling_rate:0,persist:false}}});
  const text=await readFile(new URL('./deliver.mjs',import.meta.url),'utf8');assert.deepEqual([...new Set(text.match(/https:\/\/[\w.]+/g))].sort(),['https://api.cloudflare.com','https://api.github.com']);assert.doesNotMatch(text,/sk_|stripe\.com/);assert.deepEqual(text.match(/AbortSignal\.timeout\([^)]*\)/g),['AbortSignal.timeout(10_000)']); // The five minutes of the way back hang on it.
  assert.equal(await difference(css,async url=>good(new Request(url))),null);
});
test('the workflow: by hand, main, first attempt, green, and the way back always runs',async()=>{
  const flow=await readFile(new URL('../../../.github/workflows/portal-staging.yml',import.meta.url),'utf8'), steps=flow.split(/^      - /m).slice(1), at=text=>{const found=steps.flatMap((step,i)=>step.includes(text)?[i]:[]);assert.equal(found.length,1,text);return found[0];};
  assert.deepEqual(/^on:\n((?: .*\n)+)/m.exec(flow)[1].match(/^  \w+/gm),['  workflow_dispatch']);assert.equal(flow.match(/runs-on:/g).length,1);assert.match(flow,/^    if: github\.ref == 'refs\/heads\/main'$/m);assert.match(flow,/^    environment: portal-staging /m);assert.match(flow,/^    shell: bash /m);assert.match(flow,/cancel-in-progress: false/);
  assert.match(steps[0],/test "\$GITHUB_RUN_ATTEMPT" = 1/);assert.match(steps[0],/test "\$GITHUB_REF" = refs\/heads\/main/);
  const checked=at('deliver.mjs green'), out=at('deliver.mjs deliver'), back=at('deliver.mjs recover');assert.equal(out,checked+1);assert.equal(back,out+1);
  assert.match(steps[back],/if: always\(\) && inputs\.task == 'deliver'/);for (const i of [checked,out]) assert.match(steps[i],/if: inputs\.task == 'deliver'/);
  const minutes=steps.map(step=>Number(/timeout-minutes: (\d+)/.exec(step)?.[1])), job=Number(/^    timeout-minutes: (\d+)/m.exec(flow)[1]);assert.ok(minutes.every(x=>x>0) && minutes.reduce((a,b)=>a+b)<=job);
  for (const [i,step] of steps.entries()) if (step.includes('secrets.')) {assert.ok([out,back,at('deliver.mjs off')].includes(i));assert.deepEqual(step.match(/secrets\.\w+/g),['secrets.PORTAL_STAGING_CLOUDFLARE_KEY']);assert.match(step,/printf %s "\$KEY" \| env -u KEY node /);}
  for (const i of [back,at('deliver.mjs off')]) assert.equal(minutes[i],5);
  assert.doesNotMatch(flow,/op:\/\/|vars\.|: write|npm |npx /);for (const [line] of flow.matchAll(/uses: .*/g)) assert.match(line,/@[0-9a-f]{40} /);
});
