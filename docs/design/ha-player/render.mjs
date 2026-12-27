#!/usr/bin/env node
// Writes the HTML and PNG boards and the strings table in README.md, then checks every board.
// Needs a local Chromium only: CHROMIUM=/usr/bin/chromium node render.mjs
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { boards } from './boards.mjs';
const here = new URL('.', import.meta.url), at = n => new URL(n, here);

const strings = JSON.parse(readFileSync(at('strings.json')));
const notes = JSON.parse(readFileSync(at('string-notes.json')));
const rows = [], walk = (o, p) => { for (const [k, v] of Object.entries(o)) typeof v === 'string' ? rows.push([[...p, k].join('.'), v]) : walk(v, [...p, k]); };
walk(strings, []);
const cell = s => s.replace(/\|/g, '\\|').replace(/\n/g, '<br>');
const noteFor = k => Object.entries(notes).filter(([p]) => k === p || (p.endsWith('*') && k.startsWith(p.slice(0, -1)))).map(e => e[1]).join(' ');
if (existsSync(at('README.md'))) {
  const table = ['| Key | English text | Note |', '| --- | --- | --- |', ...rows.map(([k, v]) => `| \`${k}\` | ${/^\[%key/.test(v) ? `Same as \`${v.replace(/^\[%key:(component::cassist::)?|%\]$/g, '').replaceAll('::', '.')}\`` : cell(v)} | ${cell(noteFor(k))} |`)].join('\n');
  const doc = readFileSync(at('README.md'), 'utf8');
  writeFileSync(at('README.md'), doc.replace(/<!-- strings -->[\s\S]*<!-- \/strings -->/, () => `<!-- strings -->\n${table}\n<!-- /strings -->`));
}

if (process.argv.includes('--table')) process.exit(0); // only the table in README.md
const dir = mkdtempSync(join(tmpdir(), 'ha-boards-'));
const chrome = spawn(process.env.CHROMIUM || '/usr/bin/chromium', ['--headless=new', '--no-sandbox', '--disable-gpu', '--hide-scrollbars', '--force-color-profile=srgb', '--remote-debugging-port=0', `--user-data-dir=${dir}`, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
const ws = await new Promise((ok, no) => { let b = ''; chrome.stderr.on('data', d => { b += d; const m = b.match(/ws:\/\/\S+/); if (m) ok(m[0]); }); chrome.on('exit', () => no(new Error('Chromium did not start'))); });
const port = new URL(ws).port;
const target = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find(x => x.type === 'page');
const sock = new WebSocket(target.webSocketDebuggerUrl); await new Promise(r => sock.onopen = r);
let id = 0; const wait = new Map(), ev = new Map();
sock.onmessage = m => { const d = JSON.parse(m.data); if (d.id) { wait.get(d.id)(d.result ?? d); wait.delete(d.id); } else ev.get(d.method)?.(d.params); };
const cdp = (method, params = {}) => new Promise(r => { wait.set(++id, r); sock.send(JSON.stringify({ id, method, params })); });
await cdp('Page.enable'); await cdp('Network.enable');
const outside = []; ev.set('Network.requestWillBeSent', p => { if (!p.request.url.startsWith('file:') && !p.request.url.startsWith('data:')) outside.push(p.request.url); });

function check() {
  const out = [], lum = c => { const [r, g, b] = c.map(v => (v /= 255) <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4); return .2126 * r + .7152 * g + .0722 * b; };
  const rgb = s => { const m = s.match(/[\d.]+/g).map(Number); return { c: m.slice(0, 3), a: m[3] ?? 1 }; };
  const bg = e => { for (; e; e = e.parentElement) { const b = rgb(getComputedStyle(e).backgroundColor); if (b.a === 1) return b.c; } return [255, 255, 255]; };
  let low = 99; const host = {};
  for (const e of document.querySelectorAll('body *')) {
    const s = getComputedStyle(e), r = e.getBoundingClientRect(), own = [...e.childNodes].some(n => n.nodeType === 3 && n.data.trim());
    if (own || e.matches('svg')) {
      const a = lum(rgb(s.color).c), b = lum(bg(e)), k = (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
      if (e.closest('.mc,.bt,.wn,.te,.al .i,.sp,.rp .lg')) { host[`${own ? 'text' : 'icon'} ${s.color} on rgb(${bg(e).join(', ')})`] = +k.toFixed(2); continue; } // Home Assistant's own colour pairs: reported, not judged
      if (own) low = Math.min(low, k); if (k < (own ? 4.5 : 3)) out.push(`contrast ${k.toFixed(2)}: ${(e.textContent || e.parentElement.ariaLabel || 'icon').trim().slice(0, 50)}`);
    }
    if (e.matches('svg') && !(e.querySelector('path').getBBox().height > 0)) out.push(`empty icon in ${e.parentElement.className}`);
    if (e.matches('code') && !e.closest('.big2') && e.getClientRects().length > 1) out.push(`broken command: ${e.textContent}`);
    if (e.closest('svg')) continue;
    if (e.scrollWidth > e.clientWidth + 1 && e.clientWidth && s.display !== 'inline' && !e.matches('.ti,.tt,.fd .v') && !e.querySelector('.ti,.tt,.fd .v')) out.push(`overflow: ${e.className || e.tagName} ${e.textContent.trim().slice(0, 40)}`);
    const box = e.closest('.s'); if (box && box !== e) { const q = box.getBoundingClientRect(); if (r.width && (r.right > q.right + 1 || r.left < q.left - 1 || r.bottom > q.bottom + 1)) out.push(`outside panel: ${e.className || e.tagName}`); }
    if (e.matches('button.ib,button.it') && !e.closest('.mc .ct') // Home Assistant sets the size of its card buttons
      && (r.width < 48 || r.height < 47.9)) out.push(`small target ${r.width}x${r.height}: ${e.ariaLabel || e.textContent}`);
  }
  return { out: [...new Set(out)], low: +low.toFixed(2), host, h: Math.ceil(document.documentElement.getBoundingClientRect().height) };
}
let bad = 0; const pairs = {};
for (const [name, html] of Object.entries(boards)) {
  writeFileSync(at(`${name}.html`), html);
  await cdp('Emulation.setDeviceMetricsOverride', { width: 1180, height: 900, deviceScaleFactor: 1, mobile: false });
  const loaded = new Promise(r => ev.set('Page.loadEventFired', r)); await cdp('Page.navigate', { url: at(`${name}.html`).href }); await loaded;
  const { result: { value: v } } = await cdp('Runtime.evaluate', { expression: `(${check})()`, returnByValue: true });
  await cdp('Emulation.setDeviceMetricsOverride', { width: 1180, height: v.h, deviceScaleFactor: 1, mobile: false });
  const { data } = await cdp('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: 1180, height: v.h, scale: 1 } });
  writeFileSync(at(`${name}.png`), Buffer.from(data, 'base64'));
  console.log(`${name}: 1180x${v.h}, lowest text contrast ${v.low}, ${v.out.length} problems`); v.out.forEach(x => console.log('  ' + x)); bad += v.out.length; Object.assign(pairs, v.host);
}
console.log('Home Assistant colour pairs:', pairs);
console.log(`${rows.length} strings, ${outside.length} requests outside the folder`);
sock.close(); chrome.kill(); await new Promise(r => chrome.on('exit', r)); rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
process.exit(bad || outside.length ? 1 : 0);
