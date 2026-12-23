// Clickable prototype. Address options: world=none|empty|home|studio, theme=light|dark, tab=home|music|board|settings, open=<screen>,
// fault=lost|full|joining|unsure|look, still=1
import { createEngine, LIBRARY } from './fake-engine.js';
import { icon, mark, art } from './look.js';
import { settings, setupForm, secure, first, pair, KINDS } from './setup.js';

const Q = new URLSearchParams(location.search), q = (k, d) => Q.get(k) || d;
const world = q('world', 'home');
const E = createEngine(world, { still: Q.has('still'), full: q('fault') === 'full', joining: q('fault') === 'joining' }), S = E.s;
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
const color = (id) => `var(--l${Math.max(0, [...S.inputs, ...S.buses].findIndex((x) => x.id === id)) % 6})`;

// ---- words for what there is
const isBus = (x) => !!E.bus(x.id);
const kindName = (x) => (isBus(x) ? 'Mix' : x.kind === 'player' ? 'Player' : x.kind === 'cast' ? 'Cast speaker' : KINDS[x.kind]?.short || 'Stream');
const soundName = (x) => (x.player ? x.player.track : x.name);
const sounding = (x) => (isBus(x) ? E.into(x.id).some((r) => !r.mute && sounding(E.source(r.from))) : x.state === 'playing');
function soundLine(x) {
  if (isBus(x)) return E.into(x.id).length ? `Mix of ${list(E.into(x.id).map((r) => esc(E.source(r.from).name)))}` : 'Nothing goes in yet';
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (x.state === 'paused') return state('', 'pause', 'Paused');
  if (x.player) return `${esc(x.player.by)}`;
  return x.state === 'stopped' ? 'Stopped' : `${kindName(x)}, live`;
}
// the same words as in the Android app
const syncLine = (o) => (!o.available ? gone(o) : {
  in_sync: state('good', 'check', 'In sync'), joining: state('warn', 'wait', `Joining. Silent for about ${Math.max(1, Math.round((o.joined - Date.now()) / 1000))} more seconds`),
  adjusting: state('warn', 'wait', `Playing, still getting in sync${o.syncMin > 1 ? `. About ${o.syncMin} min` : ''}`),
}[o.sync] || state('warn', 'warn', 'Playing. Not known if in sync'));
const gone = (o) => (o.reason === 'in_use' ? state('warn', 'warn', 'Used by another app') : state('err', 'off', `Not found for ${o.forMin} min`));
const roomsOf = (x) => E.from(x.id).map((r) => E.output(r.to)).filter(Boolean);
const names = (os) => (os.length > 2 ? `${os[0].name} and ${os.length - 1} more rooms` : list(os.map((o) => o.name)));
function status(x) {
  const os = roomsOf(x), ok = os.filter((o) => o.available && o.sync === 'in_sync').length, lost = os.filter((o) => !o.available);
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (!sounding(x)) return x.state === 'paused' ? state('', 'pause', 'Paused') : 'Silent';
  if (lost.length) return os.length === 1 ? gone(lost[0]) : state('err', 'off', `${lost.length} of ${os.length} rooms not reached`);
  if (os.length === 1) return os[0].sync === 'in_sync' || os[0].sync === 'unknown' ? state('good', 'sound', 'Playing') : syncLine(os[0]);
  if (ok === os.length) return state('good', 'check', 'Playing in sync');
  return os.every((o) => o.sync === 'unknown') ? state('warn', 'warn', 'Playing. Not known if in sync') : state('warn', 'wait', `${ok} of ${os.length} rooms in sync`);
}
function placeLine(o) {
  if (!o.available) return gone(o);
  const xs = E.into(o.id).map((r) => E.source(r.from));
  return xs.length ? list(xs.map((x) => `${esc(soundName(x))}${x.state === 'paused' ? ', paused' : x.state === 'waiting' ? ', waiting' : ''}`)) : 'Nothing playing';
}
const cover = (x) => (x?.player ? art(x.player.art) : `<span class="blank" ${x ? `style="color:${color(x.id)}"` : ''}>${icon(!x ? 'speaker' : isBus(x) ? 'mix' : 'live')}</span>`);
const wave = (x) => `<span class="wave ${!x ? 'flat' : x.state === 'waiting' ? 'gap' : sounding(x) ? 'on' : 'flat'}" ${x ? `style="--c:${color(x.id)}"` : ''}></span>`;
const volume = (o) => `<div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${o.volume}" style="--v:${o.volume}%" aria-label="Volume, ${esc(o.name)}" data-in="volume" data-id="${o.id}" data-k="vol-${o.id}"><output>${o.volume}</output></div>`;
const playBtn = (x, cls = 'pri') => (x?.player ? round(x.state === 'playing' ? 'pause' : 'play', x.state === 'playing' ? `Pause ${x.player.track}` : `Play ${x.player.track}`, act('toggle', x.id), cls) : '');

