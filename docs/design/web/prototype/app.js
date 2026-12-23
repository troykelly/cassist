// Clickable prototype. Address options: idea=a|b|c, world=empty|home|studio, theme=light|dark, open=<screen>, fault=lost|full, still=1
import { createEngine, LIBRARY } from './fake-engine.js';
import { icon, mark, art } from './look.js';
import { settings, setupForm, secure, first, pair, KINDS } from './setup.js';

const Q = new URLSearchParams(location.search), q = (k, d) => Q.get(k) || d;
const idea = q('idea', 'a'), world = q('world', 'home');
const E = createEngine(world, { still: Q.has('still'), full: q('fault') === 'full' }), S = E.s;
const ui = { tab: q('tab', idea === 'b' ? 'board' : 'home'), room: q('room', 'o1'), sel: q('sel'), sheet: [], lost: q('fault') === 'lost', find: '' };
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
  if (x.state === 'waiting') return state('warn', 'wait', x.reason === 'input_lost' ? `No signal for ${x.forMin} min` : 'Waiting for sound');
  if (x.state === 'paused') return state('', 'pause', 'Paused');
  if (x.player) return `${esc(x.player.by)}`;
  return x.state === 'stopped' ? 'Stopped' : `${kindName(x)}, live`;
}
const syncLine = (o) => ({
  joining: state('warn', 'wait', 'Joining. Silent for a moment'), adjusting: state('warn', 'wait', `Playing, but not in time yet. About ${o.syncMin} min`), unknown: state('', 'warn', 'Can’t check its timing'),
})[o.sync] || '';
function placeLine(o) {
  if (!o.available) return state('err', 'off', `Not found for ${o.forMin} min`);
  const rs = E.into(o.id); if (!rs.length) return 'Quiet';
  const xs = rs.map((r) => E.source(r.from)), x = xs[0];
  if (xs.length > 1) return list(xs.map((y) => esc(soundName(y))));
  if (x.state === 'waiting') return state('warn', 'wait', `${esc(x.name)} has no signal`);
  return (x.state === 'paused' ? state('', 'pause', `Paused: ${esc(soundName(x))}`) : esc(soundName(x)));
}
const cover = (x) => (x?.player ? art(x.player.art) : `<span class="blank" ${x ? `style="color:${color(x.id)}"` : ''}>${icon(!x ? 'speaker' : isBus(x) ? 'mix' : 'live')}</span>`);
const wave = (x) => `<span class="wave ${!x ? 'flat' : x.state === 'waiting' ? 'gap' : sounding(x) ? 'on' : 'flat'}" ${x ? `style="--c:${color(x.id)}"` : ''}></span>`;
const volume = (o) => `<div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${o.volume}" style="--v:${o.volume}%" aria-label="Volume, ${esc(o.name)}" data-in="volume" data-id="${o.id}" data-k="vol-${o.id}"><output>${o.volume}</output></div>`;
const playBtn = (x, cls = 'pri') => (x?.player ? round(x.state === 'playing' ? 'pause' : 'play', x.state === 'playing' ? `Pause ${x.player.track}` : `Play ${x.player.track}`, act('toggle', x.id), cls) : '');

