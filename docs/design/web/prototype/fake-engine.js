// A made-up engine for the prototype. It keeps the lists and the rules of the router API
// (inputs, buses, outputs, routes; all changes of a list or none). It makes no sound.
const player = (track, len, pos, art, by, kind = 'music') => ({ track, by, len, pos, art, kind });

export const LIBRARY = [
  { id: 'm1', title: 'Slow Morning', by: 'Hanna Vale', art: 0, kind: 'music', len: 214, recent: true },
  { id: 'm2', title: 'October Sketches', by: 'The Paper Lanterns', art: 1, kind: 'music', len: 187, recent: true },
  { id: 'b1', title: 'A Map of Quiet Water', by: 'Robin Vale', art: 2, kind: 'book', len: 2320, pos: 754, recent: true },
  { id: 'm3', title: 'Field Recordings', by: 'Ida Morrow', art: 3, kind: 'music', len: 402 },
  { id: 'm4', title: 'Tall Grass', by: 'North Pier Trio', art: 4, kind: 'music', len: 251, recent: true },
  { id: 'm5', title: 'Harbour Lights', by: 'Quentin Ash', art: 5, kind: 'music', len: 199 },
  { id: 'b2', title: 'The Coast at Dusk', by: 'Mara Linden', art: 6, kind: 'book', len: 5160, pos: 1083 },
  { id: 'm6', title: 'Paper Boats', by: 'Hanna Vale', art: 7, kind: 'music', len: 233 },
  { id: 'b3', title: 'Seven Small Gardens', by: 'Tom Arkwright', art: 1, kind: 'book', len: 4020 },
  { id: 'm7', title: 'Kitchen Dances', by: 'Los Vecinos', art: 5, kind: 'music', len: 176 },
];

const out = (id, name, kind, volume, more = {}) => ({ id, name, kind, volume, available: true, reason: null, sync: 'in_sync', ...more });
const inp = (id, name, kind, state = 'playing', more = {}) => ({ id, name, kind, state, reason: null, created: false, player: null, ...more });
const route = (from, to, gain = 0, mute = false) => ({ from, to, gain, mute, fade: null });

const GROUPS = {
  home: () => [{ id: 'g1', name: 'Downstairs', outputs: ['o1', 'o2'] }],
  two: () => GROUPS.home(),
  studio: () => [{ id: 'g1', name: 'Foyer', outputs: ['o2', 'o3'] }, { id: 'g2', name: 'Public areas', outputs: ['o2', 'o3', 'o4', 'o5'] }],
};

