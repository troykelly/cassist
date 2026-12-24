// Rooms and Music: what plays where, for everybody at home.
import { LIBRARY } from './fake-engine.js';
import { icon, art } from './look.js';
import { E, S, ui, esc, act, btn, round, list, bdi, state, clock, spoken, at, color, isBus, isLive, soundName, sounding, soundLine, syncLine, gone, helpFor, roomsOf, names, shared, pausedLine } from './app.js';

export const shead = (title) => `<div class="shead">${ui.sheet.length > 1 ? round('back', 'Back', act('back'), 'line') : ''}<h1 id="sheet-title" tabindex="-1">${bdi(title)}</h1>${round('x', 'Close', act('close'), 'line')}</div>`;
const head = (title, sheet) => (sheet ? shead(title) : `<div class="shead"><h1 id="pane-title" tabindex="-1">${bdi(title)}</h1></div>`);

// a speaker that cannot play now: what happens next, by the reason that Cassist gives
export function waitWords(x, o) {
  const n = bdi(o.name), t = bdi(soundName(x)), r = E.find(x.id, o.id);
  if (o.reason === 'in_use') return `Something else is using ${n}. Choose it again when it is free.`;
  if (o.reason === 'not_taken') return `Cassist restarted. Tap Try again to play ${t} here.`;
  if (isLive(x)) return `${n} is not found. ${t} will play there when it is back.`;
  if (x.state === 'playing' && roomsOf(x).some((y) => y !== o && y.available)) return `${n} is not found. It joins ${r?.lost ? 'again ' : ''}when it is back.`;
  return `${n} is not found. Press play when it is back.`;
}
// chosen and in order, but nobody hears it: the volume is 0, or the sound is muted in this room
const hush = (x, o) => (!o.available || !sounding(x) ? '' : E.find(x.id, o.id)?.mute ? 'Silent. The sound is muted here' : o.volume === 0 ? 'Silent. The volume is 0' : '');
const mutedAll = (x) => roomsOf(x).length > 0 && roomsOf(x).every((o) => hush(x, o));
function status(x) {
  if (ui.lost) return sounding(x) ? state('', 'sound', 'Was playing') : state('', 'pause', `Was paused${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`);
  const os = roomsOf(x), ok = os.filter((o) => o.available && o.sync === 'in_sync').length, miss = os.filter((o) => !o.available), stuck = os.find((o) => o.stuck);
  if (miss.length && miss.length === os.length) return miss[0].reason === 'not_found' ? state('err', 'off', `${bdi(miss[0].name)} is not found`) : gone(miss[0]);
  if (x.state === 'waiting') return state('warn', 'wait', 'Waiting for the sender');
  if (!sounding(x)) return x.state === 'paused' ? pausedLine(x) : x.state === 'stopped' ? 'Stopped' : 'Silent';
  if (miss.length) return state('err', 'off', `${bdi(miss[0].name)} is not found`);
  if (stuck) return state('warn', 'warn', `${bdi(stuck.name)} is silent`);
  if (mutedAll(x)) return state('warn', 'warn', os.length === 1 ? hush(x, os[0]) : 'Silent in all rooms');
  if (os.length === 1) return ['in_sync', 'unknown'].includes(os[0].sync) ? state('good', 'sound', 'Playing') : syncLine(os[0], true);
  if (ok === os.length) return state('good', 'check', 'Playing in sync');
  return os.every((o) => o.sync === 'unknown') ? state('warn', 'warn', 'Playing. Not known if in sync') : state('warn', 'wait', `${ok} of ${os.length} rooms in sync`);
}
function placeLine(o) {
  const xs = E.into(o.id).map((r) => E.source(r.from));
  if (!o.available) return ui.lost ? 'Was not available' : gone(o);
  if (!xs.length) return ui.lost ? 'Was not playing' : 'Nothing playing';
  return list(xs.map((x) => `${bdi(soundName(x))}${x.state === 'paused' ? ', paused' : x.state === 'waiting' ? ', waiting' : ''}`));
}
export { placeLine };
export const cover = (x) => (x.player ? art(x.player.art) : `<span class="live-pic" style="--c:${color(x.id)}">${icon(isBus(x) ? 'mix' : 'live')}</span>`);
const wave = (x) => `<span class="wave ${x.state === 'waiting' ? 'gap' : sounding(x) && !mutedAll(x) ? 'on' : 'flat'}" style="--c:${color(x.id)}"></span>`;
export const volume = (o) => `<div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${o.volume}" style="--v:${o.volume}%" aria-label="${esc(o.name)} volume" aria-valuetext="${o.volume} percent" data-in="volume" data-id="${o.id}" data-k="vol-${o.id}"><output>${o.volume}</output></div>`;
const playBtn = (x, big = '') => (x.player && x.state !== 'stopped' ? round(x.state === 'playing' ? 'pause' : 'play', `${x.state === 'playing' ? 'Pause' : 'Play'} ${x.player.track}${roomsOf(x).length ? ` in ${list(roomsOf(x).map((o) => o.name))}` : ''}`, act('toggle', x.id), `${x.state === 'playing' ? 'pri' : 'line'} ${big}`) : '');
export const step = (a, ic, t, sub, end) => `<li><button class="row" ${a}>${ic}<span class="t"><b>${bdi(t)}</b><span>${sub}</span></span>${end}</button></li>`;
const again = (x, o) => (['in_use', 'not_taken'].includes(o.reason) ? `<p class="btns">${btn('Try again', act('tryagain', x ? x.id : '', o.id), 'tone')}</p>` : '');