// ---- one room
function room(o, sheet) {
  const rs = E.into(o.id), xs = rs.map((r) => E.source(r.from)), x = xs[0];
  const h = sheet ? shead(o.name) : `<div class="shead"><h1>${esc(o.name)}</h1>${rs.length ? btn('Stop here', act('stop', o.id), 'quiet') : ''}</div>`;
  let now = '';
  if (!o.available) now = `<div class="note err">${icon('off')}<p><strong>Cassist can’t find this speaker.</strong>Check that it has power and Wi-Fi. It plays again by itself when it is back.</p></div>`;
  if (rs.length === 1) {
    const p = x.player;
    now += `<div class="now"><div class="cover">${cover(x)}</div><div><h3>${esc(soundName(x))}</h3><p class="mut">${soundLine(x)}</p>${syncLine(o)}</div><div class="play">${p ? `
      <div class="seek"><input type="range" min="0" max="${p.len}" value="${p.pos}" style="--v:${(p.pos / p.len) * 100}%" aria-label="Position" aria-valuetext="${clock(p.pos)} of ${clock(p.len)}" data-in="seek" data-id="${x.id}" data-k="seek-${x.id}"><span>${clock(p.pos)}</span><span>${clock(p.len)}</span></div>
      <div class="btns">${playBtn(x, 'pri big')}${round('next', 'Next', act('next', x.id), 'line')}${btn('Change music', act('pick', o.id), '', 'music')}</div>` : `<div class="btns">${btn('Play something else', act('pick', o.id), '', 'music')}${isBus(x) ? btn('Open mix', act('mixer', x.id), '', 'gear') : ''}</div>`}</div></div>`;
  } else if (rs.length) {
    now += `<ul class="rows block">${xs.map((y) => `<li class="row"><div class="thumb">${cover(y)}</div><div class="t"><b>${esc(soundName(y))}</b><span>${soundLine(y)}</span></div></li>`).join('')}</ul><p class="btns block">${btn('Set levels', act('mixer', o.id), 'pri', 'gear')}${btn('Play something else', act('pick', o.id), '', 'music')}</p>`;
  } else now += `<section class="block"><h2>Play here</h2><div class="tiles" style="margin-block-start:.75rem">${LIBRARY.slice(0, 4).map((m) => tile(m, o.id)).join('')}</div><p class="btns" style="margin-block-start:1rem">${btn('See all music', act('pick', o.id), '', 'music')}</p></section>`;
  return `${h}${rs.length ? `${now}${volume(o)}` : `${volume(o)}${now}`}${rs.length === 1 ? also(x, o.id) : ''}
    ${rs.length ? `<p class="btns block">${sheet ? btn('Stop here', act('stop', o.id)) : ''}${rs.length === 1 ? btn('Levels and cross-fade', act('mixer', o.id), '', 'gear') : ''}</p>` : ''}`;
}
const tile = (m, o) => `<button class="tile" ${act('playhere', o || '', m.id)}>${art(m.art)}<b>${esc(m.title)}</b><span>${esc(m.by)}</span></button>`;
const sw = (label, sub, on, a, ic = 'speaker') => `<li><button class="row" role="switch" aria-checked="${on}" ${a}>${icon(ic)}<span class="t"><b>${esc(label)}</b><span>${sub}</span></span><span class="switch">${icon('check')}</span></button></li>`;
function also(x, not) {
  const others = S.outputs.filter((o) => o.id !== not && o.available);
  return `<section class="block"><div class="head"><h2>${not ? 'Play it in more rooms' : 'Play it in'}</h2></div>
    ${S.groups.length ? `<div class="chips" style="margin-block-end:.75rem">${S.groups.map((g) => { const all = g.outputs.every((id) => E.find(x.id, id)); return `<button class="chip" aria-pressed="${all}" ${act('group', x.id, g.id)}>${icon(all ? 'check' : 'group')}${esc(g.name)}</button>`; }).join('')}<button class="chip add" ${act('open', 'group')}>${icon('plus')}New group</button></div>` : ''}
    <ul class="rows">${others.map((o) => { const on = !!E.find(x.id, o.id), b = E.into(o.id).filter((r) => r.from !== x.id); return sw(o.name, on ? syncLine(o) || 'Playing this, in sync' : b.length ? `Plays ${esc(soundName(E.source(b[0].from)))}` : 'Quiet', on, act('link', x.id, o.id)); }).join('')}</ul></section>`;
}

