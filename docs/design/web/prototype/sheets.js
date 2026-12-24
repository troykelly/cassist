// Questions, levels and lists that open above a page.
import { LIBRARY } from './fake-engine.js';
import { icon } from './look.js';
import { E, S, ui, esc, act, btn, list, bdi, db, at, soundName, soundLine, isBus, sounding, roomsOf, names, result, touched, ends } from './app.js';
import { detail, music, shead, step, placeLine, waitWords, volume } from './rooms.js';
import { goes, mk, placeState } from './board.js';
import { setupForm, addAny, secure } from './setup.js';

const pct = (g) => ((g + 600) / 720) * 100;
const ticks = [-600, -300, -120, 0, 120].map((g) => `<span class="${g ? '' : 'zero'}" style="--p:${pct(g) / 100}">${g > 0 ? '+' : g ? '−' : ''}${Math.abs(g / 10)}</span>`).join('');
const quit = (t = 'Change nothing') => btn(t, `type="button" ${act('back')}`, 'quiet');
const boxes = (os, on, small = placeLine) => `<fieldset><legend class="sr">Rooms</legend><div class="pick">${os.map((o) => `<label><input type="checkbox" name="out" value="${o.id}" ${on(o) ? 'checked' : ''} ${o.available || small === '' ? '' : 'disabled'}><span>${bdi(o.name)}${small ? `<small>${small(o)}</small>` : ''}</span></label>`).join('')}</div></fieldset>`;

