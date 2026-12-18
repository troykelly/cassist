import {createPresentationState} from './state.mjs';
import {copy} from './copy.mjs';
import {tightCopy} from './tight-copy.mjs';

const ns = 'http://www.w3.org/2000/svg';
const amber = new Set(['paused', 'buffering', 'reconnecting']);
const error = new Set(['lost', 'access', 'format', 'source', 'failed', 'stayedOn']);
const neutral = new Set(['ready', 'unknown', 'unsupported', 'pending', 'unverified']);
const active = new Set(['playing', 'paused']);
const automatic = new Set(['connecting', 'buffering', 'reconnecting']);
const power = new Set(['unsupported', 'pending', 'unverified', 'stayedOn', 'backOn']);

function artwork(doc) {
  const svg = doc.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 400 400');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.classList.add('ca-art');
  function add(tag, attrs, cls) {
    const node = doc.createElementNS(ns, tag);
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
    if (cls) node.setAttribute('class', cls);
    svg.append(node);
  }
  add('rect', {width: 400, height: 400}, 'tile');
  for (let i = 40; i < 400; i += 40) add('path', {d: `M${i} 0V400 M0 ${i}H400`}, 'grid');
  add('circle', {cx: 200, cy: 200, r: 178}, 'disc');
  for (let r = 40; r <= 178; r += 14) add('circle', {cx: 200, cy: 200, r}, 'ring');
  for (const x of [15, 385]) for (const y of [15, 385]) add('path', {d: `M${x-5} ${y}h10 M${x} ${y-5}v10`}, 'star');
  for (let i = 0; i < 9; i++) {
    const y = 190 - i * 5;
    add('path', {d: `M${38+i*11} ${y} Q125 ${y+38} 194 ${y+2} T${363-i*6} ${y+2}`}, 'wave crest');
    const yy = 214 + i * 13;
    add('path', {d: `M${29+i*i*1.1} ${yy} Q120 ${yy-11} 230 ${yy} T${371-i*i*1.1} ${yy}`}, 'wave swell');
  }
  add('circle', {cx: 261, cy: 106, r: 25}, 'wave sun-ring');
  add('circle', {cx: 261, cy: 106, r: 16}, 'wave sun');
  add('path', {d: 'M27 200H373'}, 'still');
  add('circle', {cx: 200, cy: 200, r: 18}, 'still ring');
  add('circle', {cx: 200, cy: 200, r: 9}, 'still dot');
  add('circle', {cx: 200, cy: 200, r: 82}, 'veil');
  for (let x = 132; x <= 285; x += 19) add('path', {d: `M${x} 229l58 -58`}, 'veil');
  return svg;
}

function interpolate(pattern, values) {
  return pattern.replace(/\{(\w+)\}/g, (_, key) => values[key]);
}

