// Clickable prototype. Address options: world=none|empty|home|two|studio|crowded|names, theme=light|dark, dir=rtl, tab=home|music|board|settings,
// open=<screen>, show=<id>, sel=<id>, fault=lost|lostact|noanswer|full|joining|late|gone|waiting|quiet|restart|unsure|pending|look, still=1, bare=1
import { createEngine, LIBRARY } from './fake-engine.js';
import { icon, mark, art } from './look.js';
import { settings, pair, KINDS } from './setup.js';
import { board, lines, narrow } from './board.js';
import { home, music, waitWords } from './rooms.js';
import { SHEETS } from './sheets.js';

export const Q = new URLSearchParams(location.search), q = (k, d) => Q.get(k) || d;
const world = q('world', 'home'), fault = q('fault', '');
export const E = createEngine(world, { still: Q.has('still'), full: fault === 'full', fault }), S = E.s;
export const ui = { tab: q('tab', 'home'), show: q('show'), sel: q('sel'), first: [], only: Q.has('only'), filter: q('filter', ''), side: q('side', 'sounds'), bfind: q('bfind', ''), sheet: [], find: q('find', ''), msg: null, focus: '',
  lost: fault.startsWith('lost'), lostact: fault === 'lostact', unsure: fault === 'unsure', restart: fault === 'restart', look: fault === 'look', pending: fault === 'pending' ? 'p1-o5' : '' };
