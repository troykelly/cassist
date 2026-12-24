// SPDX-License-Identifier: Apache-2.0
// Makes a finished build of the receiver page ready for static hosting:
//
//   node receiver/hosting/prepare.mjs DIRECTORY
//
// It checks that exactly the files of the page are there and writes `_headers`, which
// Cloudflare reads and does not serve. No network, no packages.
import {lstat, readdir, readFile, writeFile} from 'node:fs/promises';
import {join, relative, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';

// Everything in the folder would be public. So a new file of the page is named here
// before it goes out, and one that is left over from an older build stops the work.
export const pageFiles = [
  'app.mjs', 'audio.mjs', 'cast-bridge.mjs', 'index.html', 'main.mjs',
  'presentation/copy.mjs', 'presentation/receiver.css', 'presentation/receiver.mjs',
  'presentation/state.mjs', 'presentation/tight-copy.mjs',
  'sync/clock.mjs', 'sync/playout.mjs', 'sync/stream.mjs',
];
// The reviewed policy. The page carries the same text; a change needs both.
export const policy = "default-src 'none'; script-src 'self' https://www.gstatic.com https://ajax.googleapis.com; style-src 'self' 'unsafe-inline'; connect-src http: https:; base-uri 'none'; form-action 'none'; object-src 'none'";
export const headers = `/*
  Content-Security-Policy: ${policy}; frame-ancestors 'none'
  X-Content-Type-Options: nosniff
  Referrer-Policy: no-referrer
`;
const maximum = 256 * 1024;

async function files(root, at = root) {
  const found = [];
  for (const name of await readdir(at)) {
    const path = join(at, name), info = await lstat(path);
    if (info.isDirectory()) found.push(...await files(root, path));
    else if (!info.isFile()) throw new Error(`${relative(root, path)} is not a plain file`);
    else found.push([relative(root, path), info.size]);
  }
  return found;
}

export async function prepare(directory) {
  const root = resolve(directory), found = new Map(await files(root));
  found.delete('_headers'); // Ours, from the last time.
  for (const name of found.keys()) if (!pageFiles.includes(name)) throw new Error(`${name} does not belong to the page`);
  for (const name of pageFiles) {
    if (!found.has(name)) throw new Error(`${name} is missing`);
    if (found.get(name) === 0 || found.get(name) > maximum) throw new Error(`${name} is empty or too large`);
  }
  const page = await readFile(join(root, 'index.html'), 'utf8');
  if (!page.includes('<base href="/">')) throw new Error('the page must be built for the root of its host');
  const tags = page.match(/<meta\s[^>]*http-equiv\s*=[^>]*>/gi) ?? [];
  if (tags.length !== 1 || tags[0] !== `<meta http-equiv="Content-Security-Policy" content="${policy}">`)
    throw new Error('the page does not carry the reviewed security policy');
  await writeFile(join(root, '_headers'), headers);
  return {files: found.size, bytes: [...found.values()].reduce((sum, size) => sum + size, 0)};
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    if (process.argv.length !== 3) throw new Error('usage: node receiver/hosting/prepare.mjs DIRECTORY');
    const {files: count, bytes} = await prepare(process.argv[2]);
    console.log(`${count} files, ${bytes} bytes, ready to be served`);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