const SETS = {
  empty: () => ({
    inputs: [], buses: [], routes: [],
    outputs: [out('o1', 'Kitchen', 'cast', 35), out('o2', 'Living room', 'cast', 40), out('o3', 'Bedroom', 'cast', 20)],
  }),
  home: () => ({
    inputs: [
      inp('p1', 'Kitchen player', 'player', 'playing', { created: true, player: player('Slow Morning', 214, 81, 0, 'Hanna Vale') }),
      inp('p2', 'Office player', 'player', 'paused', { created: true, player: player('The Coast at Dusk', 5160, 2460, 6, 'Mara Linden', 'book') }),
      inp('i1', 'Turntable', 'vban'),
      inp('i2', 'Town radio', 'url', 'playing', { created: true }),
    ],
    buses: [],
    outputs: [
      out('o1', 'Kitchen', 'cast', 35), out('o2', 'Living room', 'cast', 48), out('o3', 'Bedroom', 'cast', 20, { available: false, reason: 'in_use' }),
      out('o4', 'Office', 'cast', 30), out('o5', 'Bathroom', 'cast', 25),
      out('o6', 'Terrace', 'cast', 55, { available: false, reason: 'not_found', forMin: 12 }),
    ],
    routes: [route('p1', 'o1'), route('p1', 'o2'), route('p2', 'o4')],
  }),
  names: () => ({
    inputs: [inp('p1', 'Player', 'player', 'playing', { created: true, player: player('Früh am Morgen über den Dächern der schlafenden Stadt', 214, 81, 0, 'Das Kammerorchester der kleinen Straße') })], buses: [],
    outputs: [out('o1', 'A very long name that somebody typed without thinking of a small screen', 'cast', 35), out('o2', 'Küche', 'cast', 48), out('o3', 'Büro', 'cast', 20), out('o4', '台所', 'cast', 30), out('o5', 'المطبخ', 'cast', 25)],
    routes: [route('p1', 'o1'), route('p1', 'o2'), route('p1', 'o3')],
  }),
  two: () => { const s = SETS.home(); s.routes.push(route('p1', 'o5', -120), route('i1', 'o5')); return s; },   // two sounds in one room
  crowded: () => {   // a studio on a full day: 12 sounds, 5 mixes, 24 places
    const n = (l, f) => l.map((x, k) => f(x, k + 1));
    return {
      inputs: [...n(['Studio A', 'Studio B', 'Studio C', 'Mobile desk', 'Church hall', 'Town hall', 'Sports ground', 'Announcer', 'Weather line'], (x, k) => inp(`i${k}`, x, ['aes67', 'ravenna', 'st2110_30', 'webrtc'][k % 4], k === 6 ? 'waiting' : 'playing', k === 6 ? { reason: 'input_lost', forMin: 7 } : {})),
        inp('p1', 'Music bed', 'player', 'playing', { created: true, player: player('Tall Grass', 251, 96, 4, 'North Pier Trio') }), inp('p2', 'Night music', 'player', 'playing', { created: true, player: player('Harbour Lights', 199, 20, 5, 'Quentin Ash') }), inp('i10', 'Door bell', 'vban')],
      buses: n(['Music mix', 'Main programme', 'Evening music', 'Speech only', 'Outdoor'], (x, k) => ({ id: `b${k}`, name: x })),
      outputs: n(['Control room', 'Foyer left', 'Foyer right', 'Café', 'Terrace', 'Green room', 'Stage monitors', 'Web stream', 'Meeting room', 'Workshop', 'Loading dock', 'Archive feed', 'Hall north', 'Hall south', 'Balcony', 'Library', 'Garden', 'Car park', 'Office 1', 'Office 2', 'Kitchen', 'Corridor', 'Radio link', 'Night archive'],
        (x, k) => out(`o${k}`, x, k % 3 ? 'cast' : 'aes67', 40, k === 11 ? { available: false, reason: 'not_found', forMin: 5 } : k === 19 ? { available: false, reason: 'in_use' } : k === 5 ? { sync: 'adjusting', syncMin: 18 } : {})),
      routes: [['i1', 'b1'], ['p1', 'b1'], ['b1', 'b2'], ['i8', 'b2'], ['p2', 'b3'], ['i8', 'b4'], ['i9', 'b4'], ['b4', 'b5'], ['p1', 'b5'], ['b2', 'o1'], ['b2', 'o2'], ['b2', 'o3'], ['b2', 'o8'], ['b1', 'o4'], ['b1', 'o5'], ['i2', 'o7'], ['i6', 'o12'],
        ['b5', 'o15'], ['b5', 'o17'], ['b5', 'o18'], ['b4', 'o22'], ['i3', 'o13'], ['i3', 'o14'], ['i4', 'o23'], ['i7', 'o24'], ['p2', 'o21']].map(([a, b]) => route(a, b)),
    };
  },
  none: () => ({ inputs: [], buses: [], routes: [], outputs: [] }),
  studio: () => ({
    inputs: [
      inp('i1', 'Studio A', 'aes67'), inp('i2', 'Studio B', 'aes67'),
      inp('i3', 'Announcer', 'webrtc'),
      inp('i4', 'Outside line', 'st2110_30', 'waiting', { reason: 'input_lost', forMin: 2 }),
      inp('p1', 'Music bed', 'player', 'playing', { created: true, player: player('Tall Grass', 251, 96, 4, 'North Pier Trio') }),
    ],
    buses: [{ id: 'b1', name: 'Music mix' }, { id: 'b2', name: 'Main programme' }, { id: 'b3', name: 'Evening music' }],
    outputs: [
      out('o1', 'Control room', 'aes67', 60), out('o2', 'Foyer left', 'aes67', 45), out('o3', 'Foyer right', 'aes67', 45),
      out('o4', 'Café', 'cast', 35), out('o5', 'Terrace', 'cast', 50, { sync: 'adjusting', syncMin: 18 }), out('o6', 'Green room', 'cast', 30),
      out('o7', 'Stage monitors', 'ravenna', 70), out('o8', 'Web stream', 'webrtc', 100, { sync: 'unknown' }),
      out('o9', 'Meeting room', 'cast', 25), out('o10', 'Workshop', 'vban', 40, { sync: 'unknown' }),
      out('o11', 'Loading dock', 'cast', 40, { available: false, reason: 'not_found', forMin: 5 }),
      out('o12', 'Archive feed', 'st2110_30', 100),
    ],
    routes: [
      route('i1', 'b1', 0), route('p1', 'b1', -120), route('p1', 'b3'), route('b1', 'b2', -30), route('i3', 'b2', 20),
      route('b2', 'o1'), route('b2', 'o2'), route('b2', 'o3'), route('b2', 'o8'),
      route('b1', 'o4'), route('b1', 'o5'), route('i4', 'o12'), route('i2', 'o7'),
    ],
  }),
};