// ---- what is shown beside the list, or as a sheet on a phone
const head = (title, sheet) => (sheet ? shead(title) : `<div class="shead"><h1>${esc(title)}</h1></div>`);
const tile = (m, to) => `<button class="tile" ${act('playhere', to || '', m.id)}>${art(m.art)}<b>${esc(m.title)}</b><span>${esc(m.by)}</span></button>`;
const sw = (label, sub, on, a, more = '') => `<li><button class="row" role="switch" aria-checked="${on}" ${a}><span class="t"><b>${esc(label)}</b><span>${sub}</span></span><span class="switch">${icon('check')}</span></button>${more}</li>`;
function sound(x, sheet) {
  const os = roomsOf(x), p = x.player, live = !p && !isBus(x), mixed = (o) => E.into(o.id).length > 1;
  const row = (o) => {
    const on = os.includes(o), others = E.into(o.id).map((r) => E.source(r.from)).filter((y) => y !== x);
    if (!on && !o.available) return `<li class="row"><span class="t"><b>${esc(o.name)}</b><span>${gone(o)}</span></span></li>`;
    const sub = !on ? placeLine(o) : x.state === 'paused' ? 'Paused' : x.state === 'waiting' ? 'Silent, waiting' : syncLine(o);
    return sw(o.name, `${sub}${on && others.length ? `<span style="display:block">Together with ${list(others.map((y) => esc(soundName(y))))}</span>` : ''}`, on, act('link', x.id, o.id),
      on ? `${volume(o)}${mixed(o) ? `<p>${btn('Levels in this room', act('mixer', o.id), 'quiet', 'gear')}</p>` : ''}` : '');
  };
  return `${head(os.length ? names(os) : x.name, sheet)}<div class="now"><div class="cover">${cover(x)}</div><div><h3>${esc(soundName(x))}</h3><p class="mut">${p ? esc(p.by) : isBus(x) ? soundLine(x) : 'Live. It cannot be paused.'}</p><p>${status(x)}</p></div>${p ? `<div class="play">
      <div class="seek"><input type="range" min="0" max="${p.len}" value="${p.pos}" style="--v:${(p.pos / p.len) * 100}%" aria-label="Position" aria-valuetext="${clock(p.pos)} of ${clock(p.len)}" data-in="seek" data-id="${x.id}" data-k="seek-${x.id}"><span>${clock(p.pos)}</span><span>${clock(p.len)}</span></div>
      <div class="btns ctl">${round('prev', 'Previous', act('previous', x.id), 'line')}${playBtn(x, 'pri big')}${round('next', 'Next', act('next', x.id), 'line')}</div></div>` : ''}</div>
    ${live && x.state === 'waiting' ? `<div class="note" style="margin-block-end:1.25rem">${icon('wait')}<p>Nothing arrives at the moment. The sound comes back by itself with the sender.</p></div>` : ''}
    <p class="btns">${os.length ? btn('Choose something else', act('change', x.id), '', 'music') : ''}${isBus(x) ? btn('Levels of this mix', act('mixer', x.id), '', 'gear') : os.length === 1 ? btn('Levels and cross-fade', act('mixer', os[0].id), '', 'gear') : ''}</p>
    <section class="block"><h2>Where it plays</h2>${S.groups.length ? `<div class="chips" style="margin-block:.75rem">${S.groups.map((g) => { const all = g.outputs.every((id) => E.find(x.id, id)); return `<button class="chip" aria-pressed="${all}" ${act('group', x.id, g.id)}>${icon(all ? 'check' : 'group')}${esc(g.name)}</button>`; }).join('')}</div>` : ''}
    <ul class="rows where">${[...os, ...S.outputs.filter((o) => !os.includes(o) && o.available), ...S.outputs.filter((o) => !os.includes(o) && !o.available)].map(row).join('')}</ul></section>
    ${os.length > 1 ? `<p class="btns block">${btn('Stop in all rooms', act('stop', x.id), '', 'stop')}</p>` : ''}`;
}
function quiet(o, sheet) {
  const why = o.available ? '' : o.reason === 'in_use' ? `<div class="note warn">${icon('warn')}<p><strong>Another app uses this speaker.</strong>Cassist never takes a speaker away. Stop the other app, then you can play here.</p></div>`
    : `<div class="note err">${icon('off')}<p><strong>The player cannot find this speaker.</strong>Check that it has power and Wi-Fi. It comes back here by itself.</p></div>`;
  return sheet && !why ? music(o.id) : `${head(o.name, sheet)}<p class="mut" style="margin-block-end:1rem">${placeLine(o)}</p>${why || `${volume(o)}${offers(o.id)}`}`;
}
function group(g, sheet) {
  const os = g.outputs.map(E.output), ids = new Set(os.flatMap((o) => E.into(o.id).map((r) => r.from))), top = Math.max(...os.map((o) => o.volume), 0);
  const x = ids.size === 1 && E.source([...ids][0]), all = x && os.every((o) => E.find(x.id, o.id));
  return `${head(g.name, sheet)}<p class="mut">Group of ${os.length} rooms. ${all ? `${esc(soundName(x))}, ${x.state === 'paused' ? 'paused' : 'playing'}` : ids.size ? 'Only some rooms play.' : 'Not playing.'}</p>
    <p class="btns block">${btn(all ? 'Choose something else' : 'Play something here', act('pick', g.id), 'pri', all ? 'music' : 'play')}</p>
    <section class="block"><h2>Volume of the group</h2><div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${top}" style="--v:${top}%" aria-label="Volume of ${esc(g.name)}" data-in="gvol" data-id="${g.id}" data-k="gvol-${g.id}"><output>${top}</output></div></section>
    <section class="block"><h2>Rooms in it</h2><ul class="rows where" style="margin-block-start:.5rem">${S.outputs.map((o) => { const on = g.outputs.includes(o.id); return sw(o.name, on ? placeLine(o) : 'Not in the group', on, act('member', g.id, o.id), on && o.available ? volume(o) : ''); }).join('')}</ul></section>`;
}

