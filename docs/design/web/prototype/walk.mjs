// node walk.mjs <puppeteer-core folder> [seconds of random taps]: does the main tasks as a person would.
// Every tap is a real one, at the middle of the button, and fails if something lies over it.
import http from 'node:http'; import { readFile } from 'node:fs/promises'; import { pathToFileURL } from 'node:url'; import path from 'node:path'; import assert from 'node:assert/strict';
const here = import.meta.dirname, T = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2' };
const srv = http.createServer(async (q, r) => { try { const f = path.join(here, new URL(q.url, 'http://x').pathname.replace(/\/$/, '/index.html')); const b = await readFile(f); r.writeHead(200, { 'content-type': T[path.extname(f)] }).end(b); } catch { r.writeHead(404).end(); } }).listen(0, '127.0.0.1');
await new Promise((r) => srv.once('listening', r));
const { default: puppeteer } = await import(pathToFileURL(path.join(process.argv[2], 'lib/puppeteer/puppeteer-core.js')).href);
const b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] }), errors = [], wait = (ms) => new Promise((r) => setTimeout(r, ms));
let p, w;
const go = async (q) => { await p?.close(); p = await b.newPage(); p.on('pageerror', (e) => errors.push(e.message)); await p.setViewport({ width: w, height: w < 900 ? 844 : 900 }); await p.goto(`http://127.0.0.1:${srv.address().port}/?bare&${q}`, { waitUntil: 'networkidle0' }); };
// Each room exactly once: in the cards of the first screen, and in the lists of one sound
const roomsOnce = () => p.evaluate(async () => {
  const { S } = await import('./app.js'), bad = [], count = (l, what) => { for (const o of S.outputs) { const n = l.filter((x) => x === o.id).length; if (n !== 1) bad.push(`${what}: ${o.name} is there ${n} times`); } };
  const cards = [...document.querySelectorAll('.places [data-rooms]')]; if (cards.length) count(cards.flatMap((e) => e.dataset.rooms.split(' ').filter(Boolean)), 'cards');
  for (const pl of document.querySelectorAll('.player')) if (pl.querySelector('#add')) { const n = [...pl.querySelectorAll('.box li b bdi, .more li b bdi')].map((e) => S.outputs.find((o) => o.name === e.textContent)?.id); count(n, 'rooms of a sound'); }
  return bad;
});
const tap = async (sel, what = sel) => {
  const scope = (await p.$('dialog[open]')) ? 'dialog[open] ' : '';
  if (scope && sel.startsWith('dialog ')) sel = sel.slice(7);
  let hit; for (let k = 0; k < 30 && !hit; k++) { for (const e of await p.$$(scope + sel)) if (await e.isVisible()) { hit = e; break; } if (!hit) await wait(100); }
  assert(hit, `${w}: nothing to tap: ${what}`);
  const [x, y, over] = await hit.evaluate((e) => { e.scrollIntoView({ block: 'center' }); const r = e.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2, t = document.elementFromPoint(x, y); return [x, y, e.contains(t) || (e.closest('label') && t?.closest('label') === e.closest('label')) ? '' : t ? `${t.tagName}.${t.className}` : 'outside']; });
  assert.equal(over, '', `${w}: something lies over ${what}`);
  await p.mouse.click(x, y); await wait(90);
};
const word = (t, inn = '') => tap(`${inn}::-p-xpath(.//button[not(@disabled)][contains(normalize-space(.), "${t}")])`, t);
const see = async (t) => { try { await p.waitForFunction((x) => document.body.innerText.replace(/\s+/g, ' ').includes(x), { timeout: 3000 }, t); } catch { throw new Error(`${w}: not seen: ${t}`); } };
const not = async (t) => assert(!(await p.evaluate(() => document.body.innerText)).includes(t), `${w}: must not be there: ${t}`);
const card = (t) => p.waitForFunction((x) => [...document.querySelectorAll('.places .live')].some((e) => e.innerText.replace(/\s+/g, ' ').includes(x)), { timeout: 3000 }, t).catch(() => { throw new Error(`${w}: no card: ${t}`); });
const undo = async () => { await tap('[data-act=undo]', 'Undo'); await see('Undone.'); }, noUndo = async () => assert.equal(await p.$('[data-act=undo]'), null, `${w}: no Undo after music was lost`);
const focus = async (what) => assert(await p.evaluate(() => document.activeElement && document.activeElement !== document.body), `${w}: the focus is lost after ${what}`);
const once = async (what) => assert.deepEqual(await roomsOnce(), [], `${w}: ${what}`);

