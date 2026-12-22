// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Hosted test only: a bounded loopback TLS shim forwarding bytes to the one
// previously pinned local workerd listener. It does not terminate WebSocket.
import {execFileSync, spawn} from 'node:child_process';
import {X509Certificate} from 'node:crypto';
import {once} from 'node:events';
import {readFile, realpath, stat} from 'node:fs/promises';
import {connect} from 'node:net';
import {join, isAbsolute} from 'node:path';
import {Transform} from 'node:stream';
import {createServer} from 'node:tls';

const witness='private_engine::tests::native_workerd_peer';
const permit=(valid,message)=>{if (!valid) throw Error(message);};
async function within(promise,ms,message) {
  let timeout;
  try {
    return await Promise.race([promise,new Promise((_,reject)=>{timeout=setTimeout(()=>reject(Error(message)),ms);})]);
  } finally {clearTimeout(timeout);}
}

export async function startEnginePeer({binary,scratch,targetPort,install,env}) {
  permit(isAbsolute(binary) && await realpath(binary)===binary && (await stat(binary)).isFile(),'missing exact Rust peer');
  permit(Number.isInteger(targetPort) && targetPort>1023 && targetPort<=65535,'invalid fixed fixture port');
  const key=join(scratch,'rust-fixture.key'), cert=join(scratch,'rust-fixture.pem');
  const caKey=join(scratch,'rust-fixture-ca.key'), ca=join(scratch,'rust-fixture-ca.pem');
  const csr=join(scratch,'rust-fixture.csr');
  const openssl=args=>execFileSync('/usr/bin/openssl',args,{env,timeout:5000,stdio:'ignore'});
  // Ephemeral test-only root and separate server leaf; never a release asset.
  openssl(['req','-x509','-newkey','ec','-pkeyopt','ec_paramgen_curve:P-256','-noenc',
    '-days','1','-subj','/CN=Synthetic Test Root','-addext','basicConstraints=critical,CA:TRUE,pathlen:0',
    '-addext','keyUsage=critical,keyCertSign,cRLSign','-keyout',caKey,'-out',ca]);
  openssl(['req','-new','-newkey','ec','-pkeyopt','ec_paramgen_curve:P-256','-noenc',
    '-subj','/CN=engine.fixture.invalid','-addext','subjectAltName=DNS:engine.fixture.invalid',
    '-addext','basicConstraints=critical,CA:FALSE','-addext','extendedKeyUsage=serverAuth',
    '-keyout',key,'-out',csr]);
  openssl(['x509','-req','-in',csr,'-CA',ca,'-CAkey',caKey,'-set_serial','1','-days','1',
    '-copy_extensions','copy','-out',cert]);
  const certificate=await readFile(cert);
  const root=await readFile(ca);
  permit(((await stat(key)).mode&0o777)===0o600 && ((await stat(caKey)).mode&0o777)===0o600,'nonprivate fixture key');
  const sockets=new Set();
  const wire=[0,0];
  let attached=0, pause=0, child, exited, outcome, failure=false, childClosed=false;
  const track=socket=>{
    sockets.add(socket);
    socket.once('close',()=>sockets.delete(socket));
  };
  const meter=index=>new Transform({transform(chunk,_encoding,done) {
    wire[index]+=chunk.length;
    if (index!==1 || pause===0) {done(null,chunk);return;}
    // The peer times a read from its first byte, so this outlasts a short one.
    const wait=pause;
    pause=0;
    this.push(chunk.subarray(0,1));
    setTimeout(()=>done(null,chunk.subarray(1)),wait);
  }});
  const server=createServer({key:await readFile(key),cert:certificate,ALPNProtocols:['http/1.1'],handshakeTimeout:5000},front=>{
    if (attached++!==0 || front.alpnProtocol!=='http/1.1' || front.servername!=='engine.fixture.invalid') {
      failure=true; front.destroy(); return;
    }
    const backend=connect({port:targetPort,host:'127.0.0.1'});
    track(backend);
    const failed=()=>{failure=true;front.destroy();backend.destroy();};
    front.on('error',failed);
    backend.on('error',failed);
    // Preserve normal stream half-close/drain; this includes the peer Close
    // frame and any already queued TLS shutdown traffic.
    front.pipe(meter(0)).pipe(backend);
    backend.pipe(meter(1)).pipe(front);
  });
  server.on('tlsClientError',()=>{failure=true;});
  server.on('connection',track);
  server.on('error',()=>{failure=true;});
  function kill() {
    // Node may report exit before stream close. Once the leader is reaped,
    // never signal its numeric PID/PGID again; timeout and fail instead.
    if (childClosed || child?.pid === undefined || child.exitCode!==null || child.signalCode!==null) return;
    try {process.kill(-child.pid,'SIGKILL');}
    catch(error) {if (error.code!=='ESRCH') throw error;}
  }
  async function close() {
    try {if (exited) kill();}
    finally {
      const draining=[...sockets].map(socket=>new Promise(resolve=>socket.once('close',resolve)));
      for (const socket of sockets) socket.destroy();
      if (server.listening) draining.push(new Promise((done,reject)=>server.close(e=>e?reject(e):done())));
      if (exited) draining.push(exited);
      await within(Promise.all(draining),5000,'Rust peer teardown timed out');
      permit(sockets.size===0,'Rust peer sockets did not close');
    }
  }
  try {
    const listening=once(server,'listening');
    server.listen({port:0,host:'127.0.0.1',backlog:1});
    await listening;
    const input=JSON.stringify({port:server.address().port,rootDerB64:new X509Certificate(root).raw.toString('base64url'),...install});
    permit(Buffer.byteLength(input)<=8192,'oversized peer configuration');
    child=spawn(binary,[witness,'--exact','--ignored','--nocapture','--test-threads=1'],{env,detached:true,stdio:['pipe','pipe','pipe']});
    process.once('exit',kill); // Detached group: also end it if the runner exits abruptly.
    const output=[];
    let size=0, errors=0;
    let signalReady;
    const readySignal=new Promise(resolve=>{signalReady=resolve;});
    child.stdout.on('data',part=>{
      size+=part.length;
      if (size>4096) {kill();return;}
      output.push(part);
      if (Buffer.concat(output).includes('native Rust capabilities peer ready\n')) signalReady(true);
    });
    child.stderr.on('data',part=>{errors+=part.length;if (errors>4096) kill();});
    child.stdin.on('error',()=>{failure=true;});
    exited=new Promise(resolve=>{
      child.on('error',()=>{failure=true;});
      child.once('close',(code,signal)=>{childClosed=true;signalReady(false);resolve({code,signal});});
    });
    child.stdin.end(input);
    permit(await within(readySignal,6000,'Rust peer upgrade timed out'),'Rust peer upgrade not witnessed');
    outcome=async()=>{
      const {code,signal}=await within(exited,5000,'Rust peer completion timed out');
      const stdout=Buffer.concat(output).toString('utf8');
      permit(!failure && attached===1 && code===0 && signal===null && size<=4096 && errors===0,'Rust peer failed');
      permit((stdout.match(/^running 1 test$/gm)??[]).length===1 &&
        (stdout.match(/^test result: ok\. 1 passed; 0 failed; 0 ignored;/gm)??[]).length===1 &&
        stdout.includes(witness) && stdout.includes('native Rust capabilities peer completed'),'exact Rust peer test not witnessed');
    };
    return {finish:outcome,close,counts:()=>[...wire],splitNextRead:ms=>{pause=ms;}};
  } catch(error) {
    await close();
    throw error;
  }
}