// ---- one sound and its rooms
function sound(x, sheet) {
  const os = roomsOf(x), p = x.player, rest = S.outputs.filter((o) => !os.includes(o)), n = os.length, others = (o) => E.into(o.id).map((r) => E.source(r.from)).filter((y) => y !== x);
  const on = (o) => {
    const sub = ui.lost ? status(x) : !o.available ? gone(o) : x.state === 'paused' ? 'Paused' : x.state === 'stopped' ? 'Stopped' : !sounding(x) ? 'Silent, waiting' : hush(x, o) ? state('warn', 'warn', hush(x, o)) : syncLine(o);
    return `<li><button class="row" role="switch" aria-checked="true" ${act('link', x.id, o.id)}><span class="t"><b><span class="sr">Play in </span>${bdi(o.name)}</b><span class="sr">,</span><span>${sub}${others(o).length ? `<span class="ln">Together with ${list(others(o).map((y) => bdi(soundName(y))))}</span>` : ''}</span></span><span class="switch">${icon('check')}</span></button>
      ${o.stuck ? `<p class="btns">${btn('Play anyway, not in sync', act('anyway', o.id), 'tone')}${btn('Take this room off', act('link', x.id, o.id), 'tone')}</p>` : ''}${!o.available && !ui.lost ? `<p class="mut">${waitWords(x, o)}</p>${again(x, o)}` : ''}${!ui.lost && hush(x, o) ? `<p class="btns">${E.find(x.id, o.id).mute ? btn('Sound on', act('mute', x.id, o.id), 'tone', 'vol') : btn('Set it to 20', act('vol20', o.id), 'tone', 'vol')}</p>` : ''}${o.available ? volume(o) : ''}</li>`;
  };
  const add = (o) => {
    if (ui.pending === `${x.id}-${o.id}`) return `<li class="row" aria-busy="true"><span class="t"><b>${bdi(o.name)}</b><span>${state('', 'work', 'Adding this room…')}</span></span></li>`;
    if (!o.available && !(o.reason === 'not_found' && (isLive(x) || sounding(x)))) return `<li class="row"><span class="t"><b>${bdi(o.name)}</b><span>${placeLine(o)}</span></span></li>`;
    return step(act('link', x.id, o.id), '', o.name, o.available ? `${placeLine(o)}${E.into(o.id).length ? '. Asks you first.' : ''}` : `${placeLine(o)}<span class="ln">If you add it, it plays when it is back</span>`, icon(E.into(o.id).length ? 'go' : 'plus'));
  };
  const grp = S.groups.filter((g) => !g.outputs.every((id) => E.find(x.id, id))), free = rest.filter((o) => o.available && !E.into(o.id).length);
  return `<div class="player">${head(soundName(x), sheet)}<div class="now"><div class="cover">${cover(x)}</div><div class="about"><p class="mut">${p ? bdi(p.by) : isBus(x) ? soundLine(x) : 'Live. It cannot be paused.'}</p><p class="where">${n ? esc(names(os)) : 'No room'}</p>${x.state === 'waiting' ? '' : `<p>${status(x)}</p>`}</div>${p && x.state !== 'stopped' ? `<div class="play">
      <div class="seek" dir="ltr"><input type="range" min="0" max="${p.len}" value="${p.pos}" style="--v:${(p.pos / p.len) * 100}%" aria-label="Position" aria-valuetext="${spoken(p.pos)} of ${spoken(p.len)}" data-in="seek" data-id="${x.id}" data-k="seek-${x.id}"><span>${clock(p.pos)}</span><span>${clock(p.len)}</span></div>
      <div class="btns ctl" dir="ltr">${p.kind === 'book' ? `${round('back30', 'Back 30 seconds', act('step', x.id, -30), 'line')}${playBtn(x, 'big')}${round('on30', 'Forward 30 seconds', act('step', x.id, 30), 'line')}` : `${round('prev', 'Previous', act('previous', x.id), 'line')}${playBtn(x, 'big')}${round('next', 'Next', act('next', x.id), 'line')}`}</div></div>` : ''}</div>
    ${!p && x.state === 'waiting' ? `<div class="note warn">${icon('wait')}<p><strong>No sound is coming from ${bdi(x.name)}.</strong>It will start again by itself.</p></div>` : ''}
    <p class="btns main">${n && p ? btn('Choose something else', act('pick', x.id), '', 'music') : ''}${isBus(x) ? btn('Levels of this mix', act('mixer', x.id), '', 'gear') : ''}</p>
    ${n ? `<section class="block"><h2>Rooms</h2><div class="box"><ul>${os.map(on).join('')}</ul><p class="btns all">${rest.some((o) => o.available) ? btn('Move to another room', act('open', 'move', x.id), 'tone', 'move') : ''}${btn(n > 1 ? 'Stop in all rooms' : 'Stop', act('stop', x.id), '', 'stop')}</p></div></section>` : ''}
    ${rest.length && !ui.lost ? `<section class="block" id="add"><h2>${n ? 'Add a room' : 'Choose a room'}</h2>${grp.length || free.length > 1 ? `<div class="chips">${free.length > 1 ? `<button class="chip" ${act('linkfree', x.id)}>${icon('plus')}Play in ${free.length} free rooms</button>` : ''}${grp.map((g) => `<button class="chip" ${act('group', x.id, g.id)}>${icon('group')}${bdi(g.name)}</button>`).join('')}</div>` : ''}
    <ul class="more">${[...rest].sort((a, b) => b.available - a.available).map(add).join('')}</ul></section>` : ''}
    ${n === 1 && !isBus(x) && !ui.lost ? `<p class="btns block">${btn('Levels and cross-fade', act('mixer', os[0].id), 'quiet', 'gear')}</p>` : ''}</div>`;
}
// ---- one room with two sounds together. 100 is unchanged, 50 is -12 dB, 0 is mute; a gain above 0 is shown as 100 and stays
const simple = (r) => (r.mute ? 0 : Math.min(100, Math.round(100 * 10 ** (r.gain / 400))));
function together(o, sheet) {
  const rs = E.into(o.id);
  return `<div class="player">${head(o.name, sheet)}<h2>${rs.length} sounds together</h2><p class="mut">These sliders set how loud each sound is beside the other. The volume of the whole room is below.</p><div class="box"><ul>${rs.map((r) => { const x = E.source(r.from), v = simple(r), also = roomsOf(x).filter((y) => y !== o); return `<li class="mixed"><div class="row"><span class="thumb">${cover(x)}</span><span class="t"><b>${bdi(soundName(x))}</b><span>${soundLine(x)}${also.length ? `<span class="ln">Also in ${esc(names(also))}</span>` : ''}</span></span>${playBtn(x)}</div>
      <div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${v}" style="--v:${v}%" aria-label="How loud ${esc(soundName(x))} is here" aria-valuetext="${v} percent" data-in="simple" data-id="${x.id}" data-to-id="${o.id}" data-k="simple-${x.id}"><output>${v}</output></div><p class="btns">${btn(`End ${bdi(soundName(x))} here`, act('link', x.id, o.id))}</p></li>`; }).join('')}</ul></div>
    <section class="block"><h2>Volume of the whole room</h2>${volume(o)}</section><p class="btns block">${btn('Choose something else', act('pick', o.id), '', 'music')}${btn('Levels and cross-fade', act('mixer', o.id), 'quiet', 'gear')}</p></div>`;
}
function quiet(o, sheet) {
  const why = o.available ? '' : o.reason === 'in_use' ? `<div class="note warn">${icon('warn')}<p><strong>Another app uses this speaker.</strong>${helpFor(o)} Cassist never takes a speaker away.</p></div>${again(null, o)}`
    : `<div class="note err">${icon('off')}<p><strong>Cassist cannot find this speaker.</strong>${helpFor(o)} It comes back here by itself.</p></div>`;
  return sheet && !why ? music(o.id) : `${head(o.name, sheet)}${why || `<p class="mut gap">${placeLine(o)}</p>${volume(o)}${offers(o.id)}`}`;
}
function group(g, sheet) {
  const os = g.outputs.map(E.output), xs = [...new Set(os.flatMap((o) => E.into(o.id).map((r) => r.from)))].map(E.source), here = os.filter((o) => o.available), top = Math.max(...here.map((o) => o.volume), 0);
  const line = (x) => { const inn = roomsOf(x).filter((o) => os.includes(o)), out = roomsOf(x).filter((o) => !os.includes(o)); return `<li class="row"><span class="thumb">${cover(x)}</span><span class="t"><b>${bdi(soundName(x))}</b><span>${inn.length === os.length ? 'In all rooms of this group' : `Only in ${esc(names(inn))}`}${out.length ? `, and in ${esc(names(out))}` : ''}<span class="ln">${status(x)}</span></span></span>${playBtn(x)}</li>`; };
  return `${head(g.name, sheet)}<p class="mut">Group of ${os.length} ${os.length === 1 ? 'room' : 'rooms'}.${xs.length ? '' : ' Nothing plays.'}</p>${xs.length ? `<ul class="box">${xs.map(line).join('')}</ul>` : ''}
    <p class="btns block">${btn('Choose music', act('pick', g.id), xs.length ? 'tone' : 'pri', 'music')}</p>
    <section class="block"><h2>Volume of the group</h2><p class="mut" id="gv">Changes all rooms together. A quieter room stays quieter.</p><div class="vol">${icon('vol')}<input type="range" min="0" max="100" value="${top}" style="--v:${top}%" aria-label="${esc(g.name)} volume" aria-describedby="gv" aria-valuetext="${top} percent" data-in="gvol" data-id="${g.id}" data-k="gvol-${g.id}"><output>${top}</output></div></section>
    <section class="block"><h2>Rooms in this group</h2><div class="box"><ul>${os.map((o) => `<li><div class="row"><span class="t"><b>${bdi(o.name)}</b><span>${placeLine(o)}</span></span></div>${o.available ? volume(o) : ''}</li>`).join('')}</ul></div></section>
    <p class="btns block">${btn('Change rooms in this group', act('open', 'members', g.id), '', 'group')}${btn('Delete this group', act('open', 'delgroup', g.id), 'quiet', 'trash')}</p>`;
}
export function detail(x, sheet) {
  if (S.groups.includes(x)) return group(x, sheet);
  if (S.outputs.includes(x)) return shared(x) ? together(x, sheet) : E.into(x.id).length ? sound(E.source(E.into(x.id)[0].from), sheet) : quiet(x, sheet);
  return sound(x, sheet);
}

// ---- the first screen: one card for each thing that plays, the music first, then its rooms. A room with two sounds has a card of its own. Then all other rooms, each once
export function home() {
  const own = (x) => roomsOf(x).filter((o) => !shared(o)), noRoom = S.inputs.filter((x) => x.player && x.state === 'paused' && !E.from(x.id).length);
  const on = [...S.inputs, ...S.buses].filter((x) => own(x).length), both = S.outputs.filter(shared), free = S.outputs.filter((o) => !E.into(o.id).length), other = free.filter((o) => o.available), no = free.filter((o) => !o.available);
  const pick = [...on, ...both, ...noRoom, ...free, ...S.groups], sel = pick.find((x) => x.id === ui.show) || on[0] || both[0] || other[0] || no[0];
  if (!S.outputs.length) return `<div class="none">${icon('work')}<h1>Looking for speakers</h1><p class="mut">Turn on a speaker that uses the same Wi-Fi.</p><p class="btns">${btn('Speaker not showing?', act('open', 'help'))}</p></div>`;
  const li = (x, cls, rooms, pic, title, lines, end = '', foot = '') => `<li class="place ${cls} ${sel === x ? 'sel' : ''}" data-rooms="${rooms.map((o) => o.id).join(' ')}"><button class="go" ${sel === x ? 'aria-current="true"' : ''} ${act('show', x.id)}>${pic}<span class="txt">${title}${lines.join('')}</span></button>${end}${foot}</li>`;
  const whatL = (t) => `<span class="what">${t}</span>`, glyph = (i) => `<span class="blank">${icon(i)}</span>`, nm = (t) => `<span class="name clip">${bdi(t)}</span>`;
  // a long name is cut after two lines, but "and 3 more rooms" never, because Pause acts on those rooms too
  const where = (os) => (os.length > 2 ? `<span class="wh"><span class="clip1">${bdi(os[0].name)}</span> and ${os.length - 1} more rooms</span>` : `<span class="wh clip">${esc(names(os))}</span>`);
  const foot = (x, t) => (ui.lost ? '' : `<span class="foot" aria-hidden="true">${x ? wave(x) : ''}<span>${t}</span>${icon('go')}</span>`);
  const one = (x) => {
    const os = own(x), more = both.filter((o) => E.find(x.id, o.id)), slim = isLive(x), miss = os.find((o) => !o.available), extra = more.length ? whatL(`Also heard in ${esc(names(more))}`) : '';
    const none = os.every((o) => !o.available), tell = miss && none && !ui.lost ? whatL(state(miss.reason === 'not_found' ? 'err' : 'warn', miss.reason === 'not_found' ? 'off' : 'warn', waitWords(x, miss))) : '';
    return li(x, `live ${slim ? 'slim' : ''} ${sounding(x) && !none && !mutedAll(x) && !ui.lost ? 'loud' : ''}`, os, cover(x), nm(soundName(x)), [where(os), tell || whatL(status(x)), extra, '<span class="sr">Rooms and volume</span>'], slim ? (ui.lost ? '' : `<span class="arrow">${icon('go')}</span>`) : playBtn(x), slim ? '' : foot(x, 'Rooms and volume'));
  };
  const two = (o) => li(o, 'live loud', [o], `<span class="live-pic two">${icon('sound')}</span>`, nm(`${E.into(o.id).length} sounds together`), [where([o]), whatL(list(E.into(o.id).map((r) => bdi(soundName(E.source(r.from)))))), '<span class="sr">Sounds and volume</span>'], '', foot(null, 'Sounds and volume'));
  const stray = (x) => li(x, 'live ask', [], cover(x), nm(soundName(x)), ['<span class="wh">No room</span>', whatL(pausedLine(x))], `<button class="btn tone" aria-label="Choose a room for ${esc(soundName(x))}" ${act('show', x.id)}><span>Choose a room</span></button>`);
  const cut = (x) => x.state === 'stopped' || own(x).every((o) => o.reason === 'not_taken'), stopped = on.filter(cut), now = on.filter((x) => !cut(x)), h = (t) => `<h2 class="sec">${t}</h2>`;
  return `<div class="split"><section><div class="head"><h1>Rooms</h1>${btn('Add speaker', act('open', 'addout'), '', 'plus')}</div>
    ${now.length || both.length || noRoom.length ? `${h(ui.lost ? 'Before the connection was lost' : 'Now')}<ul class="places">${now.map(one).join('')}${both.map(two).join('')}${noRoom.map(stray).join('')}</ul>` : ''}
    ${stopped.length ? `${h('Stopped by the restart')}<ul class="places">${stopped.map((x) => li(x, 'live ask', own(x), cover(x), nm(soundName(x)), x.state === 'stopped' ? [where(own(x)), whatL('Stopped')] : [where(own(x)), whatL(state('warn', 'warn', waitWords(x, own(x)[0])))], x.state !== 'stopped' ? `<button class="btn tone" ${act('tryagain', x.id, own(x)[0].id)}><span>Try again</span></button>` : `<span class="btns">${btn('Play again', act('replay', x.id), 'tone', 'play')}${btn('Choose music', act('pick', x.id), 'quiet', 'music')}</span>`)).join('')}</ul>` : ''}
    ${other.length ? `${h(on.length || both.length ? 'Other rooms' : 'Choose music for a room')}<ul class="places">${other.map((o) => li(o, 'still', [o], glyph('speaker'), nm(o.name), [whatL(placeLine(o))], `<button class="btn tone" aria-label="Choose music for ${esc(o.name)}" ${act('pick', o.id)}>${icon('music')}<span>Choose music</span></button>`)).join('')}</ul>` : ''}
    ${no.length ? `${h(ui.lost ? 'Not available then' : 'Not available now')}<ul class="places">${no.map((o) => li(o, 'still no', [o], glyph('speaker'), nm(o.name), [whatL(placeLine(o)), ui.lost ? '' : whatL(helpFor(o))], ui.lost ? '' : `<span class="arrow">${icon('go')}</span>`)).join('')}</ul>` : ''}
    ${h('Groups')}<ul class="places">${S.groups.map((g) => li(g, 'still grp', [], glyph('group'), nm(g.name), [whatL(esc(names(g.outputs.map(E.output))))], `<span class="arrow">${icon('go')}</span>`)).join('')}</ul><p>${btn('New group', act('open', 'group'), 'quiet', 'plus')}</p>
    </section><section class="pane" aria-label="Details">${detail(sel)}</section></div>`;
}

// ---- music. `to` is a room, a group, or a sound (all its rooms)
export const place = (to) => (!to ? '' : (E.output(to) || S.groups.find((g) => g.id === to))?.name || names(roomsOf(E.source(to))));
const tile = (m, to) => `<button class="tile" ${act('playhere', to || '', m.id)}>${art(m.art)}<b>${bdi(m.title)}</b><span>${bdi(m.by)}</span></button>`;
function offers(to) {
  const f = ui.find.trim().toLowerCase(), has = (t) => t.toLowerCase().includes(f), hit = LIBRARY.filter((m) => has(`${m.title} ${m.by}`)), o = to && (E.output(to) || (E.source(to) && roomsOf(E.source(to)).length === 1 && roomsOf(E.source(to))[0]));
  const now = o ? [...S.inputs, ...S.buses].filter((x) => roomsOf(x).length && (x.player || isBus(x)) && has(soundName(x)) && !E.find(x.id, o.id)) : [], live = S.inputs.filter((x) => !x.player && has(x.name) && !(o && E.find(x.id, o.id))).concat(o ? [] : S.buses.filter((b) => has(b.name)));
  const sec = (t, rows) => (rows.length ? `<section class="block"><h2>${t}</h2><ul class="rows">${rows.join('')}</ul></section>` : ''), row = (a, pic, t, sub, end) => step(a, `<span class="thumb">${pic}</span>`, t, sub, end);
  const whereNow = (x) => `${x.state === 'paused' ? 'Paused' : 'Playing'} in ${esc(names(roomsOf(x)))}${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}`;
  const book = (m) => { const x = m.kind === 'book' && S.inputs.find((y) => y.player?.track === m.title && roomsOf(y).length); return x ? whereNow(x) : `${bdi(m.by)}${m.kind === 'book' ? `, book${m.pos ? `, stopped at ${at(m)}` : ''}` : ''}`; };
  const empty = o && !E.into(o.id).length && o.available, busy = (m) => m.kind === 'book' && S.inputs.some((y) => y.player?.track === m.title && roomsOf(y).length);   // a triangle only where it starts at once
  return `${sec('Now', now.map((x) => row(act('open', 'join', x.id, o.id), cover(x), soundName(x), whereNow(x), icon('go'))))}
    ${f ? '' : `<section class="block"><h2>Played lately</h2><div class="tiles">${LIBRARY.filter((m) => m.recent).map((m) => tile(m, to)).join('')}</div></section>`}
    ${sec('Live', live.map((x) => row(o ? act('link', x.id, o.id) : act('open', 'show', x.id), cover(x), x.name, x.state === 'waiting' || isBus(x) ? soundLine(x) : 'Sending now', icon(empty && x.state === 'playing' ? 'play' : 'go'))))}
    ${sec('Music and books', hit.filter((m) => f || !m.recent).map((m) => row(act('playhere', to || '', m.id), art(m.art), m.title, book(m), `<span class="mut">${clock(m.len)}</span>${icon(empty && !busy(m) ? 'play' : 'go')}`)))}
    ${hit.length || live.length || now.length ? '' : `<p class="block mut">Nothing found for “${esc(ui.find)}”. Try fewer letters.</p>`}`;
}
export const music = (to) => `<div class="${to ? '' : 'mus'}">${to ? shead(`Play in ${place(to)}`) : '<div class="head"><h1>Music</h1></div>'}<div class="field"><label class="sr" for="find">Search</label><input id="find" type="search" placeholder="Search music, books and artists" value="${esc(ui.find)}" data-in="find" data-k="find"></div>${offers(to)}</div>`;