for (w of [390, 1440]) {
  const phone = w < 900, show = (n) => tap(`.places [data-act=show][data-k="show-${n}"]`), inn = phone ? '' : '.pane ';
  // the checker itself: with one room taken out, it must notice
  await go('world=home'); await once('first screen'); await p.evaluate(() => document.querySelector('.places .still[data-rooms="o5"]').remove()); assert.equal((await roomsOnce()).length, 1, 'the check of rooms sees a missing room');
  for (const q of ['world=empty', 'world=home', 'world=two', 'world=studio', 'world=crowded', 'world=names', 'world=home&fault=joining', 'world=home&fault=late', 'world=home&fault=gone', 'world=home&fault=waiting', 'world=home&fault=restart', 'world=home&fault=lost', 'world=home&fault=look']) { await go(q); await once(q); }
  // music in the kitchen in two taps, then a second room, which joins first and plays later
  await go('world=empty'); await tap('[aria-label="Choose music for Kitchen"]'); await word('Slow Morning'); await see('Slow Morning now plays in Kitchen.'); await focus('choosing music'); await word('Living room', inn); await see('Slow Morning is joining in Living room.'); await once('second room'); await undo(); await once('undo');
  // move a book, and back; move it into a room that plays
  await go('world=home'); await show('p2'); await word('Move to another room', inn); await see('Moves at once.'); await word('Bathroom'); await see('It is still paused.'); await focus('moving'); await once('moved'); await undo(); await card('The Coast at Dusk Office');
  await word('Move to another room', inn); await word('Kitchen'); await see('Slow Morning stops in Kitchen and goes on in Living room.'); await word('Move to Kitchen'); await once('moved into a room that played'); await undo();
  // other music in one of two joined rooms; then in the only room: said before, no Undo after
  await go('world=home'); await show('p1'); await word('Choose something else', inn); await word('Harbour Lights'); await see('Slow Morning ends in both rooms.'); await tap('dialog input[value=o2]'); await see('goes on in Living room.'); await word('Play'); await card('Harbour Lights Kitchen'); await card('Slow Morning Living room'); await once('split'); await undo(); await card('Slow Morning Kitchen and Living room');
  await go('world=home'); await show('p2'); await word('Choose something else', inn); await word('Harbour Lights'); await see('The Coast at Dusk ends in Office, at 41 min. You cannot go back to this point in it.'); await word('Play Harbour Lights'); await see('Harbour Lights now plays in Office.'); await noUndo();
  // stop asks; the last room off only pauses, and the player stays there without a room
  await go('world=home'); await show('p1'); await word('Stop in all rooms', inn); await see('To go on later, use Pause.'); await word('Stop in all rooms'); await see('Slow Morning stopped in Kitchen and Living room.'); await noUndo(); await focus('stopping'); await once('stopped');
  await go('world=home'); await show('p2'); await tap(`${inn}[role=switch]`); await see('The Coast at Dusk is paused. No room plays it.'); if (phone) await tap('[aria-label="Close"]'); await tap('.hush, [data-act=hush]'); await see('No room'); await once('no room'); await word('Choose a room'); await word('Bathroom', inn); await see('Press Play to start.');
  // live sound into a busy room: both together, with Undo
  await go('world=home'); await show('p2'); if (phone) await tap('[aria-label="Close"]'); await tap('.tabs [data-k="tab-music"]'); await word('Turntable'); await word('Office'); await see('You hear both at the same time.'); await word('Play both together'); await see('Turntable and The Coast at Dusk play together in Office.'); await undo();
  // speakers that are not there: nothing claims that they play
  await go('world=home&tab=music'); await word('Turntable'); await word('Terrace'); await see('Terrace is not found. Turntable will play there when it is back.'); await not('now plays in Terrace'); await focus('a missing speaker');
  await go('world=home&fault=waiting'); await see('Press play when it is back.'); await go('world=home&fault=restart'); await see('Cassist restarted. Tap Try again to play Studio line here.'.replace('Studio line', 'Turntable')); await show('i1'); await word('Try again', inn); await see('Turntable now plays in Bathroom.');
  await go('world=crowded&tab=board&sel=b2'); assert.equal(await p.$eval('[data-to="o19"]', (e) => e.disabled), true, 'a speaker that another app uses cannot be waited for');
  await go('world=home&fault=restart'); await word('Play again'); await see('Slow Morning'); await focus('playing again');
  await go('world=studio&tab=board&open=place,o11'); await see('Not found for 5 min.');
  // groups: volume keeps the proportion, a room that comes in gets the music, delete asks
  await go('world=home'); await show('g1'); await see('In all rooms of this group'); const vols = (n) => p.evaluate((x) => { const q = `${document.querySelector('dialog[open]') ? 'dialog ' : ''}[data-in=gvol]`, i = document.querySelector(q); i.value = x; i.dispatchEvent(new Event('input', { bubbles: true })); return [...document.querySelector(q).closest('section').nextElementSibling.querySelectorAll('[data-in=volume]')].map((v) => +v.value); }, n);
  assert.deepEqual(await vols(24), [18, 24]); assert.deepEqual(await vols(0), [0, 0]); assert.deepEqual(await vols(48), [35, 48]);
  await word('Change rooms in this group', inn); await tap('dialog input[value=o4]'); await see('The Coast at Dusk ends in Office, at 41 min.'); await see('Slow Morning then plays in Office too.'); await word('Save'); await see('Group of 3 rooms'); await once('group changed'); await word('Delete this group', inn); await word('Delete the group'); await see('is deleted. What plays goes on.'); await focus('deleting a group');
  // the board: route, undo in the bar, a mix from a mix, fade and stop, remove
  await go('world=studio&tab=board'); await word('Studio A'); await word('Play on 3 free places'); await see('was sent to 3 places.'); assert.equal(await p.$eval('[data-k="link-i1-o9"] .word', (e) => e.textContent), 'Joining'); await focus('free places'); await undo();
  await go('world=studio&tab=board'); await word('Studio B'); assert.equal(await p.$eval('[data-k="link-i2-o11"] .word', (e) => e.textContent), 'Play when it is back'); await word('Loading dock'); await see('Loading dock is not found. Studio B will play there when it is back.'); await not('now plays in Loading dock');
  await go('world=studio&tab=board'); await word('New mix'); for (const v of ['b1', 'i2']) await tap(`dialog input[value=${v}]`); await word('Make the mix'); await see('is ready. Now tap where it should go.'); await see('goes nowhere yet'.replace('goes', phone ? 'Goes' : 'goes')); await tap('[data-k="link-n100-b2"]'); await see('becomes one more sound'); await word('Put it into'); await see('now goes into Main programme.');
  await word('Levels'); await tap('dialog [name=s][value="30"]'); await word('Start cross-fade'); await see('seconds left'); await focus('starting a fade'); await word('Stop fade'); await see('Both sounds stay as loud as they are now.'); assert.equal(await p.$$eval('dialog .fader', (x) => x.length), 2, 'both sounds stay after Stop fade');
  await go('world=studio&tab=board'); await word('Announcer'); await word('Remove'); await see('No place becomes silent.'); await see('It also leaves Main programme.'); await word('Remove'); await see('Announcer is removed.'); await focus('removing');
  await go('world=studio&tab=board'); if (phone) { await word('Places'); await word('Archive feed'); await see('Silent. Outside line sends nothing.'); } else { await word('Archive feed'); await see('Silent. Outside line sends nothing'); await word('Look at Outside line'); await see('waits for'.replace('waits for', 'is sent to 1 place')); }
  await go('world=crowded&tab=board'); await p.type('#bfind', 'garden'); await see(phone ? 'Places (1)' : 'Garden'); await word('Problems'); await see('Nothing found.');
  await go('world=home&fault=full'); await tap('[aria-label="Choose music for Bathroom"]'); await word('Tall Grass'); await see('Cassist cannot play more'); await word('Show what is playing'); await once('full');
  // a finger on a slider: up, down and a tap change nothing, sideways does; then the keyboard: the focus is always in view
  if (phone) {
    let c; const at = async (sel) => p.$eval(sel, (e) => { e.scrollIntoView({ block: 'center' }); const r = e.getBoundingClientRect(); return [r.x + r.width * 0.8, r.y + r.height / 2]; });
    const swipe = async (sel, dx, dy, ends = 'touchEnd') => { const [x, y] = await at(sel), t = (type, k) => c.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' || type === 'touchCancel' ? [] : [{ x: x + dx * k, y: y + dy * k }] }); await t('touchStart', 0); for (let k = 1; k <= 8; k++) { await t('touchMove', k / 8); await wait(16); } await t(ends); await wait(500); };
    for (const [n, sel, val] of [['volume', '[data-in=volume][data-id=o1]', 'S.outputs.find((o) => o.id === "o1").volume'], ['position', '[data-in=seek]', 'S.inputs.find((x) => x.id === "p1").player.pos']]) {
      await go('world=home&still=1&open=show,p1'); const s = `dialog ${sel}`, now = () => p.evaluate(async (v) => { const { S } = await import('./app.js'); return new Function('S', `return ${v}`)(S); }, val), was = await now();
      c = await p.createCDPSession(); await c.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      for (const [dx, dy, w2] of [[0, -160, 'up'], [0, 160, 'down'], [0, 0, 'a tap'], [30, 140, 'slanting']]) { await swipe(s, dx, dy); assert.equal(await now(), was, `${n}: ${w2} must change nothing`); assert.equal(+(await p.$eval(s, (e) => e.value)), was, `${n}: ${w2} must not move the slider`); }
      const [span, wide] = await p.$eval(s, (e) => [e.max - e.min, e.clientWidth - 24]), want = was - (span * 60) / wide; await swipe(s, -60, 6); const got = await now(); assert(got < was && Math.abs(got - want) <= (span * 9) / wide, `${n}: sideways from its own value ${was} should give about ${Math.round(want)}, gives ${got}`);
      { await go('world=home&still=1&open=show,p1'); c = await p.createCDPSession(); await c.send('Emulation.setTouchEmulationEnabled', { enabled: true }); const [x, y] = await at(s), t = (type, d) => c.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x: x + d, y }] }); await t('touchStart', 0); for (const d of [-10, -25, -40, -25, -10, 0]) { await t('touchMove', d); await wait(16); } await t('touchEnd'); await wait(500); assert.equal(await now(), was, `${n}: out and back ends where it began`); }
    }
  }
  await go('world=home'); const view = async (what) => assert.deepEqual(await p.evaluate(() => { const e = document.activeElement; if (e === document.body) return ''; const r = e.getBoundingClientRect(), b = document.querySelector('.tabs'), low = getComputedStyle(b).position === 'fixed' && !e.closest('dialog, .tabs') ? b.getBoundingClientRect().top : innerHeight; return r.top >= -1 && r.bottom <= low + 1 ? '' : `${e.textContent.slice(0, 40)} ${Math.round(r.top)} to ${Math.round(r.bottom)}, visible until ${Math.round(low)}`; }), '', `${w}: focus out of view, ${what}`);
  for (let k = 0; k < 18; k++) { await p.keyboard.press('Tab'); await wait(30); await view(`Tab ${k}`); }
  await go(`world=home&${phone ? 'open=show,p1' : 'show=p1'}`); for (let k = 0; k < 40 && !(await p.evaluate(() => document.activeElement.matches('[data-k="link-p1-o2"]'))); k++) await p.keyboard.press('Tab'); await p.keyboard.press('Space'); await wait(200); await view('after a room was switched off');
  // a silent room says why, and one tap helps
  await go('world=home&fault=quiet'); await see('Silent in all rooms'); await show('p1'); await word('Set it to 20', inn); await not('The volume is 0'); await word('Sound on', inn); await not('muted here'); await see('Playing in sync'); await focus('Sound on');
  // a book: 30 seconds back and on keep the place, and a jump can be taken back
  await go('world=home&still=1'); await show('p2'); const place = () => p.evaluate(async () => (await import('./app.js')).S.inputs.find((x) => x.id === 'p2').player.pos), from = await place();
  await tap(`${inn}[aria-label="Forward 30 seconds"]`); assert.equal(await place(), from + 30); await tap(`${inn}[aria-label="Back 30 seconds"]`); assert.equal(await place(), from); assert.equal(await p.$(`${inn}[aria-label="Next"]`), null, 'no Next in a book');
  await p.evaluate((q) => { const i = document.querySelector(`${q}[data-in=seek]`); i.value = +i.value + 3000; i.dispatchEvent(new Event('input', { bubbles: true })); i.dispatchEvent(new Event('change', { bubbles: true })); }, phone ? 'dialog ' : inn); await see('is now at'); await tap('[data-act=undo]'); assert.equal(await place(), from); await see('Back at');
  // no answer from Cassist: only what is known, and once more
  await go('world=home&fault=noanswer'); await tap('.places .round'); await see('Cassist did not answer in time. Slow Morning still plays.'); await tap('[data-act=oncemore]'); await see('Paused');
  // random taps: rooms once, the focus never lost, "now plays" only where it is true
  const end = Date.now() + 1000 * (process.argv[3] || 15); let n = 0, seed = 7; const rnd = (m) => { seed = (seed * 48271) % 2147483647; return seed % m; };
  while (Date.now() < end) {
    await go(`world=${['home', 'two', 'studio'][rnd(3)]}`);
    for (let k = 0; k < 40 && Date.now() < end; k++, n++) {
      const done = await p.evaluate((r) => { const l = [...(document.querySelector('dialog[open]') || document).querySelectorAll('button:not(:disabled), dialog input[type=checkbox]:not(:disabled)')].filter((e) => e.checkVisibility() && !['theme', 'tab'].includes(e.dataset.act)); const e = l[r % l.length]; if (!e) return ''; e.focus(); const t = e.innerText || e.ariaLabel || e.value; e.click(); return t; }, rnd(1e6));
      await wait(15);
      const st = await p.evaluate(async () => { const { S, E } = await import('./app.js'), t = document.querySelector('.msg p')?.textContent || '', m = t.match(/^(.*?) now plays in (.*?)(?: and \d+ more rooms)?\.(?: |$)/), bad = []; if (m) for (const o of S.outputs) if (m[2] === o.name && !(o.available && E.into(o.id).some((r) => { const x = E.source(r.from); return E.bus(x.id) || x.state === 'playing'; }))) bad.push(t); if (document.activeElement === document.body) bad.push('focus lost'); const said = document.querySelector('.dock .bar p, .chosen > p')?.textContent.match(/[Pp]lays on (\d+)/); if (said && +said[1] !== [...document.querySelectorAll('.ready.yes')].filter((n) => S.outputs.some((o) => o.id === n.dataset.to) && n.querySelector('.word')?.textContent === 'Plays here').length) bad.push('wrong number of places'); for (const n of document.querySelectorAll('.ready.yes')) { const o = S.outputs.find((x) => x.id === n.dataset.to), t = n.querySelector('.word')?.textContent; if (o && t === 'Plays here' && (!o.available || o.sync === 'joining')) bad.push(`${o.name}: Plays here, but silent`); } return bad; });
      assert.deepEqual([...await roomsOnce(), ...st], [], `${w}: after "${done}" (tap ${n})`); assert.deepEqual(errors, [], `${w}: after "${done}"`);
    }
  }
  console.log(w, 'ok,', n, 'random taps');
}
await b.close(); srv.close(); assert.deepEqual(errors, []);