// Consumes complete, ordered, trusted observations; never starts playback or
// changes device power. Mount into a dedicated full-screen receiver container.
export function mountReceiver(root, {locale = 'en'} = {}) {
  const lang = typeof locale === 'string' ? locale.toLowerCase().split('-')[0] : 'en';
  const t = Object.hasOwn(copy, lang) ? copy[lang] : copy.en;
  const language = t === copy.en ? 'en' : lang;
  const numberingSystem = language === 'ar' ? 'arab' : 'latn';
  const number = new Intl.NumberFormat(language, {numberingSystem, useGrouping: false});
  const padded = new Intl.NumberFormat(language, {numberingSystem, useGrouping: false, minimumIntegerDigits: 2});
  const time = seconds => {
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor(seconds / 60) % 60;
    const text = hours ? `${number.format(hours)}:${padded.format(minutes)}` : number.format(minutes);
    return `\u2066${text}:${padded.format(seconds % 60)}\u2069`;
  };
  const doc = root.ownerDocument;
  const state = createPresentationState();
  root.classList.add('ca-receiver');
  root.lang = language;
  root.dir = language === 'ar' ? 'rtl' : 'ltr';
  const element = (tag, cls, parent) => {
    const node = doc.createElement(tag);
    node.className = cls;
    parent?.append(node);
    return node;
  };
  root.replaceChildren();
  const frame = element('div', 'ca-frame', root);
  const header = element('header', 'ca-header', frame);
  element('span', 'ca-brand', header).textContent = 'Cassist';
  const badge = element('span', 'ca-badge', header);
  const badgeText = element('span', '', badge);
  const icon = element('span', 'ca-icon', badge);
  icon.setAttribute('aria-hidden', 'true');
  const body = element('main', 'ca-body', frame);
  const art = artwork(doc);
  body.append(art);
  const content = element('div', 'ca-content', body);
  const compactStatus = element('p', 'ca-status-compact', content);
  const kicker = element('p', 'ca-kicker', content);
  const heading = element('h1', 'ca-title', content);
  const secondary = element('p', 'ca-secondary', content);
  const chapter = element('p', 'ca-chapter', content);
  const action = element('p', 'ca-action', content);
  const guidance = element('p', 'ca-guidance', content);
  const tightHeading = element('h1', 'ca-title ca-tight', content);
  const tightAction = element('p', 'ca-action ca-tight', content);
  const tightGuidance = element('p', 'ca-guidance ca-tight', content);
  const measure = element('div', 'ca-measure', content);
  const scope = element('p', 'ca-scope', measure);
  const bar = element('div', 'ca-bar', measure);
  bar.setAttribute('aria-hidden', 'true');
  const fill = element('span', 'ca-fill', bar);
  const times = element('div', 'ca-times', measure);
  const elapsed = element('span', '', times);
  const total = element('span', '', times);
  const footer = element('footer', 'ca-footer', frame);
  const footChapter = element('span', 'ca-footer-chapter', footer);
  const footText = element('span', '', footer);
  const live = element('div', 'ca-sr', frame);
  live.setAttribute('role', 'status');
  live.setAttribute('aria-atomic', 'true');
  let announcement;
  let previousKind;
  function text(node, value = '') {
    if (node.textContent !== value) node.textContent = value;
    node.hidden = !value;
  }
  // Separate text nodes and isolation, never HTML interpolation.
  const isolated = value => `\u2068${value}\u2069`;
  function paint(view) {
    const {kind, details, audioState} = view;
    const blank = kind === 'blank';
    const metadata = !!details;
    const mood = amber.has(kind) ? 'amber' : error.has(kind) ? 'error' : neutral.has(kind) ? 'neutral' : 'mint';
    function flag(key, value) { if (root.dataset[key] !== value) root.dataset[key] = value; }
    flag('kind', kind);
    flag('mood', mood);
    flag('art', error.has(kind) || metadata && details.title ? 'waves' : active.has(kind) && !metadata || kind === 'backOn' ? 'veil' : 'still');
    flag('metadata', String(metadata));
    frame.hidden = blank;
    let label = '', title = '', note = '', instruction = '', extra = '', author = '', chapterLabel = '', foot = '';
    if (!blank && active.has(kind)) {
      label = t[kind];
      title = metadata ? details.title || t.audio : t[kind];
      extra = [kind === 'paused' && metadata ? t.paused : '', view.live ? t.live : ''].filter(Boolean).join(' · ');
      if (metadata) {
        author = [details.author && interpolate(t.by, {author: isolated(details.author)}), details.secondary && isolated(details.secondary)].filter(Boolean).join(' · ');
        if (!details.title && !author) author = t.noTitle;
        if (details.chapter) chapterLabel = interpolate(details.chapters ? t.chapters : t.chapter, {n: number.format(details.chapter), total: number.format(details.chapters)});
        if (!details.position) foot = view.live ? t.noDuration : t.noPosition;
      } else note = t.hidden;
    } else if (!blank) {
      [label, title, instruction, note] = t[kind];
      if (automatic.has(kind) && !view.automatic) { instruction = ''; note = t.unknown[3]; }
      if (kind === 'reconnecting' && !view.automatic) label = t.unknown[0];
      if (power.has(kind)) foot = audioState === 'playing' ? t.audioPlaying : audioState === 'paused' ? t.paused : t.hidden;
      else if (kind === 'unknown') foot = t.unavailable;
      else if (kind !== 'reconnecting') foot = t.noAudio;
    }
    text(badgeText, label);
    text(icon, kind === 'playing' ? '▶' : kind === 'paused' ? 'Ⅱ' : error.has(kind) ? '!' : automatic.has(kind) || kind === 'pending' ? '⋯' : kind === 'backOn' ? '✓' : '·');
    text(compactStatus, kind === 'playing' && metadata && !view.live ? label : '');
    text(kicker, extra);
    text(heading, metadata && details.title ? isolated(title) : title);
    text(secondary, author);
    const compactChapter = metadata && !details.position && chapterLabel;
    flag('positionChapter', String(!!compactChapter));
    text(chapter, chapterLabel);
    text(action, instruction);
    text(guidance, note);
    const tight = !blank && tightCopy[language][kind];
    flag('tightCopy', String(!!tight));
    text(tightHeading, tight ? tight[0] : '');
    text(tightAction, tight && (!automatic.has(kind) || view.automatic) ? tight[1] : '');
    text(tightGuidance, tight ? automatic.has(kind) && !view.automatic ? t.unknown[3] : tight[2] : '');
    footer.hidden = !foot;
    text(footChapter, compactChapter ? `${chapterLabel} · ` : '');
    text(footText, foot);
    const position = details?.position;
    measure.hidden = !position;
    text(scope, position ? t[position.scope] : '');
    text(elapsed, position ? interpolate(t.elapsed, {time: time(position.elapsed)}) : '');
    text(total, position ? interpolate(t.total, {time: time(position.total)}) : '');
    const width = position ? `${position.elapsed / position.total * 100}%` : '';
    if (fill.style.inlineSize !== width) fill.style.inlineSize = width;
    const message = blank ? '' : [active.has(kind) ? label : title, instruction, note, !metadata && view.live ? t.live : ''].filter(Boolean).join('. ');
    if (announcement !== message) {
      if (previousKind !== undefined && !blank) live.textContent = message;
      else live.textContent = '';
      announcement = message;
    }
    if (blank) live.textContent = '';
    previousKind = kind;
  }
  paint({kind: 'unknown', audioState: 'unknown'});
  let mounted = true;
  return Object.freeze({
    update(snapshot) {
      if (!mounted) return false;
      const view = state(snapshot);
      if (!view) return false;
      paint(view);
      return true;
    },
    destroy() {
      if (!mounted) return;
      mounted = false;
      root.replaceChildren();
      root.dataset.kind = 'blank';
    },
  });
}
