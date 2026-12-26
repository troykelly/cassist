// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// The files that go out, in Cloudflare's local runtime. Marked values go through every address,
// good and bad, and nothing that the runtime prints or answers may hold one.
// Usage: node check-runtime.mjs DIRECTORY, with workerd and workerd.capnp in it, prepared as for
// native-run.mjs. It runs the same files under the same names as deliver.mjs uploads.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {copyFile,mkdir,readFile,readdir,rm,writeFile} from 'node:fs/promises';
import {request as ask} from 'node:http';
import {connect} from 'node:net';
import {dirname,join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {bindings,compatibility,files,recording,settings} from './deliver.mjs';
import {host,page} from './site.mjs';

const [runtime,spoil]=process.argv.slice(2), dir=join(runtime,'staging'), q=JSON.stringify;
assert.equal(recording(settings),null);
await rm(dir,{recursive:true,force:true});await mkdir(dir,{mode:0o700});
await copyFile(join(runtime,'workerd.capnp'),join(dir,'schema.capnp'));
for (const [name,path] of files) {
  let text=await readFile(new URL(path,import.meta.url),'utf8');
  if (spoil==='log') text=text.replace('  try {return','  console.log(request.url);try {return');
  await mkdir(dirname(join(dir,'code',name)),{recursive:true});await writeFile(join(dir,'code',name),text);
}
const modules=files.map(([name,,type])=>`(name = ${q(name)}, ${type==='text/plain'?'text':'esModule'} = embed ${q('code/'+name)})`).join(', ');
await writeFile(join(dir,'worker.capnp'),`using Workerd = import "schema.capnp";
const config :Workerd.Config = (services = [
  (name = "worker", worker = (compatibilityDate = "${compatibility}", globalOutbound = "nothing",
    modules = [${modules}],
    bindings = [${bindings.map(x=>`(name = ${q(x.name)}, text = ${q(spoil==='environment'?'production':x.text)})`).join(', ')}])),
  (name = "nothing", network = (allow = []))],
  sockets = [(name = "http", address = "127.0.0.1:0", http = (forwardedProtoHeader = "x-test-proto"), service = "worker")]);`);
const child=spawn(join(runtime,'workerd'),['serve','--experimental','--verbose','--control-fd','3','worker.capnp'],{cwd:dir,env:{},stdio:['ignore','pipe','pipe','pipe']});
let printed='';for (const stream of [child.stdout,child.stderr]) stream.on('data',bytes=>{printed+=bytes;});
const port=await new Promise((done,no)=>{let text='';child.stdio[3].on('data',x=>{text+=x;if (text.includes('\n')) done(JSON.parse(text.trim()).port);});child.once('exit',()=>no(Error('the runtime ended: '+printed.slice(0,600))));AbortSignal.timeout(8000).addEventListener('abort',()=>no(Error('the runtime does not start')));});
const marks={code:'MARKcode4f1c',state:'MARKstate9b2e',token:'MARKtoken77aa',cookie:'MARKcookie31dd',body:'MARKbody05ce'}, answers=[];
const send=(path,{method='GET',proto='https',name=host,headers={},body}={})=>new Promise((done,no)=>{const r=ask({host:'127.0.0.1',port,path,method,setHost:false,headers:{host:name,'x-test-proto':proto,...headers}},response=>{let text='';response.on('data',x=>{text+=x;});response.on('end',()=>{answers.push(JSON.stringify([response.rawHeaders,text]));done({status:response.statusCode,headers:response.headers,text});});});r.on('error',no);r.end(body);});
const query=`?code=${marks.code}&state=${marks.state}&id_token=${marks.token}`, secret={cookie:`__Host-cassist-login=${marks.cookie}`,authorization:`Bearer ${marks.token}`};
try {
  const first=await send('/'+(spoil==='environment'?query:''));
  if (spoil==='environment') {assert.equal(first.status,503);await sleep(300);for (const mark of Object.values(marks)) assert.ok(!printed.includes(mark) && !answers[0].includes(mark),'an error names the address');console.log('staging runtime: a wrong environment serves nothing');}
  else {
    assert.deepEqual([first.status,first.text],[200,page]);assert.equal((await send('/portal.css')).headers['content-type'],'text/css; charset=utf-8');
    const paths=['/','/portal.css','/_auth/login','/_auth/callback','/_auth/recover','/_auth/logout','/billing','/_stripe/webhook','/%zz','//x','/'+'a'.repeat(6000)];
    for (const path of paths) for (const method of ['GET','POST','HEAD','DELETE']) for (const proto of ['https','http']) {
      const answer=await send(path+query,{method,proto,headers:secret,...(method==='POST'?{body:marks.body}:{})});assert.ok([200,308,400,403,404,405,414].includes(answer.status),`${method} ${path.slice(0,20)} ${answer.status}`);assert.equal(answer.headers['set-cookie'],undefined);
    }
    assert.equal((await send('/',{proto:'http'})).headers.location,`https://${host}/`);assert.equal((await send('/',{name:'cassist.app'})).status,404);
    // Broken off in the middle, and not HTTP at all.
    for (const text of [`GET /_auth/callback${query} HTTP/1.1\r\nHost: ${host}\r\nCookie: ${marks.cookie}\r\n`,`NONSENSE ${marks.code}\r\n\r\n`]) await new Promise(done=>{const socket=connect(port,'127.0.0.1',()=>{socket.write(text);setTimeout(()=>{socket.destroy();done();},200);});socket.on('error',done);});
    await sleep(500);
    for (const [name,mark] of Object.entries(marks)) for (const form of [mark,encodeURIComponent(mark),Buffer.from(mark).toString('base64').slice(0,14)]) {
      assert.ok(!printed.includes(form),`a ${name} was printed`);assert.ok(!answers.some(x=>x.includes(form)),`a ${name} came back`);
    }
    console.log(`staging runtime: ${answers.length} answers, ${printed.length} characters printed, no marked value`);
  }
} finally {child.kill('SIGKILL');}
if (!spoil) execFileSync(process.execPath,[import.meta.filename,runtime,'environment'],{stdio:'inherit',timeout:30_000});
