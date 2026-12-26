// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Offline, synthetic workerd exercise for the exact portal package closure.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {mkdir,readFile,realpath,writeFile} from 'node:fs/promises';
import {dirname,isAbsolute,join,posix} from 'node:path';
import {binaryHash,compatibilityDate,runtimeVersion,schemaHash} from '../backend/native-do/pin.mjs';
import {aliases,checked,digest,modules,portalArchives} from './native-pins.mjs';

const [artifacts]=process.argv.slice(2);
assert.ok(process.argv.length===3 && isAbsolute(artifacts) && await realpath(artifacts)===artifacts);
const binary=join(artifacts,'workerd'), schema=await checked(join(artifacts,'workerd.capnp'),schemaHash);
const elf=await checked(binary,binaryHash(process.arch));
assert.deepEqual([...elf.subarray(0,6)],[127,69,76,70,2,1]);
assert.equal(elf.readUInt16LE(18),process.arch==='arm64'?183:62);
const env={HOME:artifacts,TMPDIR:artifacts,LANG:'C',PATH:'/usr/bin:/bin'};
assert.equal(execFileSync(binary,['--version'],{env,encoding:'utf8',timeout:3000,maxBuffer:4096}).trim(),runtimeVersion);
const root=join(artifacts,'portal-fixture');
await mkdir(root,{mode:0o700});
const embedded=[];
const staged=[];
async function put(file,bytes,embed=false) {
  await mkdir(dirname(join(root,file)),{recursive:true});
  await writeFile(join(root,file),bytes,{flag:'wx',mode:0o400});
  if (embed) embedded.push(file);
  if (file.endsWith('.mjs') || file.endsWith('.js')) staged.push(join(root,file));
}
const decoder=new TextDecoder('utf-8',{fatal:true});
const exact={
  'portal-oidc.mjs':[["import * as oidc from 'openid-client';",'openid-client']],
  'portal-transaction.mjs':[
    ["import { CompactEncrypt } from 'jose/jwe/compact/encrypt';",'jose/jwe/compact/encrypt'],
    ["import { compactDecrypt } from 'jose/jwe/compact/decrypt';",'jose/jwe/compact/decrypt'],
  ],
  'vendor/openid-client/build/index.js':[
    ["import * as oauth from 'oauth4webapi';",'oauth4webapi'],
    ["import { compactDecrypt } from 'jose/jwe/compact/decrypt';",'jose/jwe/compact/decrypt'],
    ["import { JOSEError } from 'jose/errors';",'jose/errors'],
    ["export { AuthorizationResponseError, ResponseBodyError, WWWAuthenticateChallengeError, } from 'oauth4webapi';",'oauth4webapi'],
  ],
};
function link(file,bytes,edges) {
  const lines=decoder.decode(bytes).split('\n');
  for (const [specifier,target] of Object.entries(edges)) {
    assert.ok(Object.hasOwn(modules,target));
    const path=posix.relative(posix.dirname(file),`vendor/${target}`);
    if (specifier.startsWith('.')) {
      assert.equal(posix.normalize(path),posix.normalize(specifier));
      continue;
    }
    assert.equal(aliases[specifier],target);
    const declarations=(exact[file]??[]).filter(([,s])=>s===specifier);
    assert.ok(declarations.length);
    for (const [statement] of declarations) {
      const hits=lines.flatMap((line,i)=>line===statement?[i]:[]);
      assert.equal(hits.length,1,'exact declaration changed');
      lines[hits[0]]=statement.replace(`'${specifier}'`,`'${path.startsWith('.')?path:`./${path}`}'`);
    }
  }
  const output=lines.join('\n');
  assert.ok(!/\bimport\s*\(/.test(output));
  for (const match of output.matchAll(/^(?:import\b[^\r\n]*?\bfrom\s*|export\b[^\r\n]*?\bfrom\s*|import\s*)(['"])([^'"\r\n]+)\1/gm))
    assert.ok(match[2].startsWith('./') || match[2].startsWith('../'),'unexpected bare import');
  return output;
}

await put('schema.capnp',schema);
for (const {name,files} of portalArchives()) {
  for (const [,file,size,hash] of files) {
    const data=await checked(join(artifacts,file),hash,size);
    if (file.endsWith('/LICENSE.md')) {
      assert.equal(digest(await readFile(new URL(`licenses/${name}.txt`,import.meta.url))),hash);
      continue;
    }
    const [, ,edges]=modules[file.slice('vendor/'.length)];
    await put(file,link(file,data,edges),true);
  }
}
const app='portal-oidc.mjs', exercise='portal-oidc.exercise.mjs';
const transaction='portal-transaction.mjs', transactionExercise='portal-transaction.exercise.mjs';
await put(transaction,link(transaction,await readFile(new URL(transaction,import.meta.url)),{
  'jose/jwe/compact/encrypt':aliases['jose/jwe/compact/encrypt'],
  'jose/jwe/compact/decrypt':aliases['jose/jwe/compact/decrypt'],
}),true);
await put(transactionExercise,link(transactionExercise,await readFile(new URL(transactionExercise,import.meta.url)),{}),true);
await put(app,link(app,await readFile(new URL(app,import.meta.url)),{'openid-client':aliases['openid-client']}),true);
await put(exercise,link(exercise,await readFile(new URL(exercise,import.meta.url)),{}),true);
// The test-only SQLite composition must not enter the workerd module list.
const composition='portal-composition.test.mjs';
for (const file of ['billing.mjs','login-replay.mjs','pages.mjs','portal-http.mjs','portal-session.mjs',composition]) await put(file,await readFile(new URL(file,import.meta.url)));
const node=await realpath(process.execPath);
const preflight=`if (!/^26\\.15\\.[01]$/.test(process.versions.node) || Object.keys(process.env).length ||
  !process.allowedNodeEnvironmentFlags.has('--allow-net') || !process.permission ||
  ['net','child','worker','fs.write','addons'].some(scope=>process.permission.has(scope)))
  throw Error('unqualified offline Node fixture');`;
let compositionOutput;
try {
  compositionOutput=execFileSync(node,['--permission','--test-reporter=tap',...staged.map(path=>`--allow-fs-read=${path}`),
    `--import=data:text/javascript,${encodeURIComponent(preflight)}`,join(root,composition)],
  {cwd:root,env:{},stdio:['ignore','pipe','pipe'],encoding:'utf8',timeout:5000,maxBuffer:8192});
} catch { throw Error('offline Node portal composition failed'); }
assert.ok(/^# tests 1$/m.test(compositionOutput) && /^# pass 1$/m.test(compositionOutput),
  'offline Node portal composition missing pass');
console.log('portal Node SQLite composition: 1/1');
// The same session code, and billing, on the SQLite of a real Durable Object.
const storageExercise='portal-storage.exercise.mjs';
const fetchExercise='portal-fetch.exercise.mjs', costExercise='portal-cost.exercise.mjs';
for (const file of ['portal-storage.mjs',storageExercise,fetchExercise,costExercise]) await put(file,await readFile(new URL(file,import.meta.url)),true);
embedded.push('billing.mjs','login-replay.mjs','portal-session.mjs');
await mkdir(join(root,'storage'),{mode:0o700}); // workerd has no SQLite for objects in memory
await put('fixture.mjs',`import {DurableObject} from 'cloudflare:workers';
import {exercisePortalOidc} from './${exercise}';
import {exercisePortalStorage} from './${storageExercise}';
import {portalObject} from './portal-storage.mjs';
import {exercisePortalFetch} from './${fetchExercise}';
import {exercisePortalCost} from './${costExercise}';
export class PortalStorage extends DurableObject {asked=0;
alarm() {} // The runtime sets no alarm without it.
count() {return ++this.asked;}
async fetch(request) {
  try {return Response.json(await (new URL(request.url).pathname==='/cost'?exercisePortalCost:exercisePortalStorage)(this.ctx.storage,this));} catch {return new Response(null,{status:500});}
}}
export default {async fetch(request,env) {
  if (request.method==='POST' && new URL(request.url).pathname==='/fetch')
    try {return Response.json(await exercisePortalFetch());} catch {return new Response(null,{status:500});}
  if (request.method==='POST' && new URL(request.url).pathname==='/storage')
    return portalObject(env.STORAGE).fetch(request);
  if (request.method==='POST' && new URL(request.url).pathname==='/cost')
    return env.STORAGE.get(env.STORAGE.idFromName('cost')).fetch(request);
  // Every request must reach the same object, or billing's limit in memory is no limit.
  if (request.method==='POST' && new URL(request.url).pathname==='/one')
    return Response.json({count:await portalObject(env.STORAGE).count()});
  if (request.method!=='POST' || new URL(request.url).pathname!=='/exercise') return new Response(null,{status:404});
  try {return Response.json(await exercisePortalOidc());} catch {return new Response(null,{status:500});}
}};`,true);
const q=JSON.stringify;
await put('fixture.capnp',`using Workerd = import "schema.capnp";
const config :Workerd.Config = (
  services = [
    (name = "fixture", worker = (compatibilityDate = ${q(compatibilityDate)}, globalOutbound = "deny",
      modules = [${['fixture.mjs',...embedded.filter(x=>x!=='fixture.mjs')].map(x=>`(name = ${q(x)}, esModule = embed ${q(x)})`).join(',')} ],
      durableObjectNamespaces = [(className = "PortalStorage", uniqueKey = "synthetic-portal-storage", enableSql = true)],
      durableObjectStorage = (localDisk = "disk"), bindings = [(name = "STORAGE", durableObjectNamespace = "PortalStorage")])),
    (name = "disk", disk = (path = "storage", writable = true)),
    (name = "deny", worker = (compatibilityDate = ${q(compatibilityDate)}, globalOutbound = "deny",
      modules = [(name = "deny.mjs", esModule = "export default {fetch(r){return new Response(null,{status:302,headers:{location:r.url}});}};")]))],
  sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "fixture")]);`);

const child=spawn(binary,['serve','--experimental','--control-fd','1','fixture.capnp'],{cwd:root,env,stdio:['ignore','pipe','pipe']});
// Drain all stderr, but keep only a bounded private startup sample. Report
// allowlisted categories, never raw diagnostics or protocol payloads.
const stderr=Buffer.alloc(16*1024);
let sampled=0;
child.stderr.on('data',chunk=>{
  const n=Math.min(chunk.length,stderr.length-sampled);
  if (n>0) {chunk.copy(stderr,sampled,0,n);sampled+=n;}
});
const exit=new Promise(resolve=>{
  child.once('error',()=>resolve({spawnError:true}));
  child.once('exit',(code,signal)=>resolve({code,signal}));
});
const closed=new Promise(resolve=>child.once('close',resolve));
function startupDiagnostic(status={}) {
  const text=stderr.toString('utf8',0,sampled);
  const categories=[
    ['module-resolution',/module (?:not found|not defined|not registered)|cannot find module|no such module|failed to resolve/i],
    ['config',/config|capnp|parse error/i],
    ['compatibility',/compatibility (?:date|flag)|unsupported compatibility/i],
    ['bind',/address already in use|bind.*fail|listen.*fail/i],
  ].filter(([,re])=>re.test(text)).map(([category])=>category);
  const signal=['SIGTERM','SIGKILL','SIGABRT','SIGSEGV','SIGINT'].includes(status.signal)?status.signal:'none';
  console.error(`portal native startup status=${Number.isInteger(status.code)?status.code:'none'} signal=${signal} category=${status.spawnError?'spawn':categories.join(',')||'unknown'} stderr_sample_bytes=${sampled}`);
}
const ready=new Promise((resolve,reject)=>{
  let line='';
  child.stdout.on('data',bytes=>{
    line+=bytes.toString('utf8');
    if (line.length>1024) return reject(Error('invalid portal listener control output'));
    if (!line.includes('\n')) return;
    child.stdout.pause();
    try {
      const {socket,port}=JSON.parse(line.trim());
      assert.ok(socket==='http' && Number.isInteger(port) && port>0 && port<65536);
      resolve(port);
    } catch {reject(Error('invalid portal listener control output'));}
  });
});
const timeout=(ms,label)=>new Promise((_,reject)=>AbortSignal.timeout(ms).addEventListener('abort',()=>reject(Error(label)),{once:true}));
try {
  let status,port;
  try {
    port=await Promise.race([ready,timeout(5000,'portal listener readiness timeout'),exit.then(async result=>{
      status=result;
      await Promise.race([closed,timeout(1000,'portal diagnostic close timeout')]);
      throw Error('portal listener exited before readiness');
    })]);
  } catch (error) {startupDiagnostic(status);throw error;}
  const response=await fetch(`http://127.0.0.1:${port}/exercise`,{method:'POST',redirect:'error',signal:AbortSignal.timeout(15000)});
  assert.equal(response.status,200,'portal native exercise');
  const reader=response.body.getReader();
  let size=0;
  const chunks=[];
  for (;;) {
    const {done,value}=await reader.read();
    if (done) break;
    size+=value.length;
    assert.ok(size<=1024);
    chunks.push(value);
  }
  const expected={accepted:1,negativeCases:21,acceptedNetwork:{discovery:1,token:1,jwks:1},sealed:{winners:1,markers:2,claimCalls:5}};
  assert.deepEqual(JSON.parse(decoder.decode(Buffer.concat(chunks))),expected);
  console.log(`portal workerd ${process.arch}: ${JSON.stringify(expected)}`);
  const stored=await fetch(`http://127.0.0.1:${port}/storage`,{method:'POST',redirect:'error',signal:AbortSignal.timeout(15000)});
  assert.equal(stored.status,200,'portal storage exercise');
  const kept={sessions:4,slots:4,markers:9};
  assert.deepEqual(JSON.parse((await stored.text()).slice(0,1024)),kept);
  console.log(`portal workerd storage: ${JSON.stringify(kept)}`);
  const fetched=await fetch(`http://127.0.0.1:${port}/fetch`,{method:'POST',redirect:'error',signal:AbortSignal.timeout(15000)});
  assert.equal(fetched.status,200,'portal fetch exercise');
  const sent={identity:[302],stripe:[302]};
  assert.deepEqual(JSON.parse((await fetched.text()).slice(0,1024)),sent);
  console.log(`portal workerd fetch: ${JSON.stringify(sent)}`);
  for (const count of [1,2,3]) {
    const one=await fetch(`http://127.0.0.1:${port}/one`,{method:'POST',redirect:'error',signal:AbortSignal.timeout(15000)});
    assert.deepEqual(await one.json(),{count},'one object for all requests');
  }
  console.log('portal workerd: one object for all requests');
  // What Cloudflare and Stripe count for each step: rows read, rows written, calls to
  // Stripe. A change that costs more fails here; one that costs less lowers the number.
  const cost=await fetch(`http://127.0.0.1:${port}/cost`,{method:'POST',redirect:'error',signal:AbortSignal.timeout(15000)});
  assert.equal(cost.status,200,'portal cost exercise');
  const {steps,stored:held,alarms}=await cost.json();
  assert.equal(alarms,1,'one alarm for all sign-ins');
  assert.deepEqual(Object.fromEntries(Object.entries(steps).map(([name,{read,written,stripe}])=>[name,[read,written,stripe]])),{
    'sign-in':[15,6,0],'sign-in that removes four expired sessions':[29,10,0],'page view: session':[2,0,0],'sign-out':[5,1,0],
    'buy':[5,6,2],'event that changes something':[4,1,1],'event that changes nothing':[3,0,1],
    'access, paid':[1,0,0],'page view: billing':[1,0,0],'access, once a day':[5,1,2],'access, unknown account':[0,0,0],
  });
  // Whole pages, not always the same number. Billing has an index of logins, too.
  assert.ok(held.rows===605 && held.bytes<=256*1024,'stored bytes');
  console.log(`portal workerd cost: ${held.rows} rows in ${held.bytes} bytes`);
} finally {
  child.kill('SIGTERM');
  try {await Promise.race([exit,timeout(2000,'portal native termination timeout')]);}
  catch {child.kill('SIGKILL');await Promise.race([exit,timeout(2000,'portal native reap timeout')]);throw Error('portal native shutdown escalated');}
}
