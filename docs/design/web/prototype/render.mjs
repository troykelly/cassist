// node render.mjs <puppeteer-core folder> <output folder> [name filter]
import http from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import path from 'node:path';
const [, , pp, outDir, only = '.'] = process.argv, here = import.meta.dirname;
const T = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2' };
const srv = http.createServer(async (q, r) => { const f = path.join(here, path.normalize(new URL(q.url, 'http://x').pathname).replace(/\/$/, '/index.html')); try { const b = await readFile(f); r.writeHead(200, { 'content-type': T[path.extname(f)] || 'text/plain' }).end(b); } catch { r.writeHead(404).end(); } }).listen(0, '127.0.0.1');
await new Promise((r) => srv.once('listening', r));
const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href);
const b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] });
const P = [390, 844], D = [1440, 900], N = [320, 640], TB = [820, 1180], L = [844, 390], ST = 'world=studio&tab=board', X = 'world=crowded&tab=board';
const both = (n, q, z) => ['light', 'dark'].map((t) => [`${n}-${t}`, `theme=${t}&${q}`, z]);
// name, address options, size, more: big = text size, end = scrolled to the end, grey = without colour, keys = Tab presses, tap = a real tap first
const shots = [
  ...both('01-rooms-phone', '', P), ...both('01-rooms-desktop', '', D), ['01-rooms-tablet-light', 'theme=light', TB], ['01-rooms-landscape-dark', 'theme=dark', L], ['01-rooms-names-phone-light', 'world=names&theme=light', P], ['01-two-sounds-phone-light', 'world=two&theme=light', P], ['01-two-sounds-desktop-light', 'world=two&theme=light&show=o5', D],
  ['02-nothing-plays-phone-light', 'world=empty&theme=light', P], ['02-nothing-plays-desktop-light', 'world=empty&theme=light', D], ['02-no-speakers-phone-light', 'world=none&theme=light', P],
  ['03-choose-phone-light', 'theme=light&open=pick,o5', P], ['03-join-or-move-phone-light', 'theme=light&open=pick,o5;join,p2,o5', P],
  ...both('04-playing-phone', 'open=show,p1', P), ['04-playing-landscape-light', 'theme=light&open=show,p1', L], ['04-playing-names-phone-light', 'world=names&theme=light&open=show,p1', P], ['04-book-paused-phone-light', 'theme=light&open=show,p2', P], ['04-two-sounds-inside-phone-light', 'world=two&theme=light&open=show,o5', P], ['04-no-room-phone-light', 'theme=light', P, { act: { do: 'unroute', from: 'p2', to: 'o4' } }],
  ['05-joining-phone-light', 'theme=light&fault=joining&open=show,p1', P], ['05-joining-desktop-dark', 'theme=dark&fault=joining', D], ['05-still-silent-phone-light', 'theme=light&fault=late&open=show,p1', P], ['05-adding-phone-light', 'theme=light&fault=pending&open=show,p1', P],
  ['06-group-phone-light', 'theme=light&open=show,g1', P], ['06-group-desktop-light', 'theme=light&show=g1', D], ['06-group-silent-phone-light', 'world=two&theme=light&open=show,g1', P, { act: { do: 'remove', id: 'p1' } }], ['06-group-change-phone-light', 'theme=light&open=show,g1;members,g1', P, { tap: 'dialog input[value=o4]' }], ['06-group-delete-phone-light', 'theme=light&open=show,g1;delgroup,g1', P],
  ['07-speaker-gone-phone-light', 'theme=light&open=show,o6', P], ['07-speaker-in-use-phone-light', 'theme=light&open=show,o3', P], ['07-gone-while-others-play-phone-light', 'theme=light&fault=gone&open=show,p1', P], ['07-only-speaker-gone-phone-light', 'theme=light&fault=waiting', P], ['07-live-waiting-phone-light', 'world=studio&theme=light&open=show,i4', P], ['07-speaker-help-phone-light', 'world=none&theme=light&open=help', P],
  ['08-one-room-phone-light', 'theme=light&open=show,p2;pick,p2;where,m6,p2', P], ['08-joined-rooms-phone-light', 'theme=light&open=show,p1;pick,p1;where,m6,p1', P], ['08-one-of-two-rooms-phone-light', 'theme=light&open=show,p1;pick,p1;where,m6,p1', P, { tap: 'dialog input[value=o2]' }], ['08-no-room-chosen-phone-light', 'theme=light&tab=music&open=where,m6', P], ['08-both-together-home-phone-light', 'theme=light&open=busy,Turntable,o4,p2', P], ['08-both-together-connections-desktop-light', `theme=light&${ST}&sel=i2&open=busy,Studio B,o1,b2`, D],
  ['08-move-phone-light', 'theme=light&open=show,p2;move,p2', P], ['08-move-into-playing-phone-light', 'theme=light&open=show,p2;move,p2;moveask,p2,o1', P], ['08-stop-phone-light', 'theme=light&open=show,p1;stopask,p1', P], ['08-undo-in-sheet-phone-light', 'theme=light&open=show,p1', P, { tap: 'dialog [data-k="link-p1-o2"]' }],
  ['09-no-connection-phone-light', 'theme=light&fault=lost', P], ['09-no-connection-desktop-dark', 'theme=dark&fault=lost', D], ['09-lost-while-adding-phone-light', 'theme=light&fault=lostact', P], ['09-not-sure-phone-dark', 'theme=dark&fault=unsure', P], ['09-restart-phone-light', 'theme=light&fault=restart', P], ['09-full-phone-light', 'theme=light&open=full', P], ['09-only-look-phone-light', 'theme=light&fault=look', P],
  ...both('10-board-desktop', ST, D), ...both('10-board-phone', ST, P), ['10-board-places-phone-light', `theme=light&${ST}&side=places`, P], ['10-chosen-desktop-light', `theme=light&${ST}&sel=b1`, D], ['10-chosen-desktop-dark', `theme=dark&${ST}&sel=b2`, D], ['10-chosen-phone-light', `theme=light&${ST}&sel=i1`, P], ['10-chosen-mix-phone-light', `theme=light&${ST}&sel=b3`, P], ['10-chosen-tablet-light', `theme=light&${ST}&sel=b1`, TB], ['10-chosen-end-desktop-light', `theme=light&${ST}&sel=i1`, D, { end: 1 }],
  ['10-silent-place-desktop-light', `theme=light&${ST}&sel=o12`, D], ['10-silent-place-phone-light', `theme=light&${ST}&open=place,o12`, P], ['10-undo-in-bar-desktop-light', `theme=light&${ST}&sel=i1`, D, { tap: '[data-k="linkfree-i1"]' }], ['10-undo-phone-light', `theme=light&${ST}&sel=i1`, P, { tap: '[data-k="linkfree-i1"]' }], ['10-mix-into-mix-phone-light', `theme=light&${ST}&sel=b3&open=into,b3,b2`, P],
  ['11-many-desktop-light', `theme=light&${X}`, D, { full: 1 }], ['11-many-chosen-desktop-light', `theme=light&${X}&sel=b2`, D, { full: 1 }], ['11-many-only-this-desktop-dark', `theme=dark&${X}&sel=i8&only`, D], ['11-many-chosen-grey-desktop', `theme=light&${X}&sel=b5`, D, { full: 1, grey: 1 }], ['11-many-problems-desktop-light', `theme=light&${X}&filter=problem`, D], ['11-many-silent-phone-light', `theme=light&${X}&side=places&filter=silent`, P], ['11-many-find-phone-light', `theme=light&${X}&bfind=hall`, P],
  ['12-rooms-studio-desktop-dark', 'world=studio&theme=dark', D], ['12-rooms-studio-desktop-light', 'world=studio&theme=light', D], ['12-rooms-studio-phone-light', 'world=studio&theme=light', P],
  ['13-levels-desktop-light', `theme=light&${ST}&open=mixer,b2`, D], ['13-levels-phone-dark', `theme=dark&${ST}&open=mixer,b1`, P], ['13-fading-phone-light', `theme=light&${ST}&open=mixer,b1&fade`, P, { end: 1 }], ['13-new-mix-phone-light', `theme=light&${ST}&open=newmix`, P],
  ['14-remove-sound-phone-light', `theme=light&${ST}&open=remove,i3`, P], ['14-remove-mix-desktop-light', `theme=light&${ST}&sel=b2&open=remove,b2`, D],
  ['15-add-phone-light', `theme=light&${ST}&open=addany;add`, P], ['15-aes67-phone-light', `theme=light&${ST}&open=add;kind,aes67,in`, P], ['15-add-speaker-phone-light', 'theme=light&open=addout', P], ['16-music-desktop-light', 'theme=light&tab=music', D],
  ['20-first-visit-phone-light', 'theme=light&open=first', P], ['21-pair-phone-light', 'theme=light&open=pair', P], ['21-pair-wrong-code-phone-light', 'theme=light&open=pair&badcode', P],
  ['30-320px-rooms', 'theme=light', N], ['30-320px-playing', 'theme=light&open=show,p1', N], ['30-320px-board', `theme=light&${ST}`, N], ['30-320px-chosen', `theme=light&${ST}&sel=b1`, N],
  ['31-200pct-rooms', 'theme=light', P, { big: 2 }], ['31-200pct-playing-dark', 'theme=dark&open=show,p1', P, { big: 2 }], ['31-200pct-joined-rooms', 'theme=light&open=where,m6,p1', P, { big: 2 }], ['31-200pct-board', `theme=light&${ST}`, P, { big: 2 }], ['31-200pct-chosen', `theme=light&${ST}&sel=b1`, P, { big: 2 }],
  ['32-rtl-rooms-phone', 'theme=light&dir=rtl', P], ['32-rtl-playing-phone', 'theme=light&dir=rtl&open=show,p1', P], ['32-rtl-board-desktop', `theme=light&dir=rtl&${ST}&sel=b1`, D],
  ['33-focus-rooms-desktop-light', 'theme=light', D, { keys: 9 }], ['33-focus-switch-desktop-dark', 'theme=dark', D, { focus: '[role=switch]' }], ['33-focus-slider-desktop-light', 'theme=light', D, { focus: '[data-in=volume]' }], ['33-focus-board-desktop-light', `theme=light&${ST}&sel=i1`, D, { focus: '.ready:not(:disabled)' }], ['33-focus-checkbox-phone-light', 'theme=light&open=where,m6,p1', P, { focus: 'dialog [type=checkbox]' }], ['33-focus-undo-phone-dark', 'theme=dark&open=show,p1&msg=Slow Morning stopped in Living room.&undo', P, { focus: '[data-act=undo]' }],
];
await mkdir(outDir, { recursive: true }); let bad = 0;
for (const [name, query, [w, h], o = {}] of shots) {
  if (!name.match(only)) continue;
  const p = await b.newPage(), scale = w > 1000 ? 1 : 2; p.on('pageerror', (e) => { bad++; console.log(name, 'ERROR', e.message); }); p.on('requestfailed', (r) => console.log(name, 'FAILED', r.url()));
  await p.setViewport({ width: w, height: h, deviceScaleFactor: scale });
  if (o.big) await p.evaluateOnNewDocument((s) => addEventListener('DOMContentLoaded', () => { document.documentElement.style.fontSize = `${s * 100}%`; }), o.big);
  await p.goto(`http://127.0.0.1:${srv.address().port}/?still=1&${encodeURI(query)}`, { waitUntil: 'networkidle0' });
  if (o.act) await p.evaluate(async (c) => { const m = await import('./app.js'); m.E.apply([c]); }, o.act);
  if (o.tap) await (await p.waitForSelector(o.tap, { visible: true })).click();
  if (o.grey) await p.addStyleTag({ content: 'html{filter:grayscale(1)}' });
  for (let k = 0; k < (o.keys || 0); k++) await p.keyboard.press('Tab');
  if (o.focus) { await p.keyboard.press('Tab'); await p.focus(o.focus); }
  if (o.end) await p.evaluate(() => { scrollTo(0, 99999); const d = document.querySelector('dialog[open]'); if (d) d.scrollTop = 99999; });
  await new Promise((r) => setTimeout(r, 120));
  const m = await p.evaluate(() => {
    const root = document.querySelector('dialog[open]') || document, W = innerWidth, wide = Math.max(document.documentElement.scrollWidth, document.querySelector('dialog[open]')?.scrollWidth || 0) > W;
    const text = (e) => (e.ariaLabel || e.textContent).trim().slice(0, 24), box = (e) => e.getBoundingClientRect();
    return { wide, small: [...root.querySelectorAll('button,select,summary')].filter((e) => { const r = box(e); return r.width && (r.height < 43.5 || r.width < 43.5); }).map(text), cut: [...root.querySelectorAll('button,h1,h2,b,p')].filter((e) => { const r = box(e); return r.width && !e.closest('.sr') && (r.right > W + 1 || r.left < -1); }).map(text) };
  });
  if (m.wide || m.small.length || m.cut.length) console.log(name, JSON.stringify(m));
  await p.screenshot({ path: path.join(outDir, `${name}.png`) });
  const [tall, full] = await p.evaluate(() => [document.querySelector('dialog[open]')?.scrollHeight || 0, document.documentElement.scrollHeight]);
  if (tall > h && w < 1000 && !o.end && h > 500) { await p.setViewport({ width: w, height: Math.min(4000, tall + 60), deviceScaleFactor: scale }); await p.addStyleTag({ content: 'dialog{max-block-size:none!important}' }); await p.screenshot({ path: path.join(outDir, `${name}-full.png`) }); }
  else if (!tall && !o.end && full > h * 1.05 && (w < 1000 || o.full) && h > 500) { await p.addStyleTag({ content: '@media (max-width:47.99rem){.tabs{position:static!important;flex-basis:100%}.top{flex-wrap:wrap}main{padding-block-end:2rem!important}}body>#msg,.dock{position:static!important}' }); await p.evaluate(() => dispatchEvent(new Event('resize'))); await p.screenshot({ path: path.join(outDir, `${name}-full.png`), fullPage: true }); }
  await p.close();
}
await b.close(); srv.close(); console.log('done, page errors:', bad);