// ---- the three ideas for the main screen
const addSound = () => btn('Add', act('open', 'add'), '', 'plus');
function ideaA() {
  const o = E.output(ui.room) || S.outputs[0], playing = S.outputs.filter((p) => E.into(p.id).some((r) => sounding(E.source(r.from)))).length;
  return `<div class="split"><section><div class="head"><div><h1>${playing ? 'Rooms' : 'Where shall it play?'}</h1><p>${playing ? `${playing} of ${S.outputs.length} playing` : 'Choose a room, then the music.'}</p></div>${addSound()}</div>
    <ul class="places">${S.outputs.map((p) => {
      const rs = E.into(p.id), x = rs[0] && E.source(rs[0].from), peers = x ? E.from(x.id).filter((r) => r.to !== p.id && E.output(r.to)).length : 0;
      const sync = rs.length && p.available ? syncLine(p) : '';
      return `<li class="place ${rs.length ? 'live' : ''}" data-room="${p.id}"><button class="go" ${act('room', p.id)}>${cover(x)}<span><span class="name">${esc(p.name)}</span><span class="what">${placeLine(p)}${peers && !sync ? `<span class="sr">, together with ${peers} more</span>` : ''}</span>${sync ? `<span class="what">${sync}</span>` : ''}</span></button>${!p.available ? '' : x ? playBtn(x, 'line') : round('play', `Choose music for ${p.name}`, act('pick', p.id), 'pri')}${rs.length ? wave(x) : ''}</li>`;
    }).join('')}</ul></section><section class="pane" aria-label="${esc(o.name)}">${room(o)}</section></div>`;
}
function ideaC() {
  const src = [...S.inputs, ...S.buses], here = (x) => E.from(x.id).filter((r) => E.output(r.to));
  const on = src.filter((x) => here(x).length).sort((a, b) => here(b).length - here(a).length), idle = src.filter((x) => !E.from(x.id).length), quiet = S.outputs.filter((o) => !E.into(o.id).length);
  return `<div class="head"><div><h1>${on.length ? 'Playing now' : 'It is quiet'}</h1></div>${btn('Play music', act('tab', 'music'), 'pri', 'play')}</div>
    <div class="bands">${on.map((x, k) => `<section class="band ${k ? '' : 'first'}">${cover(x)}<div><h2>${esc(soundName(x))}</h2><p class="mut">${soundLine(x)}</p></div>${playBtn(x) || (isBus(x) ? round('gear', `Levels of ${x.name}`, act('mixer', x.id), 'line') : '')}${wave(x)}
      <div class="chips">${here(x).map((r) => { const o = E.output(r.to); return `<button class="chip" ${act('room', o.id)}>${icon(o.available ? 'speaker' : 'off')}${esc(o.name)} <span class="mut">${o.available ? o.volume : 'not found'}</span></button>`; }).join('')}<button class="chip add" ${act('rooms', x.id)}>${icon('plus')}Room</button></div></section>`).join('')}</div>
    ${quiet.length ? `<section class="block"><h2>Quiet rooms</h2><div class="chips" style="margin-block-start:.75rem">${quiet.map((o) => `<button class="chip" ${act('room', o.id)}>${icon(o.available ? 'play' : 'off')}${esc(o.name)}${o.available ? '' : ' <span class="mut">not found</span>'}</button>`).join('')}</div></section>` : ''}
    <section class="block"><h2>Ready, but playing nowhere</h2><div class="chips" style="margin-block-start:.75rem">${idle.map((x) => `<button class="chip" ${act('rooms', x.id)}>${icon(isBus(x) ? 'mix' : 'live')}${esc(x.name)}</button>`).join('')}<button class="chip add" ${act('open', 'add')}>${icon('plus')}Add a sound</button></div></section>`;
}
function board() {
  const sel = ui.sel && E.source(ui.sel), selOut = ui.sel && E.output(ui.sel), src = S.inputs;
  const left = (x, copy = '') => `<button class="node ${ui.sel === x.id ? 'sel' : ''}" aria-pressed="${ui.sel === x.id}" data-from${copy}="${x.id}" ${act('sel', x.id)}><span class="mark glyph" style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : x.player ? 'music' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${x.player && x.state === 'playing' ? esc(x.player.track) : soundLine(x)}</span></span></button>`;
  const right = (o) => {
    const b = E.bus(o.id), on = sel && E.find(sel.id, o.id), loop = sel && b && E.feeds(o.id, sel.id), busy = sel && !b && !on && E.into(o.id).length;
    const sub = loop ? 'Would feed itself' : b ? soundLine(b) : !o.available || !E.into(o.id).length ? placeLine(o) : syncLine(o) || list(E.into(o.id).map((r) => esc(E.source(r.from).name)));
    const mk = !sel || loop ? '' : icon(on ? 'check' : busy ? 'mix' : 'plus');
    return `<button class="node ${sel && !loop ? 'ready' : ''} ${on ? 'yes' : ''} ${ui.sel === o.id ? 'sel' : ''} ${loop ? 'no' : ''}" ${loop ? 'disabled' : ''} aria-pressed="${sel ? !!on : ui.sel === o.id}" data-to="${o.id}" ${sel ? act('link', sel.id, o.id) : act('sel', o.id)}><span class="t"><b>${esc(o.name)}</b><span>${sub}</span></span><span class="mark">${mk}</span></button>`;
  };
  const midNode = (b) => (sel && sel.id !== b.id ? right(b).replace('data-to', `data-from="${b.id}" data-to`) : left(b).replace('data-from', `data-to="${b.id}" data-from`));
  const free = sel ? S.outputs.filter((o) => o.available && !E.into(o.id).length) : [];
  const dock = sel ? `<div class="dock"><span role="status"><b>${esc(sel.name)}</b> goes to ${E.from(sel.id).length || 'nowhere yet'}${E.from(sel.id).length === 1 ? ' place' : E.from(sel.id).length ? ' places' : ''}. Tap where it should go.</span><span class="btns">${free.length > 1 ? btn(`All ${free.length} free`, act('linkfree', sel.id)) : ''}${isBus(sel) ? btn('Levels', act('mixer', sel.id), '', 'gear') : ''}${btn('Done', act('sel', ''))}</span></div>`
    : selOut ? `<div class="dock"><span><b>${esc(selOut.name)}</b> gets ${E.into(selOut.id).length ? list(E.into(selOut.id).map((r) => esc(E.source(r.from).name))) : 'nothing yet'}.</span><span class="btns">${btn('Open', act('open', 'room', selOut.id))}${btn('Levels', act('mixer', selOut.id), '', 'gear')}${btn('Done', act('sel', ''))}</span></div>` : '';
  return `<div class="head"><div><h1>Connections</h1><p>Tap a sound, then tap where it should go.</p></div><div class="btns">${btn('New mix', act('open', 'newmix'), '', 'mix')}${addSound()}</div></div>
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

// ---- music
function music(to) {
  const f = ui.find.toLowerCase(), hit = LIBRARY.filter((m) => `${m.title} ${m.by}`.toLowerCase().includes(f)), o = to && E.output(to), live = S.inputs.filter((x) => !x.player && x.name.toLowerCase().includes(f)).concat(S.buses);
  const row = (m) => `<li><button class="row" ${act('playhere', to || '', m.id)}><span class="thumb">${art(m.art)}</span><span class="t"><b>${esc(m.title)}</b><span>${esc(m.by)}${m.kind === 'book' ? ', audiobook' : ''}</span></span><span class="mut">${clock(m.len)}</span></button></li>`;
  return `${o ? shead(`Play in ${o.name}`) : '<div class="head"><h1>Music</h1></div>'}
    <div class="field"><label class="sr" for="find">Search</label><input id="find" type="search" placeholder="Search music, books and artists" value="${esc(ui.find)}" data-in="find" data-k="find"></div>
    ${f ? '' : `<section class="block"><h2>Played lately</h2><div class="tiles" style="margin-block-start:.75rem">${LIBRARY.filter((m) => m.recent).map((m) => tile(m, to)).join('')}</div></section>`}
    ${live.length ? `<section class="block"><h2>Live sounds</h2><ul class="rows" style="margin-block-start:.5rem">${live.map((x) => `<li><button class="row" ${to ? act('link', x.id, to) : act('rooms', x.id)}><span class="mark" style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${soundLine(x)}</span></span></button></li>`).join('')}</ul></section>` : ''}
    ${['music', 'book'].map((k) => [k, hit.filter((m) => m.kind === k)]).filter(([, l]) => l.length).map(([k, l]) => `<section class="block"><h2>${k === 'book' ? 'Audiobooks' : 'All music'}</h2><ul class="rows" style="margin-block-start:.5rem">${l.map(row).join('')}</ul></section>`).join('')}
    ${hit.length || live.length ? '' : `<p class="block mut">Nothing found for “${esc(ui.find)}”. Try fewer letters.</p>`}`;
}

// ---- sheets
export const shead = (title) => `<div class="shead">${ui.sheet.length > 1 ? round('back', 'Back', act('back')) : ''}<h1 id="sheet-title" tabindex="-1">${esc(title)}</h1>${round('x', 'Close', act('close'), 'line')}</div>`;
function mixer(id) {
  const t = E.source(id) || E.output(id), rs = E.into(id), fading = rs.find((r) => r.fade), names = rs.map((r) => E.source(r.from));
  const others = [...S.inputs, ...S.buses].filter((x) => x.id !== id && !(E.bus(id) && E.feeds(id, x.id))), opt = (l, s) => l.map((x) => `<option value="${x.id}" ${x.id === s ? 'selected' : ''}>${esc(x.name)}</option>`).join('');
  const o = rs[0]?.from, i = rs[1]?.from || others.find((x) => x.id !== o)?.id;
  return `${shead(t.name)}<p class="mut">${E.bus(id) ? `This mix plays on ${E.from(id).length ? list(E.from(id).map((r) => esc((E.output(r.to) || E.bus(r.to)).name))) : 'nothing yet'}.` : 'How loud each sound is in this room.'}</p>
    <div class="block">${rs.map((r, k) => `<div class="fader"><div><h2>${esc(names[k].name)}</h2><span class="mut">${r.fade ? (r.fade.way === 'in' ? 'Fading in' : 'Fading out') : r.mute ? 'Muted' : soundLine(names[k])}</span></div><span class="db">${db(r.gain)}</span><button class="btn tog" aria-pressed="${r.mute}" aria-label="Mute ${esc(names[k].name)}" ${act('mute', r.from, r.to)}>${icon(r.mute ? 'mute' : 'vol')}${r.mute ? 'Muted' : 'Mute'}</button>
      <input type="range" min="-600" max="120" step="10" value="${r.gain}" style="--v:${((r.gain + 600) / 720) * 100}%" aria-label="Level of ${esc(names[k].name)}" aria-valuetext="${db(r.gain)}" data-in="gain" data-id="${r.from}" data-to-id="${r.to}" data-k="gain-${r.from}"><div class="scale" aria-hidden="true"><span>−60</span><span>−30</span><span>0</span><span>+12</span></div></div>`).join('') || '<p class="mut">Nothing goes in yet.</p>'}</div>
    <p class="btns">${btn('Add a sound', act('open', 'addto', id), '', 'plus')}</p>
    ${rs.length ? `<section class="block"><h2>Cross-fade</h2>${fading ? `<div class="note" style="margin-block-start:.75rem">${icon('mix')}<p><strong>Fading from ${esc(E.source(rs.find((r) => r.fade?.way === 'out')?.from)?.name || '')} to ${esc(E.source(rs.find((r) => r.fade?.way === 'in')?.from)?.name || '')}</strong>It goes on, even if you close this page.</p></div>` : `<form data-form="fade" data-id="${id}" style="margin-block-start:.75rem">
      <div class="field"><label for="fo">From</label><select id="fo" name="out">${opt(names, o)}</select></div><div class="field"><label for="fi">To</label><select id="fi" name="in">${opt(others, i)}</select></div>
      <fieldset><legend>How long</legend><div class="pick four">${[2, 5, 10, 30].map((s) => `<label><input type="radio" name="s" value="${s}" ${s === 5 ? 'checked' : ''}><span>${s} s</span></label>`).join('')}</div></fieldset><button class="btn pri">${icon('mix')}Start cross-fade</button></form>`}</section>` : ''}`;
}
const SHEETS = {
  room: (id) => room(E.output(id), true), pick: (id) => music(id), mixer,
  rooms: (id) => `${shead(E.source(id).name)}<p class="mut">${soundLine(E.source(id))}</p>${also(E.source(id))}`,
  where: (m) => { const x = LIBRARY.find((y) => y.id === m); return `${shead(x.title)}<p class="mut">Where shall it play?</p><ul class="rows block">${S.outputs.filter((o) => o.available).map((o) => `<li><button class="row" ${act('playhere', o.id, m)}>${icon('speaker')}<span class="t"><b>${esc(o.name)}</b><span>${placeLine(o)}</span></span>${icon('play')}</button></li>`).join('')}</ul>`; },
  busy: (chs, id, by) => `${shead(`${E.output(id).name} is already playing`)}<p>${list([by].flat().map((b) => esc(soundName(E.source(b)))))} plays there now. What would you like?</p><div class="stack block">${btn('Play the new one instead', act('again', 'replace'), 'pri')}${btn('Play both together', act('again', 'mix'), '', 'mix')}${btn('Leave it as it is', act('back'), 'quiet')}</div>`,
  addto: (id) => `${shead(`Add to ${(E.source(id) || E.output(id)).name}`)}<ul class="rows">${[...S.inputs, ...S.buses].filter((x) => x.id !== id).map((x) => { const loop = E.bus(id) && E.feeds(id, x.id); return `<li><button class="row" ${loop || E.find(x.id, id) ? 'disabled' : ''} ${act('addto', x.id, id)}><span style="color:${color(x.id)}">${icon(isBus(x) ? 'mix' : 'live')}</span><span class="t"><b>${esc(x.name)}</b><span>${loop ? 'Not possible: it would feed itself' : E.find(x.id, id) ? 'Already in' : soundLine(x)}</span></span>${loop ? '' : icon(E.find(x.id, id) ? 'check' : 'plus')}</button></li>`; }).join('')}</ul>`,
  newmix: () => `${shead('New mix')}<p class="mut">A mix joins sounds into a new one. You can play it anywhere, or use it in another mix.</p><form data-form="newmix" class="block"><div class="field"><label for="mn">Name</label><input id="mn" name="name" value="Mix ${S.buses.length + 1}" required maxlength="60"></div><fieldset><legend>What goes in</legend><div class="pick">${[...S.inputs, ...S.buses].map((x) => `<label><input type="checkbox" name="from" value="${x.id}"><span>${esc(x.name)}<small>${soundLine(x)}</small></span></label>`).join('')}</div></fieldset><button class="btn pri">Make the mix</button></form>`,
  group: () => `${shead('New group')}<p class="mut">A group is a name for rooms that you often use together.</p><form data-form="group" class="block"><div class="field"><label for="gn">Name</label><input id="gn" name="name" placeholder="Upstairs" required maxlength="60"></div><fieldset><legend>Rooms</legend><div class="pick">${S.outputs.map((o) => `<label><input type="checkbox" name="out" value="${o.id}"><span>${esc(o.name)}</span></label>`).join('')}</div></fieldset><button class="btn pri">Save group</button></form>`,
  full: () => `${shead('No room for more')}<div class="note warn">${icon('warn')}<p><strong>The music computer is at its limit.</strong>Everything that plays now goes on. Nothing was changed.</p></div><p class="block">To make room, stop a sound that nobody needs, or close a mix.</p><p class="btns block">${btn('OK', act('back'), 'pri')}</p>`,
  add: () => setupForm(null, 'in'), addout: () => setupForm(null, 'out'), kind: (k, d) => setupForm(k, d), secure: (st) => secure(st),
};

// ---- drawing, without losing the focus or a slider that is held
let held = false, last = '', lastSheet = '';
function draw() {
  if (held) return;
  const k = document.activeElement?.dataset?.k, page = q('open');
  if (page === 'first' || page === 'pair') { if (!last) { last = 'x'; $('#app').innerHTML = `<main id="main" class="page">${page === 'first' ? first() : pair()}</main>`; } return; }
  const tabs = [...(idea === 'b' ? [['board', 'link', 'Connections']] : [['home', idea === 'a' ? 'rooms' : 'sound', idea === 'a' ? 'Rooms' : 'Playing']]), ['music', 'music', 'Music'], ...(idea === 'b' ? [] : [['board', 'link', 'Connections']]), ['settings', 'gear', 'Settings']];
  const body = { home: idea === 'c' ? ideaC : ideaA, board, music: () => music(), settings: () => settings() }[ui.tab]();
  const html = `<header class="top"><span class="brand">${mark}Cassist</span><nav class="tabs" aria-label="Main">${tabs.map(([t, i, n]) => `<button ${ui.tab === t ? 'aria-current="page"' : ''} ${act('tab', t)}>${icon(i)}<span>${n}</span></button>`).join('')}</nav></header>
    <main id="main" tabindex="-1">${ui.lost ? `<div class="note warn" role="alert" style="margin-block-end:1rem">${icon('off')}<p><strong>No connection to the music computer</strong>The music may still be playing. You see what was last known. Cassist tries again by itself.</p></div>` : ''}<div ${ui.lost ? 'inert style="opacity:.6"' : ''}>${body}</div></main>`;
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
function run(changes, done) {
  const a = E.apply(changes); if (a.accepted) { done?.(a); draw(); return a; }
  if (a.error.code === 'output_busy') { asked = [changes, done]; open('busy', 0, a.error.output, a.error.by); } else if (a.error.code === 'no_capacity') open('full');
  else toast(a.error.code === 'loop' ? 'Not possible: this mix would feed itself.' : 'That did not work. Nothing was changed.');
  return a;
}
const phone = () => !matchMedia('(min-width: 62rem)').matches;
const DO = {
  tab: (t) => { ui.tab = t; ui.sel = null; ui.find = ''; scrollTo(0, 0); }, open, back, close, pick: (id) => { ui.find = ''; open('pick', id); }, mixer: (id) => open('mixer', id), rooms: (id) => open('rooms', id), sel: (id) => { ui.sel = ui.sel === id ? null : id; },
  room: (id) => { ui.room = id; if (idea !== 'a' || phone()) open('room', id); },
  toggle: (id) => run([{ do: 'transport', input: id, op: E.source(id).state === 'playing' ? 'pause' : 'resume' }]), next: (id) => run([{ do: 'transport', input: id, op: 'next' }]),
  playhere: (o, m) => { if (!o) return open('where', m); run([{ do: 'playHere', output: o, play: { id: m } }], () => { ui.room = o; close(); toast(`Playing in ${esc(E.output(o).name)}`); if (idea === 'a' && phone()) open('room', o); }); },
  link: (from, to) => { const r = E.find(from, to), n = (E.output(to) || E.bus(to)).name; if (r) run([{ do: 'unroute', from, to }], () => toast(`Removed from ${esc(n)}`, () => run([{ do: 'route', from, to, gain: r.gain, mute: r.mute, ifBusy: 'mix' }]))); else run([{ do: 'route', from, to }], () => { if (ui.sheet.at(-1)?.[0] === 'pick' || ui.sheet.at(-1)?.[0] === 'busy') back(); }); },
  linkfree: (from) => run(S.outputs.filter((o) => o.available && !E.into(o.id).length).map((o) => ({ do: 'route', from, to: o.id })), (a) => toast(`Added to ${a.results.length} places`)),
  group: (from, g) => { const ids = S.groups.find((x) => x.id === g).outputs, all = ids.every((id) => E.find(from, id)); run(ids.filter((id) => all || !E.find(from, id)).map((to) => ({ do: all ? 'unroute' : 'route', from, to }))); },
  again: (how) => { const [c, done] = asked; ui.sheet.pop(); ui.moved = true; run(c.map((x) => ({ ...x, ifBusy: how })), done); },
  stop: (id) => { const rs = E.into(id).map((r) => ({ ...r })); run(rs.map((r) => ({ do: 'unroute', from: r.from, to: id })), () => { close(); toast(`Stopped in ${esc(E.output(id).name)}`, () => run(rs.map((r) => ({ do: 'route', from: r.from, to: id, gain: r.gain, mute: r.mute, ifBusy: 'mix' })))); }); },
  mute: (from, to) => run([{ do: 'setRoute', from, to, mute: !E.find(from, to).mute }]), addto: (from, to) => run([{ do: 'route', from, to, ifBusy: 'mix' }], back),
  theme: (t) => { document.documentElement.dataset.theme = t; }, swap: (...s) => { ui.sheet.pop(); open(...s); },
  found: (kind, name) => { E.setup('in', kind, name); ui.sheet = []; ui.tab = 'board'; ui.sel = S.inputs.at(-1).id; toast(`${esc(name)} is ready. Now tap where it should go.`); },
};
document.addEventListener('click', (e) => { const b = e.target.closest('[data-act]'); if (b) { DO[b.dataset.act]?.(...JSON.parse(b.dataset.args)); draw(); } });
document.addEventListener('input', (e) => {
  const i = e.target, id = i.dataset.id; if (!i.dataset.in) return;
  if (i.type === 'range') i.style.setProperty('--v', `${((i.value - i.min) / (i.max - i.min)) * 100}%`);
  if (i.dataset.in === 'volume') { i.nextElementSibling.textContent = i.value; run([{ do: 'setVolume', output: id, volume: +i.value }]); }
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
if (!Q.has('still')) $('#proto').innerHTML = ['a', 'b', 'c'].map((i) => `<a href="?idea=${i}&world=${world}">Idea ${i.toUpperCase()}</a>`).join('') + ['empty', 'home', 'studio'].map((w) => `<a href="?idea=${idea}&world=${w}">${w}</a>`).join('');
E.watch(draw);
for (const s of (q('open') || '').split(';')) if (s && !['first', 'pair'].includes(s)) ui.sheet.push(s.split(','));
draw();
