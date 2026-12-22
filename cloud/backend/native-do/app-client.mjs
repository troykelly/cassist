// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Test-only RFC 6455 subset: one bounded text frame per message, no extensions.
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { request } from 'node:http';

// `withhold` models a peer that receives a Close frame and never answers it.
export function appUpgrade(port, proof, {path='/v1/app', extra=[], host='fixture.invalid', protocol='cassist.app.v1', withhold=false}={}) {
  const key=randomBytes(16).toString('base64');
  const expected=createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
  return new Promise((resolve,reject)=>{
    const req=request({hostname:'127.0.0.1',port,path,headers:[
      'Host',host,'Connection','Upgrade','Upgrade','websocket','Sec-WebSocket-Version','13',
      'Sec-WebSocket-Key',key,'Sec-WebSocket-Protocol',protocol,'Authorization',`Bearer ${proof}`,...extra]},response=>{
      clearTimeout(timeout);
      response.resume();
      resolve({status:response.statusCode});
    });
    const timeout=setTimeout(()=>req.destroy(Error('app fixture upgrade timed out')),4000);
    req.on('error',error=>{clearTimeout(timeout);reject(error);});
    req.on('upgrade',(response,socket,head)=>{
      clearTimeout(timeout);
      try {
        assert.equal(response.statusCode,101);
        assert.equal(response.headers['sec-websocket-accept'],expected);
        assert.equal(response.headers['sec-websocket-protocol'],protocol);
        assert.equal(response.headers['sec-websocket-extensions'],undefined);
        const app=new EventTarget();
        let pending=head;
        const frames=()=>{
          while (pending.length>=2) {
            const opcode=pending[0];
            assert.ok([0x81,0x88].includes(opcode));
            let size=pending[1], start=2;
            assert.ok(size<127);
            if (size===126) {
              if (pending.length<4) break;
              size=pending.readUInt16BE(2);
              start=4;
            }
            assert.ok(size<=4096);
            if (pending.length<start+size) break;
            const payload=pending.subarray(start,start+size);
            pending=pending.subarray(start+size);
            if (opcode===0x88) {
              assert.ok(size>=2 && size<=125);
              app.dispatchEvent(Object.assign(new Event('close'),{code:payload.readUInt16BE()}));
              if (!withhold) socket.end(mask(0x88,payload));
            } else app.dispatchEvent(new MessageEvent('message',{data:payload.toString('utf8')}));
          }
        };
        const fail=error=>{app.dispatchEvent(Object.assign(new Event('error'),{error}));socket.destroy();};
        socket.on('error',fail);
        socket.on('data',chunk=>{
          try {pending=Buffer.concat([pending,chunk]);assert.ok(pending.length<=8192);frames();}
          catch (error) {fail(error);}
        });
        app.send=text=>socket.write(mask(0x81,Buffer.from(text)));
        app.close=()=>socket.destroy();
        resolve({status:101,app});
        // Let callers arm their message listener before consuming a buffered hello.
        setImmediate(()=>{try {frames();} catch (error) {fail(error);}});
      } catch (error) {socket.destroy();reject(error);}
    });
    req.end();
  });
}

function mask(opcode,payload) {
  assert.ok(payload.length<=4096);
  const start=payload.length<126?2:4;
  const key=randomBytes(4), frame=Buffer.alloc(start+4+payload.length);
  frame[0]=opcode;
  frame[1]=0x80|(start===2?payload.length:126);
  if (start===4) frame.writeUInt16BE(payload.length,2);
  key.copy(frame,start);
  for (let i=0;i<payload.length;i++) frame[start+4+i]=payload[i]^key[i%4];
  return frame;
}
