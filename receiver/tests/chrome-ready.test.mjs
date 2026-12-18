import assert from 'node:assert/strict';
import {EventEmitter, once} from 'node:events';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';
import {setTimeout as delay} from 'node:timers/promises';
import {chromiumLifecycle, connectChromium, parsePortFile, stopChromium} from './chrome-ready.mjs';

async function fixture(t) {
  const profile = await mkdtemp(join(tmpdir(), 'cassist-ready-test-'));
  t.after(() => rm(profile, {recursive:true,force:true}));
  const child = new EventEmitter();
  child.stderr = new EventEmitter();
  return {profile,child,life:chromiumLifecycle(child),file:join(profile,'DevToolsActivePort')};
}

test('port file rejects partial and malformed records', () => {
  for (const bad of ['1234', '1234\n', '0\n/devtools/browser/abc', '65536\n/devtools/browser/abc', '12\nhttps://example.test', '12\n/devtools/browser/abc\nextra']) {
    assert.equal(parsePortFile(bad), null, bad);
  }
  assert.equal(parsePortFile('65535\r\n/devtools/browser/a-12\r\n'), 65535);
});

test('split port publication reaches page discovery without a stderr banner; HTTP is bounded', async t => {
  const {profile,life,file} = await fixture(t);
  let requests = 0;
  const http = createServer(() => { requests++; });
  http.listen(0, '127.0.0.1');
  await once(http,'listening');
  t.after(() => { http.closeAllConnections(); http.close(); });
  const port = http.address().port;
  await writeFile(file, `${port}\n`);
  const result = assert.rejects(connectChromium(profile, life, {timeout:800,interval:10}), /page discovery/);
  await delay(35);
  assert.equal(requests, 0);
  await writeFile(file, `${port}\n/devtools/browser/a-12\n`);
  await result;
  assert.equal(requests, 1);
});

test('invalid port file fails at its startup deadline', async t => {
  const {profile,life,file} = await fixture(t);
  await writeFile(file, '1234\n/devtools/browser/');
  await assert.rejects(connectChromium(profile, life, {timeout:60,interval:10}), /port file incomplete or invalid/);
});

test('early exit and spawn failure are sanitized', async t => {
  const exited = await fixture(t);
  const waiting = assert.rejects(connectChromium(exited.profile, exited.life), e => {
    assert.match(e.message, /exit code=7 signal=null; stderr classes=dbus/);
    assert.doesNotMatch(e.message, /secret|private/);
    return true;
  });
  exited.child.stderr.emit('data', Buffer.from('secret private db'));
  exited.child.stderr.emit('data', Buffer.from('us/warning'));
  exited.child.emit('exit',7,null);
  await waiting;
  const failed = await fixture(t);
  failed.child.emit('error', Object.assign(new Error('/private/secret'), {code:'ENOENT'}));
  await assert.rejects(connectChromium(failed.profile, failed.life), /spawn error ENOENT; stderr classes=none/);
});

test('cleanup escalates only after the first wait and is bounded', async t => {
  const {child,life} = await fixture(t);
  const signals = [];
  child.kill = signal => { signals.push(signal); };
  assert.equal(await stopChromium(child,life,10),false);
  assert.deepEqual(signals,['SIGTERM','SIGKILL']);
  child.emit('exit',null,'SIGKILL');
  assert.equal(await stopChromium(child,life,10),true);
  assert.deepEqual(signals,['SIGTERM','SIGKILL']);
});
