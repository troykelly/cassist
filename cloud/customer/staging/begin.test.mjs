// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// No network: a made-up Cloudflare that knows exactly our calls.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {openSync} from 'node:fs';
import test from 'node:test';
import {begin,empty} from './begin.mjs';
import {pattern,recording,settings,worker,zone} from './deliver.mjs';

const scripts='/accounts/A/workers/scripts', ours=`${scripts}/${worker}`, self=`/accounts/A/workers/workers/${worker}`, version='22222222-1111-4111-8111-111111111111', home={id:'Z',name:zone,account:{id:'A'}}, away={id:'Y',name:'other.invalid',account:{id:'A'}};
const names=['Individual Workers Editor','Workers Routes Write','Zone Read','Workers Admin','API Tokens Write','Workers Scripts Write'];
function cloud(more={}) {
  const s={list:[{id:'T0',name:'other'}],routes:[],set:null,sub:null,past:[],changes:[],said:[],tokens:new Set(),lie:()=>null,reach:{},self:200,...more}, ok=(result,info)=>({status:200,body:{success:true,result,...(info?{result_info:info}:{})}}), none=status=>({status,body:{success:false}});
  const get=full=>{
    const path=full.replace(/[?&]per_page=50&page=\d+$/,''), page=Number(/page=(\d+)$/.exec(full)?.[1]??1);
    return path===`/zones?name=${zone}`?ok([home]):path==='/zones'?ok(page>1?[]:[home,away],{total_count:page>1?0:2}):path==='/accounts/A/workers/workers?order_by=name'?ok(s.list.slice(50*(page-1),50*page),{total_count:s.count??s.list.length}):path==='/zones/Z/workers/routes'?ok(s.routes)
      :path==='/user/tokens/permission_groups'?ok(names.map(name=>({name,id:`g ${name}`}))):path==='/user'?ok({id:'U'}):path==='/user/tokens/verify'?s.self===200?ok({id:'S'}):none(s.self):path===self?s.set?ok({name:worker,...s.set,subdomain:s.sub}):none(404):path===`${ours}/versions/${version}`?ok({})
      :path===`${ours}/deployments`?s.past.length?ok({deployments:s.past.map(version_id=>({versions:[{version_id,percentage:100}]}))}):none(404):path.startsWith('/user/tokens/')?s.tokens.has(path.slice(13))?ok({}):none(404):assert.fail(path);
  };
  s.call=async(method,path,body)=>{
    if (method==='GET') return get(path);
    s.changes.push(`${method} ${path}`);const lie=s.lie(path);if (lie==='refused') return none(500);
    if (path==='/accounts/A/workers/workers') {assert.deepEqual([body.name,body.tags,body.subdomain,recording(body)],[worker,[worker],{enabled:false,previews_enabled:false},null]);s.list=[...s.list,{id:'T1',name:worker}];s.set={...body,...s.odd};s.sub=s.oddAddress??body.subdomain;}
    else if (path===`${ours}/versions`) return ok({id:version});
    else if (path===`${ours}/deployments`) s.past.push(body.versions[0].version_id);
    else if (path==='/user/tokens') {s.asked=body;s.tokens.add('K');if (lie==='lost') throw Error('timeout');return ok({id:'K',value:'SECRETVALUE'});}
    else if (path==='/user/tokens/K' && method==='DELETE') s.tokens.delete('K');
    else if (path==='/user/tokens/S' && method==='DELETE') s.self=401;else assert.fail(path);
    if (lie==='lost') throw Error('timeout');return ok({});
  };
  s.as=value=>async(method,full)=>{assert.deepEqual([value,method],['SECRETVALUE','GET']);const path=full.replace(/\?per_page=50&page=\d+$/,''), r=s.reach;
    if (r.late>0) {r.late--;return none(403);}
    for (const [name,at] of Object.entries({all:scripts,dns:'/zones/Z/dns_records',tokens:'/user/tokens',list:'/accounts/A/workers/workers',other:'/accounts/A/workers/workers/other',code:`${scripts}/other`,away:'/zones/Y/workers/routes'})) if (path===at) {if (r[name]==='silent') throw Error('timeout');return r[name]==='down'?none(500):r[name]?ok([{id:'other',name:'other'}]):none(403);}
    if (r.blind && path.startsWith(r.blind)) return none(403);
    if (path==='/zones' && !r.zones) return ok(full.endsWith('page=1')?[home]:[]);return get(full);};
  s.go=task=>begin(task,{call:s.call,as:s.as,say:x=>s.said.push(x),clock:()=>Date.UTC(2026,11,26),pause:async()=>{}});return s;
}
const ready=more=>cloud({list:[{id:'T0',name:'other'},{id:'T1',name:worker}],set:{...settings,tags:[worker]},sub:{enabled:false,previews_enabled:false},past:[version],...more});

