// Clickable prototype. Address options: world=none|empty|home|studio|names, theme=light|dark, tab=home|music|board|settings, open=<screen>,
// fault=lost|full|joining|late|unsure|look, still=1
import { createEngine, LIBRARY } from './fake-engine.js';
import { icon, mark, art } from './look.js';
import { settings, setupForm, secure, first, pair, KINDS } from './setup.js';

const Q = new URLSearchParams(location.search), q = (k, d) => Q.get(k) || d;
const world = q('world', 'home');
const E = createEngine(world, { still: Q.has('still'), full: q('fault') === 'full', joining: q('fault') === 'joining', late: q('fault') === 'late' }), S = E.s;
const ui = { tab: q('tab', 'home'), show: q('show'), sel: q('sel'), sheet: [], lost: q('fault') === 'lost', unsure: q('fault') === 'unsure', find: '' };
document.documentElement.dataset.theme = q('theme', matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
const $ = (s) => document.querySelector(s);
export const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
const clock = (s) => `${s >= 3600 ? `${Math.floor(s / 3600)}:` : ''}${String(Math.floor(s / 60) % 60).padStart(s >= 3600 ? 2 : 1, '0')}:${String(s % 60).padStart(2, '0')}`;
const db = (g) => `${g > 0 ? '+' : g < 0 ? '−' : ''}${Math.abs(g / 10)} dB`;
const act = (name, ...args) => `data-act="${name}" data-args="${esc(JSON.stringify(args))}" data-k="${name}-${args.join('-')}"`;
const btn = (label, a, cls = '', ic = '') => `<button class="btn ${cls}" ${a}>${ic && icon(ic)}${label}</button>`;
const round = (ic, label, a, cls = '') => `<button class="round ${cls}" aria-label="${esc(label)}" ${a}>${icon(ic)}</button>`;
const state = (kind, ic, text) => `<span class="state ${kind}">${icon(ic)}<span>${text}</span></span>`;
const list = (a) => (a.length < 2 ? a.join('') : `${a.slice(0, -1).join(', ')} and ${a.at(-1)}`);
const spoken = (t) => `${Math.floor(t / 60)} ${Math.floor(t / 60) === 1 ? 'minute' : 'minutes'} ${t % 60}`;
const at = (p) => `${Math.floor(p.pos / 60)} min`;
const color = (id) => `var(--l${Math.max(0, [...S.inputs, ...S.buses].findIndex((x) => x.id === id)) % 6})`;

// ---- words for what there is
const isBus = (x) => !!E.bus(x.id);
const kindName = (x) => (isBus(x) ? 'Mix' : x.kind === 'player' ? 'Player' : x.kind === 'cast' ? 'Cast speaker' : KINDS[x.kind]?.short || 'Stream');
const soundName = (x) => (x.player ? x.player.track : x.name);
const sounding = (x) => (isBus(x) ? E.into(x.id).some((r) => !r.mute && sounding(E.source(r.from))) : x.state === 'playing');
const pausedLine = (x) => state('', 'pause', `Paused${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`);
function soundLine(x) {
  if (isBus(x)) return E.into(x.id).length ? `Mix of ${list(E.into(x.id).map((r) => esc(E.source(r.from).name)))}` : 'Nothing goes in yet';
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (x.state === 'paused') return pausedLine(x);
  if (x.player) return `${esc(x.player.by)}`;
  return x.state === 'stopped' ? 'Stopped' : `${kindName(x)}, live`;
}
// the same words as in the Android app
const syncLine = (o) => (ui.lost ? state('', 'sound', 'Was playing') : !o.available ? gone(o) : o.stuck ? state('warn', 'warn', 'Still silent. It could not get in sync.') : {
  in_sync: state('good', 'check', 'In sync'), joining: state('warn', 'wait', `Joining. Silent for about ${Math.max(1, Math.round((o.joined - Date.now()) / 1000))} more seconds`),
  adjusting: state('warn', 'wait', `Playing, still getting in sync${o.syncMin > 1 ? `. About ${o.syncMin} min` : ''}`),
}[o.sync] || state('warn', 'warn', 'Playing. Not known if in sync'));
const gone = (o) => (o.reason === 'in_use' ? state('warn', 'warn', 'Used by another app') : state('err', 'off', `Not found for ${o.forMin} min`));
const roomsOf = (x) => E.from(x.id).map((r) => E.output(r.to)).filter(Boolean);
const helpFor = (o) => (o.reason === 'in_use' ? 'Stop the sound in the other app, then try again.' : 'Check that the speaker has power and Wi-Fi.');
const names = (os) => (os.length > 2 ? `${os[0].name} and ${os.length - 1} more rooms` : list(os.map((o) => o.name)));
// a long name takes two lines at most, and "and 3 more rooms" is never cut, because Pause acts on those rooms too
const nameHtml = (os) => (os.length > 2 ? `<span class="name clip" dir="auto">${esc(os[0].name)}</span><span class="name">and ${os.length - 1} more rooms</span>` : `<span class="name clip" dir="auto">${esc(names(os))}</span>`);
function status(x) {
  if (ui.lost) return sounding(x) ? state('', 'sound', 'Was playing') : state('', 'pause', `Was paused${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`);
  const os = roomsOf(x), ok = os.filter((o) => o.available && o.sync === 'in_sync').length, lost = os.filter((o) => !o.available);
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (!sounding(x)) return x.state === 'paused' ? pausedLine(x) : 'Silent';
  if (lost.length) return os.length === 1 ? gone(lost[0]) : state('err', 'off', `${lost.length} of ${os.length} rooms not reached`);
  if (os.length === 1) return os[0].sync === 'in_sync' || os[0].sync === 'unknown' ? state('good', 'sound', 'Playing') : syncLine(os[0]);
  if (ok === os.length) return state('good', 'check', 'Playing in sync');
  return os.every((o) => o.sync === 'unknown') ? state('warn', 'warn', 'Playing. Not known if in sync') : state('warn', 'wait', `${ok} of ${os.length} rooms in sync`);
}
function placeLine(o) {
  if (!o.available) return ui.lost ? 'Was not available' : gone(o);
  if (ui.lost && !E.into(o.id).length) return 'Was not playing';
  const xs = E.into(o.id).map((r) => E.source(r.from));
  return xs.length ? list(xs.map((x) => `${esc(soundName(x))}${x.state === 'paused' ? ', paused' : x.state === 'waiting' ? ', waiting' : ''}`)) : 'Nothing playing';
}
const cover = (x) => (x?.player ? art(x.player.art) : `<span class="blank" ${x ? `style="color:${color(x.id)}"` : ''}>${icon(!x ? 'speaker' : isBus(x) ? 'mix' : 'live')}</span>`);
const wave = (x) => `<span class="wave ${!x ? 'flat' : x.state === 'waiting' ? 'gap' : sounding(x) ? 'on' : 'flat'}" ${x ? `style="--c:${color(x.id)}"` : ''}></span>`;
const volume = (o) => `<div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${o.volume}" style="--v:${o.volume}%" aria-label="${esc(o.name)} volume" aria-valuetext="${o.volume} percent" data-in="volume" data-id="${o.id}" data-k="vol-${o.id}"><output>${o.volume}</output></div>`;
const playBtn = (x, big = '') => (x?.player ? round(x.state === 'playing' ? 'pause' : 'play', `${x.state === 'playing' ? 'Pause' : 'Play'} ${x.player.track} in ${names(roomsOf(x))}`, act('toggle', x.id), `${x.state === 'playing' ? 'pri' : 'line'} ${big}`) : '');

// ---- what is shown beside the list, or as a sheet on a phone
const head = (title, sheet) =>  (sheet ? shead(title) : `<div class="shead"><h1>${esc(title)}</h1></div>`);
const tile = (m, to) => `<button class="tile" ${act('playhere', to || '', m.id)}>${art(m.art)}<b>${esc(m.title)}</b><span>${esc(m.by)}</span></button>`;
const step = (a, ic, t, sub, end, off = '') => `<li><button class="row" ${off ? 'disabled' : a}>${ic}<span class="t"><b dir="auto">${esc(t)}</b><span>${sub}</span></span>${end}</button></li>`;
function sound(x, sheet) {
  const os = roomsOf(x), p = x.player, live = !p && !isBus(x), rest = S.outputs.filter((o) => !os.includes(o)), n = os.length;
  const on = (o) => {
    const others = E.into(o.id).map((r) => E.source(r.from)).filter((y) => y !== x), sub = !ui.lost && x.state === 'paused' ? 'Paused' : x.state === 'waiting' ? 'Silent, waiting' : ui.lost ? status(x) : syncLine(o);
    return `<li><button class="row" role="switch" aria-checked="true" ${act('link', x.id, o.id)}><span class="t"><b dir="auto"><span class="sr">Play in </span>${esc(o.name)}</b><span class="sr">,</span><span>${sub}${others.length ? `<span style="display:block">Together with ${list(others.map((y) => esc(soundName(y))))}</span>` : ''}</span></span><span class="switch">${icon('check')}</span></button>${o.available ? volume(o) : `<p class="mut">${helpFor(o)}</p>`}${o.stuck ? `<p class="btns">${btn('Play anyway, not in sync', act('anyway', o.id), 'tone')}${btn('Take this room off', act('link', x.id, o.id), 'tone')}</p>` : ''}${others.length ? `<p>${btn('Levels in this room', act('mixer', o.id), 'quiet', 'gear')}</p>` : ''}</li>`;
  };
  return `<div class="player">${head(n ? names(os) : x.name, sheet)}<div class="now"><div class="cover">${cover(x)}</div><div><h2 class="song">${esc(soundName(x))}</h2><p class="mut">${p ? esc(p.by) : isBus(x) ? soundLine(x) : 'Live. It cannot be paused.'}</p>${x.state === 'waiting' ? '' : `<p>${status(x)}</p>`}</div>${p ? `<div class="play">
      <div class="seek"><input type="range" min="0" max="${p.len}" value="${p.pos}" style="--v:${(p.pos / p.len) * 100}%" aria-label="Position" aria-valuetext="${spoken(p.pos)} of ${spoken(p.len)}" data-in="seek" data-id="${x.id}" data-k="seek-${x.id}"><span>${clock(p.pos)}</span><span>${clock(p.len)}</span></div>
      <div class="btns ctl">${round('prev', 'Previous', act('previous', x.id), 'line')}${playBtn(x, 'big')}${round('next', 'Next', act('next', x.id), 'line')}</div></div>` : ''}</div>
    ${live && x.state === 'waiting' ? `<div class="note warn" style="margin-block-end:1.25rem">${icon('wait')}<p><strong>No sound is coming from ${esc(x.name)}.</strong>It will start again by itself.</p></div>` : ''}
    <p class="btns">${n ? btn('Choose something else', act('pick', x.id), '', 'music') : ''}${isBus(x) ? btn('Levels of this mix', act('mixer', x.id), '', 'gear') : ''}</p>
    ${n ? `<section class="block"><h2>Where it plays</h2><div class="box"><ul>${os.map(on).join('')}</ul><p class="btns">${rest.some((o) => o.available) ? btn('Move to another room', act('open', 'move', x.id), 'tone', 'move') : ''}${btn(n > 1 ? 'Stop in all rooms' : 'Stop', act('stop', x.id), 'tone', 'stop')}</p></div></section>` : ''}
    ${rest.length ? `<section class="block"><h2>${n ? 'Add a room' : 'Where should it play?'}</h2>${S.groups.some((g) => !g.outputs.every((id) => E.find(x.id, id))) ? `<div class="chips" style="margin-block:.6rem .3rem">${S.groups.filter((g) => !g.outputs.every((id) => E.find(x.id, id))).map((g) => `<button class="chip" ${act('group', x.id, g.id)}>${icon('group')}${esc(g.name)}</button>`).join('')}</div>` : ''}
    <ul class="more">${[...rest].sort((a, b) => b.available - a.available).map((o) => (o.available ? step(act('link', x.id, o.id), '', o.name, placeLine(o), icon('plus')) : `<li class="row"><span class="t"><b dir="auto">${esc(o.name)}</b><span>${placeLine(o)}</span></span></li>`)).join('')}</ul></section>` : ''}
    ${n === 1 && !isBus(x) ? `<p class="btns block">${btn('Levels and cross-fade', act('mixer', os[0].id), 'quiet', 'gear')}</p>` : ''}</div>`;
}
function quiet(o, sheet) {
  const why = o.available ? '' : o.reason === 'in_use' ? `<div class="note warn">${icon('warn')}<p><strong>Another app uses this speaker.</strong>${helpFor(o)} Cassist never takes a speaker away.</p></div>`
    : `<div class="note err">${icon('off')}<p><strong>Cassist cannot find this speaker.</strong>${helpFor(o)} It comes back here by itself.</p></div>`;
  return sheet && !why ? music(o.id) : `${head(o.name, sheet)}<p class="mut" style="margin-block-end:1rem">${placeLine(o)}</p>${why || `${volume(o)}${offers(o.id)}`}`;
}
function group(g, sheet) {
  const os = g.outputs.map(E.output), ids = new Set(os.flatMap((o) => E.into(o.id).map((r) => r.from))), here = os.filter((o) => o.available), top = Math.max(...here.map((o) => o.volume), 0);
  const x = ids.size === 1 && E.source([...ids][0]), all = x && os.every((o) => E.find(x.id, o.id));
  return `${head(g.name, sheet)}<p class="mut">Group of ${os.length} rooms. ${all ? `${esc(soundName(x))}, ${x.state === 'paused' ? 'paused' : 'playing'}` : ids.size ? 'Only some rooms play.' : 'Not playing.'}</p>
    <p class="btns block">${all ? playBtn(x) : ''}${btn(all ? 'Choose something else' : 'Choose music', act('pick', g.id), all ? '' : 'tone', 'music')}</p>
    <section class="block"><h2>Volume of the group</h2><p class="mut" id="gv">Changes all rooms together. A quieter room stays quieter.</p><div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${top}" style="--v:${top}%" aria-label="${esc(g.name)} volume" aria-describedby="gv" aria-valuetext="${top} percent" data-in="gvol" data-id="${g.id}" data-k="gvol-${g.id}"><output>${top}</output></div></section>
    <section class="block"><h2>Rooms in this group</h2><div class="box"><ul>${os.map((o) => `<li><div class="row"><span class="t"><b dir="auto">${esc(o.name)}</b><span>${placeLine(o)}</span></span></div>${o.available ? volume(o) : ''}</li>`).join('')}</ul></div></section>
    <p class="btns block">${btn('Change rooms in this group', act('open', 'members', g.id), '', 'group')}</p>`;
}

// ---- the main screen: one card for each thing that plays, because Pause acts on all its rooms. Then the quiet rooms.
const cards = () => [...S.inputs, ...S.buses].filter((x) => roomsOf(x).length);
function home() {
  const on = cards(), free = S.outputs.filter((o) => !E.into(o.id).length), other = free.filter((o) => o.available), no = free.filter((o) => !o.available), pick = [...on, ...free, ...S.groups], sel = pick.find((x) => x.id === ui.show) || on[0] || other[0] || no[0];
  if (!S.outputs.length) return `<div class="none">${icon('work')}<h1>Looking for speakers</h1><p class="mut">Turn on a speaker that uses the same Wi-Fi.</p><p class="btns">${btn('Speaker not showing?', act('open', 'help'))}</p></div>`;
  const li = (x, cls, pic, title, lines, end = '', foot = '') => `<li class="place ${cls} ${sel === x ? 'sel' : ''}"><button class="go" ${sel === x ? 'aria-current="true"' : ''} ${act('show', x.id)}>${pic}<span>${title}${lines.join('')}</span></button>${end}${foot}</li>`;
  const what = (t) => `<span class="what">${t}</span>`, glyph = (i) => `<span class="blank">${icon(i)}</span>`, nm = (x) => `<span class="name clip" dir="auto">${esc(x.name)}</span>`;
  const foot = (x) => `<span class="foot" aria-hidden="true">${ui.lost ? '' : `${wave(x)}<span>Rooms and volume</span>${icon('go')}`}</span>`;
  return `<div class="split"><section><div class="head"><h1>Rooms</h1>${btn('Add', act('open', 'add'), '', 'plus')}</div>
    ${on.length ? `<h2 class="sec">Now</h2><ul class="places">${on.map((x) => li(x, `live ${sounding(x) && !ui.lost ? 'loud' : ''}`, cover(x), nameHtml(roomsOf(x)), [`<span class="song clip" dir="auto">${esc(soundName(x))}</span>`, what(status(x)), ui.lost ? '' : '<span class="sr">Rooms and volume</span>'], playBtn(x), foot(x))).join('')}</ul>` : ''}
    ${other.length ? `<h2 class="sec">${on.length ? 'Other rooms' : 'Choose music for a room'}</h2><ul class="places">${other.map((o) => li(o, 'still', glyph('speaker'), nm(o), [what(placeLine(o))], `<button class="btn tone" aria-label="Choose music for ${esc(o.name)}" ${act('pick', o.id)}>${icon('music')}<span class="lbl">Choose music</span></button>`)).join('')}</ul>` : ''}
    ${no.length ? `<h2 class="sec">Not available now</h2><ul class="places">${no.map((o) => li(o, 'still no', glyph('speaker'), nm(o), [what(placeLine(o)), ui.lost ? '' : what(helpFor(o))])).join('')}</ul>` : ''}
    <h2 class="sec">Groups</h2><ul class="places">${S.groups.map((g) => li(g, 'still', glyph('group'), nm(g), [what(esc(names(g.outputs.map(E.output))))], `<span class="mut">${icon('go')}</span>`)).join('')}</ul><p style="padding-inline:.25rem;margin-block-start:.3rem">${btn('New group', act('open', 'group'), 'quiet', 'plus')}</p>
    </section><section class="pane" aria-label="Details">${detail(sel)}</section></div>`;
}
const detail = (x, sheet) => (S.groups.includes(x) ? group(x, sheet) : S.outputs.includes(x) ? quiet(x, sheet) : sound(x, sheet));
const goes = (x) => {   // "plays on 2 places and goes into Main programme"
  const n = roomsOf(x).length, mixes = E.from(x.id).map((r) => E.bus(r.to)).filter(Boolean).map((b) => esc(b.name));
  return [n ? `plays on ${n} ${n === 1 ? 'place' : 'places'}` : '', mixes.length ? `goes into ${list(mixes)}` : ''].filter(Boolean).join(' and ') || 'goes nowhere yet';
};
function board() {
  const sel = ui.sel && E.source(ui.sel), selOut = ui.sel && E.output(ui.sel), src = S.inputs;
  const left = (x, copy = '') => `<button class="node ${ui.sel === x.id ? 'sel' : ''}" aria-pressed="${ui.sel === x.id}" data-from${copy}="${x.id}" ${act('sel', x.id)}><span class="mark glyph" style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : x.player ? 'music' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${x.player && x.state === 'playing' ? esc(x.player.track) : soundLine(x)}</span></span></button>`;
  const right = (o) => {   // a place, or a mix as a target
    const b = E.bus(o.id), on = sel && E.find(sel.id, o.id), loop = sel && b && E.feeds(o.id, sel.id), busy = sel && !b && !on && E.into(o.id).length;
    const sub = loop ? 'Not possible: it would feed itself' : sel && b ? (on ? state('good', 'mix', `${esc(sel.name)} goes into this mix`) : `Put ${esc(sel.name)} into this mix`) : b ? soundLine(b) : !o.available || !E.into(o.id).length ? placeLine(o) : (o.sync === 'in_sync' ? list(E.into(o.id).map((r) => esc(E.source(r.from).name))) : syncLine(o));
    const mk = !sel || loop ? '' : icon(on ? 'check' : busy ? 'mix' : 'plus');
    return `<button class="node ${sel && !loop ? 'ready' : ''} ${on ? 'yes' : ''} ${ui.sel === o.id ? 'sel' : ''} ${loop ? 'no' : ''}" ${loop ? 'disabled' : ''} aria-pressed="${sel ? !!on : ui.sel === o.id}" data-to="${o.id}" ${sel ? act('link', sel.id, o.id) : act('sel', o.id)}>${b && sel ? `<span class="mark glyph" style="color:${color(b.id)}">${icon('mix')}</span>` : ''}<span class="t"><b>${esc(o.name)}</b><span>${sub}</span></span><span class="mark">${mk}</span></button>`;
  };
  const midNode = (b) => (sel && sel.id !== b.id ? right(b).replace('data-to', `data-from="${b.id}" data-to`) : left(b).replace('data-from', `data-to="${b.id}" data-from`));
  const free = sel ? S.outputs.filter((o) => o.available && !E.into(o.id).length) : [];
  const dock = sel ? `<div class="dock"><span role="status"><b>${esc(sel.name)}</b> ${goes(sel)}.</span><span class="btns">${free.length > 1 ? btn(`All ${free.length} free`, act('linkfree', sel.id)) : ''}${isBus(sel) ? btn('Levels', act('mixer', sel.id), '', 'gear') : ''}${btn('Done', act('sel', ''))}</span></div>`
    : selOut ? `<div class="dock"><span><b>${esc(selOut.name)}</b> gets ${E.into(selOut.id).length ? list(E.into(selOut.id).map((r) => esc(E.source(r.from).name))) : 'nothing yet'}.</span><span class="btns">${btn('Levels', act('mixer', selOut.id), '', 'gear')}${btn('Done', act('sel', ''))}</span></div>` : '';
  return `<div class="head"><div><h1>Connections</h1><p>Tap a sound, then tap where it should go.</p></div><div class="btns">${btn('New mix', act('open', 'newmix'), '', 'mix')}${btn('Add', act('open', 'add'), '', 'plus')}</div></div>
    <div class="board three ${sel ? 'choosing' : ''}" id="board"><svg aria-hidden="true"></svg>
      <div class="col"><h2>Sounds</h2>${src.length ? src.map((x) => left(x)).join('') : '<p class="mut">No sounds yet. Add one, or play music.</p>'}${S.buses.length ? `<h2 class="slim" style="margin-block-start:.6rem">Mixes</h2>${S.buses.map((b) => `<div class="slim">${left(b)}</div>`).join('')}` : ''}</div>
      <div class="col wide"><h2>${sel ? 'Or put it into a mix' : 'Mixes'}</h2>${S.buses.map(midNode).join('') || '<p class="mut">No mixes. A mix joins several sounds into a new one.</p>'}</div>
      <div class="col"><h2>${sel ? 'Play it on' : 'Play on'}</h2>${S.outputs.map(right).join('')}${S.buses.length ? `<h2 class="slim" style="margin-block-start:.6rem">${sel ? 'Or put it into' : 'Into a mix'}</h2>${S.buses.map((b) => `<div class="slim">${right(b)}</div>`).join('')}` : ''}</div>
    </div>${dock}`;
}
function lines() {
  const b = $('#board'); if (!b) return;
  const box = b.getBoundingClientRect(), vis = (s) => [...b.querySelectorAll(s)].find((e) => e.offsetParent), sel = ui.sel;
  const crowded = box.width < 760 && !sel && S.routes.length > 5;   // a phone shows short plugs, and whole lines only for what was tapped
  b.firstElementChild.innerHTML = S.routes.map((r) => {
    if (box.width < 760 && sel && r.from !== sel && r.to !== sel) return '';
    const f = vis(`[data-from="${r.from}"]`), t = vis(`[data-to="${r.to}"]`); if (!f || !t) return '';
    const a = f.getBoundingClientRect(), c = t.getBoundingClientRect(), y1 = a.top + a.height / 2 - box.top, y2 = c.top + c.height / 2 - box.top, x1 = a.right - box.left;
    let x2 = c.left - box.left, d;
    if (crowded) return `<path d="M${x1 + 1} ${y1}h9M${x2 - 1} ${y2}h-9" stroke="${color(r.from)}"/>`;
    if (x2 < x1) { x2 = c.right - box.left; d = `M${x1} ${y1}c40 0 44 ${y2 - y1} 3 ${y2 - y1}m8 -7l-8 7 8 7`; } else { const m = (x2 - x1) * 0.55; d = `M${x1} ${y1}C${x1 + m} ${y1} ${x2 - m} ${y2} ${x2} ${y2}`; }
    return `<path d="${d}" stroke="${color(r.from)}" class="${sel && r.from !== sel && r.to !== sel ? 'dim' : ''} ${r.mute || !sounding(E.source(r.from)) ? 'off' : ''}"/>`;
  }).join('');
}

// ---- music. `to` is a room, a group, or a sound (all its rooms)
const place = (to) => (!to ? '' : (E.output(to) || S.groups.find((g) => g.id === to))?.name || names(roomsOf(E.source(to))));
function offers(to) {
  const f = ui.find.toLowerCase(), has = (t) => t.toLowerCase().includes(f), hit = LIBRARY.filter((m) => has(`${m.title} ${m.by}`)), o = to && (E.output(to) || (E.source(to) && roomsOf(E.source(to)).length === 1 && roomsOf(E.source(to))[0]));
  const now = o ? cards().filter((x) => (x.player || isBus(x)) && has(soundName(x)) && !E.find(x.id, o.id)) : [], live = S.inputs.filter((x) => !x.player && has(x.name)).concat(o ? [] : S.buses), sec = (t, rows) => (rows.length ? `<section class="block"><h2>${t}</h2><ul class="rows" style="margin-block-start:.5rem">${rows.join('')}</ul></section>` : '');
  const row = (a, pic, t, sub, end) => step(a, `<span class="thumb">${pic}</span>`, t, sub, end), whereNow = (x) => `${x.state === 'paused' ? 'Paused' : 'Playing'} in ${esc(names(roomsOf(x)))}${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`;
  const book = (m) => { const x = m.kind === 'book' && cards().find((y) => y.player?.track === m.title); return x ? whereNow(x) : `${esc(m.by)}${m.kind === 'book' ? `, book${m.pos ? `, stopped at ${at(m)}` : ''}` : ''}`; };
  return `${sec('Now', now.map((x) => row(act('open', 'join', x.id, o.id), cover(x), soundName(x), whereNow(x), icon('go'))))}
    ${f ? '' : `<section class="block"><h2>Played lately</h2><div class="tiles" style="margin-block-start:.75rem">${LIBRARY.filter((m) => m.recent).map((m) => tile(m, to)).join('')}</div></section>`}
    ${sec('Live', live.map((x) => row(o ? act('link', x.id, o.id) : act('open', 'show', x.id), cover(x), x.name, x.state === 'waiting' ? soundLine(x) : isBus(x) ? soundLine(x) : 'Sending now', icon(o ? 'play' : 'go'))))}
    ${sec('Music and books', hit.map((m) => row(act('playhere', to || '', m.id), art(m.art), m.title, book(m), `<span class="mut">${clock(m.len)}</span>`)))}
    ${hit.length || live.length ? '' : `<p class="block mut">Nothing found for “${esc(ui.find)}”. Try fewer letters.</p>`}`;
}
const music = (to) => `${to ? shead(`Play in ${place(to)}`) : '<div class="head"><h1>Music</h1></div>'}<div class="field"><label class="sr" for="find">Search</label><input id="find" type="search" placeholder="Search music, books and artists" value="${esc(ui.find)}" data-in="find" data-k="find"></div>${offers(to)}`;

// ---- sheets
export const shead = (title) => `<div class="shead">${ui.sheet.length > 1 ? round('back', 'Back', act('back')) : ''}<h1 id="sheet-title" tabindex="-1" dir="auto">${esc(title)}</h1>${round('x', 'Close', act('close'), 'line')}</div>`;
function mixer(id) {
  if (!E.source(id) && !E.output(id)) return '';
  const t = E.source(id) || E.output(id), rs = E.into(id), fading = rs.find((r) => r.fade), src = rs.map((r) => E.source(r.from));
  const others = [...S.inputs, ...S.buses].filter((x) => x.id !== id && !(E.bus(id) && E.feeds(id, x.id))), opt = (l, s) => l.map((x) => `<option value="${x.id}" ${x.id === s ? 'selected' : ''}>${esc(x.name)}</option>`).join('');
  const o = rs[0]?.from, i = rs[1]?.from || others.find((x) => x.id !== o)?.id;
  return `${shead(t.name)}<p class="mut">${E.bus(id) ? `This mix plays on ${E.from(id).length ? list(E.from(id).map((r) => esc((E.output(r.to) || E.bus(r.to)).name))) : 'nothing yet'}.` : 'How loud each sound is in this room.'}</p>
    <div class="block">${rs.map((r, k) => `<div class="fader"><div><h2>${esc(src[k].name)}</h2><span class="mut">${r.fade ? (r.fade.way === 'in' ? 'Fading in' : 'Fading out') : r.mute ? 'Muted' : soundLine(src[k])}</span></div><span class="db">${db(r.gain)}</span><button class="btn tog" aria-pressed="${r.mute}" aria-label="Mute ${esc(src[k].name)}" ${act('mute', r.from, r.to)}>${icon(r.mute ? 'mute' : 'vol')}${r.mute ? 'Muted' : 'Mute'}</button>
      <input type="range" min="-600" max="120" step="10" value="${r.gain}" style="--v:${((r.gain + 600) / 720) * 100}%" aria-label="Level of ${esc(src[k].name)}" aria-valuetext="${db(r.gain)}" data-in="gain" data-id="${r.from}" data-to-id="${r.to}" data-k="gain-${r.from}"><div class="scale" aria-hidden="true"><span>−60</span><span>−30</span><span>0</span><span>+12</span></div></div>`).join('') || '<p class="mut">Nothing goes in yet.</p>'}</div>
    <p class="btns">${btn('Add a sound', act('open', 'addto', id), '', 'plus')}</p>
    ${rs.length ? `<section class="block"><h2>Cross-fade</h2>${fading ? `<div class="note" style="margin-block-start:.75rem">${icon('mix')}<p><strong>Fading from ${esc(E.source(rs.find((r) => r.fade?.way === 'out')?.from)?.name || '')} to ${esc(E.source(rs.find((r) => r.fade?.way === 'in')?.from)?.name || '')}</strong>It goes on, even if you close this page.</p></div>` : `<form data-form="fade" data-id="${id}" style="margin-block-start:.75rem">
      <div class="field"><label for="fo">From</label><select id="fo" name="out">${opt(src, o)}</select></div><div class="field"><label for="fi">To</label><select id="fi" name="in">${opt(others, i)}</select></div>
      <fieldset><legend>How long</legend><div class="pick four">${[2, 5, 10, 30].map((s) => `<label><input type="radio" name="s" value="${s}" ${s === 5 ? 'checked' : ''}><span>${s} s</span></label>`).join('')}</div></fieldset><button class="btn pri">${icon('mix')}Start cross-fade</button></form>`}</section>` : ''}`;
}
const SHEETS = {
  show: (id) => { const x = [...S.inputs, ...S.buses, ...S.outputs, ...S.groups].find((y) => y.id === id); return x && !E.into(id).length || isBus(x) || E.source(id) ? detail(x, true) : sound(E.source(E.into(id)[0].from), true); }, pick: (id) => music(id), mixer,
  // one question for every "play this there": which rooms, and what happens to what plays now
  where: (m, to) => {
    const x = LIBRARY.find((y) => y.id === m), y = E.source(to), g = S.groups.find((h) => h.id === to), os = y ? roomsOf(y) : g ? g.outputs.map(E.output) : E.output(to) ? [E.output(to)] : S.outputs, one = to && os.length === 1, ids = to ? os.filter((o) => o.available).map((o) => o.id) : [];
    return `${shead(one ? `Play ${x.title} in ${os[0].name}?` : `Where should ${x.title} play?`)}<form data-form="where" data-id="${m}">${to || !S.groups.length ? '' : `<div class="chips">${S.groups.map((h) => `<button type="button" class="chip" ${act('tick', h.id)}>${icon('group')}${esc(h.name)}</button>`).join('')}</div>`}
      ${one ? `<input type="hidden" name="out" value="${os[0].id}">` : `<fieldset><legend class="sr">Rooms</legend><div class="pick">${os.map((o) => `<label><input type="checkbox" name="out" value="${o.id}" ${ids.includes(o.id) ? 'checked' : ''} ${o.available ? '' : 'disabled'}><span dir="auto">${esc(o.name)}<small>${placeLine(o)}</small></span></label>`).join('')}</div></fieldset>`}
      <div id="result" role="status">${result(ids)}</div><button class="btn pri" id="go" ${ids.length ? '' : 'disabled'}>${icon('play')}<span>${one ? `Play ${esc(x.title)}` : goText(ids.length)}</span></button>${btn(one && touched(ids)[0] ? `Keep ${esc(soundName(touched(ids)[0]))}` : 'Change nothing', `type="button" ${act('back')}`, 'quiet')}</form>`;
  },
  join: (from, to) => { const x = E.source(from), o = E.output(to), os = roomsOf(x); return `${shead(soundName(x))}<p>It ${x.state === 'paused' ? 'is paused' : 'plays'} in ${esc(names(os))}${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}.</p><div class="stack block">${btn(os.length === 1 ? 'Play in both rooms' : `Play in ${esc(o.name)} too`, act('link', from, to), 'tone', 'plus')}${btn(`Move to ${esc(o.name)}`, act('move', from, to), 'tone', 'move')}${btn('Change nothing', act('back'), 'quiet')}</div>`; },
  move: (id) => { const x = E.source(id), os = roomsOf(x); return `${shead('Move to which room?')}<p class="mut">${esc(soundName(x))} stops in ${esc(names(os))} and goes on in the room you choose.</p><ul class="rows block">${S.outputs.filter((o) => o.available && !os.includes(o)).map((o) => step(act('move', id, o.id), icon('speaker'), o.name, placeLine(o), icon('move'))).join('')}</ul>`; },
  into: (from, to) => { const a = E.source(from), b = E.bus(to), os = roomsOf(b); return `${shead(`Put ${a.name} into ${b.name}?`)}<div class="flow">${[a, b].map((z) => `<span class="node"><span class="mark" style="color:${color(z.id)}">${icon('mix')}</span><span class="t"><b>${esc(z.name)}</b><span>${soundLine(z)}</span></span></span>`).join(icon('move'))}</div><p>${esc(a.name)} becomes one more sound in ${esc(b.name)}. ${os.length ? `You will hear it wherever ${esc(b.name)} plays: ${esc(names(os))}.` : ''} ${esc(a.name)} still plays where it plays now.</p><div class="stack block">${btn(`Put it into ${esc(b.name)}`, act('link', from, to, 1), 'pri', 'mix')}${btn('Change nothing', act('back'), 'quiet')}</div>`; },
  busy: (what, id, by) => { const o = E.output(id), xs = [by].flat().map(E.source), old = list(xs.map((x) => esc(soundName(x)))); return `${shead(`Play ${what} in ${o.name}?`)}<div class="note">${icon('info')}<p>${xs.map((x) => ends(x, [id])).join(' ')}</p></div><div class="stack block">${btn(`Play ${esc(what)}`, act('again', 'replace'), 'pri', 'play')}${btn('Play both together', act('again', 'mix'), 'tone', 'mix')}${btn(`Keep ${old}`, act('back'), 'quiet')}</div>`; },
  members: (id) => { const g = S.groups.find((h) => h.id === id); return `${shead(`Rooms in ${g.name}`)}<p class="mut">This changes only the group. What plays now goes on.</p><form data-form="members" data-id="${id}" class="block"><fieldset><legend class="sr">Rooms</legend><div class="pick">${S.outputs.map((o) => `<label><input type="checkbox" name="out" value="${o.id}" ${g.outputs.includes(o.id) ? 'checked' : ''}><span dir="auto">${esc(o.name)}</span></label>`).join('')}</div></fieldset><button class="btn pri">Save</button></form>`; },
  help: () => `${shead('Speaker not showing?')}<ol class="num"><li><p>Check that the speaker has power.</p></li><li><p>Check that it uses the same Wi-Fi as Cassist. A guest network does not work.</p></li><li><p>Turn the speaker off and on again, and wait one minute.</p></li></ol><p class="block">Studio devices do not appear by themselves.</p><p class="btns block">${btn('Add another output', act('open', 'addout'), 'tone')}</p>`,
  addto: (id) => `${shead(`Add to ${(E.source(id) || E.output(id)).name}`)}<ul class="rows">${[...S.inputs, ...S.buses].filter((x) => x.id !== id).map((x) => { const loop = E.bus(id) && E.feeds(id, x.id); return `<li><button class="row" ${loop || E.find(x.id, id) ? 'disabled' : ''} ${act('addto', x.id, id)}><span style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${loop ? 'Not possible: it would feed itself' : E.find(x.id, id) ? 'Already in' : soundLine(x)}</span></span>${loop ? '' : icon(E.find(x.id, id) ? 'check' : 'plus')}</button></li>`; }).join('')}</ul>`,
  newmix: () => `${shead('New mix')}<p class="mut">A mix joins sounds into a new one. You can play it anywhere, or use it in another mix.</p><form data-form="newmix" class="block"><div class="field"><label for="mn">Name</label><input id="mn" name="name" value="Mix ${S.buses.length + 1}" required maxlength="60"></div><fieldset><legend>What goes in</legend><div class="pick">${[...S.inputs, ...S.buses].map((x) => `<label><input type="checkbox" name="from" value="${x.id}"><span>${esc(x.name)}<small>${soundLine(x)}</small></span></label>`).join('')}</div></fieldset><button class="btn pri">Make the mix</button></form>`,
  group: () => `${shead('New group')}<p class="mut">A group is a name for rooms that you often use together.</p><form data-form="group" class="block"><div class="field"><label for="gn">Name</label><input id="gn" name="name" placeholder="Upstairs" required maxlength="60"></div><fieldset><legend>Rooms</legend><div class="pick">${S.outputs.map((o) => `<label><input type="checkbox" name="out" value="${o.id}"><span>${esc(o.name)}</span></label>`).join('')}</div></fieldset><button class="btn pri">Save group</button></form>`,
  full: () => `${shead('No room for more')}<div class="note warn">${icon('warn')}<p><strong>The music computer is at its limit.</strong>Everything that plays now goes on. Nothing was changed.</p></div><p class="block">To make room, stop a sound that nobody needs, or close a mix.</p><p class="btns block">${btn('OK', act('back'), 'pri')}</p>`,
  add: () => setupForm(null, 'in'), addout: () => setupForm(null, 'out'), kind: (k, d) => setupForm(k, d), secure: (st) => secure(st),
};

// ---- drawing, without losing the focus or a slider that is held
const note = (ic, t, p, b = '', cls = 'warn') => `<div class="note top-note ${cls}" role="alert">${icon(ic)}<div><strong>${t}</strong><p>${p}</p>${b && `<p class="btns" style="margin-block-start:.6rem">${b}</p>`}</div></div>`;
let held = false, last = '', lastSheet = '';
function draw() {
  if (held) return;
  const k = document.activeElement?.dataset?.k, page = q('open');
  if (page === 'first' || page === 'pair') { if (!last) { last = 'x'; $('#app').innerHTML = `<main id="main" class="page">${page === 'first' ? first() : pair()}</main>`; } return; }
  const tabs = [['home', 'rooms', 'Rooms'], ['music', 'music', 'Music'], ['board', 'link', 'Connections'], ['settings', 'gear', 'Settings']], look = q('fault') === 'look';
  const body = { home, board, music: () => music(), settings: () => settings() }[ui.tab]();
  const html = `<header class="top"><span class="brand">${mark}Cassist</span><nav class="tabs" aria-label="Main">${tabs.map(([t, i, n]) => `<button ${ui.tab === t ? 'aria-current="page"' : ''} ${act('tab', t)}>${icon(i)}<span>${n}</span></button>`).join('')}</nav></header>
    <main id="main" tabindex="-1" class="${look ? 'look' : ''}">${ui.lost ? note('off', 'Cannot reach Cassist at home.', 'Is this browser on your home Wi-Fi? The page tries again by itself.', btn('Try now', act('retry'))) + '<h2 class="sec">Last seen 2 min ago</h2>' : ''}${ui.unsure ? note('warn', 'Not sure if that worked', 'Cassist restarted when you tapped Next. Check what is playing before you tap again.', btn('Close', act('sure'))) : ''}${look ? note('info', 'This browser may only look', 'To control the rooms, pair it again with a code that allows it.', `<a class="btn keep" href="?open=pair">Pair again</a>`, 'info') : ''}<div ${ui.lost ? 'inert class="was"' : ''}>${body}</div></main>`;
  if (html !== last) { last = html; const y = $('.pane')?.scrollTop; $('#app').innerHTML = html; if (y) $('.pane').scrollTop = y; }
  const d = $('#sheet'), top = ui.sheet.at(-1), sh = top ? SHEETS[top[0]](...top.slice(1)) : '';
  if (sh !== lastSheet) {
    const fresh = !lastSheet || ui.moved; lastSheet = sh; ui.moved = false;
    const y = d.scrollTop; $('#sheet-in').innerHTML = sh;
    if (sh && !d.open) d.showModal(); if (!sh && d.open) d.close();
    d.scrollTop = fresh ? 0 : y; if (fresh && sh) $('#sheet-title')?.focus({ preventScroll: true });
    if (!fresh && k) document.querySelector(`dialog [data-k="${CSS.escape(k)}"]`)?.focus({ preventScroll: true });
  }
  if (k && !document.activeElement?.dataset?.k) (d.open ? d : document).querySelector(`[data-k="${CSS.escape(k)}"]`)?.focus({ preventScroll: true });
  if (ui.tab === 'board') lines();
}
export const open = (...s) => { ui.sheet.push(s); ui.moved = true; draw(); };
const back = () => { ui.sheet.pop(); ui.moved = true; draw(); }, close = () => { ui.sheet = []; draw(); };
let timer; const toast = (text, undo) => { clearTimeout(timer); $('#toast').innerHTML = `<div><span>${text}</span>${undo ? '<button>Undo</button>' : ''}</div>`; if (undo) $('#toast button').onclick = () => { undo(); $('#toast').innerHTML = ''; }; timer = setTimeout(() => { $('#toast').innerHTML = ''; }, 10000); };
let asked = null;
const what = (c) => { const m = c.find((x) => x.play)?.play.id, f = c.find((x) => x.do === 'route')?.from; return m ? LIBRARY.find((x) => x.id === m).title : E.source(f) ? soundName(E.source(f)) : ''; };
function run(changes, done) {
  const a = E.apply(changes); if (a.accepted) { done?.(a); draw(); return a; }
  if (a.error.code === 'output_busy') { asked = [changes, done]; open('busy', what(changes), a.error.output, a.error.by); } else if (a.error.code === 'no_capacity') open('full');
  else toast(a.error.code === 'loop' ? 'Not possible: this mix would feed itself.' : 'That did not work. Nothing was changed.');
  return a;
}
const phone = () => !matchMedia('(min-width: 62rem)').matches;
// Undo goes back to the routes of before. The engine can do that; it cannot bring back the music that a player had.
const snap = () => ({ routes: S.routes.map((x) => ({ ...x })), loud: S.inputs.filter((x) => x.player && x.state === 'playing').map((x) => x.id), ids: S.inputs.map((x) => x.id) });
const undoTo = (b) => () => {
  const same = (l, x) => l.some((y) => y.from === x.from && y.to === x.to);
  if (run([...S.routes.filter((x) => !same(b.routes, x)).map((x) => ({ do: 'unroute', from: x.from, to: x.to })), ...b.routes.filter((x) => !same(S.routes, x)).map((x) => ({ do: 'route', from: x.from, to: x.to, gain: x.gain, mute: x.mute, ifBusy: 'mix' })),
    ...S.inputs.filter((x) => !b.ids.includes(x.id)).map((x) => ({ do: 'remove', id: x.id })), ...b.loud.filter((id) => E.source(id)?.state === 'paused').map((id) => ({ do: 'transport', input: id, op: 'resume' }))]).accepted) { close(); }
};
let lostMusic = false;   // music that was replaced cannot come back, so there is no Undo then
const runU = (changes, text, done) => { const b = snap(); lostMusic = false; return run(changes, (a) => { done?.(a); toast(text, lostMusic ? null : undoTo(b)); }); };
const goTo = (id) => { close(); if (ui.tab === 'board') return; ui.tab = 'home'; ui.show = id; if (phone()) open('show', id); };
const goText = (n) => (n > 1 ? `Play in ${n} rooms` : 'Play');
const touched = (ids) => cards().filter((y) => ids.some((id) => E.find(y.id, id)));
const sameOnly = (ids) => { const t = touched(ids), y = t[0]; return t.length === 1 && y.player && roomsOf(y).filter((o) => o.available).every((o) => ids.includes(o.id)) && ids.every((id) => E.find(y.id, id)) ? y : null; };
// what follows for a sound when something new takes these rooms. TODO in the build: "It keeps its place, 41 min", once the engine does that
function ends(y, ids) {
  const os = roomsOf(y), rest = os.filter((o) => !ids.includes(o.id)), t = esc(soundName(y));
  if (rest.length) return `${t} goes on in ${esc(names(rest))}.`;
  return `${t} ends ${os.length === 1 ? 'there' : os.length === 2 ? 'in both rooms' : `in all ${os.length} rooms`}.${y.player ? ' You cannot undo this.' : isBus(y) ? '' : ' Live sound cannot go back in time.'}`;
}
function result(ids) {
  if (!ids.length) return '<p class="mut">Choose at least one room.</p>';
  const out = touched(ids).map((y) => ends(y, ids));
  return out.length ? `<div class="note">${icon('info')}<p>${out.join(' ')}</p></div>` : '';
}
const DO = {
  tab: (t) => { ui.tab = t; ui.sel = null; ui.find = ''; scrollTo(0, 0); }, open, back, close, pick: (id) => { ui.find = ''; open('pick', id); }, mixer: (id) => open('mixer', id), sel: (id) => { ui.sel = ui.sel === id ? null : id; },
  show: (id) => { ui.show = id; if (phone()) open('show', id); }, retry: () => { ui.lost = false; toast('Connected again'); }, sure: () => { ui.unsure = false; },
  tick: (g) => { for (const id of S.groups.find((x) => x.id === g).outputs) { const b = $(`dialog input[value="${id}"]`); if (b && !b.disabled) b.checked = true; } tell($('dialog form')); },
  previous: (id) => run([{ do: 'transport', input: id, op: 'previous' }]),
  toggle: (id) => run([{ do: 'transport', input: id, op: E.source(id).state === 'playing' ? 'pause' : 'resume' }]), next: (id) => run([{ do: 'transport', input: id, op: 'next' }]),
  playhere: (to, m) => {
    const x = LIBRARY.find((y) => y.id === m), o = E.output(to), g = S.groups.find((h) => h.id === to), cur = x.kind === 'book' && cards().find((y) => y.player?.track === x.title);
    if (o && cur && !E.find(cur.id, to)) return open('join', cur.id, to);   // the book is open in another room: move it, or play it in both
    if (!(o || g) || (o ? [to] : g.outputs).some((id) => E.into(id).length || !E.output(id).available)) return open('where', m, to);
    run([{ do: 'playHere', output: to, play: { id: m } }], () => { goTo(E.into(o ? to : g.outputs[0])[0].from); toast(`Playing in ${esc((o || g).name)}`); });
  },
  link: (from, to, sure) => {
    const x = E.source(from), o = E.output(to), n = esc((o || E.bus(to)).name), t = esc(soundName(x)), a = esc(x.name), last = roomsOf(x).length === 1;
    if (E.find(from, to)) return runU([{ do: 'unroute', from, to }], !o ? `${a} no longer goes into ${n}.` : last && x.player ? `${t} is paused. No room plays it.` : `${t} stopped in ${n}.`, () => { if (!roomsOf(x).length && ui.sheet.at(-1)?.[0] === 'show') close(); });
    if (!o && isBus(x) && !sure) return open('into', from, to);
    run([{ do: 'route', from, to }], () => {
      const top = ui.sheet.at(-1); if (top && !(top[0] === 'show' && top[1] === from)) goTo(from); else ui.show = from;
      toast(!o ? `${a} now goes into ${n}.` : x.state === 'paused' ? `${n} added. Press Play to start.` : x.state === 'waiting' ? `${n} added. ${t} has no sound yet.` : `${t} now plays in ${n}.`);
    });
  },
  move: (from, to) => { const x = E.source(from), old = roomsOf(x); runU([{ do: 'route', from, to }, ...old.map((o) => ({ do: 'unroute', from, to: o.id }))], `${esc(soundName(x))} ${x.state === 'paused' ? 'moved to' : 'now plays in'} ${esc(E.output(to).name)}.`, () => goTo(from)); },
  linkfree: (from) => { const os = S.outputs.filter((o) => o.available && !E.into(o.id).length); runU(os.map((o) => ({ do: 'route', from, to: o.id })), `Added to ${os.length} places`); },
  group: (from, g) => run(S.groups.find((x) => x.id === g).outputs.filter((id) => !E.find(from, id)).map((to) => ({ do: 'route', from, to })), () => toast(`Added to ${esc(S.groups.find((x) => x.id === g).name)}.`)),
  anyway: (id) => { Object.assign(E.output(id), { stuck: false, sync: 'unknown' }); }, again: (how) => { const [c, done] = asked; lostMusic = how === 'replace' && [ui.sheet.at(-1)[3]].flat().some((i) => E.source(i)?.player); ui.sheet.pop(); ui.moved = true; run(c.map((x) => (['route', 'playHere'].includes(x.do) ? { ...x, ifBusy: how } : x)), done); },
  stop: (id) => { const x = E.source(id), os = roomsOf(x); runU(os.map((o) => ({ do: 'unroute', from: id, to: o.id })), x.player ? `${esc(soundName(x))} is paused. No room plays it.` : `${esc(soundName(x))} stopped in ${esc(names(os))}.`, close); },
  mute: (from, to) => run([{ do: 'setRoute', from, to, mute: !E.find(from, to).mute }]), addto: (from, to) => run([{ do: 'route', from, to, ifBusy: 'mix' }], back),
  theme: (t) => { document.documentElement.dataset.theme = t; }, swap: (...s) => { ui.sheet.pop(); open(...s); },
  found: (kind, name) => { E.setup('in', kind, name); ui.sheet = []; ui.tab = 'board'; ui.sel = S.inputs.at(-1).id; toast(`${esc(name)} is ready. Now tap where it should go.`); },
};
document.addEventListener('click', (e) => { const b = e.target.closest('[data-act]'); if (b) { DO[b.dataset.act]?.(...JSON.parse(b.dataset.args)); draw(); } });
document.addEventListener('input', (e) => {
  const i = e.target, id = i.dataset.id; if (!i.dataset.in) return;
  if (i.type === 'range') i.style.setProperty('--v', `${((i.value - i.min) / (i.max - i.min)) * 100}%`);
  if (i.dataset.in === 'volume') { i.nextElementSibling.textContent = i.value; run([{ do: 'setVolume', output: id, volume: +i.value }]); }
  if (i.dataset.in === 'gvol') {   // from the values of before the drag, so that the proportion does not drift with rounding
    const os = S.groups.find((g) => g.id === id).outputs.map(E.output).filter((o) => o.available), b = ui.base;
    if (!b || os.some((o) => b.last[o.id] !== o.volume)) ui.base = { was: Object.fromEntries(os.map((o) => [o.id, o.volume])), last: {} };
    const was = ui.base.was, top = Math.max(...Object.values(was), 1); i.nextElementSibling.textContent = i.value;
    ui.base.last = Object.fromEntries(os.map((o) => [o.id, Math.min(100, Math.round((was[o.id] * i.value) / top))]));
    for (const o of os) for (const v of document.querySelectorAll(`[data-in="volume"][data-id="${o.id}"]`)) { const n = ui.base.last[o.id]; v.value = n; v.style.setProperty('--v', `${n}%`); v.nextElementSibling.textContent = n; }
    run(os.map((o) => ({ do: 'setVolume', output: o.id, volume: ui.base.last[o.id] })));
  }
  if (i.dataset.in === 'gain') { i.closest('.fader').querySelector('.db').textContent = db(+i.value); i.ariaValueText = db(+i.value); run([{ do: 'setRoute', from: id, to: i.dataset.toId, gain: +i.value }]); }
  if (i.dataset.in === 'seek') run([{ do: 'transport', input: id, op: 'seek', pos: +i.value }]);
  if (i.dataset.in === 'find') { const at = i.selectionStart; ui.find = i.value; draw(); const n = $('dialog[open] #find') || $('#find'); n.focus(); n.setSelectionRange(at, at); }
});
function tell(f) { const ids = new FormData(f).getAll('out'); $('#result').innerHTML = result(ids); $('#go').disabled = !ids.length; $('#go span').textContent = goText(ids.length); }
document.addEventListener('change', (e) => { const f = e.target.form; if (f?.dataset.form === 'where') tell(f); });
document.addEventListener('pointerdown', (e) => { if (e.target.type === 'range') held = true; });
for (const n of ['pointerup', 'pointercancel']) document.addEventListener(n, () => { if (held) { held = false; setTimeout(draw); } });
document.addEventListener('submit', (e) => {
  e.preventDefault(); const f = e.target, v = new FormData(f), id = f.dataset.id;
  if (f.dataset.form === 'fade') { if (v.get('out') === v.get('in')) return toast('Choose two different sounds.'); run([{ do: 'crossfade', to: id, out: v.get('out'), in: v.get('in'), ms: v.get('s') * 1000 }]); }
  if (f.dataset.form === 'newmix') run([{ do: 'createBus', name: v.get('name'), ref: 'm' }, ...v.getAll('from').map((x) => ({ do: 'route', from: x, to: 'ref:m' }))], (a) => { close(); ui.tab = 'board'; ui.sel = a.results[0].id; });
  if (f.dataset.form === 'where') {
    const ids = v.getAll('out'), y = sameOnly(ids), os = ids.map(E.output), text = `Playing in ${esc(names(os))}`;
    if (y) run([{ do: 'transport', input: y.id, op: 'play', play: { id } }], () => { goTo(y.id); toast(text); });
    else { const music = touched(ids).some((t) => t.player), quietBefore = !touched(ids).length; (music || quietBefore ? (c, t, d) => run(c, (a) => { d(a); toast(t); }) : runU)([{ do: 'createInput', inputKind: 'player', name: `${os[0].name} player`, ref: 'p' }, ...ids.map((to) => ({ do: 'route', from: 'ref:p', to, ifBusy: 'replace' })), { do: 'transport', input: 'ref:p', op: 'play', play: { id } }], text, (a) => goTo(a.results[0].id)); }
  }
  if (f.dataset.form === 'members') { if (!v.getAll('out').length) return toast('Choose at least one room.'); run([{ do: 'setGroup', group: id, outputs: v.getAll('out') }], () => { back(); toast('Group saved'); }); }
  if (f.dataset.form === 'group') { if (!v.getAll('out').length) return toast('Choose at least one room.'); run([{ do: 'createGroup', name: v.get('name'), outputs: v.getAll('out') }], back); }
  if (f.dataset.form === 'stream') { const n = v.get('name'); if (f.dataset.dir === 'in') DO.found(f.dataset.kind, n); else { E.setup('out', f.dataset.kind, n); close(); toast(`${esc(n)} is added.`); } }
  if (f.dataset.form === 'secure') { DO.swap('secure', 'working'); if (!Q.has('still')) setTimeout(() => ui.sheet.at(-1)?.[1] === 'working' && DO.swap('secure', 'ready'), 5000); }
  draw();
});
$('#sheet').addEventListener('cancel', (e) => { e.preventDefault(); back(); });
$('#sheet').addEventListener('click', (e) => { if (e.target.id === 'sheet') close(); });
addEventListener('resize', lines); document.fonts?.ready.then(lines);
if (!Q.has('still')) $('#proto').innerHTML = ['none', 'empty', 'home', 'studio', 'names'].map((w) => `<a href="?world=${w}">${w}</a>`).join('');
E.watch(draw);
for (const s of (q('open') || '').split(';')) if (s && !['first', 'pair'].includes(s)) ui.sheet.push(s.split(','));
draw();
