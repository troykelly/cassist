// Connections: everything that a router does. Three columns with lines from 48rem on; below that, first the sound, then where it goes.
import { icon } from './look.js';
import { E, S, ui, $, esc, act, btn, round, list, bdi, state, isBus, soundLine, sounding, roomsOf, gone, syncLine, color, freePlaces, message } from './app.js';

export const narrow = () => matchMedia('(max-width: 47.99rem)').matches;
// a mark tells sounds apart without colour: letters for sounds, numbers for mixes
export const markOf = (x) => { const k = S.buses.indexOf(x); return k >= 0 ? `${k + 1}` : String.fromCharCode(65 + (S.inputs.indexOf(x) % 26)); };
export const mk = (x, on) => `<span class="mk ${isBus(x) ? 'n' : ''} ${on ? 'on' : ''}" style="--c:${color(x.id)}" aria-hidden="true">${markOf(x)}</span>`;
const tag = (x, on) => `<span class="tag">${mk(x, on)}${bdi(x.name)}</span>`;
const thing = (id) => E.source(id) || E.output(id);
const waits = (x, o) => o.reason === 'not_found' && !x.player;   // live sound and mixes may wait for a speaker that is not found, never for one that another app uses

// what a place does now, and if not, why not
export function placeState(o) {
  const rs = E.into(o.id), xs = rs.map((r) => E.source(r.from));
  if (!o.available) return { silent: true, problem: true, text: rs.length ? state(o.reason === 'in_use' ? 'warn' : 'err', o.reason === 'in_use' ? 'warn' : 'off', o.reason === 'in_use' ? 'Silent. Used by another app' : 'Silent. Speaker not found') : gone(o), next: rs.length ? null : '' };
  if (!xs.length) return { silent: true, text: 'Nothing plays here' };
  const loud = rs.filter((r) => !r.mute && sounding(E.source(r.from)));
  if (!loud.length) {
    const r = rs[0], x = xs[0], w = xs.find((y) => y.state === 'waiting');
    return { silent: true, problem: !!w, cause: w || x, text: state('warn', w ? 'wait' : 'pause', `Silent. ${esc((w || x).name)} ${w ? 'sends nothing' : r.mute ? 'is muted here' : 'is paused'}`) };
  }
  const tags = `<span class="tags">${xs.map((x) => tag(x, ui.sel === x.id)).join('')}</span>`;
  return { text: o.sync === 'in_sync' ? tags : `${tags}${syncLine(o, true)}`, problem: ['joining', 'adjusting'].includes(o.sync) };
}
export const goes = (x) => {   // "plays on 2 places and goes into Main programme"
  const os = roomsOf(x), here = os.filter((o) => o.available), late = sounding(x) ? here.filter((o) => o.sync === 'joining').length : 0, n = here.length - late, miss = os.filter((o) => !o.available), mixes = E.from(x.id).map((r) => E.bus(r.to)).filter(Boolean);
  const verb = sounding(x) ? 'plays on' : 'is sent to';
  return [n ? `${verb} ${n} ${n === 1 ? 'place' : 'places'}` : '', late ? `is joining on ${late}${n ? ' more' : late === 1 ? ' place' : ' places'}` : '', mixes.length ? `goes into ${list(mixes.map((b) => bdi(b.name)))}` : '', miss.length ? `waits for ${list(miss.map((o) => bdi(o.name)))}` : ''].filter(Boolean).join(' and ') || 'goes nowhere yet';
};
const gets = (b) => { const xs = E.into(b.id).map((r) => E.source(r.from)); return xs.length ? `Gets ${list(xs.map((x) => tag(x)))}` : 'Nothing goes in yet'; };