test('it makes the empty Worker once, and finishes one that was broken off',async()=>{
  const s=cloud();assert.equal(await s.go('worker'),null);assert.deepEqual(s.changes,['POST /accounts/A/workers/workers',`POST ${ours}/versions`,`POST ${ours}/deployments`]);assert.match(s.said[0],/Made the Worker/);
  await s.go('worker');assert.equal(s.changes.length,3);assert.match(s.said[1],/already there/);
  const lost=cloud({lie:path=>path.endsWith('/workers/workers')?'lost':null});await lost.go('worker');assert.deepEqual(lost.past,[version]);
  const half=cloud({lie:path=>path.endsWith('/deployments')?'refused':null});await assert.rejects(half.go('worker'),/not live/);half.lie=()=>null;await half.go('worker');assert.deepEqual(half.past,[version]);
  assert.equal((await (await import(`data:text/javascript,${encodeURIComponent(empty)}`)).default.fetch()).status,503);
});
test('it leaves a Worker without our mark alone, reads whole lists, and says it when the result is not as expected',async()=>{
  const many=Array.from({length:70},(_,i)=>({id:`N${i}`,name:`n${i}`}));
  const taken=ready({set:{...settings,tags:[]},list:[...many,{id:'T1',name:worker}]});await assert.rejects(taken.go('worker'),/without our mark/);assert.deepEqual(taken.changes,[]);
  const cut=cloud({count:9});await assert.rejects(cut.go('worker'),/not complete/);assert.deepEqual(cut.changes,[]);
  const used=ready({routes:[{id:'r',pattern,script:worker}]});await assert.rejects(used.go('worker'),/only for the beginning/);assert.deepEqual(used.changes,[]);
  for (const more of [{odd:{observability:null}},{odd:{logpush:true}},{odd:{tags:[]}},{oddAddress:{enabled:true,previews_enabled:false}},{oddAddress:{enabled:false,previews_enabled:true}}]) {const s=cloud(more);await assert.rejects(s.go('worker'),/LOOK AT IT NOW/);assert.deepEqual(s.said,[]);}
  const s=cloud({list:many});s.lie=path=>{if (path.endsWith('/deployments')) s.list=s.list.filter(x=>x.name!=='n69');return null;};await assert.rejects(s.go('worker'),/other Workers changed/);
  const r=cloud();r.lie=path=>{if (path.endsWith('/deployments')) r.routes=[{id:'r',pattern:'x/*',script:worker}];return null;};await assert.rejects(r.go('worker'),/has a route/);
});
test('the key is for this Worker and this zone for 30 days, and is never in a message',async()=>{
  const s=ready({reach:{late:2}});assert.equal(await s.go('key'),'SECRETVALUE');assert.equal(s.asked.expires_on,'2027-01-25T00:00:00Z');assert.match(s.said.join(),/until 2027-01-25/);assert.doesNotMatch(s.said.join(),/SECRET/);
  const inZone={'com.cloudflare.api.account.zone.Z':'*'};assert.deepEqual(s.asked.policies.map(x=>[x.effect,x.resources,x.permission_groups]),[['allow',{'com.cloudflare.api.account.A':{'com.cloudflare.edge.worker.script.T1':'*'}},[{id:'g Individual Workers Editor'}]],['allow',inZone,[{id:'g Workers Routes Write'}]],['allow',inZone,[{id:'g Zone Read'}]]]);
  await assert.rejects(cloud().go('key'),/not there yet/);await assert.rejects(ready({set:{...settings,tags:[]}}).go('key'),/not there yet/);await assert.rejects(ready({list:[{id:'T1',name:worker}]}).go('key'),/nothing to try/);
  await assert.rejects(ready({lie:path=>path==='/user/tokens'?'lost':null}).go('key'),/If there is one named "cassist-portal-staging until 2027-01-25/);
});
test('a key that reaches more, or whose limits are not proven, is taken back and never handed out',async()=>{
  for (const reach of [{all:true},{dns:true},{tokens:true},{other:true},{list:true},{code:true},{away:true},{zones:true},{late:99},{blind:`${ours}/versions/`},{blind:`${ours}/deployments`},{blind:self},{blind:'/zones/Z/workers/routes'},{away:'down'},{dns:'silent'}]) {const x=ready({reach});await assert.rejects(x.go('key'),error=>/It was taken back/.test(error.message) && !/SECRET/.test(error.message),JSON.stringify(reach));assert.equal(x.tokens.size,0);assert.deepEqual(x.said,[]);}
  let left=2;const slow=ready({reach:{dns:true},lie:path=>path==='/user/tokens/K' && left-->0?'refused':null});await assert.rejects(slow.go('key'),/It was taken back/);
  const kept=ready({reach:{dns:true},lie:path=>path==='/user/tokens/K'?'refused':null});await assert.rejects(kept.go('key'),/could NOT be taken back. Delete "cassist/);
});
test('a token never goes to a screen',()=>{
  for (const task of ['short','key']) {const {status,stderr}=spawnSync(process.execPath,[new URL('./begin.mjs',import.meta.url).pathname,task],{input:'{}',stdio:['pipe',openSync('/dev/null','w'),'pipe'],encoding:'utf8'});assert.equal(status,1);assert.match(stderr,/not to a screen/);}
});
test('the short token ends after two hours or when told, and only then says so',async()=>{
  const s=cloud();assert.equal(await s.go('short'),'SECRETVALUE');assert.equal(s.asked.expires_on,'2026-12-26T02:00:00Z');assert.deepEqual(s.asked.policies.map(x=>x.permission_groups[0].id),['g Workers Admin','g Zone Read','g Workers Routes Write','g API Tokens Write']);assert.doesNotMatch(s.said.join(),/SECRET/);
  await s.go('end');assert.match(s.said.at(-1),/taken back/);assert.deepEqual(s.changes.at(-1),'DELETE /user/tokens/S');
  const x=cloud({lie:()=>'refused'});await assert.rejects(x.go('end'),/could NOT be taken back/);assert.deepEqual(x.said,[]);await assert.rejects(cloud().go('else'),/unknown task/);
});
