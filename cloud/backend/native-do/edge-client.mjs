// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { createConnection } from 'node:net';
import { once } from 'node:events';
import { syntheticProof } from '../remote-browse-wss/synthetic-proof.test-helper.mjs';

export async function checkPrivateIngress(port) {
  const {token}=await syntheticProof({environment:'local',tenant:'test',registration:'test',route:'test'},'app',1,Date.now()+30_000);
  const auth=`Authorization: Bearer ${token}`;
  async function probe(path='/v1/app', extra=[]) {
    const socket=createConnection({host:'127.0.0.1',port});
    try {
      await once(socket,'connect',{signal:AbortSignal.timeout(3000)});
      socket.write([`GET ${path} HTTP/1.1`, 'Host: fixture.invalid', 'Connection: Upgrade','Upgrade: websocket',
        'Sec-WebSocket-Version: 13','Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==','Sec-WebSocket-Protocol: cassist.app.v1',
        auth,...extra,'',''].join('\r\n'));
      const signal=AbortSignal.timeout(3000);
      const stop=()=>socket.destroy(Error('private edge probe timed out'));
      signal.addEventListener('abort',stop,{once:true});
      try {
        let wire='';
        for await (const part of socket) {
          wire+=part.toString('utf8');
          assert.ok(wire.length<=4096);
          const split=wire.indexOf('\r\n\r\n');
          if (split<0) continue;
          const header=wire.slice(0,split);
          assert.match(header,/^HTTP\/1\.1 200 /);
          const size=Number(/\r\ncontent-length: ([0-9]+)/i.exec(header)?.[1]);
          assert.ok(Number.isSafeInteger(size) && size>0);
          if (wire.length>=split+4+size) return JSON.parse(wire.slice(split+4,split+4+size));
        }
      } finally {signal.removeEventListener('abort',stop);}
      assert.fail('incomplete private edge probe');
    } finally {socket.destroy();}
  }
  const valid=await probe();
  assert.deepEqual(valid.visible,['connection','upgrade','sec-websocket-key','sec-websocket-version','sec-websocket-protocol']);
  assert.deepEqual(valid.calls,['profile','admit','resolve','dispatch','release']);
  const malformed=await probe('/v1/app',[auth]);
  assert.equal(malformed.mergedAuth,true);
  assert.deepEqual(malformed.calls,[]);
  for (const h of ['Origin: https://fixture.invalid','Cookie: n=x','Sec-WebSocket-Extensions: permessage-deflate','Content-Length: 0']) {
    const denied=await probe('/v1/app',[h]);
    assert.deepEqual(denied.calls,[]);
  }
  assert.deepEqual((await probe('/v1/app?')).calls,[]);
  const normalized=await probe('/not-app/../v1/app');
  assert.equal(normalized.pathCanonical,true);
  assert.equal(normalized.rawCanonical,false);
  assert.equal(normalized.rawDotSegment,true);
  assert.deepEqual(normalized.calls,[]); // Compare Request.url, not normalized URL.pathname.
}