function shown() {   // which cards the search, the filters and "only this sound" leave
  const f = ui.bfind.trim().toLowerCase(), has = (x) => `${x.name} ${x.player?.track || ''}`.toLowerCase().includes(f), next = (x) => S.routes.filter((r) => r.from === x.id || r.to === x.id).map((r) => thing(r.from === x.id ? r.to : r.from));
  let ok = (x) => !f || has(x) || (!narrow() && next(x).some(has));   // a phone has no lines that would explain a neighbour
  if (ui.filter) { const p = new Set(S.outputs.filter((o) => placeState(o)[ui.filter])); const a = ok; ok = (x) => a(x) && (S.outputs.includes(x) ? p.has(x) : (ui.filter === 'problem' && x.state === 'waiting') || next(x).some((y) => p.has(y)) || ui.sel === x.id); }
  const x = ui.only && E.source(ui.sel);
  if (x) { const set = new Set([x]), down = (y) => E.from(y.id).forEach((r) => { const t = thing(r.to); set.add(t); if (E.bus(r.to)) down(t); }), up = (y) => E.into(y.id).forEach((r) => { const t = E.source(r.from); set.add(t); up(t); }); down(x); up(x); const a = ok; ok = (y) => a(y) && set.has(y); }
  return ok;
}
const card = (x, cls, a, pic, sub, end = '', more = '') => `<button class="node ${cls}" ${a} ${more}>${pic}<span class="t"><b>${bdi(x.name)}</b><span class="sub">${sub}</span></span>${end}</button>`;
const src = (x, phone) => card(x, ui.sel === x.id ? 'sel' : '', act('sel', x.id), mk(x, ui.sel === x.id), isBus(x) ? `${gets(x)}${E.from(x.id).length || ui.sel === x.id ? '' : '. Goes nowhere yet'}` : x.player && x.state === 'playing' ? esc(x.player.track) : soundLine(x),
  phone ? `<span class="mark">${icon('go')}</span>` : '', `aria-pressed="${ui.sel === x.id}" data-from="${x.id}" data-to="${isBus(x) ? x.id : ''}"`);
function target(o, x) {   // where the chosen sound can go
  const b = E.bus(o.id), on = E.find(x.id, o.id), loop = b && E.feeds(o.id, x.id), busy = !b && !on && E.into(o.id).length, off = loop || (!on && !b && !o.available && !waits(x, o));
  const [ic, word] = loop ? ['', ''] : on ? [!b && o.available && o.sync === 'joining' && sounding(x) ? 'wait' : 'check', b ? 'Goes in' : !o.available ? 'Waits' : !sounding(x) ? 'Is sent here' : o.sync === 'joining' ? 'Joining' : 'Plays here'] : b ? ['plus', 'Put it in'] : !o.available ? (waits(x, o) ? ['wait', 'Play when it is back'] : ['', '']) : busy ? ['mix', 'Busy: asks first'] : ['plus', 'Play here'];
  return card(o, `ready ${on ? 'yes' : ''} ${off ? 'no' : ''}`, off ? 'disabled' : act('link', x.id, o.id), b ? mk(b) : '', loop ? 'Not possible: it would feed itself' : b ? gets(b) : placeState(o).text, `<span class="mark">${word && `<span class="word">${word}</span>`}${ic && icon(ic)}</span>`, `aria-pressed="${!!on}" data-to="${o.id}" ${b ? `data-from="${b.id}"` : ''}`);
}
const place = (o, phone) => card(o, ui.sel === o.id ? 'sel' : '', phone ? act('open', 'place', o.id) : act('sel', o.id), '', placeState(o).text, phone ? `<span class="mark">${icon('go')}</span>` : '', `aria-pressed="${ui.sel === o.id}" data-to="${o.id}"`);
const noPlace = (x) => (E.from(x.id).length ? 'Only into a mix. Tap a place below to play it there too.' : 'No place yet. Tap one below.');
const none = (t) => `<p class="mut empty">${t}</p>`;
const free = (x) => { const n = freePlaces().length; return n > 1 ? btn(`Play on ${n} free places`, act('linkfree', x.id), 'tone', 'plus') : ''; };

