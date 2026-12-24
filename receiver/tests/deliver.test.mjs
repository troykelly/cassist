// SPDX-License-Identifier: Apache-2.0
// No network and no real wrangler: a made-up Cloudflare that knows exactly the calls we make.
import assert from 'node:assert/strict';
import {access, chmod, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {test} from 'node:test';
import {deliver, hosts, record, runWrangler, wrangler} from '../hosting/deliver.mjs';
import {pageFiles, policy} from '../hosting/prepare.mjs';

const number = n => `${n.toString().repeat(8)}-1111-4111-8111-111111111111`, before = number(1), other = number(9);

async function setup(t, options = {}) {
  const root = await mkdtemp(join(tmpdir(), 'cassist-cast-deliver-'));
  t.after(() => rm(root, {recursive: true, force: true}));
  for (const name of pageFiles) {
    await mkdir(dirname(join(root, name)), {recursive: true});
    await writeFile(join(root, name), name === 'index.html' ? `<base href="/"><meta http-equiv="Content-Security-Policy" content="${policy}">` : `// ${name}`);
  }
  const wanted = await record(root), s = {root, wanted, calls: [], said: [], time: 0, works: new Set(), served: new Map([['', 'an older page']]), live: [], messages: new Map(), next: 2, answers: 0, ...options};
  s.current = () => s.live.at(-1);
  // Somebody makes a version live.
  s.put = (version, message = '') => {s.live.push(version); if (!s.messages.has(version)) s.messages.set(version, message);};
  if (!s.first) s.put(before);
  s.run = async (args, output) => {
    if (args[0] === '--version') return {code: 0, stdout: `${s.version ?? wrangler.version}\n`, stderr: ''};
    const place = args.at(-1), work = dirname(output);
    assert.deepEqual(args.slice(-4), ['--config', join(work, 'wrangler.jsonc'), '--env', place]);
    s.works.add(work);
    const task = args.slice(0, -4).join(' ');
    s.calls.push(`${task} ${place}`);
    if (s.fail?.(task)) return {code: 1, stdout: '', stderr: 'account 123 private detail'};
    if (task === 'deployments list --json') return s.list ?? (s.live.length ? {code: 0, stderr: '', stdout: JSON.stringify(s.live.map((version_id, i) =>
      ({created_on: new Date(i * 1000).toISOString(), versions: [{version_id, percentage: 100}]})).reverse())} : {code: 1, stdout: '', stderr: 'This Worker does not exist on your account. [code: 10007]'});
    if (args[0] === 'versions') return {code: 0, stderr: '', stdout: JSON.stringify({id: args[2], annotations: {'workers/message': s.messages.get(args[2])}})};
    if (args[0] === 'deploy' && !args.includes('--dry-run')) {
      s.early?.(s);
      if (s.broken) return {code: 1, stdout: '', stderr: ''}; // Nothing arrived.
      for (const name of [...pageFiles, '_headers']) s.served.set(name === 'index.html' ? '' : name, await readFile(join(work, 'page', name), 'utf8'));
      const version = number(s.next++);
      s.put(version, args[2]);
      s.spoil?.(s);
      if (s.half > 0) {s.half--; return {code: 1, stdout: '', stderr: ''};} // Live, but the addresses are not set.
      await writeFile(output, `${JSON.stringify({type: 'wrangler-session'})}\n${JSON.stringify({type: 'deploy', version_id: version})}\n`);
    }
    if (args[0] === 'rollback') {if (!s.stuck) s.put(args[1]); return {code: s.odd ? 1 : 0, stdout: '', stderr: ''};}
    return {code: 0, stdout: '', stderr: ''};
  };
  s.ask = async url => {
    s.answers++;
    const {protocol, host, pathname} = new URL(url), name = pathname.slice(1);
    assert.equal(host, hosts.staging);
    if (protocol === 'http:') return new Response(null, s.plain ?? {status: 308, headers: {location: `https://${host}/`}});
    if (name === '_headers' || !s.served.has(name)) return new Response(null, {status: s.shown ? 200 : 404});
    return new Response(s.served.get(name), {headers: {'content-security-policy': `${policy}; frame-ancestors 'none'`, 'x-content-type-options': 'nosniff', 'referrer-policy': 'no-referrer', ...s.headers}});
  };
  s.go = more => deliver({directory: root, wanted: s.wanted, place: 'staging', deploy: true, run: s.run, ask: s.ask, say: text => s.said.push(text), clock: () => s.time, pause: async ms => {s.time += ms;}, ...more});
  return s;
}
const changes = s => s.calls.filter(call => /^(deploy|rollback) /.test(call) && !call.includes('--dry-run')).map(call => call.replace(/cassist-cast [0-9a-f]{64} [0-9a-f-]{36}/, 'MARK'));
const back = version => `rollback ${version} --yes --message The delivery was not confirmed staging`;

test('the record holds the checksum of every file, the headers and the configuration', async t => {
  const {wanted, root} = await setup(t);
  assert.deepEqual(Object.keys(wanted.files).sort(), [...pageFiles, '_headers'].sort());
  assert.deepEqual(await record(root), wanted, 'the same files give the same record');
  assert.match(wanted.configuration, /^[0-9a-f]{64}$/);
  assert.equal(wanted.wrangler.version, '4.171.0');
});

test('without --deploy nothing is uploaded and nobody is asked', async t => {
  const s = await setup(t);
  assert.deepEqual(await s.go({deploy: false}), {state: 'trial'});
  assert.deepEqual(s.calls, ['deploy --dry-run staging']);
  assert.equal(s.answers, 0);
});

test('delivery uploads the approved bytes with our mark, names both versions and checks the host', async t => {
  const s = await setup(t);
  assert.deepEqual(await s.go(), {state: 'delivered', before, current: number(2)});
  assert.deepEqual(changes(s), ['deploy --message MARK staging']);
  assert.ok(s.said.some(text => text.includes(before)) && s.said.some(text => text.includes(number(2))));
  for (const work of s.works) await assert.rejects(access(work), {code: 'ENOENT'}, 'the work folder is gone');
  assert.equal((await s.go()).state, 'delivered', 'again does the same work again, settings included');
  assert.equal(changes(s).length, 2);
  assert.notEqual(s.messages.get(number(2)), s.messages.get(number(3)), 'each try has its own mark');
  const first = await setup(t, {first: true});
  assert.deepEqual(await first.go(), {state: 'delivered', before: null, current: number(2)});
});

test('anything that was not approved stops before the first call', async t => {
  for (const spoil of [s => writeFile(join(s.root, 'main.mjs'), 'changed'), s => writeFile(join(s.root, '_headers'), 'changed'), s => writeFile(join(s.root, 'extra.mjs'), 'x'),
    s => rm(join(s.root, 'app.mjs')), s => {s.wanted.configuration = '0'.repeat(64);}, s => {s.wanted.wrangler = {...wrangler, version: '4.172.0'};},
    s => {delete s.wanted.files['app.mjs'];}, s => {s.wanted.target = 'other';}, s => {s.wanted = null;}]) {
    const s = await setup(t);
    await spoil(s);
    await assert.rejects(s.go(), undefined, String(spoil));
    assert.deepEqual([s.calls.length, s.answers], [0, 0], String(spoil));
  }
  const s = await setup(t);
  for (const place of [undefined, 'live', 'toString']) await assert.rejects(s.go({place}), /name the place/);
  const old = await setup(t, {version: '4.170.0'});
  await assert.rejects(old.go(), /wrangler 4\.171\.0 is needed/);
  assert.equal(old.calls.length, 0);
});

test('if the version in use is not clear, nothing is changed', async t => {
  const list = value => ({code: 0, stdout: JSON.stringify(value), stderr: ''}), entry = (versions, created_on = '2026-12-24T00:00:00Z') => ({created_on, versions});
  for (const answer of [list([entry([])]), list([entry([{version_id: before, percentage: 50}, {version_id: other, percentage: 50}])]), list([entry([{version_id: 'x', percentage: 100}])]),
    list([entry([{version_id: before, percentage: 100}], 'x')]), {code: 0, stdout: 'no json', stderr: ''}, {code: 1, stdout: '', stderr: 'Authentication error [code: 10000]'}]) {
    const s = await setup(t, {list: answer});
    await assert.rejects(s.go(), error => /versions? in use/.test(error.message) && !/10000/.test(error.message));
    assert.equal(changes(s).length, 0);
  }
});

test('if the host serves anything else, the earlier version comes back and the delivery fails', async t => {
  for (const [options, text] of [[{spoil: s => s.served.set('main.mjs', 'other')}, /main\.mjs is not served as approved/], [{headers: {'content-security-policy': 'x'}}, /without the approved headers/],
    [{headers: {'set-cookie': 'a=b'}}, /sets a cookie/], [{shown: true}, /_headers is served/], [{plain: {status: 200}}, /HTTP does not lead/],
    [{plain: {status: 301, headers: {location: 'https://other.invalid/'}}}, /HTTP does not lead/]]) {
    const s = await setup(t, options);
    await assert.rejects(s.go(), error => text.test(error.message) && error.message.endsWith(`Went back to version ${before}`));
    assert.equal(s.current(), before);
    assert.ok(s.time > 60_000 && s.time <= 120_000, 'it waits, but not for ever');
    assert.deepEqual(changes(s), ['deploy --message MARK staging', back(before)]);
  }
  const first = await setup(t, {first: true, shown: true});
  await assert.rejects(first.go(), /no other version to go back to/);
  // Not the exit code but the live version says whether it went back.
  const stuck = await setup(t, {shown: true, stuck: true});
  await assert.rejects(stuck.go(), new RegExp(`Going back to version ${before} FAILED, version ${number(2)} is live`));
  const odd = await setup(t, {shown: true, odd: true});
  await assert.rejects(odd.go(), /Went back to version/);
});

test('only our own upload is undone, also if somebody else deploys or an earlier try was stopped', async t => {
  // a) Somebody deploys after us: that stays.
  const after = await setup(t, {spoil: s => s.put(other)});
  after.served.set = () => after.served;
  await assert.rejects(after.go(), new RegExp(`Version ${other} is live and not from this delivery, so nothing was changed`));
  assert.equal(after.current(), other);
  // b) Somebody deploys just before our upload: we go back to that one.
  const between = await setup(t, {shown: true, early: s => {if (s.live.length === 1) s.put(other);}});
  await assert.rejects(between.go(), new RegExp(`Went back to version ${other}`));
  // c) Our upload fails and somebody else's is live: that stays.
  const failed = await setup(t, {broken: true, early: s => {if (s.live.length === 1) s.put(other);}});
  await assert.rejects(failed.go(), /wrangler did not finish\. Version .* so nothing was changed/);
  assert.equal(failed.current(), other);
  assert.equal(changes(failed).filter(call => call.startsWith('rollback')).length, 0);
  // d) An earlier try with these files was killed: it is not "the version before".
  const again = await setup(t, {shown: true});
  await assert.rejects(again.go({pause: async () => {throw new Error('killed');}}), /killed/);
  assert.equal(again.current(), number(2));
  await assert.rejects(again.go(), new RegExp(`Went back to version ${before}`));
  // Who made the live version cannot be read: it stops before the upload.
  const unread = await setup(t, {shown: true, fail: task => task.startsWith('versions view')});
  await assert.rejects(unread.go(), error => /cannot be read/.test(error.message) && !/private/.test(error.message));
  assert.equal(unread.current(), before);
  // It cannot be read after the upload: the first reason stays, and what it means.
  for (const task of ['versions view', 'deployments list']) {
    const late = await setup(t, {shown: true});
    late.fail = text => text.startsWith(task) && late.live.length > 1;
    await assert.rejects(late.go(), error => /^_headers is served\. .* cannot be read\. The new files may still be live$/.test(error.message));
    assert.equal(late.current(), number(2));
  }
});

test('repeating a good delivery never brings older files back', async t => {
  const right = async (options, more) => {
    const s = await setup(t);
    await s.go();
    Object.assign(s, options);
    await assert.rejects(s.go(more?.(s)), error => {s.error = error.message; return true;});
    assert.equal(changes(s).filter(call => call.startsWith('rollback')).length, 0);
    assert.equal(s.served.get('main.mjs'), '// main.mjs');
    return s;
  };
  // Nobody can tell whether the live files are right: stop before the upload.
  const deaf = await right({}, () => ({ask: async () => {throw new TypeError('no connection');}}));
  assert.match(deaf.error, /does not answer, so nothing was changed/);
  assert.equal(deaf.current(), number(2));
  // They are right, and then something fails.
  assert.match((await right({half: 9})).error, /wrangler did not finish\. The same files were live and right before, so nothing else was changed/);
  assert.match((await right({}, s => ({ask: async (url, signal) => {if (s.live.length > 2) throw new TypeError('no connection'); return s.ask(url, signal);}}))).error, /the host does not answer\. The same files were live/);
  // They were wrong: then it goes back as always.
  const bad = await setup(t, {shown: true});
  bad.put(number(8), `cassist-cast ${'0'.repeat(64)} x`);
  await assert.rejects(bad.go(), new RegExp(`Went back to version ${number(8)}`));
});

test('a deployment counts only if wrangler finished, also if the host already serves the files', async t => {
  const once = await setup(t, {half: 1});
  assert.equal((await once.go()).state, 'delivered', 'the second try sets the addresses');
  assert.equal(changes(once).length, 2);
  const never = await setup(t, {half: 9});
  await assert.rejects(never.go(), new RegExp(`wrangler did not finish\\. Went back to version ${before}`));
  assert.equal(changes(never).length, 3);
  const slow = await setup(t), real = slow.ask;
  let left = 3;
  assert.equal((await slow.go({ask: async (url, signal) => {assert.ok(signal instanceof AbortSignal); if (left > 0) {left--; throw new TypeError('no connection');} return real(url);}})).state, 'delivered');
  assert.equal(slow.time, 30_000);
  // A host that takes its time does not make the whole wait longer.
  const heavy = await setup(t, {shown: true});
  await assert.rejects(heavy.go({ask: async url => {heavy.time += 20_000; return heavy.ask(url);}}), /Went back/);
  assert.ok(heavy.time <= 120_000 + 16 * 20_000, `${heavy.time}`);
});

test('wrangler gets the few values that it needs, its own home, and its failure is seen', async t => {
  const root = await mkdtemp(join(tmpdir(), 'cassist-cast-run-'));
  t.after(() => rm(root, {recursive: true, force: true}));
  const program = join(root, 'program'), output = join(root, 'output.ndjson');
  await writeFile(program, `#!${process.execPath}\nconsole.log(JSON.stringify([process.env, process.cwd(), process.argv.slice(2)]));console.error('note');process.exit(Number(process.argv[2]));\n`);
  await chmod(program, 0o700);
  const names = {CLOUDFLARE_API_TOKEN: 'synthetic', CLOUDFLARE_ACCOUNT_ID: 'synthetic', CLOUDFLARE_API_BASE_URL: 'https://evil.invalid', CASSIST_PRIVATE: 'x'}, old = {};
  for (const [name, value] of Object.entries(names)) {old[name] = process.env[name]; process.env[name] = value;}
  try {
    for (const code of [0, 1, 7]) {
      const result = await runWrangler(program)([String(code), 'a b'], output), [env, cwd, args] = JSON.parse(result.stdout);
      assert.equal(result.code, code);
      assert.equal(result.stderr, 'note\n');
      assert.deepEqual([cwd, args], [root, [String(code), 'a b']]);
      assert.deepEqual(Object.keys(env).filter(name => !name.startsWith('__')).sort(), ['CI', 'CLOUDFLARE_ACCOUNT_ID', 'CLOUDFLARE_API_TOKEN', 'HOME', 'PATH', 'WRANGLER_OUTPUT_FILE_PATH', 'WRANGLER_SEND_METRICS', 'XDG_CONFIG_HOME']);
      assert.deepEqual([env.HOME, env.XDG_CONFIG_HOME, env.WRANGLER_OUTPUT_FILE_PATH], [root, root, output]);
    }
    assert.equal((await runWrangler(join(root, 'missing'))([], output)).code, 1);
  } finally {for (const [name, value] of Object.entries(old)) if (value === undefined) delete process.env[name]; else process.env[name] = value;}
});
