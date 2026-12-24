// node render.mjs <puppeteer-core folder> <output folder> [name filter]
import http from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import path from 'node:path';
const [, , pp, outDir, only = ''] = process.argv, here = import.meta.dirname;
const T = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2' };
const srv = http.createServer(async (q, r) => { const f = path.join(here, path.normalize(new URL(q.url, 'http://x').pathname).replace(/\/$/, '/index.html')); try { const b = await readFile(f); r.writeHead(200, { 'content-type': T[path.extname(f)] || 'text/plain' }).end(b); } catch { r.writeHead(404).end(); } }).listen(0, '127.0.0.1');
await new Promise((r) => srv.once('listening', r));
const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href);
const b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] });
const P = [390, 844], D = [1440, 900], N = [320, 640], TB = [820, 1180], L = [844, 390];
const shots = [
  ...[['phone', P], ['desktop', D]].flatMap(([n, z]) => ['light', 'dark'].flatMap((t) => [[`01-rooms-${n}-${t}`, `theme=${t}`, z], [`10-board-${n}-${t}`, `world=studio&tab=board&theme=${t}`, z]])),
  ['02-nothing-plays-phone-light', 'world=empty&theme=light', P], ['02-nothing-plays-desktop-light', 'world=empty&theme=light', D], ['02-no-speakers-phone-light', 'world=none&theme=light', P], ['01-rooms-tablet-light', 'theme=light', TB], ['01-rooms-landscape-dark', 'theme=dark', L], ['01-rooms-names-phone-light', 'world=names&theme=light', P],
  ['03-choose-phone-light', 'theme=light&open=pick,o5', P], ['03-join-or-move-phone-light', 'theme=light&open=pick,o5;join,p2,o5', P], ['04-playing-phone-light', 'theme=light&open=show,p1', P], ['04-playing-phone-dark', 'theme=dark&open=show,p1', P], ['04-playing-landscape-light', 'theme=light&open=show,p1', L], ['04-playing-names-phone-light', 'world=names&theme=light&open=show,p1', P], ['04-book-paused-phone-light', 'theme=light&open=show,p2', P], ['04-move-phone-light', 'theme=light&open=show,p2;move,p2', P],
  ['05-joining-phone-light', 'theme=light&fault=joining&open=show,p1', P], ['05-joining-desktop-dark', 'theme=dark&fault=joining', D], ['05-still-silent-phone-light', 'theme=light&fault=late&open=show,p1', P],
  ['06-group-phone-light', 'theme=light&open=show,g1', P], ['06-group-members-phone-light', 'theme=light&open=show,g1;members,g1', P], ['06-group-desktop-light', 'theme=light&show=g1', D],
  ['07-speaker-gone-phone-light', 'theme=light&open=show,o6', P], ['07-speaker-in-use-phone-light', 'theme=light&open=show,o3', P], ['07-live-waiting-phone-light', 'world=studio&theme=light&open=show,i4', P], ['07-speaker-help-phone-light', 'world=none&theme=light&open=help', P],
  ['08-one-room-phone-light', 'theme=light&open=show,p2;pick,p2;where,m6,o4', P], ['08-joined-rooms-phone-light', 'theme=light&open=show,p1;pick,p1;where,m6,p1', P], ['08-from-music-phone-light', 'theme=light&tab=music&open=where,m6', P], ['08-mix-or-replace-phone-dark', 'theme=dark&open=busy,Turntable,o4,p2', P],
  ['09-no-connection-phone-light', 'theme=light&fault=lost', P], ['09-no-connection-desktop-dark', 'theme=dark&fault=lost', D], ['09-not-sure-phone-dark', 'theme=dark&fault=unsure', P], ['09-full-phone-light', 'theme=light&open=full', P], ['09-only-look-phone-light', 'theme=light&fault=look', P],
  ['10-board-end-phone-light', 'world=studio&theme=light&tab=board&sel=i1', P, 1, 'end'], ['10-board-end-desktop-dark', 'world=studio&theme=dark&tab=board&sel=b1', D, 1, 'end'], ['10-mix-into-mix-phone-light', 'world=studio&theme=light&tab=board&sel=b3&open=into,b3,b2', P], ['10-mix-into-mix-desktop-light', 'world=studio&theme=light&tab=board&sel=b3&open=into,b3,b2', D],
  ['10-board-chosen-phone-light', 'world=studio&theme=light&tab=board&sel=i1', P], ['10-board-chosen-desktop-light', 'world=studio&theme=light&tab=board&sel=b1', D], ['10-board-mix-chosen-phone-light', 'world=studio&theme=light&tab=board&sel=b3', P], ['11-rooms-studio-desktop-dark', 'world=studio&theme=dark', D], ['11-rooms-studio-phone-light', 'world=studio&theme=light', P],
  ['12-levels-fade-phone-dark', 'world=studio&theme=dark&tab=board&open=mixer,b1', P], ['12-levels-fade-desktop-light', 'world=studio&theme=light&tab=board&open=mixer,b2', D], ['12-new-mix-phone-light', 'world=studio&theme=light&tab=board&open=newmix', P],
  ['13-add-phone-light', 'world=studio&theme=light&tab=board&open=add', P], ['13-aes67-phone-light', 'world=studio&theme=light&tab=board&open=add;kind,aes67,in', P], ['14-music-desktop-light', 'theme=light&tab=music', D],
  ['20-first-visit-phone-light', 'theme=light&open=first', P], ['21-pair-phone-light', 'theme=light&open=pair', P],
  ...[['form', 'light', P], ['working', 'dark', P], ['ready', 'light', D], ['renew', 'light', P], ['failed', 'dark', P]].map(([k, t, z]) => [`22-secure-${k}-${z === P ? 'phone' : 'desktop'}-${t}`, `theme=${t}&tab=settings&open=secure,${k}`, z]),
  ['30-320px-rooms', 'theme=light', N], ['30-320px-playing', 'theme=light&open=show,p1', N], ['30-320px-board', 'world=studio&theme=light&tab=board', N], ['31-200pct-rooms', 'theme=light', P, 2], ['31-200pct-playing', 'theme=light&open=show,p1', P, 2], ['31-200pct-playing-dark', 'theme=dark&open=show,p1', P, 2], ['31-200pct-joined-rooms', 'theme=light&open=where,m6,p1', P, 2], ['31-200pct-board', 'world=studio&theme=light&tab=board', P, 2],
];
await mkdir(outDir, { recursive: true }); let bad = 0;
for (const [name, query, [w, h], big, end] of shots) {
  if (!name.includes(only)) continue;
  const p = await b.newPage(); p.on('pageerror', (e) => { bad++; console.log(name, 'ERROR', e.message); }); p.on('requestfailed', (r) => console.log(name, 'FAILED', r.url()));
  await p.setViewport({ width: w, height: h, deviceScaleFactor: w > 1000 ? 1 : 2 });
  await p.goto(`http://127.0.0.1:${srv.address().port}/?still=1&${query}`, { waitUntil: 'networkidle0' });
  if (big) await p.evaluate((s) => { document.documentElement.style.fontSize = `${s * 100}%`; dispatchEvent(new Event('resize')); }, big);
  if (end) { await p.evaluate(() => scrollTo(0, 99999)); await new Promise((r) => setTimeout(r, 200)); }
  const m = await p.evaluate(() => {
    const root = document.querySelector('dialog[open]') || document, W = innerWidth;
    const wide = Math.max(document.documentElement.scrollWidth, document.querySelector('dialog[open]')?.scrollWidth || 0) > W;
    const small = [...root.querySelectorAll('button,select,summary')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.height < 43.5 || r.width < 43.5); }).map((e) => e.textContent.trim().slice(0, 20));
    const cut = [...root.querySelectorAll('button,h1,h2,b')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.right > W + 1 || r.left < -1); }).map((e) => e.textContent.trim().slice(0, 20));
    return { wide, small, cut };
  });
  if (m.wide || m.small.length || m.cut.length) console.log(name, JSON.stringify(m));
  await p.screenshot({ path: path.join(outDir, `${name}.png`) });
  const full = await p.evaluate(() => (document.querySelector('dialog[open]') ? 0 : document.documentElement.scrollHeight)), tall = await p.evaluate(() => document.querySelector('dialog[open]')?.scrollHeight || 0);
  if (tall > h && w < 1000) { await p.setViewport({ width: w, height: Math.min(4000, tall + 60), deviceScaleFactor: 2 }); await p.addStyleTag({ content: 'dialog{max-block-size:none!important}' }); await p.screenshot({ path: path.join(outDir, `${name}-full.png`) }); }
  if (!end && full > h * 1.05 && w < 1000) await p.addStyleTag({ content: '.tabs{position:static!important}.top{flex-wrap:wrap}.tabs{flex-basis:100%}main{padding-block-end:2rem!important}' });
  if (!end && full > h * 1.05 && w < 1000) await p.screenshot({ path: path.join(outDir, `${name}-full.png`), fullPage: true });
  await p.close();
}
await b.close(); srv.close(); console.log('done, page errors:', bad);
