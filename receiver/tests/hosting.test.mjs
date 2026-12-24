// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import {mkdir, mkdtemp, readFile, rm, symlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {test} from 'node:test';
import {pageFiles, policy, prepare} from '../hosting/prepare.mjs';

const page = (text = policy) => `<!doctype html><base href="/"><meta http-equiv="Content-Security-Policy" content="${text}"><script type="module" src="main.mjs"></script>`;

async function folder(t, change = {}) {
  const root = await mkdtemp(join(tmpdir(), 'cassist-cast-hosting-'));
  t.after(() => rm(root, {recursive: true, force: true}));
  const all = {...Object.fromEntries(pageFiles.map(name => [name, '//'])), 'index.html': page(), ...change};
  for (const [name, text] of Object.entries(all)) {
    if (text === null) continue;
    await mkdir(dirname(join(root, name)), {recursive: true});
    await writeFile(join(root, name), text);
  }
  return root;
}
async function refused(root, message) {
  await assert.rejects(prepare(root), error => error.message === message);
  await assert.rejects(readFile(join(root, '_headers')), {code: 'ENOENT'});
}

test('the finished page gets its headers, twice the same', async t => {
  const root = await folder(t);
  for (let i = 0; i < 2; i++) assert.equal((await prepare(root)).files, 13);
  assert.equal(await readFile(join(root, '_headers'), 'utf8'),
    "/*\n  Content-Security-Policy: default-src 'none'; script-src 'self' https://www.gstatic.com https://ajax.googleapis.com; style-src 'self' 'unsafe-inline'; connect-src http: https:; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'\n  X-Content-Type-Options: nosniff\n  Referrer-Policy: no-referrer\n");
});

test('anything that is not a file of the page is refused, also a hidden one or one left over', async t => {
  for (const name of ['.secret.mjs', '.git/a.mjs', '.env', 'old.mjs', '404.html', 'tests/fixture.html', '_worker.js', '_worker.js/index.mjs', '_redirects', 'main.mjs.map', 'sync/_headers', 'Main.mjs'])
    await refused(await folder(t, {[name]: 'x'}), `${name} does not belong to the page`);
  const linked = await folder(t, {'main.mjs': null});
  await symlink('/etc/hostname', join(linked, 'main.mjs'));
  await refused(linked, 'main.mjs is not a plain file');
});

test('a missing, empty or too large file is refused', async t => {
  for (const name of pageFiles) await refused(await folder(t, {[name]: null}), `${name} is missing`);
  await refused(await folder(t, {'audio.mjs': ''}), 'audio.mjs is empty or too large');
  await refused(await folder(t, {'audio.mjs': 'x'.repeat(256 * 1024 + 1)}), 'audio.mjs is empty or too large');
});

test('only the reviewed security policy and a page for the root are accepted', async t => {
  const wrong = 'the page does not carry the reviewed security policy';
  for (const text of ['<base href="/">', page() + page(), page(`${policy} `), page(policy.toUpperCase()), page(policy.replace("base-uri 'none'; ", '')),
    page(policy.replace("script-src 'self'", "script-src 'self' https:")), page(policy.replace("script-src 'self'", "script-src 'self' data:")),
    page(policy.replace("script-src 'self'", "script-src 'self' 'UNSAFE-INLINE'")), `${page()}<META HTTP-EQUIV="refresh" content="0;url=https://example.invalid">`])
    await refused(await folder(t, {'index.html': text}), wrong);
  await refused(await folder(t, {'index.html': page().replace('<base href="/">', '<base href="/cast/">')}), 'the page must be built for the root of its host');
});

test('the configuration is exactly the reviewed one; nothing outside of an environment can be deployed', async () => {
  const text = await readFile(new URL('../hosting/wrangler.jsonc', import.meta.url), 'utf8');
  const place = (name, host) => ({name, routes: [{pattern: `${host}/*`, zone_name: 'cassist.app'}]});
  assert.deepEqual(JSON.parse(text.replace(/^\s*\/\/.*$/gm, '')), {
    compatibility_date: '2026-12-01', workers_dev: false, preview_urls: false, assets: {directory: './page'},
    env: {staging: place('cassist-cast-staging', 'cast-staging.cassist.app'), production: place('cassist-cast', 'cast.cassist.app')},
  });
});