document.documentElement.dataset.theme = q('theme', matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
if (Q.has('dir')) document.documentElement.dir = q('dir');
export const $ = (s, el = document) => el.querySelector(s);
export const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
export const bdi = (s) => `<bdi>${esc(s)}</bdi>`;   // a name keeps its own direction and moves nothing beside it
export const clock = (s) => `${s >= 3600 ? `${Math.floor(s / 3600)}:` : ''}${String(Math.floor(s / 60) % 60).padStart(s >= 3600 ? 2 : 1, '0')}:${String(s % 60).padStart(2, '0')}`;
export const db = (g) => `${g > 0 ? '+' : g < 0 ? '−' : ''}${Math.abs(g / 10)} dB`;
export const act = (name, ...args) => `data-act="${name}" data-args="${esc(JSON.stringify(args))}" data-k="${esc(`${name}-${args.join('-')}`)}"`;
export const btn = (label, a, cls = '', ic = '') => `<button class="btn ${cls}" ${a}>${ic && icon(ic)}<span>${label}</span></button>`;
export const round = (ic, label, a, cls = '') => `<button class="round ${cls}" aria-label="${esc(label)}" ${a}>${icon(ic)}</button>`;
export const state = (kind, ic, text) => `<span class="state ${kind}">${icon(ic)}<span>${text}</span></span>`;
export const list = (a) => (a.length < 2 ? a.join('') : `${a.slice(0, -1).join(', ')} and ${a.at(-1)}`);
export const spoken = (t) => `${Math.floor(t / 60)} ${Math.floor(t / 60) === 1 ? 'minute' : 'minutes'} ${t % 60}`;
export const at = (p) => `${Math.floor(p.pos / 60)}\u00a0min`;
export const color = (id) => `var(--l${Math.max(0, [...S.inputs, ...S.buses].findIndex((x) => x.id === id)) % 6})`;

// ---- words for what there is. The same words as in the Android app
export const isBus = (x) => !!E.bus(x.id);
export const isLive = (x) => !x.player;   // a live sound or a mix
const kindName = (x) => KINDS[x.kind]?.short || 'Stream';
export const soundName = (x) => (x.player ? x.player.track : x.name);
export const sounding = (x) => (isBus(x) ? E.into(x.id).some((r) => !r.mute && sounding(E.source(r.from))) : x.state === 'playing');
export const pausedLine = (x) => state('', 'pause', `Paused${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`);
export function soundLine(x) {
  if (isBus(x)) return E.into(x.id).length ? `Mix of ${list(E.into(x.id).map((r) => bdi(E.source(r.from).name)))}` : 'Nothing goes in yet';
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (x.state === 'paused') return pausedLine(x);
  if (x.player) return x.state === 'stopped' ? 'Stopped' : bdi(x.player.by);
  return ui.tab === 'board' ? `${kindName(x)}, live` : 'Live';
}
export const syncLine = (o, short) => (ui.lost ? state('', 'sound', 'Was playing') : !o.available ? gone(o) : o.stuck ? state('warn', 'warn', short ? 'Still silent' : 'Still silent. It could not get in sync.') : {
  in_sync: state('good', 'check', 'In sync'), joining: state('warn', 'wait', short ? 'Joining. Silent' : 'Silent until in sync. At most 1\u00a0min'),
  adjusting: state('warn', 'wait', short ? 'Playing, not in sync yet' : 'Playing, still getting in sync'),
}[o.sync] || state('warn', 'warn', short ? 'Not known if in sync' : 'Playing. Not known if in sync'));
export const gone = (o) => (o.reason === 'in_use' ? state('warn', 'warn', 'Used by another app') : o.reason === 'not_taken' ? state('warn', 'warn', 'Silent since Cassist restarted') : state('err', 'off', `Not found for ${o.forMin}\u00a0min`));
export const helpFor = (o) => (o.reason === 'in_use' ? 'Stop the sound in the other app, then try again.' : 'Check that the speaker has power and Wi-Fi.');
export const roomsOf = (x) => S.outputs.filter((o) => E.find(x.id, o.id));   // always in the same order, also after Undo
export const names = (os) => (os.length > 2 ? `${os[0].name} and ${os.length - 1} more ${ui.tab === 'board' ? 'places' : 'rooms'}` : list(os.map((o) => o.name)));
export const freePlaces = () => S.outputs.filter((o) => o.available && !E.into(o.id).length);
export const shared = (o) => E.into(o.id).length > 1;   // two sounds together

// ---- a message with Undo. It stays until the next change or until somebody closes it
const say = (text) => { $('#live').textContent = text.replace(/<[^>]+>/g, ''); };
export const toast = (text, undo) => { ui.msg = { text, undo }; say(text + (undo ? ' You can undo this.' : '')); };
export const message = () => (ui.msg ? `<div class="msg"><p>${ui.msg.text}</p>${ui.msg.undo ? btn('Undo', act('undo'), '', 'undo') : ''}${ui.msg.again ? btn('Try again', act('oncemore'), '', '') : ''}${round('x', 'Close this message', act('hush'))}</div>` : '');
let lastMsg = '';
function showMsg() {   // inside the open sheet, inside the bar of Sources and mixes, or above the tabs: never under anything
  const el = $('#msg'), d = $('#sheet'), html = !d.open && $('.dock') ? '' : message(), to = d.open ? d : document.body;
  if (el.parentNode !== to) to.append(el);
  if (html !== lastMsg) { lastMsg = html; el.innerHTML = html; }
}

// ---- drawing, without losing the focus, and never under a finger
const note = (ic, t, p, b = '', cls = 'warn') => `<div class="note top-note ${cls}" role="alert">${icon(ic)}<div><strong>${t}</strong><p>${p}</p>${b && `<p class="btns">${b}</p>`}</div></div>`;
let held = false, last = '', lastSheet = '', acted = false;
export function draw() {
  if (held) return;
  const a = document.activeElement, keep = a?.dataset?.k ? `[data-k="${CSS.escape(a.dataset.k)}"]` : a?.id && a.id !== 'sheet' ? `#${a.id}` : '', page = q('open');
  if (page === 'pair') { if (!last) { last = 'x'; $('#app').innerHTML = `<main id="main" class="page">${pair()}</main>`; } return; }
  const tabs = [['home', 'rooms', 'Rooms'], ['music', 'music', 'Music'], ...(S.buses.length || S.inputs.some((x) => !x.player) ? [['board', 'link', 'Sources and mixes']] : []), ['settings', 'gear', 'Settings']];
  const body = { home, board, music: () => music(), settings }[ui.tab]();
  const html = `<header class="top"><span class="brand">${mark}Cassist</span><nav class="tabs" aria-label="Main">${tabs.map(([t, i, n]) => `<button ${ui.tab === t ? 'aria-current="page"' : ''} ${act('tab', t)}>${icon(i)}<span>${n}</span></button>`).join('')}</nav></header>
    <main id="main" tabindex="-1" class="${ui.look ? 'look' : ''}">${ui.lost ? note('off', 'Cannot reach Cassist at home.', `${ui.lostact ? 'The connection was lost when you added Bathroom. It is not known if that worked. ' : ''}Is this browser on your home Wi-Fi? The page tries again by itself. Last seen 2 min ago.`, btn('Try now', act('retry'))) : ''}
    ${ui.restart ? note('warn', 'Cassist restarted and the sound stopped.', 'Choose what to play.', btn('Close', act('sure'))) : ''}${ui.unsure ? note('warn', 'Not sure if that worked', 'The connection was lost when you tapped Next. Check what is playing before you tap again.', btn('Close', act('sure'))) : ''}
    ${ui.look ? note('info', 'This browser may only look', 'To control the rooms, it needs a code that allows it. Ask the person who manages Cassist.', '<a class="btn keep" href="?open=pair">Pair again</a>', 'info') : ''}<div ${ui.lost ? 'inert class="was"' : ''}>${body}</div></main>`;
  if (html !== last) { last = html; const y = $('.pane')?.scrollTop; $('#app').innerHTML = html; if (y && !ui.moved) $('.pane').scrollTop = y; }
  const d = $('#sheet'), top = ui.sheet.at(-1), sh = top ? SHEETS[top[0]](...top.slice(1)) : ''; let fresh = false;
  if (sh !== lastSheet) {
    fresh = !!sh && (!lastSheet || ui.moved); lastSheet = sh; const y = d.scrollTop; $('#sheet-in').innerHTML = sh;
    if (sh && !d.open) d.showModal(); if (!sh && d.open) d.close();
    d.scrollTop = fresh ? 0 : y;
  }
  ui.moved = false; showMsg(); if (ui.tab === 'board') lines();
  // where the focus goes: where an action sent it, else where it was, else to the part that changed
  const scope = d.open ? d : document, now = document.activeElement, find = (s) => (s ? $(s, scope) : null);
  if (ui.focus || fresh || !now || now === document.body || now === d) {
    const el = find(ui.focus) || (fresh && find('#sheet-title')) || find(keep) || (acted || d.open ? find('#sheet-title') || find('#goes') || (ui.show && find(`[data-k="show-${ui.show}"]`)) || find('#main') : null);
    el?.focus({ preventScroll: !ui.focus });
    if (el?.matches(':focus-visible') && !fresh) el.scrollIntoView({ block: 'nearest' });   // with the keyboard the focus is always in view; a finger never makes the page jump
  }
  ui.focus = ''; acted = false;
}
export const open = (...s) => { ui.sheet.push(s); ui.moved = true; draw(); };
const back = () => { ui.sheet.pop(); ui.moved = true; draw(); }, close = () => { ui.sheet = []; };

// ---- changes
const phone = () => !matchMedia('(min-width: 62rem)').matches;
let asked = null;
const what = (c) => { const m = c.find((x) => x.play)?.play.id, f = c.find((x) => x.do === 'route')?.from; return m ? LIBRARY.find((x) => x.id === m).title : E.source(f) ? soundName(E.source(f)) : ''; };
let silent = fault === 'noanswer';   // the first tap gets no answer: only what the state shows is said, never that it did not happen
function run(changes, done) {
  if (silent && changes[0].do === 'transport') { silent = false; const x = E.source(changes[0].input); ui.msg = { text: `Cassist did not answer in time. ${bdi(soundName(x))} ${x.state === 'playing' ? 'still plays' : 'is still paused'}.`, again: () => run(changes, done) }; say(ui.msg.text); return; }
  const a = E.apply(changes);
  if (a.accepted) { if (changes.some((c) => !['setVolume', 'setRoute'].includes(c.do))) ui.msg = null; done?.(a); acted = true; draw(); return a; }
  if (a.error.code === 'output_busy') { asked = [changes, done]; open('busy', what(changes), a.error.output, a.error.by); } else if (a.error.code === 'no_capacity') open('full');
  else toast(a.error.code === 'loop' ? 'Not possible: this mix would feed itself.' : 'That did not work. Nothing was changed.');
  return a;
}
// Undo goes back to the routes of before. Cassist can do that; it cannot bring back the music that a player had.
const snap = () => ({ routes: S.routes.map((x) => ({ ...x })), loud: S.inputs.filter((x) => x.player && x.state === 'playing').map((x) => x.id), ids: S.inputs.map((x) => x.id) });
const undoTo = (b) => () => {
  const same = (l, x) => l.some((y) => y.from === x.from && y.to === x.to);
  run([...S.routes.filter((x) => !same(b.routes, x)).map((x) => ({ do: 'unroute', from: x.from, to: x.to })), ...b.routes.filter((x) => !same(S.routes, x)).map((x) => ({ do: 'route', from: x.from, to: x.to, gain: x.gain, mute: x.mute, ifBusy: 'mix' })),
    ...S.inputs.filter((x) => !b.ids.includes(x.id)).map((x) => ({ do: 'remove', id: x.id })), ...b.loud.filter((id) => E.source(id)?.state === 'paused').map((id) => ({ do: 'transport', input: id, op: 'resume' }))], () => { if (ui.sheet.length && !SHEETS[ui.sheet[0][0]](...ui.sheet[0].slice(1))) close(); toast('Undone.'); });
};
// text is a function, because only after the change is it known whether a room really plays
const runU = (changes, text, done, lost) => { const b = snap(); return run(changes, (a) => { done?.(a); toast(typeof text === 'function' ? text(a) : text, lost ? null : undoTo(b)); }); };
const goTo = (id) => { close(); if (ui.tab === 'board') return; ui.tab = 'home'; ui.show = id; if (phone()) { ui.sheet = [['show', id]]; ui.moved = true; } else ui.focus = '#pane-title'; };
// what is true for this sound in this room right now
export function nowWords(x, os) {
  const t = bdi(soundName(x)), here = os.filter((o) => o.available), miss = os.find((o) => !o.available), n = (l) => esc(names(l));
  if (!here.length) return waitWords(x, miss);
  if (x.state === 'paused') return `${n(os)} added. Press Play to start.`;
  if (!sounding(x)) return `${n(os)} added. No sound is coming from ${t}.`;
  const slow = here.filter((o) => o.sync === 'joining'), ok = here.filter((o) => o.sync !== 'joining');
  return [ok.length ? `${t} now plays in ${n(ok)}.` : '', slow.length ? `${t} is joining in ${n(slow)}.` : '', miss ? waitWords(x, miss) : ''].filter(Boolean).join(' ');
}
export const touched = (ids) => [...S.inputs, ...S.buses].filter((y) => ids.some((id) => E.find(y.id, id)));
const enders = (ids, but) => touched(ids).filter((y) => y.player && y.id !== but && E.from(y.id).every((r) => ids.includes(r.to)));   // music that then plays nowhere
const stopThem = (ids, but) => enders(ids, but).map((y) => ({ do: 'transport', input: y.id, op: 'stop' }));
// what follows for a sound when something new takes these rooms: first what stops, then what goes on, then if it can come back
export function ends(y, ids) {
  const os = roomsOf(y), out = os.filter((o) => ids.includes(o.id)), rest = os.filter((o) => !ids.includes(o.id)), t = bdi(soundName(y)), where = out.length < os.length || os.length < 3 && out.length === 1 ? `in ${esc(names(out))}` : os.length === 2 ? 'in both rooms' : `in all ${os.length} rooms`;
  if (rest.length) return { text: `${t} stops ${where} and goes on in ${esc(names(rest))}.` };
  if (y.player) return { loss: true, text: `${t} ends ${where}${y.player.kind === 'book' ? `, at ${at(y.player)}` : ''}. You cannot go back to this point in it.` };
  return { text: `${t} ends ${where}. You can choose it again at any time.` };
}
export function result(ids, but) {
  if (!ids.length) return '<p class="mut">Choose a room.</p>';
  const out = touched(ids).filter((y) => y.id !== but).map((y) => ends(y, ids));
  return out.length ? `<div class="note ${out.some((e) => e.loss) ? 'warn' : ''}">${icon(out.some((e) => e.loss) ? 'warn' : 'info')}<p>${out.map((e) => e.text).join(' ')}</p></div>` : '';
}
const goText = (n) => (n > 1 ? `Play in ${n} rooms` : 'Play');
const DO = {
  tab: (t) => { ui.tab = t; ui.sel = null; ui.only = false; ui.find = ''; ui.focus = ''; scrollTo(0, 0); }, open, back, close, pick: (id) => { ui.find = ''; open('pick', id); }, mixer: (id) => open('mixer', id),
  undo: () => { const u = ui.msg?.undo; ui.msg = null; u?.(); }, oncemore: () => { const u = ui.msg?.again; ui.msg = null; u?.(); }, hush: () => { ui.msg = null; },
  show: (id) => { ui.show = id; if (phone()) open('show', id); }, retry: () => { ui.lost = ui.lostact = false; toast('Connected again.'); }, sure: () => { ui.unsure = ui.restart = false; },
  sel: (id, key) => {
    const old = ui.sel; ui.sel = old === id ? null : id || null; ui.only = false; ui.first = ui.sel ? E.from(ui.sel).map((r) => r.to) : [];
    if (narrow()) { scrollTo(0, 0); ui.focus = ui.sel ? '#goes' : `[data-k="sel-${old}"]`; } else if (ui.sel && key && E.source(ui.sel)) ui.focus = '#goes'; else if (!ui.sel) ui.focus = `[data-k="sel-${old}"]`;
  },
  only: () => { ui.only = !ui.only; }, filter: (k) => { ui.filter = ui.filter === k ? '' : k; }, side: (k) => { ui.side = k; },
  tick: (g) => { for (const id of S.groups.find((x) => x.id === g).outputs) { const b = $(`dialog input[value="${id}"]`); if (b && !b.disabled) b.checked = true; } tell($('dialog form')); },
  step: (id, by) => { const p = E.source(id).player; run([{ do: 'transport', input: id, op: 'seek', pos: Math.max(0, Math.min(p.len, p.pos + by)) }]); },   // in a book nobody loses the place with one tap
  previous: (id) => run([{ do: 'transport', input: id, op: 'previous' }]),
  toggle: (id) => {
    const x = E.source(id), os = roomsOf(x), miss = os.length && os.every((o) => !o.available);
    if (x.state !== 'playing' && miss) return toast(`${bdi(os[0].name)} is still not found. ${helpFor(os[0])}`);
    run([{ do: 'transport', input: id, op: x.state === 'playing' ? 'pause' : 'resume' }]);
  },
  replay: (id) => { const x = E.source(id), m = LIBRARY.find((y) => y.title === x.player.track); run([{ do: 'transport', input: id, op: 'play', play: { id: m.id } }], () => { ui.restart = false; toast(nowWords(x, roomsOf(x))); }); },
  next: (id) => run([{ do: 'transport', input: id, op: 'next' }]),
  playhere: (to, m) => {
    const x = LIBRARY.find((y) => y.id === m), o = E.output(to), g = S.groups.find((h) => h.id === to), cur = x.kind === 'book' && S.inputs.find((y) => y.player?.track === x.title && roomsOf(y).length);
    if (o && cur && !E.find(cur.id, to)) return open('join', cur.id, to);   // the book is open in another room: move it, or play it in both
    if (!(o || g) || (o ? [to] : g.outputs).some((id) => E.into(id).length || !E.output(id).available)) return open('where', m, to);
    run([{ do: 'playHere', output: to, play: { id: m } }], (a) => { const p = E.source(a.results[0].id); goTo(p.id); toast(nowWords(p, roomsOf(p))); });
  },
  link: (from, to, sure) => {
    const x = E.source(from), o = E.output(to), n = bdi((o || E.bus(to)).name), t = bdi(soundName(x)), a = bdi(x.name), last = E.from(from).length === 1;
    if (E.find(from, to)) return runU([{ do: 'unroute', from, to }], !o ? `${a} no longer goes into ${n}.` : last && x.player ? `${t} is paused. No room plays it.` : `${t} stopped in ${n}.`);
    if (!o && isBus(x) && !sure) return open('into', from, to);
    runU([{ do: 'route', from, to }], () => (!o ? `${a} now goes into ${n}.` : nowWords(x, [o])), () => { const top = ui.sheet.at(-1); if (top && !(top[0] === 'show' && top[1] === from)) goTo(from); else if (ui.tab === 'home') ui.show = from; });
  },
  move: (from, to) => {
    const x = E.source(from), old = roomsOf(x), o = E.output(to);
    if (E.into(to).length) return open('moveask', from, to);
    runU([{ do: 'route', from, to }, ...old.map((r) => ({ do: 'unroute', from, to: r.id }))], () => (x.state === 'paused' ? `${bdi(soundName(x))} moved to ${bdi(o.name)}. It is still paused.` : nowWords(x, [o])), () => goTo(from));
  },
  linkfree: (from) => { const os = freePlaces(), x = E.source(from); runU(os.map((o) => ({ do: 'route', from, to: o.id })), () => (ui.tab === 'board' ? `${bdi(x.name)} was sent to ${os.length} places.` : nowWords(x, os))); },
  group: (from, g) => { const os = S.groups.find((x) => x.id === g).outputs.filter((id) => !E.find(from, id)); runU(os.map((to) => ({ do: 'route', from, to })), () => nowWords(E.source(from), os.map(E.output))); },
  anyway: (id) => { Object.assign(E.output(id), { stuck: false, sync: 'unknown' }); toast(`${bdi(E.output(id).name)} plays now, not in sync.`); },
  tryagain: (from, to) => {   // the same route once more: Cassist looks again whether the speaker is free
    const o = E.output(to), x = from && E.source(from);
    if (o.reason === 'not_taken') { Object.assign(o, { available: true, reason: null }); toast(nowWords(x, [o])); } else toast(`${bdi(o.name)} is still used by something else.`);
  },
  again: (how) => {
    const [c, done] = asked, [, , id, by] = ui.sheet.at(-1), lost = how === 'replace' ? stopThem([id]) : []; ui.sheet.pop(); ui.moved = true;
    const b = snap(), n = bdi(E.output(id).name), x = c.find((y) => y.do === 'route')?.from;
    run([...c.map((y) => (['route', 'playHere'].includes(y.do) ? { ...y, ifBusy: how } : y)), ...lost], (a) => {
      done?.(a); const s = E.source(x), old = [by].flat().map((i) => bdi(soundName(E.source(i))));
      toast(how === 'mix' && s ? `${list([bdi(soundName(s)), ...old])} ${E.output(id).sync === 'joining' ? 'are joining' : 'play together'} in ${n}.` : s ? nowWords(s, [E.output(id)]) : `Changed in ${n}.`, lost.length ? null : undoTo(b));
    });
  },
  pauseback: (id) => run([{ do: 'transport', input: id, op: 'pause' }], () => { ui.sheet.pop(); ui.moved = true; toast(`${bdi(soundName(E.source(id)))} is paused.`); }),
  stop: (id, sure) => {
    const x = E.source(id), os = roomsOf(x); if (x.player && !sure) return open('stopask', id);
    if (!x.player) return runU(os.map((o) => ({ do: 'unroute', from: id, to: o.id })), `${bdi(soundName(x))} stopped in ${esc(names(os))}.`, close);
    const t = bdi(soundName(x)); run([{ do: 'transport', input: id, op: 'stop' }, ...os.map((o) => ({ do: 'unroute', from: id, to: o.id }))], () => { close(); toast(`${t} stopped in ${esc(names(os))}.`); });
  },
  remove: (id) => { const x = E.source(id), n = bdi(x.name); run([{ do: 'remove', id }], () => { close(); ui.sel = null; toast(`${n} is removed.`); }); },
  delgroup: (id) => { const g = S.groups.find((x) => x.id === id), n = bdi(g.name); run([{ do: 'remove', id }], () => { close(); ui.show = null; toast(`The group ${n} is deleted. What plays goes on.`); }); },
  stopfade: (to) => run([{ do: 'stopFade', to }], () => toast('The fade is stopped. Both sounds stay as loud as they are now.')),
  vol20: (id) => run([{ do: 'setVolume', output: id, volume: 20 }]), mute: (from, to) => run([{ do: 'setRoute', from, to, mute: !E.find(from, to).mute }]),
  addto: (from, to) => runU([{ do: 'route', from, to, ifBusy: 'mix' }], () => `${bdi(E.source(from).name)} now goes into ${bdi((E.source(to) || E.output(to)).name)}.`, () => ui.sheet.pop()),
  theme: (t) => { document.documentElement.dataset.theme = t; }, swap: (...s) => { ui.sheet.pop(); open(...s); }, seeboard: () => { close(); DO.tab('board'); }, seehome: () => { close(); DO.tab('home'); },
  found: (kind, name) => { E.setup('in', kind, name); ui.sheet = []; ui.tab = 'board'; ui.sel = null; DO.sel(S.inputs.at(-1).id, true); toast(`${bdi(name)} is ready. Now tap where it should go.`); },
};
document.addEventListener('click', (e) => { const b = e.target.closest('[data-act]'); if (b && !b.disabled) { acted = true; DO[b.dataset.act]?.(...JSON.parse(b.dataset.args), ...(b.dataset.act === 'sel' ? [e.detail === 0] : [])); draw(); } });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && ui.tab === 'board' && ui.sel && !$('#sheet').open) { DO.sel(''); draw(); } });
document.addEventListener('input', (e) => {
  const i = e.target, id = i.dataset.id; if (!i.dataset.in) return;
  if (i.type === 'range') i.style.setProperty('--v', `${((i.value - i.min) / (i.max - i.min)) * 100}%`);
  if (i.dataset.in === 'volume') { i.nextElementSibling.textContent = i.value; run([{ do: 'setVolume', output: id, volume: +i.value }]); }
  if (i.dataset.in === 'gvol') {   // from the values of before the drag, so that the proportion does not drift with rounding
    const os = S.groups.find((g) => g.id === id).outputs.map(E.output).filter((o) => o.available), b = ui.base;
    if (!b || os.some((o) => b.last[o.id] !== o.volume)) ui.base = { was: Object.fromEntries(os.map((o) => [o.id, o.volume])), last: {} };
    const was = ui.base.was, top = Math.max(...Object.values(was), 1); i.nextElementSibling.textContent = i.value;
    ui.base.last = Object.fromEntries(os.map((o) => [o.id, Math.min(100, Math.round((was[o.id] * i.value) / top))]));
    for (const o of os) for (const v of document.querySelectorAll(`[data-in="volume"][data-id="${o.id}"]`)) { const n = ui.base.last[o.id]; v.value = n; v.dataset.now = n; v.style.setProperty('--v', `${n}%`); v.nextElementSibling.textContent = n; }
    run(os.map((o) => ({ do: 'setVolume', output: o.id, volume: ui.base.last[o.id] })));
  }
  if (i.dataset.in === 'gain') { i.closest('.fader').querySelector('.db').textContent = db(+i.value); i.ariaValueText = db(+i.value); run([{ do: 'setRoute', from: id, to: i.dataset.toId, gain: +i.value }]); }
  if (i.dataset.in === 'simple') { i.nextElementSibling.textContent = i.value; run([{ do: 'setRoute', from: id, to: i.dataset.toId, ...(+i.value ? { mute: false, gain: Math.round(400 * Math.log10(i.value / 100)) } : { mute: true }) }]); }
  if (i.dataset.in === 'seek') i.closest('.seek').querySelector('span').textContent = clock(+i.value);   // sent only when it is let go
  if (i.dataset.in === 'find' || i.dataset.in === 'bfind') { const pos = i.selectionStart; ui[i.dataset.in] = i.value; draw(); const n = $(`dialog[open] #${i.id}`) || $(`#${i.id}`); n.focus(); n.setSelectionRange(pos, pos); }
});
function tell(f) {
  const ids = new FormData(f).getAll('out'); if (f.dataset.form === 'members') { $('#result').innerHTML = SHEETS.memberResult(f.dataset.id, ids); $('#go').disabled = !ids.length; return; }
  $('#result').innerHTML = result(ids, f.dataset.but); $('#go').disabled = !ids.length; if (f.dataset.form === 'where') $('#go span').textContent = goText(ids.length); else if (ids.length) $('#go span').textContent = `Move to ${names(ids.map(E.output))}`;
}
document.addEventListener('change', (e) => { const i = e.target, f = i.form; if (i.dataset.in === 'seek') { const x = E.source(i.dataset.id), was = x.player.pos, go = (pos) => ({ do: 'transport', input: x.id, op: 'seek', pos }); run([go(+i.value)], () => { if (x.player.kind === 'book') toast(`${bdi(soundName(x))} is now at ${at(x.player)}.`, () => run([go(was)], () => toast(`Back at ${at(x.player)}.`))); }); } if (['where', 'move', 'members'].includes(f?.dataset.form)) tell(f); });
// A finger on a slider: only a clear sideways movement changes it, from the value it has, so that nothing ever jumps. A scroll or a tap changes nothing.
let drag = null, quietUntil = 0;
const put = (i, v) => { const n = Math.round(v / (i.step || 1)) * (i.step || 1); if (+i.value !== n) { i.value = n; i.dispatchEvent(new Event('input', { bubbles: true })); } };
addEventListener('pointerdown', (e) => { const i = e.target; if (e.pointerType !== 'touch' || i.type !== 'range' || drag) return; e.preventDefault(); drag = { i, id: e.pointerId, x: e.clientX, y: e.clientY, was: +i.value, on: false }; }, true);
addEventListener('pointermove', (e) => {
  if (e.pointerId !== drag?.id) return; const { i } = drag, dx = e.clientX - drag.x;
  if (!drag.on) { if (Math.abs(dx) < 8 || Math.abs(dx) < 1.5 * Math.abs(e.clientY - drag.y)) return; drag.on = true; }
  put(i, Math.max(+i.min, Math.min(+i.max, drag.was + ((e.clientX - drag.x) / (i.clientWidth - 24)) * (i.max - i.min) * (getComputedStyle(i).direction === 'rtl' ? -1 : 1))));
}, true);
for (const n of ['pointerup', 'pointercancel']) addEventListener(n, (e) => {
  if (e.pointerId !== drag?.id) return; const { i, was, on } = drag; drag = null; quietUntil = performance.now() + 400;
  if (n === 'pointercancel') put(i, was); else if (on) i.dispatchEvent(new Event('change', { bubbles: true }));
}, true);
// what the browser itself would do with the finger is taken back before anybody hears it
for (const n of ['input', 'change']) addEventListener(n, (e) => { const i = e.target; if (i.type !== 'range') return; if (e.isTrusted && (drag || performance.now() < quietUntil)) { e.stopImmediatePropagation(); i.value = i.dataset.now ?? i.defaultValue; } else i.dataset.now = i.value; }, true);
document.addEventListener('pointerdown', () => { held = true; });
for (const n of ['pointerup', 'pointercancel']) document.addEventListener(n, () => { held = false; setTimeout(draw); });
document.addEventListener('submit', (e) => {
  e.preventDefault(); const f = e.target, v = new FormData(f), id = f.dataset.id; acted = true;
  if (f.dataset.form === 'fade') { if (v.get('out') === v.get('in')) return toast('Choose two different sounds.'), draw(); run([{ do: 'crossfade', to: id, out: v.get('out'), in: v.get('in'), ms: v.get('s') * 1000 }], () => { ui.focus = '#fading'; }); }
  if (f.dataset.form === 'newmix') run([{ do: 'createBus', name: v.get('name'), ref: 'm' }, ...v.getAll('from').map((x) => ({ do: 'route', from: x, to: 'ref:m' }))], (a) => { close(); ui.tab = 'board'; ui.sel = null; DO.sel(a.results[0].id, true); toast(`${bdi(v.get('name'))} is ready. Now tap where it should go.`); });
  if (f.dataset.form === 'where' || f.dataset.form === 'move') {
    const ids = v.getAll('out'), os = ids.map(E.output), t = touched(ids), y = t[0], mv = f.dataset.form === 'move' && E.source(f.dataset.but);
    const lost = stopThem(ids, mv?.id);
    if (mv) { const old = roomsOf(mv).filter((o) => !ids.includes(o.id)); runU([...ids.map((to) => ({ do: 'route', from: mv.id, to, ifBusy: 'replace' })), ...old.map((o) => ({ do: 'unroute', from: mv.id, to: o.id })), ...lost], () => (mv.state === 'paused' ? `${bdi(soundName(mv))} moved to ${esc(names(os))}. It is still paused.` : nowWords(mv, os)), () => goTo(mv.id), lost.length); }
    else if (t.length === 1 && y.player && lost.length && ids.every((i) => E.find(y.id, i))) run([{ do: 'transport', input: y.id, op: 'play', play: { id } }], () => { goTo(y.id); toast(nowWords(y, os)); });
    else runU([{ do: 'createInput', inputKind: 'player', name: `${os[0].name} player`, ref: 'p' }, ...ids.map((to) => ({ do: 'route', from: 'ref:p', to, ifBusy: 'replace' })), { do: 'transport', input: 'ref:p', op: 'play', play: { id } }, ...lost], (a) => nowWords(E.source(a.results[0].id), os), (a) => goTo(a.results[0].id), lost.length);
  }
  if (f.dataset.form === 'members') { const ids = v.getAll('out'), g = S.groups.find((x) => x.id === id), add = ids.filter((i) => !g.outputs.includes(i)), play = E.into(g.outputs[0]).length; run([...(play ? stopThem(add) : []), { do: 'setGroup', group: id, outputs: ids, name: v.get('name') }], () => { ui.sheet.pop(); ui.moved = true; ui.show = id; toast(`${bdi(v.get('name'))} is saved.`); }); }
  if (f.dataset.form === 'group') { if (!v.getAll('out').length) return toast('Choose at least one room.'), draw(); run([{ do: 'createGroup', name: v.get('name'), outputs: v.getAll('out') }], (a) => { goTo(a.results[0].id); toast(`${bdi(v.get('name'))} is saved.`); }); }
  if (f.dataset.form === 'stream') { const n = v.get('name'); if (f.dataset.dir === 'in') DO.found(f.dataset.kind, n); else { E.setup('out', f.dataset.kind, n); close(); toast(`${bdi(n)} is added.`); } }
  if (f.dataset.form === 'secure') { DO.swap('secure', 'working'); if (!Q.has('still')) setTimeout(() => ui.sheet.at(-1)?.[1] === 'working' && DO.swap('secure', 'ready'), 5000); }
  draw();
});
$('#sheet').addEventListener('cancel', (e) => { e.preventDefault(); acted = true; back(); });
$('#sheet').addEventListener('click', (e) => { if (e.target.id === 'sheet') { close(); draw(); } });
let size = narrow(); addEventListener('resize', () => { if (size !== narrow()) { size = narrow(); draw(); } lines(); }); document.fonts?.ready.then(lines);
if (!Q.has('still') && !Q.has('bare')) $('#proto').innerHTML = ['none', 'empty', 'home', 'two', 'studio', 'crowded', 'names'].map((w) => `<a href="?world=${w}">${w}</a>`).join('');
if (ui.sel) ui.first = E.from(ui.sel).map((r) => r.to);
if (Q.has('fade')) E.apply([{ do: 'crossfade', to: 'b1', out: 'i1', in: 'p1', ms: 10000 }]), S.routes.forEach((r) => { if (r.fade) r.fade.end -= 4000; });
E.watch(draw);
for (const s of (q('open') || '').split(';')) if (s && s !== 'pair') ui.sheet.push(s.split(','));
draw();
if (Q.has('msg')) { ui.msg = { text: q('msg'), undo: Q.has('undo') ? () => {} : null }; draw(); }