// how loud it is at this moment, also in the middle of a fade
const moment = (r) => { if (!r.fade) return r.gain; const left = Math.max(0, Math.min(1, (r.fade.end - Date.now()) / r.fade.ms)); return Math.max(-600, Math.round((r.gain + 200 * Math.log10(Math.max(r.fade.way === 'out' ? left : 1 - left, 0.001))) / 10) * 10); };
function mixer(id) {
  const b = E.bus(id), t = E.source(id) || E.output(id); if (!t) return '';
  const rs = E.into(id), out = rs.find((r) => r.fade?.way === 'out'), inn = rs.find((r) => r.fade?.way === 'in'), src = rs.map((r) => E.source(r.from)), left = out && Math.max(1, Math.ceil((out.fade.end - Date.now()) / 1000));
  const others = [...S.inputs, ...S.buses].filter((x) => x.id !== id && !(b && E.feeds(id, x.id))), opt = (l, s) => l.map((x) => `<option value="${x.id}" ${x.id === s ? 'selected' : ''}>${esc(x.name)}</option>`).join(''), o = rs[0]?.from, i = rs[1]?.from || others.find((x) => x.id !== o)?.id;
  const st = !b && placeState(t);
  return `${shead(t.name)}<p class="mut">${b ? `This mix ${goes(b)}.` : 'How loud each sound is in this place.'}</p>
    ${st?.silent && rs.length ? `<div class="note warn gap">${icon('warn')}<p><strong>${st.cause ? `Silent. ${esc(st.cause.name)} ${st.cause.state === 'waiting' ? 'sends nothing' : 'does not play'}.` : 'Silent.'}</strong>${st.cause?.state === 'waiting' ? 'Check the device that sends. The sound starts again by itself.' : t.available ? '' : waitWords(src[0], t)}</p></div>` : ''}
    <div class="block">${rs.map((q, k) => { const r = { ...q, gain: moment(q) }; return `<div class="fader"><div><h2>${mk(src[k])} ${bdi(src[k].name)}</h2><span class="mut">${r.fade ? (r.fade.way === 'in' ? `Fading in, up to ${db(q.gain)}` : 'Fading out, then it leaves') : r.mute ? 'Muted' : soundLine(src[k])}</span></div><span class="db">${db(r.gain)}</span><button class="btn tog" aria-pressed="${r.mute}" aria-label="Mute ${esc(src[k].name)}" ${act('mute', r.from, r.to)}>${icon(r.mute ? 'mute' : 'vol')}<span>${r.mute ? 'Muted' : 'Mute'}</span></button>
      <div class="lev" dir="ltr"><input type="range" min="-600" max="120" step="10" value="${r.gain}" style="--v:${pct(r.gain)}%" aria-label="Level of ${esc(src[k].name)}" aria-valuetext="${db(r.gain)}" data-in="gain" data-id="${r.from}" data-to-id="${r.to}" data-k="gain-${r.from}"><div class="scale" aria-hidden="true">${ticks}</div></div></div>`; }).join('') || '<p class="mut">Nothing goes in yet.</p>'}</div>
    <p class="btns">${btn('Add a sound', act('open', 'addto', id), '', 'plus')}</p>${b || !t.available ? '' : `<section class="block"><h2>Volume of the place</h2>${volume(t)}</section>`}
    ${rs.length ? `<section class="block"><h2>Cross-fade</h2>${out && inn ? `<div class="note gap" id="fading" tabindex="-1">${icon('mix')}<div><strong>From ${bdi(E.source(out.from).name)} to ${bdi(E.source(inn.from).name)}: ${left} ${left === 1 ? 'second' : 'seconds'} left</strong><p>It goes on, even if you close this page.</p><p class="btns">${btn('Stop fade', act('stopfade', id), '', 'stop')}</p></div></div>` : `<form data-form="fade" data-id="${id}" class="gap"><p class="mut">The first sound gets quieter and then leaves. The second one comes in.</p>
      <div class="two"><div class="field"><label for="fo">From</label><select id="fo" name="out">${opt(src, o)}</select></div><div class="field"><label for="fi">To</label><select id="fi" name="in">${opt(others, i)}</select></div></div>
      <fieldset><legend>How long</legend><div class="pick four">${[2, 5, 10, 30].map((s) => `<label><input type="radio" name="s" value="${s}" ${s === 5 ? 'checked' : ''}><span>${s} s</span></label>`).join('')}</div></fieldset><button class="btn pri">${icon('mix')}<span>Start cross-fade</span></button></form>`}</section>` : ''}`;
}
// what is silent when this sound or mix is gone
function silentWithout(x) {
  const alive = (id) => E.into(id).some((r) => r.from !== x.id && (!E.bus(r.from) || alive(r.from))), heard = (id) => E.into(id).some((r) => r.from === x.id || (E.bus(r.from) && heard(r.from)));
  return S.outputs.filter((o) => heard(o.id) && !alive(o.id));
}
export const SHEETS = {
  show: (id) => { const x = [...S.inputs, ...S.buses, ...S.outputs, ...S.groups].find((y) => y.id === id); return x ? detail(x, true) : ''; }, pick: (id) => music(id), mixer, place: mixer,
  // one question for every "play this there": which rooms, and what happens to what plays now
  where: (m, to) => {
    const x = LIBRARY.find((y) => y.id === m), y = E.source(to), g = S.groups.find((h) => h.id === to), os = y ? roomsOf(y) : g ? g.outputs.map(E.output) : E.output(to) ? [E.output(to)] : S.outputs, one = to && os.length === 1, ids = to ? os.filter((o) => o.available).map((o) => o.id) : [], had = touched(ids);
    return `${shead(one ? `Play ${x.title} in ${os[0].name}?` : `Where should ${x.title} play?`)}<form data-form="where" data-id="${m}">${to || !S.groups.length ? '' : `<div class="chips">${S.groups.map((h) => `<button type="button" class="chip" ${act('tick', h.id)}>${icon('group')}${bdi(h.name)}</button>`).join('')}</div>`}
      ${one ? `<input type="hidden" name="out" value="${os[0].id}">` : boxes(os, (o) => ids.includes(o.id))}
      <div id="result" role="status">${result(ids)}</div><button class="btn pri" id="go" ${ids.length ? '' : 'disabled'}>${icon('play')}<span>${one ? `Play ${bdi(x.title)}` : ids.length > 1 ? `Play in ${ids.length} rooms` : 'Play'}</span></button>${quit(one && had.length === 1 ? `Keep ${bdi(soundName(had[0]))}` : undefined)}</form>`;
  },
  join: (from, to) => { const x = E.source(from), o = E.output(to), os = roomsOf(x); return `${shead(soundName(x))}<p>It ${x.state === 'paused' ? 'is paused' : 'plays'} in ${esc(names(os))}${x.player?.kind === 'book' ? ` at ${at(x.player)}` : ''}.</p><div class="stack block">${btn(`Move to ${bdi(o.name)}`, act('move', from, to), 'tone', 'move')}${btn(os.length === 1 ? 'Play in both rooms' : `Play in ${bdi(o.name)} too`, act('link', from, to), 'tone', 'plus')}${quit()}</div>`; },
  move: (id) => { const x = E.source(id), os = roomsOf(x), to = S.outputs.filter((o) => o.available && !os.includes(o)).sort((a, b) => E.into(a.id).length - E.into(b.id).length); return `${shead(`Move ${soundName(x)}${os.length > 1 ? ` from ${names(os)}` : ''} to which room?`)}<ul class="rows block">${to.map((o) => step(act('move', id, o.id), icon('speaker'), o.name, E.into(o.id).length ? `${E.into(o.id).map((r) => bdi(soundName(E.source(r.from)))).join(', ')} plays there. Asks first.` : 'Nothing playing. Moves at once.', icon(E.into(o.id).length ? 'go' : 'move'))).join('')}</ul><p class="btns block">${quit()}</p>`; },
  moveask: (from, to) => {   // the room plays something: which of its rooms, and what ends there
    const x = E.source(from), had = E.source(E.into(to)[0].from), os = roomsOf(had).filter((o) => !E.find(from, o.id)); if (!os.length) return '';   // just moved: this question is over
    return `${shead(os.length > 1 ? `Where should ${soundName(x)} play?` : `Move ${soundName(x)} to ${os[0].name}?`)}<form data-form="move" data-but="${from}">${boxes(os, () => true)}<div id="result" role="status">${result(os.map((o) => o.id), from)}</div><button class="btn pri" id="go">${icon('move')}<span>Move here</span></button>${quit()}</form>`;
  },
  stopask: (id) => { const x = E.source(id), os = roomsOf(x), e = ends(x, os.map((o) => o.id)); return `${shead(`Stop ${soundName(x)}?`)}<div class="note warn">${icon('warn')}<p>${e.text} To go on later, use Pause.</p></div><div class="stack block">${btn(os.length > 1 ? 'Stop in all rooms' : 'Stop', act('stop', id, 1), 'pri', 'stop')}${x.state === 'playing' ? btn('Pause instead', act('pauseback', id), 'tone', 'pause') : ''}${quit(`Keep ${bdi(soundName(x))}`)}</div>`; },
  into: (from, to) => {
    const a = E.source(from), b = E.bus(to), os = roomsOf(b);
    return `${shead(`Put ${a.name} into ${b.name}?`)}<div class="flow">${[a, b].map((z) => `<span class="node">${mk(z)}<span class="t"><b>${bdi(z.name)}</b><span>${soundLine(z)}</span></span></span>`).join(icon('move'))}</div><p>${bdi(a.name)} becomes one more sound in ${bdi(b.name)}.${os.length ? ` You will hear it wherever ${bdi(b.name)} plays: ${esc(names(os))}.` : ''}${roomsOf(a).length ? ` ${bdi(a.name)} still plays where it plays now.` : ''}</p><div class="stack block">${btn(`Put it into ${bdi(b.name)}`, act('link', from, to, 1), 'pri', 'mix')}${quit()}</div>`;
  },
  busy: (what, id, by) => {   // live sound or a mix for a room that has something. In Connections both choices are equal, at home the mix is the small one
    const o = E.output(id), xs = [by].flat().map(E.source), both = 'You hear both at the same time.', board = ui.tab === 'board';
    return `${shead(`Play ${what} in ${o.name}?`)}${result([id])}<div class="stack block">${btn(`Play ${bdi(what)}`, act('again', 'replace'), 'pri', 'play')}${board ? `${btn('Play both together', act('again', 'mix'), 'tone', 'mix')}<p class="mut under">${both}</p>` : ''}${quit(`Keep ${list(xs.map((x) => bdi(soundName(x))))}`)}${board ? '' : `<div class="small">${btn('Play both together', act('again', 'mix'), 'quiet', 'mix')}<p class="mut">${both}</p></div>`}</div>`;
  },
  memberResult: (id, ids) => {   // a room that comes into a playing group gets its sound; one that goes out loses it
    if (!ids.length) return '<p class="mut">Choose a room. To have no group, delete it.</p>';
    const g = S.groups.find((h) => h.id === id), play = touched(g.outputs).filter((x) => g.outputs.every((o) => E.find(x.id, o))), add = ids.filter((i) => !g.outputs.includes(i)), out = g.outputs.filter((i) => !ids.includes(i)), l = [], n = (a) => esc(names(a.map(E.output))); let loss = false;
    if (play.length && out.length) l.push(`${play.map((x) => bdi(soundName(x))).join(' and ')} stops in ${n(out)}.`);
    if (play.length && add.length) { for (const y of touched(add)) { if (play.includes(y)) continue; const e = ends(y, add); loss ||= e.loss; l.push(e.text); } l.push(`${play.map((x) => bdi(soundName(x))).join(' and ')} then plays in ${n(add)} too.`); }
    return l.length ? `<div class="note ${loss ? 'warn' : ''}">${icon(loss ? 'warn' : 'info')}<p>${l.join(' ')}</p></div>` : '';
  },
  members: (id) => { const g = S.groups.find((h) => h.id === id); return g ? `${shead(`Change ${g.name}`)}<form data-form="members" data-id="${id}"><div class="field"><label for="mg">Name</label><input id="mg" name="name" value="${esc(g.name)}" required maxlength="60"></div>${boxes(S.outputs, (o) => g.outputs.includes(o.id))}<div id="result" role="status"></div><button class="btn pri" id="go"><span>Save</span></button>${quit()}</form>` : ''; },
  delgroup: (id) => { const g = S.groups.find((h) => h.id === id); return g ? `${shead(`Delete the group ${g.name}?`)}<p>Only the group goes. Its rooms stay, and what plays in them goes on.</p><div class="stack block">${btn('Delete the group', act('delgroup', id), 'danger', 'trash')}${quit(`Keep ${bdi(g.name)}`)}</div>` : ''; },
  remove: (id) => {
    const x = E.source(id); if (!x) return ''; const os = silentWithout(x), mix = E.from(id).map((r) => E.bus(r.to)).filter(Boolean), inn = E.into(id).map((r) => E.source(r.from));
    const l = [os.length ? `${esc(names(os))} then ${os.length === 1 ? 'has' : 'have'} no sound.` : 'No place becomes silent.', mix.length ? `It also leaves ${list(mix.map((b) => bdi(b.name)))}.` : '', isBus(x) && inn.length ? `The sounds in it stay: ${list(inn.map((y) => bdi(y.name)))}.` : '', x.player && x.state !== 'stopped' ? `${bdi(soundName(x))} ends. You cannot bring it back at the same place.` : ''].filter(Boolean);
    return `${shead(`Remove ${x.name}?`)}<div class="note ${os.length || x.player ? 'warn' : ''}">${icon(os.length || x.player ? 'warn' : 'info')}<p>${l.join(' ')}</p></div><p class="block">To have it again, you ${isBus(x) ? 'make the mix' : 'add it'} again.</p><div class="stack block">${btn('Remove', act('remove', id), 'danger', 'trash')}${quit(`Keep ${bdi(x.name)}`)}</div>`;
  },
  help: () => `${shead('Speaker not showing?')}<ol class="num"><li><p>Check that the speaker has power.</p></li><li><p>Check that it uses the same Wi-Fi as Cassist. A guest network does not work.</p></li><li><p>Turn the speaker off and on again, and wait one minute.</p></li></ol><p class="block">Studio devices do not appear by themselves.</p><p class="btns block">${btn('Add a studio device', act('open', 'addout'), 'tone')}</p>`,
  addto: (id) => `${shead(`Add to ${(E.source(id) || E.output(id)).name}`)}<ul class="rows">${[...S.inputs, ...S.buses].filter((x) => x.id !== id).map((x) => { const loop = E.bus(id) && E.feeds(id, x.id), inn = E.find(x.id, id); return `<li><button class="row" ${loop || inn ? 'disabled' : ''} ${act('addto', x.id, id)}>${mk(x)}<span class="t"><b>${bdi(x.name)}</b><span>${loop ? 'Not possible: it would feed itself' : inn ? 'Already in' : soundLine(x)}</span></span>${loop ? '' : icon(inn ? 'check' : 'plus')}</button></li>`; }).join('')}</ul>`,
  newmix: () => `${shead('New mix')}<p class="mut">A mix joins sounds into a new one. You can play it anywhere, or use it in another mix.</p><form data-form="newmix" class="block"><div class="field"><label for="mn">Name</label><input id="mn" name="name" value="Mix ${S.buses.length + 1}" required maxlength="60"></div><fieldset><legend>What goes in</legend><div class="pick">${[...S.inputs, ...S.buses].map((x) => `<label><input type="checkbox" name="from" value="${x.id}">${mk(x)}<span>${bdi(x.name)}<small>${soundLine(x)}</small></span></label>`).join('')}</div></fieldset><button class="btn pri"><span>Make the mix</span></button></form>`,
  group: () => `${shead('New group')}<p class="mut">A group is a name for rooms that you often use together.</p><form data-form="group" class="block"><div class="field"><label for="gn">Name</label><input id="gn" name="name" placeholder="For example: Upstairs" required maxlength="60"></div>${boxes(S.outputs, () => false, '')}<button class="btn pri"><span>Save group</span></button></form>`,
  full: () => `${shead('Cassist cannot play more')}<div class="note warn">${icon('warn')}<p><strong>The computer that plays is at its limit.</strong>Everything that plays now goes on. Nothing was changed.</p></div><p class="block">To play something new, stop a sound that nobody needs, or remove a mix.</p><div class="stack block">${btn('Show what is playing', act('seehome'), 'pri')}${btn('Show sounds and mixes', act('seeboard'), 'tone')}${quit('Close')}</div>`,
  add: () => setupForm(null, 'in'), addout: () => setupForm(null, 'out'), addany: () => addAny(), kind: (k, d) => setupForm(k, d), secure: (st) => secure(st),
};