export function createEngine(name = 'home', { still = false, full = false, fault = '' } = {}) {
  const s = SETS[name] ? SETS[name]() : SETS.home();
  s.groups = GROUPS[name] ? GROUPS[name]() : [];
  let next = 100;
  const listeners = new Set();
  const news = () => listeners.forEach((f) => f());
  const source = (id) => s.inputs.find((x) => x.id === id) || s.buses.find((x) => x.id === id);
  const output = (id) => s.outputs.find((x) => x.id === id);
  const bus = (id) => s.buses.find((x) => x.id === id);
  const find = (from, to) => s.routes.find((r) => r.from === from && r.to === to);
  const into = (to) => s.routes.filter((r) => r.to === to);
  const from = (id) => s.routes.filter((r) => r.from === id);
  const feeds = (a, b) => a === b || from(a).some((r) => feeds(r.to, b));   // does the sound of a reach b?

  const load = (p, id) => { const m = LIBRARY.find((x) => x.id === id); p.player = player(m.title, m.len, m.pos || 0, m.art, m.by, m.kind); p.state = 'playing'; p.reason = null; };

  function apply(changes) {
    const keep = JSON.stringify(s), refs = {}, results = [];
    const real = (id) => (typeof id === 'string' && id.startsWith('ref:') ? refs[id.slice(4)] : id);
    const refuse = (code, more = {}) => Object.assign(new Error(code), { code, ...more });
    try {
      for (const c of changes) {
        let id = null;
        switch (c.do) {
          case 'createInput': {
            if (full) throw refuse('no_capacity');
            id = `n${next++}`;
            s.inputs.push(inp(id, c.name, c.inputKind, c.inputKind === 'player' ? 'stopped' : 'waiting',
              { created: true, reason: c.inputKind === 'player' ? null : 'no_signal', forMin: 0 }));
            break;
          }
          case 'createBus': id = `n${next++}`; s.buses.push({ id, name: c.name }); break;
          case 'remove':
            s.inputs = s.inputs.filter((x) => x.id !== c.id); s.buses = s.buses.filter((x) => x.id !== c.id);
            s.groups = s.groups.filter((x) => x.id !== c.id); s.routes = s.routes.filter((r) => r.from !== c.id && r.to !== c.id); break;
          case 'route': {
            const f = real(c.from), t = real(c.to);
            if (full && !find(f, t)) throw refuse('no_capacity');
            if (bus(t) && feeds(t, f)) throw refuse('loop');
            const others = output(t) ? into(t).filter((r) => r.from !== f) : [];
            if (others.length && !c.ifBusy) throw refuse('output_busy', { output: t, by: others.map((r) => r.from) });
            if (others.length && c.ifBusy === 'replace') s.routes = s.routes.filter((r) => !others.includes(r));
            const old = find(f, t);
            if (old) Object.assign(old, c.gain != null && { gain: c.gain }, c.mute != null && { mute: c.mute });
            else {
              if (output(t)?.available && from(f).some((r) => output(r.to)) && output(t).sync === 'in_sync') {
                output(t).sync = 'joining'; output(t).joined = Date.now() + 4000;
              }
              s.routes.push(route(f, t, c.gain ?? 0, c.mute ?? false));
            }
            break;
          }
          case 'setRoute': Object.assign(find(real(c.from), real(c.to)) || {}, c.gain != null && { gain: c.gain }, c.mute != null && { mute: c.mute }); break;
          case 'unroute': s.routes = s.routes.filter((r) => !(r.from === c.from && r.to === c.to)); break;
          case 'playHere': {
            const outs = s.groups.find((g) => g.id === c.output)?.outputs || [c.output], rs = s.routes.filter((r) => outs.includes(r.to));
            const ids = [...new Set(rs.map((r) => r.from))], one = ids.length === 1 && rs.length === outs.length && s.inputs.find((x) => x.id === ids[0] && x.kind === 'player');
            if (rs.length && !one && !c.ifBusy) throw refuse('output_busy', { output: rs[0].to, by: ids });
            let p = one;
            if (!p) {
              if (full) throw refuse('no_capacity');
              if (c.ifBusy === 'replace') s.routes = s.routes.filter((r) => !outs.includes(r.to));
              const n = (output(c.output) || s.groups.find((g) => g.id === c.output)).name;
              p = inp(`n${next++}`, `${n} player`, 'player', 'playing', { created: true });
              s.inputs.push(p); outs.forEach((o) => s.routes.push(route(p.id, o)));
            }
            load(p, c.play.id); id = p.id;
            break;
          }
          case 'crossfade': {
            const o = find(c.out, c.to); if (!o) throw refuse('not_found');
            let i = find(c.in, c.to);
            if (!i) { i = route(c.in, c.to, 0); s.routes.push(i); }
            i.mute = false; const end = Date.now() + c.ms;
            o.fade = { way: 'out', end, ms: c.ms }; i.fade = { way: 'in', end, ms: c.ms }; break;
          }
          case 'transport': {
            const p = s.inputs.find((x) => x.id === real(c.input));
            if (c.op === 'play') load(p, c.play.id);
            if (c.op === 'previous') p.player.pos = 0;
            if (c.op === 'stop') p.state = 'stopped';
            if (c.op === 'pause') p.state = 'paused';
            if (c.op === 'resume') p.state = 'playing';
            if (c.op === 'seek') p.player.pos = c.pos;
            if (c.op === 'next') {
              const l = LIBRARY.filter((x) => x.kind === 'music'), m = l[(l.findIndex((x) => x.title === p.player.track) + 1) % l.length];
              p.player = player(m.title, m.len, 0, m.art, m.by); p.state = 'playing';
            }
            break;
          }
          case 'setVolume': output(c.output).volume = c.volume; break;
          case 'setGroup': {   // a room that comes in gets what all others share; one that is taken out loses exactly that
            const g = s.groups.find((x) => x.id === c.group); if (c.name) g.name = c.name; if (!c.outputs) break;
            const old = g.outputs, all = [...new Set(s.routes.filter((r) => old.includes(r.to)).map((r) => r.from))].filter((f) => old.every((o) => find(f, o)));
            for (const o of old) if (!c.outputs.includes(o)) s.routes = s.routes.filter((r) => !(r.to === o && all.includes(r.from)));
            for (const o of c.outputs) if (!old.includes(o) && all.length) { s.routes = s.routes.filter((r) => r.to !== o); all.forEach((f) => s.routes.push(route(f, o))); }
            g.outputs = c.outputs; break;
          }
          case 'stopFade': for (const r of into(c.to)) if (r.fade) {   // both sounds stay at the level of this moment
            const left = Math.max(0.001, (r.fade.end - Date.now()) / r.fade.ms), part = r.fade.way === 'out' ? left : 1 - left;
            r.gain = Math.max(-600, Math.round((r.gain + 200 * Math.log10(Math.max(part, 0.001))) / 10) * 10); r.fade = null;
          } break;
          case 'createGroup': id = `n${next++}`; s.groups.push({ id, name: c.name, outputs: c.outputs }); break;
          case 'rename': source(c.id).name = c.name; break;
        }
        if (c.ref) refs[c.ref] = id;
        results.push({ id });
      }
    } catch (e) {
      if (!e.code) throw e;
      Object.assign(s, JSON.parse(keep));   // all of them or none
      return { accepted: false, error: e };
    }
    for (const p of s.inputs) if (p.player && p.state === 'playing' && !from(p.id).length) { p.state = 'paused'; p.reason = 'no_output'; }
    news();
    return { accepted: true, results };
  }

  if (fault === 'joining') {   // a picture of three rooms on their way
    output('o2').sync = 'adjusting'; output('o2').syncMin = 2; Object.assign(output('o5'), { sync: 'joining', joined: Date.now() + 4000 }); s.routes.push(route('p1', 'o5'));
  }

  if (fault === 'gone') { s.routes.push(route('p1', 'o6')); find('p1', 'o6').lost = true; }
  if (fault === 'waiting') { s.routes = s.routes.filter((r) => r.from !== 'p2'); s.routes.push(route('p2', 'o6')); source('p2').reason = 'no_output'; }
  if (fault === 'restart') {
    for (const p of s.inputs) if (p.player) p.state = 'stopped';
    s.routes.push(route('i1', 'o5')); Object.assign(output('o5'), { available: false, reason: 'not_taken' });
  }
  if (fault === 'quiet') { output('o1').volume = 0; find('p1', 'o2').mute = true; }   // two rooms, two reasons for silence
  if (fault === 'late') { Object.assign(output('o2'), { sync: 'joining', joined: Date.now() - 9000, stuck: true }); }

  if (!still) setInterval(() => {
    for (const p of s.inputs) if (p.player && p.state === 'playing') p.player.pos = (p.player.pos + 1) % p.player.len;
    const now = Date.now();
    s.routes = s.routes.filter((r) => !(r.fade && r.fade.way === 'out' && r.fade.end <= now));
    for (const r of s.routes) if (r.fade && r.fade.end <= now) r.fade = null;
    for (const o of s.outputs) if (o.sync === 'joining' && !o.stuck && o.joined <= now) o.sync = 'in_sync';
    news();
  }, 1000);

  // Setting up a stream is a separate right and a separate message in the real engine.
  function setup(direction, kind, title) {
    const id = `n${next++}`;
    if (direction === 'in') s.inputs.push(inp(id, title, kind, 'waiting', { reason: 'no_signal', forMin: 0 }));
    else s.outputs.push(out(id, title, kind, 50));
    news();
    return id;
  }

  return { s, apply, setup, source, output, bus, into, from, find, feeds, watch: (f) => listeners.add(f) };
}