function targets(x, ok) {   // in use first, then what is free, then busy, then what cannot be reached
  const rank = (o) => (!o.available ? 2 : E.into(o.id).length ? 1 : 0), on = S.outputs.filter((o) => E.find(x.id, o.id)), rest = S.outputs.filter((o) => !E.find(x.id, o.id) && ok(o)).sort((a, b) => rank(a) - rank(b));
  return { on: on.map((o) => target(o, x)).join(''), rest: rest.map((o) => target(o, x)).join('') };
}
export function board() {
  const x = ui.sel && E.source(ui.sel), o = ui.sel && E.output(ui.sel), ok = shown(), phone = narrow(), t = x && targets(x, ok), mixes = S.buses.filter(ok);
  const chip = (k, n) => `<button class="chip ${ui.filter === k ? 'on' : ''}" aria-pressed="${ui.filter === k}" ${act('filter', k)}>${ui.filter === k ? icon('check') : ''}${n}</button>`;
  const tools = `<div class="tools"><div class="field"><label class="sr" for="bfind">Find a sound or a place</label><input id="bfind" type="search" placeholder="Find a sound or a place" value="${esc(ui.bfind)}" data-in="bfind" data-k="bfind"></div><div class="chips" role="group" aria-label="Show only">${chip('silent', 'Silent')}${chip('problem', 'Problems')}</div></div>`;
  if (phone && x) return `<div class="chosen"><div class="shead">${round('back', 'Back to all sounds', act('sel', ''), 'line')}<h1 id="goes" tabindex="-1">${mk(x, true)} ${bdi(x.name)}</h1></div><p>${cap(goes(x))}.${isBus(x) ? ` ${gets(x)}.` : ''}</p>
      <p class="btns">${free(x)}${isBus(x) ? btn('Levels', act('mixer', x.id), '', 'gear') : ''}</p>
      <h2 class="sec">Goes to</h2>${S.buses.filter((b) => E.find(x.id, b.id)).map((b) => target(b, x)).join('')}${t.on || (E.from(x.id).length ? '' : none(noPlace(x)))}<h2 class="sec">${t.on ? 'More places' : 'Places'}</h2>${t.rest || none('No other place.')}
      ${S.buses.some((b) => b !== x && !E.find(x.id, b.id)) ? `<h2 class="sec">Or put it into a mix</h2>${S.buses.filter((b) => b !== x && !E.find(x.id, b.id)).map((b) => target(b, x)).join('')}` : ''}<p class="btns block">${btn(isBus(x) ? 'Remove mix' : 'Remove sound', act('open', 'remove', x.id), 'quiet', 'trash')}</p></div>`;
  const top = `<div class="head"><div><h1>Sources and mixes</h1><p>Tap a sound, then tap where it should go.</p></div><div class="btns">${btn('New mix', act('open', 'newmix'), '', 'mix')}${btn('Add sound or place', act('open', 'addany'), '', 'plus')}</div></div>${tools}`;
  const nothing = none('Nothing found. Try fewer letters, or switch the filter off.');
  if (phone) {
    if (ui.bfind && !(ui.side === 'places' ? S.outputs : [...S.inputs, ...S.buses]).some(ok) && [...S.inputs, ...S.buses, ...S.outputs].some(ok)) ui.side = ui.side === 'places' ? 'sounds' : 'places';
    const seg = (k, n) => `<button aria-pressed="${ui.side === k}" ${act('side', k)}>${n}</button>`, a = S.inputs.filter(ok), c = S.outputs.filter(ok);
    return `${top}<div class="seg" role="group" aria-label="List">${seg('sounds', `Sounds and mixes (${a.length + mixes.length})`)}${seg('places', `Places (${c.length})`)}</div>
      <div class="list">${ui.side === 'places' ? c.map((y) => place(y, true)).join('') || nothing : `${a.map((y) => src(y, true)).join('')}${mixes.length ? `<h2 class="sec">Mixes</h2>${mixes.map((y) => src(y, true)).join('')}` : ''}` || nothing}</div>`;
  }
  const ps = o && placeState(o), pos = S.outputs.filter(ok);
  const bar = x ? `<div class="dock"><div class="bar"><p>${mk(x, true)} <b>${bdi(x.name)}</b> ${goes(x)}.${isBus(x) ? ` ${gets(x)}.` : ''}</p><p class="btns">${btn(isBus(x) ? 'Remove mix' : 'Remove sound', act('open', 'remove', x.id), 'far', 'trash')}${free(x)}${btn(ui.only ? 'Show everything' : isBus(x) ? 'Show only this mix' : 'Show only this sound', act('only'), '')}${isBus(x) ? btn('Levels', act('mixer', x.id), '') : ''}${btn('Done', act('sel', ''), 'pri')}</p></div>${message()}</div>`
    : o ? `<div class="dock"><div class="bar"><p><b>${bdi(o.name)}</b>: ${ps.text}</p><p class="btns">${ps.cause ? btn(`Look at ${esc(ps.cause.name)}`, act('sel', ps.cause.id), '') : ''}${btn('Sounds and levels', act('open', 'place', o.id), '')}${btn('Done', act('sel', ''), 'pri')}</p></div>${message()}</div>` : '';
  return `${top}<div class="board ${x ? 'choosing' : ''}" id="board"><svg aria-hidden="true"></svg>
      <div class="col"><h2>Sounds</h2>${S.inputs.filter(ok).map((y) => src(y)).join('') || (S.inputs.length ? nothing : none('No sounds yet. Add one, or play music.'))}</div>
      <div class="col mid"><h2>${x ? 'Put it into a mix' : 'Mixes'}</h2>${mixes.map((b) => (x && b !== x ? target(b, x) : src(b))).join('') || none(S.buses.length ? 'No mix here.' : 'No mixes. A mix joins several sounds into a new one.')}</div>
      <div class="col">${x ? `<h2 id="goes" tabindex="-1">Goes to</h2>${t.on || none(noPlace(x))}<h2>${t.on ? 'More places' : 'Places'}</h2>${t.rest || none('No other place.')}` : `<h2>Places</h2>${pos.map((y) => place(y)).join('') || nothing}`}</div>
    </div>${bar}`;
}
const cap = (t) => t[0].toUpperCase() + t.slice(1);

