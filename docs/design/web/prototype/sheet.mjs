// node sheet.mjs <puppeteer-core folder> <image folder> <output.png> <height> <name>... : several renders side by side, for a quick look
import { pathToFileURL } from 'node:url'; import { readFile } from 'node:fs/promises'; import path from 'node:path';
const [, , pp, dir, out, h, ...names] = process.argv;
const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href);
const b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] }), p = await b.newPage();
const im = await Promise.all(names.map(async (n) => `<figure><img height="${h}" src="data:image/png;base64,${(await readFile(path.join(dir, `${n}.png`))).toString('base64')}"><figcaption>${n}</figcaption></figure>`));
await p.setViewport({ width: 4000, height: 1200 }); await p.setContent(`<style>body{margin:12px;background:#888;display:inline-flex;gap:12px;font:14px sans-serif}figure{margin:0}</style>${im.join('')}`);
await (await p.$('body')).screenshot({ path: out }); await b.close();
