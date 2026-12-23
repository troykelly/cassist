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
const P = [390, 844], D = [1440, 900], N = [320, 640], TB = [820, 1180];
const shots = [
  ...['a', 'b', 'c'].flatMap((i) => [[`${i}-home-phone-light`, `idea=${i}&theme=light`, P], [`${i}-home-phone-dark`, `idea=${i}&theme=dark`, P], [`${i}-home-desktop-light`, `idea=${i}&theme=light`, D], [`${i}-home-desktop-dark`, `idea=${i}&theme=dark`, D], [`${i}-studio-phone-light`, `idea=${i}&world=studio&theme=light`, P], [`${i}-studio-desktop-dark`, `idea=${i}&world=studio&theme=dark`, D], [`${i}-empty-phone-light`, `idea=${i}&world=empty&theme=light`, P]]),
  ['a-room-phone-light', 'theme=light&open=room,o1', P], ['a-pick-phone-light', 'world=empty&theme=light&open=pick,o1', P], ['a-music-desktop-light', 'theme=light&tab=music', D], ['a-tablet-light', 'theme=light', TB],
  ['a-board-phone-dark', 'world=studio&theme=dark&tab=board&sel=i1', P], ['a-board-desktop-light', 'world=studio&theme=light&tab=board&sel=b1', D],
  ['mixer-phone-dark', 'world=studio&theme=dark&tab=board&open=mixer,b1', P], ['mixer-desktop-light', 'world=studio&theme=light&tab=board&open=mixer,b2', D], ['newmix-phone-light', 'world=studio&theme=light&tab=board&open=newmix', P],
  ['busy-phone-light', 'theme=light&open=busy,0,o1,p1', P], ['full-phone-dark', 'theme=dark&open=full', P], ['lost-phone-light', 'theme=light&fault=lost', P], ['add-phone-light', 'world=studio&theme=light&tab=board&open=add', P], ['aes67-phone-light', 'world=studio&theme=light&tab=board&open=add;kind,aes67,in', P],
  ['secure-form-phone-light', 'theme=light&tab=settings&open=secure,form', P], ['secure-working-phone-dark', 'theme=dark&tab=settings&open=secure,working', P], ['secure-ready-desktop-light', 'theme=light&tab=settings&open=secure,ready', D], ['secure-renew-phone-light', 'theme=light&tab=settings&open=secure,renew', P], ['secure-failed-phone-dark', 'theme=dark&tab=settings&open=secure,failed', P],
  ['first-phone-light', 'theme=light&open=first', P], ['pair-phone-light', 'theme=light&open=pair', P],
  ['a-320-light', 'theme=light', N], ['a-320-board-light', 'world=studio&theme=light&tab=board', N], ['a-200pct-phone-light', 'theme=light', P, 2], ['a-200pct-room-light', 'theme=light&open=room,o1', P, 2], ['a-200pct-board-light', 'world=studio&theme=light&tab=board', P, 2],
];
await mkdir(outDir, { recursive: true }); let bad = 0;
for (const [name, query, [w, h], big] of shots) {
  if (!name.includes(only)) continue;
  const p = await b.newPage(); p.on('pageerror', (e) => { bad++; console.log(name, 'ERROR', e.message); }); p.on('requestfailed', (r) => console.log(name, 'FAILED', r.url()));
  await p.setViewport({ width: w, height: h, deviceScaleFactor: w > 1000 ? 1 : 2 });
  await p.goto(`http://127.0.0.1:${srv.address().port}/?still=1&${query}`, { waitUntil: 'networkidle0' });
  if (big) await p.evaluate((s) => { document.documentElement.style.fontSize = `${s * 100}%`; dispatchEvent(new Event('resize')); }, big);
  const m = await p.evaluate(() => {
    const root = document.querySelector('dialog[open]') || document, W = innerWidth;
    const wide = Math.max(document.documentElement.scrollWidth, document.querySelector('dialog[open]')?.scrollWidth || 0) > W;
    const small = [...root.querySelectorAll('button,select,summary')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.height < 43.5 || r.width < 43.5); }).map((e) => e.textContent.trim().slice(0, 20));
    const cut = [...root.querySelectorAll('button,h1,h2,b')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.right > W + 1 || r.left < -1); }).map((e) => e.textContent.trim().slice(0, 20));
    return { wide, small, cut };
  });
  if (m.wide || m.small.length || m.cut.length) console.log(name, JSON.stringify(m));
  await p.screenshot({ path: path.join(outDir, `${name}.png`) });
  const full = await p.evaluate(() => (document.querySelector('dialog[open]') ? 0 : document.documentElement.scrollHeight)); if (full > h * 1.05 && w < 1000) await p.screenshot({ path: path.join(outDir, `${name}-full.png`), fullPage: true });
  await p.close();
}
await b.close(); srv.close(); console.log('done, page errors:', bad);