// a line with round corners through given points
const poly = (p, r = 12) => p.map(([x, y], i) => {
  if (!i) return `M${x} ${y}`; if (i === p.length - 1) return `L${x} ${y}`;
  const cut = (a) => { const d = Math.hypot(a[0] - x, a[1] - y) || 1, k = Math.min(r, d / 2) / d; return [x + (a[0] - x) * k, y + (a[1] - y) * k]; }, a = cut(p[i - 1]), b = cut(p[i + 1]);
  return `L${a[0]} ${a[1]}Q${x} ${y} ${b[0]} ${b[1]}`;
}).join('');
export function lines() {
  const el = $('#board'); if (!el) return;
  const box = el.getBoundingClientRect(), W = box.width, rtl = document.documentElement.dir === 'rtl', sel = ui.sel;
  const at = (s) => { const e = el.querySelector(s); if (!e) return null; const q = e.getBoundingClientRect(), l = q.left - box.left; return { l: rtl ? W - l - q.width : l, r: rtl ? W - l : l + q.width, y: q.top - box.top + q.height / 2, t: q.top - box.top, b: q.bottom - box.top }; };
  const mid = [...el.querySelectorAll('.mid .node')].map((e) => at(`[data-from="${e.dataset.from}"]`)).filter(Boolean), low = mid.length ? Math.max(...mid.map((m) => m.b)) : 0, mc = mid[0];
  const rs = S.routes.filter((r) => el.querySelector(`[data-from="${r.from}"]`) && el.querySelector(`[data-to="${r.to}"]`)), spread = (all, r) => (all.length < 2 ? 0 : (all.indexOf(r) - (all.length - 1) / 2) * Math.min(7, 40 / all.length));
  let lane = 0, cross = 0; const quiet = [], strong = [], ends = [];
  for (const r of rs) {
    const a = at(`[data-from="${r.from}"]`), c = at(`[data-to="${r.to}"]`), y1 = a.y + spread(rs.filter((q) => q.from === r.from), r), y2 = c.y + spread(rs.filter((q) => q.to === r.to), r), fromMix = !!E.bus(r.from), toMix = !!E.bus(r.to);
    let d;
    const curve = (x1, ya, x2, yb) => { const m = (x2 - x1) * 0.5; return `C${x1 + m} ${ya} ${x2 - m} ${yb} ${x2} ${yb}`; };
    if (fromMix && toMix) {   // out on the right, back through the gap between two cards, and in on the left, where a mix takes its sound
      const down = c.t > a.t, gap = (down ? a.b + 8 : a.t - 8) + (cross % 3) * 3, k = 14 + (cross++ % 4) * 5;
      d = poly([[a.r, y1], [a.r + k, y1], [a.r + k, gap], [c.l - k, gap], [c.l - k, y2], [c.l, y2]], 9);
    } else if (fromMix || toMix || !mc) d = `M${a.r} ${y1}${curve(a.r, y1, c.l, y2)}`;
    else { const y = low + 16 + lane++ * 8; d = `M${a.r} ${y1}${curve(a.r, y1, mc.l, y)}L${mc.r} ${y}${curve(mc.r, y, c.l, y2)}`; }   // direct: below the last mix, never behind a card
    const on = sel && (r.from === sel || (r.to === sel && !E.bus(sel))), x = E.source(r.from), off = r.mute || !sounding(x);
    (on ? strong : quiet).push(`<path d="${d}" class="${on ? 'on' : ''} ${off ? 'off' : ''}" ${on ? `style="stroke:${color(r.from)}"` : ''}/>`);
    if (on) ends.push(`<g transform="translate(${(rtl ? W - c.l + 13 : c.l - 13).toFixed(1)} ${y2.toFixed(1)})" style="--c:${color(r.from)}"><rect x="-10" y="-10" width="20" height="20" rx="${fromMix ? 10 : 5}"/><text y="5">${markOf(x)}</text></g>`);
  }
  const flip = rtl ? ` transform="matrix(-1 0 0 1 ${W} 0)"` : '';
  el.firstElementChild.innerHTML = `<g class="${sel ? 'back' : ''}"${flip}>${quiet.join('')}</g><g${flip}>${strong.join('')}</g>${ends.join('')}`;
  el.style.setProperty('--lanes', `${low + 16 + lane * 8 - (el.querySelector('.mid')?.getBoundingClientRect().bottom - box.top || 0)}px`);
}
