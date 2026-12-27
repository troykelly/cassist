// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {spawn, execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {copyFile, mkdir, readFile, rm, writeFile} from 'node:fs/promises';
import {mkdtempSync, rmSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {dirname, isAbsolute, join} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';
import {once} from 'node:events';
import { checkPrivateIngress } from './edge-client.mjs';
import { appUpgrade } from './app-client.mjs';
import { startEnginePeer } from './engine-peer.mjs';
import { bindEngineCapabilities, encodeEngineResult, ENGINE_PROTOCOL } from '../remote-browse-wss/engine-wire.mjs';
import {binaryHash, compatibilityDate, runtimeVersion, schemaHash} from './pin.mjs';

const [binary, schema, rustPeer] = process.argv.slice(2);
assert.ok(process.platform === 'linux' && ['x64','arm64'].includes(process.arch), 'Linux x64/ARM64 only');
assert.ok([4,5].includes(process.argv.length) && isAbsolute(binary) && isAbsolute(schema) &&
  (rustPeer === undefined || isAbsolute(rustPeer)), 'supply absolute verified runtime and fixture paths');
assert.equal(createHash('sha256').update(await readFile(schema)).digest('hex'),schemaHash,'official schema');
async function validateBinary() {
  const bytes = await readFile(binary);
  assert.equal(createHash('sha256').update(bytes).digest('hex'),binaryHash(process.arch),'official binary');
  assert.deepEqual([...bytes.subarray(0,6)],[127,69,76,70,2,1],'64-bit little-endian ELF');
  assert.equal(bytes.readUInt16LE(18),process.arch==='arm64'?183:62,'native architecture');
}
await validateBinary();
const root = fileURLToPath(new URL('../../../',import.meta.url));
const files = ['cloud/backend/native-do/fixture.mjs', 'cloud/backend/native-do/artwork.mjs','cloud/backend/native-do/settlement.mjs',
  'cloud/backend/artwork-index/index.mjs', 'cloud/backend/remote-browse-wss/tenant.mjs',
  'cloud/backend/remote-browse-wss/upgrade-proof.mjs','cloud/backend/remote-browse-wss/synthetic-proof.test-helper.mjs',
  'cloud/backend/remote-browse-wss/authority.mjs','cloud/backend/remote-browse-wss/relay.mjs',
  'cloud/backend/native-do/edge.mjs','cloud/backend/remote-browse-wss/app-admission.mjs',
   'cloud/backend/remote-browse-wss/app-wire.mjs','cloud/backend/remote-browse-wss/engine-wire.mjs','api/app-wire/operations.json'];
const quote = JSON.stringify;
const modules = names=>names.map(name=>`(name = ${quote(name)}, ${name.endsWith('.json')?'json':'esModule'} = embed ${quote(name)})`).join(',');
const appModules = ['cloud/backend/native-do/edge.mjs','cloud/backend/remote-browse-wss/app-admission.mjs',
  'cloud/backend/remote-browse-wss/upgrade-proof.mjs'];
const config = `using Workerd = import "schema.capnp";
const config :Workerd.Config = (
  services = [
    (name = "fixture", worker = (
      compatibilityDate = ${quote(compatibilityDate)},
       modules = [${modules(files)}],
      globalOutbound = "deny",
       bindings = [(name = "RELAY", durableObjectNamespace = "NativeRelay"), (name = "SQL", durableObjectNamespace = "NativeSql"),
         (name = "ARTWORK", durableObjectNamespace = "NativeArtwork"), (name = "SETTLEMENT", durableObjectNamespace = "NativeSettlement")],
      durableObjectNamespaces = [(className = "NativeRelay", uniqueKey = "synthetic-relay", enableSql = true),
         (className = "NativeSql", uniqueKey = "synthetic-sql", enableSql = true),
         (className = "NativeArtwork", uniqueKey = "synthetic-artwork", enableSql = true),
         (className = "NativeSettlement", uniqueKey = "synthetic-settlement", enableSql = true)], durableObjectStorage = (localDisk = "scratch")
    )),
    (name = "app-edge", worker = (
      compatibilityDate = ${quote(compatibilityDate)}, globalOutbound = "deny",
      modules = [${modules(appModules)}],
      bindings = [(name = "RELAY", durableObjectNamespace = (serviceName = "fixture", className = "NativeRelay"))]
    )),
    (name = "deny", worker = (compatibilityDate = ${quote(compatibilityDate)}, globalOutbound = "deny",
      modules = [(name = "deny.mjs", esModule = "export default { fetch(){ throw Error('native fixture outbound denied') } };")])),
    (name = "scratch", disk = (path = ".", writable = true))
  ],
   sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "fixture"),
      (name = "app", address = "127.0.0.1:0", http = (), service = "app-edge")]
);`;

const sockets = new Set();
let child, exited;
const scratch = mkdtempSync(join(tmpdir(),'cassist-workerd-'));
// Last resort for exits that skip the finally below: an unhandled rejection,
// an uncaught error, or a parent's timeout signal. Only SIGKILL escapes it.
process.once('exit',()=>{
  child?.kill('SIGKILL');
  rmSync(scratch,{recursive:true,force:true,maxRetries:10,retryDelay:50});
});
for (const signal of ['SIGHUP','SIGINT','SIGTERM']) process.once(signal,()=>process.exit(1));
let rust;
function event(target,type,signal=AbortSignal.timeout(3000)) {
  return new Promise((resolve,reject)=>{
    function finish(error, value) {
      target.removeEventListener(type,receive);
      if (type !== 'error') target.removeEventListener('error', failed);
      signal.removeEventListener('abort', timedOut);
      if (error) reject(error); else resolve(value);
    }
    const receive = e=>finish(null,e);
    const failed = e=>finish(e.error ?? Error(`WebSocket failed while awaiting ${type}`));
    const timedOut = ()=>finish(Error(`Timed out awaiting ${type}`));
    target.addEventListener(type,receive,{once:true});
    if (type !== 'error') target.addEventListener('error',failed,{once:true});
    signal.addEventListener('abort',timedOut,{once:true});
    if (signal.aborted) timedOut();
  });
}
const message = async socket=>JSON.parse((await event(socket,'message')).data);
const post = {method:'POST'};
const limits = Object.freeze({maxSessions:2,maxQueueEntries:17});
const snapshotCounts = (...peers) => peers.map(p=>[p.reads,p.frames,p.bytes]);
const bytes = message=>Buffer.byteLength(message,'utf8');

try {
  const env = {HOME:scratch,TMPDIR:scratch,LANG:'C',PATH:'/usr/bin:/bin'};
  assert.equal(execFileSync(binary,['--version'],{env,encoding:'utf8',timeout:3000}).trim(),runtimeVersion);
  const file = join(scratch,'fixture.capnp');
  await copyFile(schema,join(scratch,'schema.capnp'));
  for (const name of files) {
    const target=join(scratch,name);
    await mkdir(dirname(target),{recursive:true});
    await copyFile(join(root,name),target);
  }
  await writeFile(file,config);
  child = spawn(binary,['serve','--experimental','--control-fd','1','--directory-path',`scratch=${scratch}`,file],
    {cwd:scratch,env,stdio:['ignore','pipe','inherit']});
  exited = once(child,'exit');
  const lines = createInterface({input:child.stdout});
  const ports = new Map();
  const ready = new Promise((resolve,reject)=>{
    lines.on('line',line=>{
      try {
        const {socket,port} = JSON.parse(line);
        assert.ok(['http','app'].includes(socket) && !ports.has(socket));
        assert.ok(Number.isInteger(port) && port>0 && port<65536);
        ports.set(socket,port);
        if (ports.size===2) resolve();
      } catch (err) {reject(err);}
    });
    AbortSignal.timeout(5000).addEventListener('abort',()=>reject(Error('fixture listen timeout')),{once:true});
  });
  await Promise.race([ready,
    exited.then(([code])=>{throw Error(`workerd exited before listen: ${code}`);})]);
  const port=ports.get('http');
  const local = `127.0.0.1:${port}`;
  await checkPrivateIngress(port);
  const request = async(path, opts)=>{
    const response = await fetch(`http://${local}${path}`,{redirect:'error',signal:AbortSignal.timeout(4000),...opts});
    assert.equal(response.status,200,path);
    return response.json();
  };
  const sql = await request('/sql');
  const settle = async mode=>request(`/settlement/${mode}`,{...post,signal:AbortSignal.timeout(8000)});
  const [single1,batch1,single8,batch8,faults,wake]=await Promise.all(['single1','batch1','single8','batch8','faults','wake'].map(settle));
  assert.deepEqual(single1,batch1,'sparse authoritative traces must match');
  assert.deepEqual([single8.calls,batch8.calls,faults.calls,wake.calls],[8,8,2,1]);
  assert.deepEqual(single8.counts.claim,[40,94,16]);
  assert.deepEqual(single8.counts.refund,[32,63,16]);
  assert.deepEqual(batch8.counts.claim,[26,59,16]);
  assert.deepEqual(batch8.counts.refund,[11,21,9]);
  assert.deepEqual([single8.counts.reserve,single8.counts.publish],[batch8.counts.reserve,batch8.counts.publish]);
  const full = ({counts,alarm,waits,calls})=>({
    sql:Object.entries(counts).filter(([k])=>k!=='init').reduce((sum,[,v])=>sum.map((n,i)=>n+v[i]),[0,0,0]),
    alarm:Object.values(alarm).reduce(([a,b],[s,d])=>[a+s,b+d],[0,0]),
    syncs:Object.entries(waits).filter(([k])=>k!=='init').reduce((sum,[,n])=>sum+n,0), calls,
  });
  assert.deepEqual(full(single1),{sql:[17,27,11],alarm:[2,1],syncs:4,calls:1});
  assert.deepEqual(full(single8),{sql:[136,237,88],alarm:[23,1],syncs:32,calls:8});
  assert.deepEqual(full(batch8),{sql:[101,160,81],alarm:[9,1],syncs:18,calls:8});
  console.log('native authoritative trace [statements,rowsRead,rowsWritten], alarm [set,delete]',JSON.stringify({sparse:full(single1),single8:full(single8),batch8:full(batch8)}));
  assert.deepEqual([sql.row,sql.read,sql.write],[{due:10},1,2]);
  assert.deepEqual([sql.committed,sql.afterReplace,sql.afterCancel],[sql.original,sql.original,sql.original]);
  assert.deepEqual([sql.remaining,sql.cleared],[[{id:1},{id:2}],null]);
  assert.deepEqual(await request('/egress'),{denied:true});
  const scheduled = await request('/artwork/scheduled');
  const legacy = await request('/artwork/legacy');
  const totals = entries => entries.reduce(([s,r,w],[,nr,nw])=>[s+1,r+nr,w+nw],[0,0,0]);
  const counts = m => Object.fromEntries(Object.entries(m.trace).filter(([name])=>!name.endsWith(':init')).map(([name,entries])=>[name,totals(entries)]));
  assert.deepEqual(counts(scheduled),{
    'scheduled:reserve':[4,2,5], 'scheduled:publish':[3,4,2], 'scheduled:warm':[1,2,0],
    'scheduled:rolledBackClaim':[5,10,2], 'scheduled:rejectedThenable':[1,1,1],
    'scheduled:verifyRollback':[1,1,0], 'scheduled:verifyThenable':[1,1,0], 'scheduled:verifyQuarantine':[1,1,0],
    'scheduled:claim':[5,10,2], 'scheduled:retry':[5,9,2], 'scheduled:refund':[4,7,2],
    'scheduled:reserveUnknown':[4,2,5], 'scheduled:quarantine':[5,10,1],
    'scheduled:setupShort':[4,2,5], 'scheduled:shortPublish':[3,4,4], 'scheduled:invalidate':[2,5,1],
  });
  assert.deepEqual(counts(legacy),{
    'legacy:reserve':[4,2,4], 'legacy:publish':[3,4,2], 'legacy:warm':[1,2,0],
    'legacy:page':[2,2,0], 'legacy:retire':[2,2,1], 'legacy:refund':[2,3,2],
  });
  assert.equal(scheduled.plans.filter(x=>x.includes('COVERING INDEX art_scheduled_active')).length,2);
  assert.equal(scheduled.plans.filter(x=>x.includes('COVERING INDEX art_scheduled_retry')).length,1);
  assert.deepEqual(legacy.alarm,[]);
  assert.deepEqual(scheduled.alarm.filter(([name])=>name==='scheduled:warm'),[]);
  assert.deepEqual(scheduled.alarm.filter(([name])=>name==='scheduled:publish'),[['scheduled:publish','get']]);
  console.log('native artwork [statements,rowsRead,rowsWritten]',JSON.stringify({...counts(scheduled),...counts(legacy)}));
  const oldWake = await request('/artwork/race-arm',post);
  let newWake = null;
  for (let n=0;n<40 && newWake===null;n++) {
    await sleep(50);
    newWake=await request('/artwork/race-newer',post);
  }
  assert.ok(newWake>oldWake,'concurrent ingress must rearm while native handler awaits');
  let observed;
  for (let n=0;n<40;n++) {
    observed=await request('/artwork/race-state');
    if (observed.race?.after===newWake) break;
    await sleep(25);
  }
  assert.deepEqual(observed,{race:{entry:null,after:newWake},pending:newWake});
  async function waitFor(path, meets, options) {
    const end=performance.now()+12_000;
    while (performance.now()<end) {
      const observation=await request(path,options);
      if (meets(observation)) return observation;
      await sleep(25);
    }
    assert.fail(`native alarm fixture did not reach ${path}`);
  }
  const [retry,combined]=await Promise.all([
    (async()=>{
      const old=await request('/artwork/retry-arm',post);
      let between;
      const final=await waitFor('/artwork/retry-state',state=>{
        if (state.retry?.length===1 && state.pending===old) between=state.pending;
        return state.retry?.length===2 && state.pending===null;
      });
      assert.equal(between,old,'failed delivery timestamp is visible outside handler while retry is pending');
      return final.retry;
    })(),
    (async()=>{
      await request('/artwork/combined-arm',post);
      const newer=await waitFor('/artwork/combined-rearm',value=>value!==null,post);
      assert.equal(newer.before,null,'ordinary ingress sees masked null during active handler');
      assert.equal(newer.after,newer.at);
      const final=await waitFor('/artwork/combined-state',state=>state.retry?.length>=2 && state.pending===null);
      return {newer,entries:final.retry};
    })(),
  ]);
  assert.deepEqual(retry,[{entry:null,isRetry:false,retryCount:0},{entry:null,isRetry:true,retryCount:1}]);
  assert.deepEqual(combined.entries,[
    {entry:null,isRetry:false,retryCount:0,beforeThrow:combined.newer.at},
    {entry:null,isRetry:false,retryCount:0},
  ],'a newly scheduled delivery replaces the failed event retry on this runtime');
  const expires = Date.now()+120_000;
  const allocated = await request(`/allocate?expires=${expires}`,post);
  assert.deepEqual(allocated.result,[true,'applied','applied','applied']);
  const credential = (slot,leg)=>allocated.proofs[slot][leg==='engine'?0:1];
  const open = async (slot,leg,{proof=credential(slot,leg),deny=false,prefix=''}={}) => {
    const socket = new WebSocket(`ws://${local}${prefix}/upgrade?slot=${slot}&leg=${leg}`,{
      protocols:[leg==='app'?'cassist.app.v1':ENGINE_PROTOCOL],headers:{authorization:`Bearer ${proof}`}});
    sockets.add(socket);
    if (deny) {await event(socket,'error');assert.notEqual(socket.readyState,WebSocket.OPEN);return;}
    const tasks = [event(socket,'open')];
    if (leg === 'app') tasks.push(message(socket));
    const [,hello] = await Promise.all(tasks);
    if (hello) assert.equal(hello.type,'hello');
    return socket;
  };
  async function connectEngine(slot,proof,binding,prefix='') {
    const socket = await open(slot,'engine',{proof,prefix});
    const peer = {socket,reads:0,frames:0,bytes:0,stall:0};
    const engine = bindEngineCapabilities({binding,socket,wallClock:()=>Date.now(),monotonicClock:()=>performance.now(),
      withCapabilities:(_,release)=>{
        peer.reads++;
        if (peer.stall) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,peer.stall);
        return release(limits);
      }});
    socket.addEventListener('message',({data})=>{
      peer.frames++; peer.bytes+=typeof data === 'string' ? bytes(data) : data.size;
      engine.receive(data);
    });
    // receive is driven by inbound messages only. No reconnect, heartbeats or timers.
    return peer;
  }
  const redEngine = await connectEngine(0,credential(0,'engine'),allocated.bindings[0]);
  const blueEngine = await connectEngine(1,credential(1,'engine'),allocated.bindings[1]);
  const beforeIngress = await request('/observe');
  const burns = beforeIngress.sql;
  assert.equal(burns.length,2);
  assert.ok(burns.every(row=>row[0]==='UPDATE' && row[1]==='registration' && row[3]===1));
  const appPort=ports.get('app'), redProof=credential(0,'app');
  for (const options of [{path:'/not-app/../v1/app'},{path:'/v1/app?'},{extra:['Sec-WebSocket-Extensions','permessage-deflate']},
    {extra:['Authorization',`Bearer ${redProof}`]},{path:'/allocate'},{path:'/upgrade?slot=0&leg=app'}]) {
    assert.equal((await appUpgrade(appPort,redProof,options)).status,403);
  }
  assert.equal((await appUpgrade(port,redProof)).status,200,'other listener serves visibility probe, not upgrades');
  const structuralDenial=await request('/observe');
  assert.deepEqual([structuralDenial.fetches,structuralDenial.appDispatches,structuralDenial.sql],[beforeIngress.fetches+1,0,[]]);
  await open(0,'app',{deny:true}); // No direct entry for the covered registration.
  const directDenial=await request('/observe');
  assert.deepEqual([directDenial.appDispatches,directDenial.sql],[0,[]]);
  let observedFetches=directDenial.fetches;
  let expectedDispatches=0;
  for (const proof of [credential(1,'app'),credential(0,'engine')]) {
    assert.equal((await appUpgrade(appPort,proof)).status,403);
    const ownerDenial=await request('/observe');
    assert.deepEqual([ownerDenial.fetches,ownerDenial.appDispatches,ownerDenial.sql],[observedFetches+2,++expectedDispatches,[]],'wrong scope and leg never burn');
    observedFetches=ownerDenial.fetches;
  }
  const admitted=await appUpgrade(appPort,redProof);
  assert.equal(admitted.status,101);
  const redApp=admitted.app;
  sockets.add(redApp);
  const hello=await message(redApp);
  assert.equal(hello.type,'hello');
  assert.equal(hello.binding,'remote_attested');
  const admittedOwner=await request('/observe');
  assert.deepEqual([admittedOwner.fetches,admittedOwner.appDispatches,admittedOwner.sql],[observedFetches+2,3,[['UPDATE','registration',2,1]]]);
  const blueApp = await open(1,'app');
  const beforeReplay=await request('/observe'); // Isolate blue registration's separate burn.
  assert.equal((await appUpgrade(appPort,redProof)).status,403);
  const replayDenial=await request('/observe');
  assert.deepEqual([replayDenial.fetches,replayDenial.appDispatches,replayDenial.sql],[beforeReplay.fetches+2,4,[]]);
  assert.equal((await appUpgrade(appPort,redProof)).status,403);
  const exhaustedAdmission=await request('/observe');
  assert.deepEqual([exhaustedAdmission.fetches,exhaustedAdmission.appDispatches,exhaustedAdmission.sql],[replayDenial.fetches+1,4,[]]);
  const roundTrip = async (engine,app,id)=>{
    const previous = snapshotCounts(engine)[0];
    const frame = JSON.stringify({type:'request',id,op:'engine.capabilities',timeoutMs:2000,body:{}});
    const response = event(app,'message');
    app.send(frame);
    const out = (await response).data, body = JSON.parse(out);
    assert.equal(body.type,'result');
    assert.equal(body.id,id);
    assert.deepEqual([body.body.maxSessions,body.body.maxQueueEntries],[limits.maxSessions,limits.maxQueueEntries]);
    assert.equal(body.body.permission,'read');
    assert.deepEqual([body.body.targetSetIds,body.body.graphIds],[[],[]]);
    assert.ok(Object.values(body.body.features).every(state=>state==='unsupported'));
    assert.equal(engine.reads-previous[0],1);
    assert.equal(engine.frames-previous[1],1);
    return {appIn:bytes(frame),appOut:bytes(out),engineOut:engine.bytes-previous[2]};
  };
  function trace(result,obs) {
    assert.equal(obs.handlers.length,2);
    assert.deepEqual(obs.handlers[0],['app',result.appIn]);
    assert.ok(obs.handlers[1][0]==='engine' && obs.handlers[1][1]>0 && obs.handlers[1][1]<=512);
    return {...result,engineIn:obs.handlers[1][1],sql:obs.sql};
  }
  const warm = await request('/observe');
  assert.equal(warm.born,allocated.born);
  const warmTrace = trace(await roundTrip(redEngine,redApp,1),await request('/observe'));
  assert.deepEqual(warmTrace.sql,[]);
  // The documented idle hibernation threshold is 10 s. No polling or
  // inspection during the interval. Require a new constructor on the real
  // socket event (a sleep alone, or a forced abort, is not evidence).
  const idleStart = snapshotCounts(redEngine,blueEngine);
  const appIdle = [];
  const countIdle = ({data})=>appIdle.push(bytes(data));
  for (const app of [redApp,blueApp]) app.addEventListener('message',countIdle);
  await sleep(13_000);
  for (const app of [redApp,blueApp]) app.removeEventListener('message',countIdle);
  assert.deepEqual(appIdle,[]);
  assert.deepEqual(snapshotCounts(redEngine,blueEngine),idleStart);
  const coldResult = await roundTrip(redEngine,redApp,2);
  const cold = await request('/observe');
  assert.notEqual(cold.born,warm.born);
  assert.deepEqual(cold.sql,[['SELECT','registration',1,0],['SELECT','tenant',1,0]]);
  assert.equal(cold.fetches,1,'first post-idle event was the app message, followed by this explicit observation');
  const coldTrace = trace(coldResult,cold);
  await roundTrip(blueEngine,blueApp,1);
  assert.deepEqual((await request('/observe')).sql,[['SELECT','registration',1,0]]);
  await roundTrip(blueEngine,blueApp,2);
  assert.deepEqual((await request('/observe')).sql,[]);
  // Real peers that receive Close 1008 and never answer. One owner replaces
  // the engine live; the other closes it for an oversized frame, hibernates
  // with the unanswered sockets listed, and is first woken by the replacement.
  async function withheldClose(mode) {
    const prefix=`/withheld/${mode}`, idle=mode==='oversized';
    const until=Date.now()+120_000;
    const held=await request(`${prefix}/allocate?expires=${until}`,post);
    const hold=async(leg,proof)=>{
      const {status,app:peer}=await appUpgrade(port,proof,{path:`${prefix}/upgrade?slot=1&leg=${leg}`,host:local,
        protocol:leg==='app'?'cassist.app.v1':ENGINE_PROTOCOL,withhold:true});
      assert.equal(status,101);
      sockets.add(peer);
      return peer;
    };
    const legs=()=>request(`${prefix}/legs`);
    const oldEngine=await hold('engine',held.proofs[1][0]), oldApp=await hold('app',held.proofs[1][1]);
    assert.equal((await message(oldApp)).type,'hello');
    const closes=Promise.all([event(oldEngine,'close'),event(oldApp,'close')]);
    closes.catch(()=>{}); // Awaited below; an earlier failure must still reach the finally.
    if (idle) {
      oldEngine.send('x'.repeat(513));
      await closes; // The frame itself, not the later replacement, ends the leg.
    }
    // A distinct expiry rotates the paid generation used by the fresh app.
    const fresh=await request(`${prefix}/replace?expires=${until+1}${idle?'&idle=1':''}`,post);
    assert.deepEqual(fresh.result,['applied','applied']);
    assert.deepEqual((await closes).map(e=>e.code),[1008,1008]);
    const closing=await legs();
    assert.deepEqual(closing.result,{engine:[[2,null]],app:[[2,null]]},'runtime lists retired CLOSING sockets');
    if (idle) await sleep(13_000);
    const engine=await connectEngine(1,fresh.proofs[0][0],fresh.bindings[0],prefix);
    const app=await open(1,'app',{proof:fresh.proofs[0][1],prefix});
    const admitted=await legs();
    assert.equal(admitted.born!==closing.born,idle,'natural eviction only in the idle case');
    const states=list=>list.map(([state])=>state).sort();
    assert.deepEqual([states(admitted.result.engine),states(admitted.result.app)],[[1,2],[1,2]]);
    await roundTrip(engine,app,1);
    // Late frames, then transport loss, on the exact old sockets.
    oldEngine.send(encodeEngineResult(held.bindings[1],1,limits));
    oldApp.send(JSON.stringify({type:'request',id:1,op:'engine.capabilities',timeoutMs:2000,body:{}}));
    await roundTrip(engine,app,2);
    oldEngine.close(); oldApp.close();
    let remaining;
    for (let n=0;n<40;n++) {
      remaining=(await legs()).result;
      if (remaining.engine.length===1 && remaining.app.length===1) break;
      await sleep(25);
    }
    assert.deepEqual([states(remaining.engine),states(remaining.app)],[[1],[1]]);
    await roundTrip(engine,app,3);
    assert.equal(engine.frames,3,'the retired app never reached the replacement engine');
    return {evicted:idle,listedAfterClose:closing.result,admitted:states(admitted.result.engine)};
  }
  // One app's read expires in a paused engine. The other app keeps the same leg,
  // and the expired app is told by that next event, also across hibernation.
  async function expiredRead(first,second,id,arrange) {
    const told=message(first);
    told.catch(()=>{});
    first.send(JSON.stringify({type:'request',id,op:'engine.capabilities',timeoutMs:50,body:{}}));
    await arrange();
    const served=message(second);
    second.send(JSON.stringify({type:'request',id,op:'engine.capabilities',timeoutMs:2000,body:{}}));
    assert.deepEqual(await told,{type:'error',id,code:'deadline_exceeded'});
    const reply=await served;
    assert.deepEqual([reply.type,reply.id],['result',id]);
  }
  async function deadline() {
    const prefix='/deadline';
    const held=await request(`${prefix}/allocate?expires=${Date.now()+120_000}`,post);
    const engine=await connectEngine(1,held.proofs[1][0],held.bindings[1],prefix);
    const first=await open(1,'app',{proof:held.proofs[1][1],prefix});
    const second=await open(1,'app',{proof:held.proofs[1][2],prefix});
    const warm=await request(`${prefix}/observe`);
    const once=async id=>{
      const frames=engine.frames;
      engine.stall=80;
      await expiredRead(first,second,id,async()=>{
        for (let n=0;n<80 && engine.frames===frames;n++) await sleep(25);
        assert.equal(engine.frames,frames+1,'the expired read reached the engine');
        engine.stall=0;
      });
      assert.equal(engine.frames,frames+2);
    };
    for (const id of [1,2,3]) await once(id);
    const hot=await request(`${prefix}/observe`);
    assert.equal(hot.born,warm.born);
    assert.deepEqual([hot.sql,hot.handlers.map(([leg])=>leg)],[[],[1,2,3].flatMap(()=>['app','app','engine'])]);
    await sleep(13_000);
    await once(4);
    const cold=await request(`${prefix}/observe`);
    assert.notEqual(cold.born,warm.born);
    assert.deepEqual(cold.sql,[['SELECT','registration',1,0],['SELECT','tenant',1,0]]);
    assert.equal(engine.socket.readyState,WebSocket.OPEN);
    return {expired:4,served:4,hotSql:hot.sql,coldSql:cold.sql};
  }
  const alarmArmed = await request('/arm',post);
  const closeDeadline = AbortSignal.timeout(25_000);
  // Separate owners share this wait, so the withheld-close idle adds no time.
  const [withheld,expiry,...closed] = await Promise.all([Promise.all(['replaced','oversized'].map(withheldClose)),deadline(),
    event(redApp,'close',closeDeadline),event(blueApp,'close',closeDeadline)]);
  assert.deepEqual(closed.map(e=>e.code),[1008,1008]);
  assert.deepEqual([redEngine.socket.readyState,blueEngine.socket.readyState],[WebSocket.OPEN,WebSocket.OPEN]);
  const alarm = await request('/observe');
  assert.notEqual(alarm.born,alarmArmed.born);
  assert.equal(alarm.handlers[0],'alarm');
  assert.deepEqual(alarm.lastAlarm,{pending:null,tags:['r1:app','r1:engine','r2:app','r2:engine'],result:'applied'});
  assert.deepEqual(alarm.sql,[['SELECT','tenant',1,0],['UPDATE','tenant',2,1],['SELECT','registration',1,0],['SELECT','registration',1,0]]);
  const replay = await request('/replay',post);
  assert.deepEqual([replay.result,replay.sql],['duplicate',[]]);
  const [oldClosed,replacement] = await Promise.all([event(blueEngine.socket,'close'),
    request(`/replace?expires=${expires}`,post)]);
  assert.deepEqual(replacement.result,['applied','applied']);
  assert.equal(oldClosed.code,1008);
  await open(1,'engine',{deny:true}); // Old proof does not revive registration.
  const fresh = await connectEngine(1,replacement.proofs[0][0],replacement.bindings[0]);
  const freshApp = await open(1,'app',{proof:replacement.proofs[0][1]});
  const freshUpgrades = await request('/observe');
  assert.deepEqual(freshUpgrades.sql,[['UPDATE','registration',2,1],['UPDATE','registration',2,1]]);
  const rebound = trace(await roundTrip(fresh,freshApp,1),await request('/observe'));
  assert.deepEqual(rebound.sql,[]);
  const fenced = [event(fresh.socket,'close'),event(freshApp,'close')];
  fresh.socket.send(encodeEngineResult(allocated.bindings[1],1,limits));
  assert.deepEqual((await Promise.all(fenced)).map(e=>e.code),[1008,1008]);
  console.log('native capabilities application bytes and SQL',JSON.stringify({idleAppFrames:0,idleEngineFrames:0,warm:warmTrace,
    firstPostIdle:coldTrace,freshUpgradeSql:freshUpgrades.sql,explicitRebind:rebound}));
  console.log('native withheld Close replies',JSON.stringify(withheld));
  console.log('native expired reads on a shared leg',JSON.stringify(expiry));
  if (rustPeer !== undefined) {
    const allocation=await request(`/rust/allocate?expires=${Date.now()+40_000}`,post);
    assert.deepEqual(allocation.result,[true,'applied','applied','applied']);
    const [engineProof,appProof,secondProof]=allocation.proofs[0];
    rust=await startEnginePeer({binary:rustPeer,scratch,targetPort:port,env,
      install:{...allocation.bindings[0],proof:engineProof}});
    const app=new WebSocket(`ws://${local}/rust/app`,{protocols:['cassist.app.v1'],headers:{authorization:`Bearer ${appProof}`}});
    sockets.add(app);
    assert.equal((await message(app)).type,'hello');
    const upgrades=await request('/rust/observe');
    assert.deepEqual(upgrades.sql,[['UPDATE','registration',2,1],['UPDATE','registration',2,1]]);
    const second=new WebSocket(`ws://${local}/rust/app`,{protocols:['cassist.app.v1'],headers:{authorization:`Bearer ${secondProof}`}});
    sockets.add(second);
    assert.equal((await message(second)).type,'hello');
    assert.deepEqual((await request('/rust/observe')).sql,[['UPDATE','registration',2,1]]);
    const readRust=async id=>{
      const before=rust.counts();
      const frame=JSON.stringify({type:'request',id,op:'engine.capabilities',timeoutMs:2000,body:{}});
      const result=event(app,'message');
      app.send(frame);
      const raw=(await result).data, reply=JSON.parse(raw);
      assert.equal(reply.type,'result');
      assert.equal(reply.id,id);
      assert.deepEqual([reply.body.maxSessions,reply.body.maxQueueEntries],[32,128]);
      assert.deepEqual([reply.body.targetSetIds,reply.body.graphIds],[[],[]]);
      assert.ok(Object.values(reply.body.features).every(state=>state==='unsupported'));
      const wire=rust.counts().map((value,index)=>value-before[index]);
      assert.ok(wire.every(n=>n>0 && n<=1024));
      return {appIn:bytes(frame),appOut:bytes(raw),wire};
    };
    const warmResult=await readRust(1), used=await request('/rust/observe');
    assert.deepEqual(used.sql,[]);
    const traceObserved=trace(warmResult,used);
    const priorWire=rust.counts(), idleMessages=[];
    const seen=({data})=>idleMessages.push(bytes(data));
    app.addEventListener('message',seen);
    await sleep(13_000);
    app.removeEventListener('message',seen);
    assert.deepEqual(idleMessages,[]);
    assert.deepEqual(rust.counts(),priorWire);
    const coldRust=await readRust(2), wake=await request('/rust/observe');
    assert.notEqual(wake.born,used.born);
    assert.equal(wake.fetches,1);
    assert.deepEqual(wake.sql,[['SELECT','registration',1,0],['SELECT','tenant',1,0]]);
    const coldObserved=trace(coldRust,wake);
    for (const id of [3,4]) {
      rust.splitNextRead(100);
      await expiredRead(app,second,id,()=>sleep(300)); // Past the split and the peer's decision.
    }
    const [closed,retired]=await Promise.all([event(app,'close'),request('/rust/disconnect',post)]);
    assert.equal(closed.code,1008);
    assert.equal(retired.result,'applied');
    await rust.finish();
    await rust.close();
    rust=undefined;
    console.log('native Rust capabilities round trip and revocation',JSON.stringify({idleAppFrames:0,idleWireBytes:[0,0],warm:traceObserved,cold:coldObserved}));
  }
  console.log(`workerd ${process.arch}: opaque upgrade and lease burn, indexed SQL, alarm rollback/consumption, native idle socket recovery, and two-registration revocation passed`);
} finally {
  try {
    if (rust) await rust.close();
  } finally {
    for (const socket of sockets) socket.close();
    if (child && child.exitCode === null && child.signalCode === null) {
      child.kill('SIGKILL');
      await exited;
    }
    await rm(scratch,{recursive:true,force:true});
  }
}
