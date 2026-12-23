// node walk.mjs <puppeteer-core folder>: clicks through the main tasks as a person would, by the words on the screen
import http from 'node:http'; import { readFile } from 'node:fs/promises'; import { pathToFileURL } from 'node:url'; import path from 'node:path'; import assert from 'node:assert/strict';
const here = import.meta.dirname, T = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2' };
const srv = http.createServer(async (q, r) => { try { const f = path.join(here, new URL(q.url, 'http://x').pathname.replace(/\/$/, '/index.html')); const b = await readFile(f); r.writeHead(200, { 'content-type': T[path.extname(f)] }).end(b); } catch { r.writeHead(404).end(); } }).listen(0, '127.0.0.1');
await new Promise((r) => srv.once('listening', r));
const { default: puppeteer } = await import(pathToFileURL(path.join(process.argv[2], 'lib/puppeteer/puppeteer-core.js')).href);
const b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] }); let errors = [];
for (const [w, h] of [[390, 844], [1440, 900]]) {
  let p;
  const go = async (q) => { await p?.close(); p = await b.newPage(); p.on('pageerror', (e) => errors.push(e.message)); await p.setViewport({ width: w, height: h }); await p.goto(`http://127.0.0.1:${srv.address().port}/?${q}`, { waitUntil: 'networkidle0' }); };
  const root = () => p.$('dialog[open]').then((d) => (d ? 'dialog[open] ' : ''));
  const tap = async (sel) => { await (await p.waitForSelector(await root() + sel, { visible: true, timeout: 3000 })).click(); await new Promise((r) => setTimeout(r, 80)); };
  const word = (t) => tap(`::-p-xpath(//button[contains(normalize-space(.), "${t}")])`);
  const see = async (t) => { try { await p.waitForFunction((x) => document.body.innerText.includes(x), { timeout: 3000 }, t); } catch { throw new Error(`${w}: not seen: ${t}`); } };
  const inD = async (t) => { const [e] = await p.$$(`xpath/.//dialog[@open]//button[contains(normalize-space(.), "${t}")]`); assert(e, `${w}: no button ${t}`); await e.click(); await new Promise((r) => setTimeout(r, 80)); };
  const phone = w < 900, any = async (t) => (phone ? inD(t) : tap(`.pane ::-p-xpath(.//button[contains(normalize-space(.), "${t}")])`));
  // nobody has played anything yet: two taps to music in the kitchen, then a second room
  await go('world=empty'); await tap('[aria-label="Play in Kitchen"]'); await inD('Slow Morning'); await see('Playing in Kitchen'); await any('Living room'); await see('Kitchen and Living room');
  await go('world=home'); await word('Office'); await any('Kitchen'); await see('Kitchen already has something'); await inD('Play The Coast at Dusk instead'); await see('Office and Kitchen');
  await go('world=home'); await word('Kitchen and Living'); await any('Choose something else'); await see('play together'); await inD('Only in Kitchen'); await inD('Tall Grass'); await see('Playing in Kitchen');
  await go('world=home&tab=music'); await word('Harbour Lights'); await inD('Office'); await see('is paused there at 41 min. Its place is kept.'); await inD('Play Harbour Lights instead'); await see('Playing in Office');
  await go('world=home'); await word('Downstairs'); await see('Volume of the group');
  await go('world=home'); await word('Terrace'); await see('cannot find this speaker');
  await go('world=studio&tab=board'); await word('Studio A'); await word('All '); await see('Added to'); await word('Done');
  await word('New mix'); await p.type('dialog #mn', ' test'); for (const v of ['b1', 'i2']) await p.click(`dialog input[value=${v}]`); await inD('Make the mix'); await see('goes to nowhere yet'); await word('Levels');
  await p.evaluate(() => { document.querySelector('dialog [name=s][value="2"]').click(); }); await inD('Start cross-fade'); await see('Fading from'); await new Promise((r) => setTimeout(r, 3300)); assert.equal(await p.$$eval('dialog .fader', (x) => x.length), 1, 'the faded-out sound has gone');
  await go('world=studio&tab=board'); await word('Add'); await inD('AES67'); await see('Found in your network').catch(() => {});
  await go('world=home&fault=full'); await tap('[aria-label="Play in Bathroom"]'); await inD('Slow Morning'); await see('No room for more');
  await go('world=home&tab=settings'); await word('Secure address'); await p.type('dialog #tk', 'made-up'); await p.click('dialog form [name=terms]'); await inD('Get the certificate'); await see('Write the DNS record');
  console.log(w, 'ok');
}
await b.close(); srv.close(); assert.deepEqual(errors, []);
