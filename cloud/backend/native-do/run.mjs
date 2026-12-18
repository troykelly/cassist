// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {spawn, execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {copyFile, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {dirname, isAbsolute, join} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';
import {once} from 'node:events';
import {binaryHash, compatibilityDate, runtimeVersion, schemaHash} from './pin.mjs';

const [binary, schema] = process.argv.slice(2);
assert.ok(process.platform === 'linux' && ['x64','arm64'].includes(process.arch), 'Linux x64/ARM64 only');
assert.ok(process.argv.length===4 && isAbsolute(binary) && isAbsolute(schema), 'supply absolute verified binary and schema paths');
assert.equal(createHash('sha256').update(await readFile(schema)).digest('hex'),schemaHash,'official schema');
async function validateBinary() {
  const bytes = await readFile(binary);
  assert.equal(createHash('sha256').update(bytes).digest('hex'),binaryHash(process.arch),'official binary');
  assert.deepEqual([...bytes.subarray(0,6)],[127,69,76,70,2,1],'64-bit little-endian ELF');
  assert.equal(bytes.readUInt16LE(18),process.arch==='arm64'?183:62,'native architecture');
}
await validateBinary();
const root = fileURLToPath(new URL('../../../',import.meta.url));
const files = ['cloud/backend/native-do/fixture.mjs', 'cloud/backend/remote-browse-wss/tenant.mjs',
  'cloud/backend/remote-browse-wss/upgrade-proof.mjs','cloud/backend/remote-browse-wss/synthetic-proof.test-helper.mjs',
  'cloud/backend/remote-browse-wss/authority.mjs','cloud/backend/remote-browse-wss/relay.mjs',
  'cloud/backend/remote-browse-wss/app-wire.mjs','api/app-wire/operations.json'];
const quote = JSON.stringify;
const config = `using Workerd = import "schema.capnp";
const config :Workerd.Config = (
  services = [
    (name = "fixture", worker = (
      compatibilityDate = ${quote(compatibilityDate)},
      modules = [${files.map(name=>`(name = ${quote(name)}, ${name.endsWith('.json')?'json':'esModule'} = embed ${quote(name)})`).join(',')}],
      globalOutbound = "deny",
      bindings = [(name = "RELAY", durableObjectNamespace = "NativeRelay"), (name = "SQL", durableObjectNamespace = "NativeSql")],
      durableObjectNamespaces = [(className = "NativeRelay", uniqueKey = "synthetic-relay", enableSql = true),
        (className = "NativeSql", uniqueKey = "synthetic-sql", enableSql = true)], durableObjectStorage = (localDisk = "scratch")
    )),
    (name = "deny", worker = (compatibilityDate = ${quote(compatibilityDate)}, globalOutbound = "deny",
      modules = [(name = "deny.mjs", esModule = "export default { fetch(){ throw Error('native fixture outbound denied') } };")])),
    (name = "scratch", disk = (path = ".", writable = true))
  ],
  sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "fixture")]
);`;

