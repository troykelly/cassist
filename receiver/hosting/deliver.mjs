// SPDX-License-Identifier: Apache-2.0
// Brings the approved files of the receiver page to one place, and nothing else.
//
//   node receiver/hosting/deliver.mjs record DIRECTORY RECORD.json
//   node receiver/hosting/deliver.mjs deliver DIRECTORY RECORD.json staging|production [--deploy]
//
// `record` writes the checksums that a release approves. `deliver` is a trial without
// --deploy: it uploads nothing. It never builds. No packages besides wrangler.
import {execFile} from 'node:child_process';
import {createHash, randomUUID} from 'node:crypto';
import {mkdir, mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {pageFiles, prepare} from './prepare.mjs';

export const wrangler = {version: '4.171.0', integrity: 'sha512-pXilcA3/5anwhJxMXvkI+FAG6s4zReAMdIVqprK14duLgAoV6/CLBsg1Zl30nUuflUCMiIWJzDvAUiFSNJDi3w=='};
export const hosts = {staging: 'cast-staging.cassist.app', production: 'cast.cassist.app'};
const names = [...pageFiles, '_headers'].sort();
const configuration = fileURLToPath(new URL('./wrangler.jsonc', import.meta.url));
const confirmation = 120_000; // How long the host may take to serve the new files.
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const versionId = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;

export async function record(directory) {
  await prepare(directory);
  const files = {};
  for (const name of names) {
    const bytes = await readFile(join(resolve(directory), name));
    files[name] = {sha256: sha256(bytes), size: bytes.length};
  }
  return {schema: 1, target: 'cast-receiver', wrangler, configuration: sha256(await readFile(configuration)), files};
}

// The approved bytes, read once. What is uploaded is written from these, so nothing
// can change between the check and the upload.
async function approved(directory, wanted) {
  if (wanted?.schema !== 1 || wanted.target !== 'cast-receiver' || JSON.stringify(wanted.wrangler) !== JSON.stringify(wrangler) ||
      JSON.stringify(Object.keys(wanted.files ?? {}).sort()) !== JSON.stringify(names)) throw new Error('this is not a record for this page');
  const config = await readFile(configuration);
  if (sha256(config) !== wanted.configuration) throw new Error('the configuration is not the approved one');
  const found = (await readdir(resolve(directory), {recursive: true, withFileTypes: true})).filter(entry => !entry.isDirectory()).length;
  if (found !== names.length) throw new Error('the folder does not hold exactly the approved files');
  const files = new Map();
  for (const name of names) {
    const bytes = await readFile(join(resolve(directory), name));
    if (bytes.length !== wanted.files[name].size || sha256(bytes) !== wanted.files[name].sha256) throw new Error(`${name} is not the approved file`);
    files.set(name, bytes);
  }
  return {config, files};
}

// What the host serves, against the approved bytes. Returns the first difference or null.
export async function difference(host, files, ask, signal) {
  const policy = /Content-Security-Policy: (.+)/.exec(files.get('_headers').toString())[1];
  for (const [name, bytes] of files) {
    if (name === '_headers') continue;
    const response = await ask(`https://${host}/${name === 'index.html' ? '' : name}`, signal);
    const body = Buffer.from(await response.arrayBuffer());
    if (response.status !== 200 || !body.equals(bytes)) return `${name} is not served as approved`;
    if (response.headers.get('content-security-policy') !== policy || response.headers.get('x-content-type-options') !== 'nosniff' ||
        response.headers.get('referrer-policy') !== 'no-referrer') return `${name} is served without the approved headers`;
    if (response.headers.get('set-cookie') !== null) return `${name} sets a cookie`;
  }
  const hidden = await ask(`https://${host}/_headers`, signal);
  await hidden.body?.cancel();
  if (hidden.status !== 404) return '_headers is served';
  const plain = await ask(`http://${host}/`, signal);
  await plain.body?.cancel();
  if (![301, 302, 307, 308].includes(plain.status) || plain.headers.get('location') !== `https://${host}/`) return 'HTTP does not lead to HTTPS';
  return null;
}

// run(args, output): wrangler with these arguments; resolves to {code, stdout, stderr}.
// Only one delivery to a place may run at a time; the caller sees to that.
export async function deliver({directory, wanted, place, deploy = false, run, ask, say = () => {}, clock = () => performance.now(), pause = ms => new Promise(done => setTimeout(done, ms))}) {
  const host = Object.hasOwn(hosts, place) ? hosts[place] : null;
  if (!host) throw new Error('name the place: staging or production');
  const {config, files} = await approved(directory, wanted);
  const work = await mkdtemp(join(tmpdir(), 'cassist-cast-')), output = join(work, 'output.ndjson');
  const call = (...args) => run([...args, '--config', join(work, 'wrangler.jsonc'), '--env', place], output);
  // Every version that we upload carries these two marks: what it is, and which try.
  let good = false; // The same files were already live and right before we began.
  const what = `cassist-cast ${sha256(JSON.stringify(wanted.files) + wanted.configuration)}`, mark = `${what} ${randomUUID()}`;

  // The versions that were live, oldest first.
  async function history() {
    const {code, stdout, stderr} = await call('deployments', 'list', '--json');
    if (code !== 0) {
      if (/has no deployments|\[code: 10007\]/.test(stdout + stderr)) return [];
      throw new Error('the versions in use cannot be read');
    }
    let list;
    try {list = JSON.parse(stdout).toSorted((a, b) => Date.parse(a.created_on) - Date.parse(b.created_on));} catch {/* Refused below. */}
    if (!list?.every(({created_on: at, versions}) => Number.isFinite(Date.parse(at)) && versions?.length === 1 && versions[0].percentage === 100 && versionId.test(versions[0].version_id)))
      throw new Error('the version in use is not clear');
    return list.map(({versions}) => versions[0].version_id);
  }
  async function message(version) {
    const {code, stdout} = await call('versions', 'view', version, '--json');
    try {if (code === 0) return JSON.parse(stdout).annotations?.['workers/message'] ?? '';} catch {/* Refused below. */}
    throw new Error(`version ${version} cannot be read`);
  }
  // Cloudflare needs a moment until every place has the new version.
  async function served() {
    const until = clock() + confirmation;
    for (;;) {
      let wrong;
      try {wrong = await difference(host, files, ask, AbortSignal.timeout(Math.max(1, Math.ceil(until - clock()))));} catch {wrong = 'the host does not answer';}
      if (wrong === null || clock() + 10_000 >= until) return wrong;
      await pause(10_000);
    }
  }
  // Undoes our own upload and nothing else. What was live before is read now, because
  // somebody else may have deployed since we began.
  async function goBack(reason) {
    if (good) throw new Error(`${reason}. The same files were live and right before, so nothing else was changed`);
    try {return await undo(reason);}
    catch (error) {
      if (error.message.startsWith(reason)) throw error;
      throw new Error(`${reason}. ${error.message}. The new files may still be live`);
    }
  }
  async function undo(reason) {
    const versions = await history(), live = versions.at(-1);
    if (live === undefined) throw new Error(`${reason}. Nothing is live`);
    if (await message(live) !== mark) throw new Error(`${reason}. Version ${live} is live and not from this delivery, so nothing was changed`);
    // Not to an earlier try with these same files, either.
    let target;
    for (const version of versions.toReversed()) if (!(await message(version)).startsWith(`${what} `)) {target = version; break;}
    if (!target) throw new Error(`${reason}. There is no other version to go back to`);
    await call('rollback', target, '--yes', '--message', 'The delivery was not confirmed');
    const now = (await history()).at(-1);
    if (now !== target) throw new Error(`${reason}. Going back to version ${target} FAILED, version ${now} is live`);
    throw new Error(`${reason}. Went back to version ${target}`);
  }

  try {
    for (const [name, bytes] of files) {
      const path = join(work, 'page', name);
      await mkdir(dirname(path), {recursive: true});
      await writeFile(path, bytes);
    }
    await writeFile(join(work, 'wrangler.jsonc'), config);
    const version = await run(['--version'], output);
    if (version.code !== 0 || version.stdout.trim() !== wrangler.version) throw new Error(`wrangler ${wrangler.version} is needed`);
    if (!deploy) {
      if ((await call('deploy', '--dry-run')).code !== 0) throw new Error('the trial run of wrangler failed');
      say(`Trial for ${place}: the files are the approved ones. Nothing was uploaded.`);
      return {state: 'trial'};
    }
    const before = (await history()).at(-1) ?? null;
    say(`Version before: ${before ?? 'none, this is the first'}`);
    // The same files again, such as to repair the settings. If they are right, no failure
    // may put older ones in their place; if nobody can tell, nothing is touched.
    if (before && (await message(before)).startsWith(`${what} `)) {
      try {good = await difference(host, files, ask, AbortSignal.timeout(confirmation)) === null;}
      catch {throw new Error('these files are already the live version, but the host does not answer, so nothing was changed');}
    }
    // wrangler makes the version live first and sets the addresses after that. So only its
    // own success counts, not what the host serves. A second try repairs a lost answer.
    let done = false;
    for (let i = 0; i < 2 && !done; i++) done = (await call('deploy', '--message', mark)).code === 0;
    if (!done) await goBack('wrangler did not finish');
    const wrong = await served();
    if (wrong !== null) await goBack(wrong);
    let current = null;
    try {current = (await readFile(output, 'utf8')).trim().split('\n').map(line => JSON.parse(line)).findLast(entry => entry.type === 'deploy').version_id;} catch {/* Only for the report. */}
    say(`${host} serves the approved files. Version now: ${current ?? 'not reported'}`);
    return {state: 'delivered', before, current};
  } finally {await rm(work, {recursive: true, force: true});}
}

// Wrangler gets only what it needs, and its messages are not repeated: they can name
// the account.
export const runWrangler = (command = 'wrangler') => (args, output) => new Promise(done => {
  const keep = ['PATH', 'CLOUDFLARE_API_TOKEN', 'CLOUDFLARE_ACCOUNT_ID'], home = dirname(output);
  const env = {...Object.fromEntries(keep.filter(name => process.env[name]).map(name => [name, process.env[name]])),
    HOME: home, XDG_CONFIG_HOME: home, CI: '1', WRANGLER_SEND_METRICS: 'false', WRANGLER_OUTPUT_FILE_PATH: output};
  execFile(command, args, {env, cwd: home, timeout: 300_000, maxBuffer: 4 * 1024 ** 2}, (error, stdout, stderr) =>
    done({code: error ? Number.isInteger(error.code) ? error.code : 1 : 0, stdout, stderr}));
});

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [task, directory, path, place, flag, ...rest] = process.argv.slice(2);
  try {
    if (task === 'record' && path && place === undefined) {
      await writeFile(path, `${JSON.stringify(await record(directory), null, 2)}\n`);
      console.log(`${names.length} files recorded`);
    } else if (task === 'deliver' && place && (flag === undefined || flag === '--deploy') && !rest.length) {
      await deliver({directory, wanted: JSON.parse(await readFile(path, 'utf8')), place, deploy: flag === '--deploy', run: runWrangler(), say: console.log,
        ask: (url, signal) => fetch(url, {redirect: 'manual', cache: 'no-store', signal})});
    } else throw new Error('usage: deliver.mjs record DIRECTORY RECORD.json | deliver DIRECTORY RECORD.json staging|production [--deploy]');
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
