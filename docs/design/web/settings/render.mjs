// node render.mjs <puppeteer-core folder> <output folder> [name pattern]: pictures of the Settings screens, with the checks for width and size of targets
import http from 'node:http'; import { readFile, mkdir } from 'node:fs/promises'; import { pathToFileURL } from 'node:url'; import path from 'node:path';
const [, , pp, out, only = '.'] = process.argv, here = path.join(import.meta.dirname, '..'), T = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2' };
const srv = http.createServer(async (q, r) => { try { const f = path.join(here, new URL(q.url, 'http://x').pathname.replace(/\/$/, '/index.html')); const b = await readFile(f); r.writeHead(200, { 'content-type': T[path.extname(f)] || 'text/plain' }).end(b); } catch { r.writeHead(404).end(); } }).listen(0, '127.0.0.1');
await new Promise((r) => srv.once('listening', r));
const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href), b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] });
const P = [390, 844], D = [1440, 900], N = [320, 640];
export const SHOTS = [
  ['01-home', 'home', P], ['01-home-desktop', 'home', D], ['01-home-dark', 'home', P, { q: 'theme=dark' }], ['01-home-restricted', 'home-restricted', P], ['01-home-missing', 'home-missing', P], ['01-notices', 'notices', P],
  ['02-devices', 'devices', P], ['02-devices-desktop', 'devices', D], ['02-devices-one', 'devices-one', P], ['02-devices-unsaved', 'devices-unsaved', P], ['02-remove', 'devices', P, { ask: 'remove' }], ['02-remove-added', 'devices', P, { ask: 'removeadds' }], ['02-remove-last', 'devices', P, { ask: 'removelast' }],
  ['03-found-none', 'found-none', P], ['03-found', 'found', P], ['03-found-320', 'found', N], ['03-found-noright', 'found-noright', P], ['03-phone', 'phone', P], ['03-phone-code', 'phone-code', P], ['03-phone-code-desktop-dark', 'phone-code', D, { q: 'theme=dark' }], ['03-phone-code-320', 'phone-code', N], ['03-phone-code-200pct', 'phone-code', P, { big: 2 }], ['03-phone-used', 'phone-used', P], ['03-phone-ended', 'phone-ended', P], ['03-phone-waiting', 'phone-waiting', P], ['03-phone-noaddress', 'phone-noaddress', P],
  ['04-ha', 'ha', P], ['04-ha-code', 'ha-code', P], ['04-browser', 'browser', P], ['04-unpaired', 'unpaired', P], ['04-ready', 'ready', P], ['04-address', 'address', P], ['04-address-name', 'address-name', P],
  ['05-networks', 'networks', P], ['05-net-add', 'net-add', P], ['05-net-never', 'net-never', P], ['05-net-remove', 'networks', P, { ask: 'net-remove' }], ['05-addr', 'addr', P], ['05-addr-refused', 'addr-refused', P], ['05-addr-paste', 'addr-paste', P], ['05-addr-bad', 'addr-bad', P], ['05-addr-never', 'addr-never', P], ['05-addr-remove', 'addr', P, { ask: 'addr-remove' }],
  ['06-secure', 'secure', P], ['06-secure-bad', 'secure-bad', P], ['06-secure-work', 'secure-work', P, { q: 'theme=dark' }], ['06-secure-wait', 'secure-wait', P], ['06-secure-ready', 'secure-ready', P], ['06-secure-renew', 'secure-renew', P], ['06-secure-conflict', 'secure-conflict', P], ['06-secure-noaddress', 'secure-noaddress', P], ['06-ends', 'secure-ready', P, { ask: 'ends' }], ['06-secure-off', 'secure-off', P], ['06-secure-left', 'secure-left', P],
  ['07-move', 'move', P], ['07-arrive', 'arrive', P], ['07-moved', 'moved', P], ['07-oldtab', 'oldtab', P], ['07-fifth', 'fifth', P], ['07-ended', 'ended', P],
  ['08-visible', 'visible', P], ['08-visible-off', 'visible-off', P], ['08-hide', 'visible', P, { ask: 'hide' }], ['08-show-private', 'visible', P, { ask: 'show-private' }], ['08-newkey', 'home', P, { ask: 'newkey' }],
  ['09-guide', '', P, { url: 'settings/guide.html' }], ['09-guide-desktop', '', D, { url: 'settings/guide.html' }], ['10-home-200pct', 'home', P, { big: 2 }], ['10-devices-320', 'devices', N], ['10-devices-rtl', 'devices', P, { q: 'dir=rtl' }],
];
await mkdir(out, { recursive: true }); let bad = 0;
for (const [name, s, [w, h], o = {}] of SHOTS) {
  if (!name.match(only)) continue;
  const p = await b.newPage(), scale = w > 1000 ? 1 : 2; p.on('pageerror', (e) => { bad++; console.log(name, 'ERROR', e.message); }); p.on('response', (r) => { if (r.status() > 399) console.log(name, r.status(), r.url()); });
  await p.setViewport({ width: w, height: h, deviceScaleFactor: scale });
  if (o.big) await p.evaluateOnNewDocument((x) => new MutationObserver((_, m) => { if (document.documentElement) { document.documentElement.style.fontSize = `${x * 100}%`; m.disconnect(); } }).observe(document, { childList: true }), o.big);
  await p.goto(`http://127.0.0.1:${srv.address().port}/${o.url || `settings/?still&s=${s}${o.ask ? `&q=${o.ask}` : ''}`}${o.q ? `&${o.q}` : ''}`, { waitUntil: 'networkidle0' });
  const m = await p.evaluate(() => { const root = document.querySelector('dialog[open]') || document, W = innerWidth, box = (e) => e.getBoundingClientRect(), t = (e) => (e.ariaLabel || e.textContent).trim().slice(0, 26);
    const qr = document.querySelector('.qr'), ad = document.querySelector('.qr-addr'); const tabs = document.querySelector('.tabs'), low = tabs && getComputedStyle(tabs).position === 'fixed' ? box(tabs).top : innerHeight;
    return { wide: Math.max(document.documentElement.scrollWidth, document.querySelector('dialog[open]')?.scrollWidth || 0) > W, small: [...root.querySelectorAll('button,summary')].filter((e) => { const r = box(e); return r.width && r.height < 43.5; }).map(t), cut: [...root.querySelectorAll('button,h1,h2,b,p,span')].filter((e) => { const r = box(e); return r.width && !e.closest('.sr') && (r.right > W + 1 || r.left < -1); }).map(t), qr: qr && { width: Math.round(box(qr).width), together: box(qr).bottom <= low && box(ad).bottom <= low && box(ad).top >= 0 } }; });
  if (m.wide || m.small.length || m.cut.length || m.qr) console.log(name, JSON.stringify(m));
  await p.screenshot({ path: path.join(out, `${name}.png`) });
  const [tall, full] = await p.evaluate(() => [document.querySelector('dialog[open]')?.scrollHeight || 0, document.documentElement.scrollHeight]);
  if (!tall && full > h * 1.05 && w < 1000) { await p.addStyleTag({ content: '@media (max-width:47.99rem){.tabs{position:static!important;flex-basis:100%}.top{flex-wrap:wrap}main{padding-block-end:2rem!important}}' }); await p.screenshot({ path: path.join(out, `${name}-full.png`), fullPage: true }); }
  await p.close();
}
await b.close(); srv.close(); console.log('done, page errors', bad);
