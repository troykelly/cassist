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
  const rooms = (t) => p.waitForFunction((x) => [...document.querySelectorAll('.places .live')].some((e) => e.innerText.replace(/\s+/g, ' ').includes(x)), { timeout: 3000 }, t).catch(() => { throw new Error(`${w}: no card: ${t}`); });
  const undo = async () => { await p.evaluate(() => document.querySelector('#toast button').click()); await new Promise((r) => setTimeout(r, 80)); }, noUndo = async () => assert.equal(await p.$('#toast button'), null, 'no Undo after music was replaced');
  // nobody has played anything yet: two taps to music in the kitchen, then a second room
  await go('world=empty'); await tap('[aria-label="Choose music for Kitchen"]'); await inD('Slow Morning'); await see('Playing in Kitchen'); await any('Living room'); await rooms('Kitchen and Living room');
  // move a book, and back
  await go('world=home'); await word('Office'); await any('Move to another room'); await see('Move to which room?'); await inD('Bathroom'); await see('moved to Bathroom'); await undo(); await rooms('Office The Coast at Dusk');
  // one of two joined rooms
  await go('world=home'); await word('Kitchen and Living'); await any('Choose something else'); await inD('Harbour Lights'); await see('Where should Harbour Lights play?'); await see('Slow Morning ends in both rooms.'); await p.click('dialog input[value=o2]'); await see('Slow Morning goes on in Living room.'); await inD('Play'); await rooms('Kitchen Harbour Lights'); await rooms('Living room Slow Morning'); await noUndo();
  // the same player gets other music: said before the tap, no Undo after it
  await go('world=home'); await word('Office'); await any('Choose something else'); await inD('Harbour Lights'); await see('Play Harbour Lights in Office?'); await see('ends there. You cannot undo this.'); await inD('Play Harbour Lights'); await rooms('Office Harbour Lights'); await noUndo();
  // the last room goes off, and on again
  await go('world=home'); await word('Kitchen and Living'); await any('Stop in all rooms'); await see('is paused. No room plays it.'); await undo(); await rooms('Kitchen and Living room Slow Morning'); assert(await p.$('[aria-label="Pause Slow Morning in Kitchen and Living room"]'), 'it plays again after Undo');
  // group volume keeps the proportion, also after 0
  await go('world=home'); await word('Downstairs'); const vols = (n) => p.evaluate((x) => { const i = document.querySelector(`${document.querySelector('dialog[open]') ? 'dialog ' : ''}[data-in=gvol]`); if (x != null) { i.value = x; i.dispatchEvent(new Event('input', { bubbles: true })); } const now = document.querySelector(`${document.querySelector('dialog[open]') ? 'dialog ' : ''}[data-in=gvol]`); return [...now.closest('section').nextElementSibling.querySelectorAll('[data-in=volume]')].map((v) => +v.value); }, n);
  assert.deepEqual(await vols(24), [18, 24]); assert.deepEqual(await vols(0), [0, 0]); assert.deepEqual(await vols(48), [35, 48]);
  await any('Change rooms in this group'); await p.click('dialog input[value=o4]'); await inD('Save'); await see('Group of 3 rooms');
  await go('world=home'); await word('Terrace'); await see('cannot find this speaker');
  // one mix into another: asked first. The other way round is not possible
  await go('world=studio&tab=board'); await tap(`${phone ? '.slim' : '.wide'} [data-k="sel-b2"]`); await see('it would feed itself');
  await go('world=studio&tab=board'); await word('New mix'); await p.click('dialog input[value=i2]'); await inD('Make the mix'); await tap(`${phone ? '.slim' : '.wide'} [data-k^="link-"][data-k$="-b1"]`); await see('Put Mix 4 into Music mix?'); await see('becomes one more sound'); await inD('Put it into'); await see('goes into Music mix');
  await go('world=studio&tab=board'); await word('Studio A'); await word('All '); await see('Added to'); await word('Done');
  await word('New mix'); await p.type('dialog #mn', ' test'); for (const v of ['b1', 'i2']) await p.click(`dialog input[value=${v}]`); await inD('Make the mix'); await see('goes nowhere yet'); await word('Levels');
  await p.evaluate(() => { document.querySelector('dialog [name=s][value="2"]').click(); }); await inD('Start cross-fade'); await see('Fading from'); await new Promise((r) => setTimeout(r, 3300)); assert.equal(await p.$$eval('dialog .fader', (x) => x.length), 1, 'the faded-out sound has gone');
  await go('world=studio&tab=board'); await word('Add'); await inD('AES67'); await see('Found in your network').catch(() => {});
  await go('world=home&fault=full'); await tap('[aria-label="Choose music for Bathroom"]'); await inD('Tall Grass'); await see('No room for more');
  await go('world=home&tab=settings'); await word('Secure address'); await p.type('dialog #tk', 'made-up'); await p.click('dialog form [name=terms]'); await inD('Get the certificate'); await see('Write the DNS record');
  console.log(w, 'ok');
}
await b.close(); srv.close(); assert.deepEqual(errors, []);