const scratch = await mkdtemp(join(tmpdir(),'cassist-workerd-'));
const sockets = new Set();
let child, exited;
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
const resultBody = {engineInstance:'synthetic_engine',permission:'read',
  features:{sessionControl:'available',queueEditing:'available',seek:'available',presentationEvidence:'available',graphEditing:'available'},
  targetSetIds:[],maxSessions:1,maxQueueEntries:1,graphIds:[]};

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
  const [line] = await Promise.race([once(lines,'line',{signal:AbortSignal.timeout(5000)}),
    exited.then(([code])=>{throw Error(`workerd exited before listen: ${code}`);})]);
  const {port} = JSON.parse(line);
  assert.ok(Number.isInteger(port) && port>0 && port<65536);
  const local = `127.0.0.1:${port}`;
  const request = async(path, opts)=>{
    const response = await fetch(`http://${local}${path}`,{...opts,redirect:'error',signal:AbortSignal.timeout(4000)});
    assert.equal(response.status,200,path);
    return response.json();
  };
  const sql = await request('/sql');
  assert.deepEqual([sql.row,sql.read,sql.write],[{due:10},1,2]);
  assert.deepEqual([sql.committed,sql.afterReplace,sql.afterCancel],[sql.original,sql.original,sql.original]);
  assert.deepEqual([sql.remaining,sql.cleared],[[{id:1},{id:2}],null]);
  assert.deepEqual(await request('/egress'),{denied:true});
  const expires = Date.now()+120_000;
  const allocated = await request(`/allocate?expires=${expires}`,post);
  assert.deepEqual(allocated.result,[true,'applied','applied','applied']);
  const credential = (slot,leg)=>allocated.proofs[slot][leg==='engine'?0:1];
  const open = async (slot,leg,{proof=credential(slot,leg),deny=false}={}) => {
    const socket = new WebSocket(`ws://${local}/upgrade?slot=${slot}&leg=${leg}`,{
      protocols:[leg==='app'?'cassist.app.v1':'synthetic-engine'],headers:{authorization:`Bearer ${proof}`}});
    sockets.add(socket);
    if (deny) {await event(socket,'error');assert.notEqual(socket.readyState,WebSocket.OPEN);return;}
    const tasks = [event(socket,'open')];
    if (leg === 'app') tasks.push(message(socket));
    const [,hello] = await Promise.all(tasks);
    if (hello) assert.equal(hello.type,'hello');
    return socket;
  };
  const redEngine = await open(0,'engine'), blueEngine = await open(1,'engine');
  const burns = (await request('/observe')).sql;
  assert.equal(burns.length,2);
  assert.ok(burns.every(row=>row[0]==='UPDATE' && row[1]==='registration' && row[3]===1));
  await open(0,'app',{proof:credential(1,'app'),deny:true});
  await open(0,'app',{proof:credential(0,'engine'),deny:true});
  assert.deepEqual((await request('/observe')).sql,[],'wrong scope and leg do not burn a lease');
  const redApp = await open(0,'app'), blueApp = await open(1,'app');
  await open(0,'app',{deny:true});
  const roundTrip = async (engine,app,id)=>{
    const dispatch = message(engine);
    app.send(JSON.stringify({type:'request',id,op:'engine.capabilities',timeoutMs:2000,body:{}}));
    const m = await dispatch;
    assert.equal(m.op,'engine.capabilities');
    const response = message(app);
    engine.send(JSON.stringify({type:'private-result',id:m.id,body:resultBody}));
    const body = await response;
    assert.equal(body.type,'result');
    assert.equal(body.id,id);
  };
  const warm = await request('/observe');
  assert.equal(warm.born,allocated.born);
  await roundTrip(redEngine,redApp,1);
  assert.deepEqual((await request('/observe')).sql,[]);
  // The documented idle hibernation threshold is 10 s. No polling or
  // inspection during the interval. Require a new constructor on the real
  // socket event (a sleep alone, or a forced abort, is not evidence).
  await sleep(13_000);
  await roundTrip(redEngine,redApp,2);
  const cold = await request('/observe');
  assert.notEqual(cold.born,warm.born);
  assert.deepEqual(cold.sql,[['SELECT','registration',1,0],['SELECT','tenant',1,0]]);
  await roundTrip(blueEngine,blueApp,1);
  assert.deepEqual((await request('/observe')).sql,[['SELECT','registration',1,0]]);
  await roundTrip(blueEngine,blueApp,2);
  assert.deepEqual((await request('/observe')).sql,[]);
  const alarmArmed = await request('/arm',post);
  const closeDeadline = AbortSignal.timeout(25_000);
  const closed = await Promise.all([event(redApp,'close',closeDeadline),event(blueApp,'close',closeDeadline)]);
  assert.deepEqual(closed.map(e=>e.code),[1008,1008]);
  assert.deepEqual([redEngine.readyState,blueEngine.readyState],[WebSocket.OPEN,WebSocket.OPEN]);
  const alarm = await request('/observe');
  assert.notEqual(alarm.born,alarmArmed.born);
  assert.equal(alarm.handlers[0],'alarm');
  assert.deepEqual(alarm.lastAlarm,{pending:null,tags:['r1:app','r1:engine','r2:app','r2:engine'],result:'applied'});
  assert.deepEqual(alarm.sql,[['SELECT','tenant',1,0],['UPDATE','tenant',2,1],['SELECT','registration',1,0],['SELECT','registration',1,0]]);
  const replay = await request('/replay',post);
  assert.deepEqual([replay.result,replay.sql],['duplicate',[]]);
  console.log(`workerd ${process.arch}: opaque upgrade and lease burn, indexed SQL, alarm rollback/consumption, native idle socket recovery, and two-registration revocation passed`);
} finally {
  for (const socket of sockets) socket.close();
  if (child && child.exitCode === null && child.signalCode === null) {
    child.kill('SIGKILL');
    await exited;
  }
  await rm(scratch,{recursive:true,force:true});
}