// ---- the main screen: one card for each thing that plays, because Pause acts on all its rooms. Then the quiet rooms.
const cards = () => [...S.inputs, ...S.buses].filter((x) => roomsOf(x).length);
function home() {
  const on = cards(), still = S.outputs.filter((o) => !E.into(o.id).length), pick = [...on, ...still, ...S.groups], sel = pick.find((x) => x.id === ui.show) || on[0] || still.find((o) => o.available) || still[0];
  if (!S.outputs.length) return `<div class="none">${icon('speaker')}<h1>No speakers yet</h1><p class="mut">Turn on a speaker in this network. It appears here by itself when the player finds it.</p><p class="btns">${btn('Add another output', act('open', 'addout'))}</p></div>`;
  const li = (x, cls, title, lines, end = '', wv = '') => `<li class="place ${cls} ${sel === x ? 'sel' : ''}"><button class="go" ${act('show', x.id)}>${cls === 'live' ? cover(x) : `<span class="blank">${icon(cls === 'grp' ? 'group' : 'speaker')}</span>`}<span><span class="name">${esc(title)}</span>${lines.map((l) => `<span class="what">${l}</span>`).join('')}</span></button>${end}${wv}</li>`;
  return `<div class="split"><section><div class="head"><h1>Rooms</h1>${btn('Add', act('open', 'add'), '', 'plus')}</div>
    ${on.length ? `<h2 class="sec">Playing or paused</h2><ul class="places">${on.map((x) => li(x, 'live', names(roomsOf(x)), [esc(soundName(x)), status(x)], playBtn(x, 'line'), wave(x))).join('')}</ul>` : `<p class="mut" style="margin-block-end:1rem">Nothing plays yet. Tap ${icon('play').replace('class="i"', 'class="i in"')}<span class="sr">Play</span> beside a room and choose the music.</p>`}
    ${still.length ? `<h2 class="sec">Quiet</h2><ul class="places">${still.map((o) => li(o, 'still', o.name, [placeLine(o)], o.available ? round('play', `Play in ${o.name}`, act('pick', o.id), 'pri') : '')).join('')}</ul>` : ''}
    <h2 class="sec">Groups</h2><ul class="places">${S.groups.map((g) => li(g, 'grp', g.name, [names(g.outputs.map(E.output))])).join('')}</ul><p style="padding-inline:.75rem;margin-block-start:.5rem">${btn('New group', act('open', 'group'), 'quiet', 'plus')}</p>
    </section><section class="pane" aria-label="Details">${detail(sel)}</section></div>`;
}
const detail = (x, sheet) => (S.groups.includes(x) ? group(x, sheet) : S.outputs.includes(x) ? quiet(x, sheet) : sound(x, sheet));
function board() {
  const sel = ui.sel && E.source(ui.sel), selOut = ui.sel && E.output(ui.sel), src = S.inputs;
  const left = (x, copy = '') => `<button class="node ${ui.sel === x.id ? 'sel' : ''}" aria-pressed="${ui.sel === x.id}" data-from${copy}="${x.id}" ${act('sel', x.id)}><span class="mark glyph" style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : x.player ? 'music' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${x.player && x.state === 'playing' ? esc(x.player.track) : soundLine(x)}</span></span></button>`;
  const right = (o) => {
    const b = E.bus(o.id), on = sel && E.find(sel.id, o.id), loop = sel && b && E.feeds(o.id, sel.id), busy = sel && !b && !on && E.into(o.id).length;
    const sub = loop ? 'Would feed itself' : b ? soundLine(b) : !o.available || !E.into(o.id).length ? placeLine(o) : (o.sync === 'in_sync' ? list(E.into(o.id).map((r) => esc(E.source(r.from).name))) : syncLine(o));
    const mk = !sel || loop ? '' : icon(on ? 'check' : busy ? 'mix' : 'plus');
    return `<button class="node ${sel && !loop ? 'ready' : ''} ${on ? 'yes' : ''} ${ui.sel === o.id ? 'sel' : ''} ${loop ? 'no' : ''}" ${loop ? 'disabled' : ''} aria-pressed="${sel ? !!on : ui.sel === o.id}" data-to="${o.id}" ${sel ? act('link', sel.id, o.id) : act('sel', o.id)}><span class="t"><b>${esc(o.name)}</b><span>${sub}</span></span><span class="mark">${mk}</span></button>`;
  };
  const midNode = (b) => (sel && sel.id !== b.id ? right(b).replace('data-to', `data-from="${b.id}" data-to`) : left(b).replace('data-from', `data-to="${b.id}" data-from`));
  const free = sel ? S.outputs.filter((o) => o.available && !E.into(o.id).length) : [];
  const dock = sel ? `<div class="dock"><span role="status"><b>${esc(sel.name)}</b> goes to ${E.from(sel.id).length || 'nowhere yet'}${E.from(sel.id).length === 1 ? ' place' : E.from(sel.id).length ? ' places' : ''}. Tap where it should go.</span><span class="btns">${free.length > 1 ? btn(`All ${free.length} free`, act('linkfree', sel.id)) : ''}${isBus(sel) ? btn('Levels', act('mixer', sel.id), '', 'gear') : ''}${btn('Done', act('sel', ''))}</span></div>`
    : selOut ? `<div class="dock"><span><b>${esc(selOut.name)}</b> gets ${E.into(selOut.id).length ? list(E.into(selOut.id).map((r) => esc(E.source(r.from).name))) : 'nothing yet'}.</span><span class="btns">${btn('Levels', act('mixer', selOut.id), '', 'gear')}${btn('Done', act('sel', ''))}</span></div>` : '';
  return `<div class="head"><div><h1>Connections</h1><p>Tap a sound, then tap where it should go.</p></div><div class="btns">${btn('New mix', act('open', 'newmix'), '', 'mix')}${btn('Add', act('open', 'add'), '', 'plus')}</div></div>
    <div class="board three" id="board"><svg aria-hidden="true"></svg>
      <div class="col"><h2>Sounds</h2>${src.length ? src.map((x) => left(x)).join('') : '<p class="mut">No sounds yet. Add one, or play music.</p>'}${S.buses.length ? `<h2 class="slim" style="margin-block-start:.6rem">Mixes</h2>${S.buses.map((b) => `<div class="slim">${left(b)}</div>`).join('')}` : ''}</div>
      <div class="col wide"><h2>Mixes</h2>${S.buses.map(midNode).join('') || '<p class="mut">No mixes. A mix joins several sounds into a new one.</p>'}</div>
      <div class="col"><h2>Play on</h2>${S.outputs.map(right).join('')}${S.buses.length ? `<h2 class="slim" style="margin-block-start:.6rem">Into a mix</h2>${S.buses.map((b) => `<div class="slim">${right(b)}</div>`).join('')}` : ''}</div>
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
    if (x2 < x1) { x2 = c.right - box.left; d = `M${x1} ${y1}c34 0 34 ${y2 - y1} 0 ${y2 - y1}`; } else { const m = (x2 - x1) * 0.55; d = `M${x1} ${y1}C${x1 + m} ${y1} ${x2 - m} ${y2} ${x2} ${y2}`; }
    return `<path d="${d}" stroke="${color(r.from)}" class="${sel && r.from !== sel && r.to !== sel ? 'dim' : ''} ${r.mute || !sounding(E.source(r.from)) ? 'off' : ''}"/>`;
  }).join('');
}

// ---- music. `to` is a room, a group, a sound (all its rooms), or only:ROOM
const place = (to) => (!to ? '' : to.startsWith('only:') ? E.output(to.slice(5)).name : (E.output(to) || S.groups.find((g) => g.id === to))?.name || names(roomsOf(E.source(to))));
function offers(to) {
  const f = ui.find.toLowerCase(), has = (t) => t.toLowerCase().includes(f), hit = LIBRARY.filter((m) => has(`${m.title} ${m.by}`)), o = to && E.output(to.replace('only:', ''));
  const now = o ? cards().filter((x) => (x.player || isBus(x)) && has(soundName(x)) && !E.find(x.id, o.id)) : [], live = S.inputs.filter((x) => !x.player && has(x.name)).concat(o ? [] : S.buses);
  const row = (a, pic, t, sub, end) => `<li><button class="row" ${a}><span class="thumb">${pic}</span><span class="t"><b>${esc(t)}</b><span>${sub}</span></span>${end}</button></li>`, sec = (t, rows) => (rows.length ? `<section class="block"><h2>${t}</h2><ul class="rows" style="margin-block-start:.5rem">${rows.join('')}</ul></section>` : '');
  return `${sec('Playing now', now.map((x) => row(act('link', x.id, o.id), cover(x), soundName(x), `Join ${esc(names(roomsOf(x)))}`, icon('plus'))))}
    ${f ? '' : `<section class="block"><h2>Played lately</h2><div class="tiles" style="margin-block-start:.75rem">${LIBRARY.filter((m) => m.recent).map((m) => tile(m, to)).join('')}</div></section>`}
    ${sec('Live', live.map((x) => row(o ? act('link', x.id, o.id) : act('open', 'show', x.id), cover(x), x.name, x.state === 'waiting' ? soundLine(x) : isBus(x) ? soundLine(x) : 'Sending now', icon(o ? 'play' : 'go'))))}
    ${sec('Music and books', hit.map((m) => row(act('playhere', to || '', m.id), art(m.art), m.title, `${esc(m.by)}${m.kind === 'book' ? `, book${m.pos ? `, stopped at ${Math.floor(m.pos / 60)} min` : ''}` : ''}`, `<span class="mut">${clock(m.len)}</span>`)))}
    ${hit.length || live.length ? '' : `<p class="block mut">Nothing found for “${esc(ui.find)}”. Try fewer letters.</p>`}`;
}
const music = (to) => `${to ? shead(`Play in ${place(to)}`) : '<div class="head"><h1>Music</h1></div>'}<div class="field"><label class="sr" for="find">Search</label><input id="find" type="search" placeholder="Search music, books and artists" value="${esc(ui.find)}" data-in="find" data-k="find"></div>${offers(to)}`;

// ---- sheets
export const shead = (title) => `<div class="shead">${ui.sheet.length > 1 ? round('back', 'Back', act('back')) : ''}<h1 id="sheet-title" tabindex="-1">${esc(title)}</h1>${round('x', 'Close', act('close'), 'line')}</div>`;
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
  where: (m) => { const x = LIBRARY.find((y) => y.id === m); return `${shead(x.title)}<p class="mut">Where should it play?</p><ul class="rows block">${[...S.groups, ...S.outputs.filter((o) => o.available)].map((o) => `<li><button class="row" ${act('playhere', o.id, m)}>${icon(o.outputs ? 'group' : 'speaker')}<span class="t"><b>${esc(o.name)}</b><span>${o.outputs ? esc(names(o.outputs.map(E.output))) : placeLine(o)}</span></span>${icon('play')}</button></li>`).join('')}</ul>`; },
  together: (id, m) => { const x = E.source(id), os = roomsOf(x), go = (to) => (m ? act('playhere', to, m, 1) : act('swappick', to)); return `${shead(`${names(os)} play together`)}<p>What you choose replaces ${esc(soundName(x))}. Where should it play?</p><div class="stack block">${btn(os.length === 2 ? 'In both rooms' : `In all ${os.length} rooms`, go(x.id), 'pri')}${os.slice(0, 4).map((o) => btn(`Only in ${esc(o.name)}`, go(`only:${o.id}`))).join('')}${btn('Change nothing', act('back'), 'quiet')}</div>`; },
  busy: (what, id, by) => { const o = E.output(id), xs = [by].flat().map(E.source), p = xs[0].player; return `${shead(`${o.name} already has something`)}<p>${list(xs.map((x) => esc(soundName(x))))} ${xs[0].state === 'paused' ? `is paused there${p ? ` at ${Math.floor(p.pos / 60)} min` : ''}` : xs.length > 1 ? 'play there now' : 'plays there now'}.${p?.kind === 'book' ? ' Its place is kept.' : ''}</p><div class="stack block">${btn(`Play ${esc(what || 'the new one')} instead`, act('again', 'replace'), 'pri')}${btn('Play both together', act('again', 'mix'), '', 'mix')}${btn(`Leave ${esc(o.name)} as it is`, act('back'), 'quiet')}</div>`; },
  addto: (id) => `${shead(`Add to ${(E.source(id) || E.output(id)).name}`)}<ul class="rows">${[...S.inputs, ...S.buses].filter((x) => x.id !== id).map((x) => { const loop = E.bus(id) && E.feeds(id, x.id); return `<li><button class="row" ${loop || E.find(x.id, id) ? 'disabled' : ''} ${act('addto', x.id, id)}><span style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${loop ? 'Not possible: it would feed itself' : E.find(x.id, id) ? 'Already in' : soundLine(x)}</span></span>${loop ? '' : icon(E.find(x.id, id) ? 'check' : 'plus')}</button></li>`; }).join('')}</ul>`,
  newmix: () => `${shead('New mix')}<p class="mut">A mix joins sounds into a new one. You can play it anywhere, or use it in another mix.</p><form data-form="newmix" class="block"><div class="field"><label for="mn">Name</label><input id="mn" name="name" value="Mix ${S.buses.length + 1}" required maxlength="60"></div><fieldset><legend>What goes in</legend><div class="pick">${[...S.inputs, ...S.buses].map((x) => `<label><input type="checkbox" name="from" value="${x.id}"><span>${esc(x.name)}<small>${soundLine(x)}</small></span></label>`).join('')}</div></fieldset><button class="btn pri">Make the mix</button></form>`,
  group: () => `${shead('New group')}<p class="mut">A group is a name for rooms that you often use together.</p><form data-form="group" class="block"><div class="field"><label for="gn">Name</label><input id="gn" name="name" placeholder="Upstairs" required maxlength="60"></div><fieldset><legend>Rooms</legend><div class="pick">${S.outputs.map((o) => `<label><input type="checkbox" name="out" value="${o.id}"><span>${esc(o.name)}</span></label>`).join('')}</div></fieldset><button class="btn pri">Save group</button></form>`,
  full: () => `${shead('No room for more')}<div class="note warn">${icon('warn')}<p><strong>The music computer is at its limit.</strong>Everything that plays now goes on. Nothing was changed.</p></div><p class="block">To make room, stop a sound that nobody needs, or close a mix.</p><p class="btns block">${btn('OK', act('back'), 'pri')}</p>`,
  add: () => setupForm(null, 'in'), addout: () => setupForm(null, 'out'), kind: (k, d) => setupForm(k, d), secure: (st) => secure(st),
};

// ---- drawing, without losing the focus or a slider that is held
const note = (ic, t, p, b = '') => `<div class="note top-note" role="alert">${icon(ic)}<div><strong>${t}</strong><p>${p}</p>${b && `<p class="btns" style="margin-block-start:.6rem">${b}</p>`}</div></div>`;
let held = false, last = '', lastSheet = '';
function draw() {
  if (held) return;
  const k = document.activeElement?.dataset?.k, page = q('open');
  if (page === 'first' || page === 'pair') { if (!last) { last = 'x'; $('#app').innerHTML = `<main id="main" class="page">${page === 'first' ? first() : pair()}</main>`; } return; }
  const tabs = [['home', 'rooms', 'Rooms'], ['music', 'music', 'Music'], ['board', 'link', 'Connections'], ['settings', 'gear', 'Settings']], look = q('fault') === 'look';
  const body = { home, board, music: () => music(), settings: () => settings() }[ui.tab]();
  const html = `<header class="top"><span class="brand">${mark}Cassist</span><nav class="tabs" aria-label="Main">${tabs.map(([t, i, n]) => `<button ${ui.tab === t ? 'aria-current="page"' : ''} ${act('tab', t)}>${icon(i)}<span>${n}</span></button>`).join('')}</nav></header>
    <main id="main" tabindex="-1" class="${look ? 'look' : ''}">${ui.lost ? note('off', 'No connection to the player', 'Music may still be playing. This page tries again by itself.', btn('Try now', act('retry'))) + '<h2 class="sec">Last seen 2 min ago</h2>' : ''}${ui.unsure ? note('warn', 'Not sure if that worked', 'The player started again while you tapped Next in the Office. Below is how it is now.', btn('OK', act('sure'))) : ''}${look ? note('warn', 'This browser may only look', 'To control the rooms, pair it again with a code that allows it.') : ''}<div ${ui.lost ? 'inert' : ''}>${body}</div></main>`;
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
let timer; const toast = (text, undo) => { clearTimeout(timer); $('#toast').innerHTML = `<div><span>${text}</span>${undo ? '<button>Undo</button>' : ''}</div>`; if (undo) $('#toast button').onclick = () => { undo(); $('#toast').innerHTML = ''; }; timer = setTimeout(() => { $('#toast').innerHTML = ''; }, 6000); };
let asked = null;
const what = (c) => { const m = c.find((x) => x.play)?.play.id, f = c.find((x) => x.do === 'route')?.from; return m ? LIBRARY.find((x) => x.id === m).title : E.source(f) ? soundName(E.source(f)) : ''; };
function run(changes, done) {
  const a = E.apply(changes); if (a.accepted) { done?.(a); draw(); return a; }
  if (a.error.code === 'output_busy') { asked = [changes, done]; open('busy', what(changes), a.error.output, a.error.by); } else if (a.error.code === 'no_capacity') open('full');
  else toast(a.error.code === 'loop' ? 'Not possible: this mix would feed itself.' : 'That did not work. Nothing was changed.');
  return a;
}
const phone = () => !matchMedia('(min-width: 62rem)').matches;
const fresh = (o, m, ifBusy) => [{ do: 'createInput', inputKind: 'player', name: `${E.output(o).name} player`, ref: 'p' }, { do: 'route', from: 'ref:p', to: o, ifBusy }, { do: 'transport', input: 'ref:p', op: 'play', play: { id: m } }];
const askPlayer = (o, m, name, x) => { asked = [fresh(o, m), () => shown(o, name)]; open('busy', LIBRARY.find((y) => y.id === m).title, o, x.id); };
const shown = (o, name) => { const id = (E.output(o) ? E.into(o) : E.into(S.groups.find((g) => g.id === o).outputs[0])).at(-1).from; close(); ui.tab = ui.tab === 'board' ? 'board' : 'home'; ui.show = id; if (phone() && ui.tab === 'home') open('show', id); toast(`Playing in ${esc(name)}`); };
const DO = {
  tab: (t) => { ui.tab = t; ui.sel = null; ui.find = ''; scrollTo(0, 0); }, open, back, close, pick: (id) => { ui.find = ''; open('pick', id); }, mixer: (id) => open('mixer', id), sel: (id) => { ui.sel = ui.sel === id ? null : id; },
  show: (id) => { ui.show = id; if (phone()) open('show', id); }, retry: () => { ui.lost = false; toast('Connected again'); }, sure: () => { ui.unsure = false; },
  change: (id) => (roomsOf(E.source(id)).length > 1 ? open('together', id) : DO.pick(E.source(id).player ? id : `only:${roomsOf(E.source(id))[0].id}`)), swappick: (to) => { ui.sheet.pop(); DO.pick(to); },
  previous: (id) => run([{ do: 'transport', input: id, op: 'previous' }]),
  member: (g, o) => { const x = S.groups.find((y) => y.id === g); run([{ do: 'setGroup', group: g, outputs: x.outputs.includes(o) ? x.outputs.filter((y) => y !== o) : [...x.outputs, o] }]); },
  toggle: (id) => run([{ do: 'transport', input: id, op: E.source(id).state === 'playing' ? 'pause' : 'resume' }]), next: (id) => run([{ do: 'transport', input: id, op: 'next' }]),
  playhere: (to, m, sure) => {
    if (!to) return open('where', m);
    const only = to.startsWith('only:'), o = only ? to.slice(5) : E.source(to) ? roomsOf(E.source(to))[0].id : to, name = place(to), xs = E.into(o).map((r) => E.source(r.from));
    if (!sure && !only && !E.source(to) && E.output(o) && xs.length === 1) {   // chosen on the Music page: say what is there before it is replaced
      if (roomsOf(xs[0]).length > 1) return open('together', xs[0].id, m);
      if (xs[0].player) { return askPlayer(o, m, name, xs[0]); }
    }
    run(only ? fresh(o, m, 'replace') : [{ do: 'playHere', output: o, play: { id: m } }], () => shown(o, name));
  },
  link: (from, to) => {
    const r = E.find(from, to), n = (E.output(to) || E.bus(to)).name;
    if (!r) return run([{ do: 'route', from, to }], () => { ui.show = from; if (['pick', 'busy', 'show'].includes(ui.sheet.at(-1)?.[0])) { const [k, id] = ui.sheet.at(-1); if (k !== 'show' || id !== from) shown(to, n); } });
    run([{ do: 'unroute', from, to }], () => { if (!E.from(from).length && ui.sheet.at(-1)?.[0] === 'show') close(); toast(`Stopped in ${esc(n)}`, () => run([{ do: 'route', from, to, gain: r.gain, mute: r.mute, ifBusy: 'mix' }])); });
  },
  linkfree: (from) => run(S.outputs.filter((o) => o.available && !E.into(o.id).length).map((o) => ({ do: 'route', from, to: o.id })), (a) => toast(`Added to ${a.results.length} places`)),
  group: (from, g) => { const ids = S.groups.find((x) => x.id === g).outputs, all = ids.every((id) => E.find(from, id)); run(ids.filter((id) => all || !E.find(from, id)).map((to) => ({ do: all ? 'unroute' : 'route', from, to }))); },
  again: (how) => { const [c, done] = asked; ui.sheet.pop(); ui.moved = true; run(c.map((x) => (['route', 'playHere'].includes(x.do) ? { ...x, ifBusy: how } : x)), done); },
  stop: (id) => { const n = names(roomsOf(E.source(id))), was = E.source(id).state, rs = E.from(id).filter((r) => E.output(r.to)).map((r) => ({ ...r })); run(rs.map((r) => ({ do: 'unroute', from: id, to: r.to })), () => { close(); toast(`Stopped in ${esc(n)}`, () => run([...rs.map((r) => ({ do: 'route', from: id, to: r.to, gain: r.gain, mute: r.mute, ifBusy: 'mix' })), ...(E.source(id).player && was === 'playing' ? [{ do: 'transport', input: id, op: 'resume' }] : [])])); }); },
  mute: (from, to) => run([{ do: 'setRoute', from, to, mute: !E.find(from, to).mute }]), addto: (from, to) => run([{ do: 'route', from, to, ifBusy: 'mix' }], back),
  theme: (t) => { document.documentElement.dataset.theme = t; }, swap: (...s) => { ui.sheet.pop(); open(...s); },
  found: (kind, name) => { E.setup('in', kind, name); ui.sheet = []; ui.tab = 'board'; ui.sel = S.inputs.at(-1).id; toast(`${esc(name)} is ready. Now tap where it should go.`); },
};
document.addEventListener('click', (e) => { const b = e.target.closest('[data-act]'); if (b) { DO[b.dataset.act]?.(...JSON.parse(b.dataset.args)); draw(); } });
document.addEventListener('input', (e) => {
  const i = e.target, id = i.dataset.id; if (!i.dataset.in) return;
  if (i.type === 'range') i.style.setProperty('--v', `${((i.value - i.min) / (i.max - i.min)) * 100}%`);
  if (i.dataset.in === 'volume') { i.nextElementSibling.textContent = i.value; run([{ do: 'setVolume', output: id, volume: +i.value }]); }
  if (i.dataset.in === 'gvol') { const os = S.groups.find((g) => g.id === id).outputs.map(E.output), top = Math.max(...os.map((o) => o.volume), 1); i.nextElementSibling.textContent = i.value; run(os.map((o) => ({ do: 'setVolume', output: o.id, volume: Math.round((o.volume * i.value) / top) }))); }
  if (i.dataset.in === 'gain') { i.closest('.fader').querySelector('.db').textContent = db(+i.value); i.ariaValueText = db(+i.value); run([{ do: 'setRoute', from: id, to: i.dataset.toId, gain: +i.value }]); }
  if (i.dataset.in === 'seek') run([{ do: 'transport', input: id, op: 'seek', pos: +i.value }]);
  if (i.dataset.in === 'find') { const at = i.selectionStart; ui.find = i.value; draw(); const n = $('dialog[open] #find') || $('#find'); n.focus(); n.setSelectionRange(at, at); }
});
document.addEventListener('pointerdown', (e) => { if (e.target.type === 'range') held = true; });
for (const n of ['pointerup', 'pointercancel']) document.addEventListener(n, () => { if (held) { held = false; setTimeout(draw); } });
document.addEventListener('submit', (e) => {
  e.preventDefault(); const f = e.target, v = new FormData(f), id = f.dataset.id;
  if (f.dataset.form === 'fade') { if (v.get('out') === v.get('in')) return toast('Choose two different sounds.'); run([{ do: 'crossfade', to: id, out: v.get('out'), in: v.get('in'), ms: v.get('s') * 1000 }]); }
  if (f.dataset.form === 'newmix') run([{ do: 'createBus', name: v.get('name'), ref: 'm' }, ...v.getAll('from').map((x) => ({ do: 'route', from: x, to: 'ref:m' }))], (a) => { close(); ui.tab = 'board'; ui.sel = a.results[0].id; });
  if (f.dataset.form === 'group') { if (!v.getAll('out').length) return toast('Choose at least one room.'); run([{ do: 'createGroup', name: v.get('name'), outputs: v.getAll('out') }], back); }
  if (f.dataset.form === 'stream') { const n = v.get('name'); if (f.dataset.dir === 'in') DO.found(f.dataset.kind, n); else { E.setup('out', f.dataset.kind, n); close(); toast(`${esc(n)} is added.`); } }
  if (f.dataset.form === 'secure') { DO.swap('secure', 'working'); if (!Q.has('still')) setTimeout(() => ui.sheet.at(-1)?.[1] === 'working' && DO.swap('secure', 'ready'), 5000); }
  draw();
});
$('#sheet').addEventListener('cancel', (e) => { e.preventDefault(); back(); });
$('#sheet').addEventListener('click', (e) => { if (e.target.id === 'sheet') close(); });
addEventListener('resize', lines); document.fonts?.ready.then(lines);
if (!Q.has('still')) $('#proto').innerHTML = ['none', 'empty', 'home', 'studio'].map((w) => `<a href="?world=${w}">${w}</a>`).join('');
E.watch(draw);
for (const s of (q('open') || '').split(';')) if (s && !['first', 'pair'].includes(s)) ui.sheet.push(s.split(','));
draw();
