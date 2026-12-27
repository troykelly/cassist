// Review boards only, not product code. Text comes from strings.json.
import { readFileSync } from 'node:fs';
const S = JSON.parse(readFileSync(new URL('./strings.json', import.meta.url)));
const HOST = { 'common::state::no': 'No', 'common::state::yes': 'Yes' };
const VARS = {
  name: 'Cassist player', stop_command: 'cassist-engine player stop', paired_command: 'cassist-engine player paired', unpair_command: 'cassist-engine player unpair',
  pair_command: 'cassist-engine player pair', example_address: 'https://player.example:8443',
};
export function raw(key) {
  let v = key.split('.').reduce((o, k) => o?.[k], S);
  if (typeof v !== 'string') throw new Error(`No string: ${key}`);
  const ref = v.match(/^\[%key:(.+)%\]$/);
  if (!ref) return v;
  if (HOST[ref[1]]) return HOST[ref[1]];
  return raw(ref[1].replace('component::cassist::', '').replaceAll('::', '.'));
}
const esc = s => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
const t = key => esc(raw(key).replace(/\{(\w+)\}/g, (_, k) => {
  if (!(k in VARS)) throw new Error(`No value: ${k}`); return VARS[k];
}));
const inline = s => s.replace(/`([^`]+)`/g, '<code>$1</code>').replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>');
const md = key => t(key).split('\n\n').map(p => /^1\. /.test(p)
  ? `<ol>${p.split(/\n(?=\d+\. )/).map(l => `<li>${inline(l.replace(/^\d+\. /, '')).replace(/\n\s*/g, '<br>')}</li>`).join('')}</ol>`
  : /^- /.test(p) ? `<ul>${p.split('\n').map(l => `<li>${inline(l.slice(2))}</li>`).join('')}</ul>` : `<p>${inline(p)}</p>`).join('');

// Icons are plain shapes drawn for these boards.
const P = {
  close: 'M6 6L18 18M18 6L6 18', back: 'M15 5L8 12L15 19', help: 'M9 9.5a3 3 0 1 1 4 2.8c-.8.4-1 .9-1 1.7M12 17.2v.3',
  dots: 'M12 5v.1M12 12v.1M12 19v.1', eye: 'M2 12s4-6 10-6 10 6 10 6-4 6-10 6S2 12 2 12zM12 10a2 2 0 1 0 .01 0',
  play: 'F8 5L19 12L8 19Z', pause: 'F7 5h4v14H7zM13 5h4v14h-4z', stop: 'F6 6h12v12H6z',
  prev: 'F18 6v12L9 12zM6 6h2v12H6z', next: 'F6 6v12l9-6zM16 6h2v12h-2z',
  browse: 'M3 7v13h14M7 4h14v12H7zM12.5 7.5l4 2.5-4 2.5z', folder: 'F3 6h7l2 2h9v11H3z',
  note: 'F10 4v10.2A3.5 3.5 0 1 0 12 17V8h6V4z', cast: 'M4 4h16v16H4zM12 8v.1M12 12a3 3 0 1 0 .01 0',
  speaker: 'M6 3h12v18H6zM12 7v.1M12 11a3.2 3.2 0 1 0 .01 0', info: 'M12 11v6M12 7.5v.1M12 3a9 9 0 1 0 .01 0',
  hist: 'M4 4h16v16H4zM8 16v-4M12 16V8M16 16v-6', cog: 'M12 9a3 3 0 1 0 .01 0M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M5.6 18.4l2.1-2.1M16.3 7.7l2.1-2.1',
  yaml: 'M9 4c-3 0-2 3-2 5s-1 3-3 3c2 0 3 1 3 3s-1 5 2 5M15 4c3 0 2 3 2 5s1 3 3 3c-2 0-3 1-3 3s1 5-2 5', copy: 'M9 8h11v12H9zM5 16V4h11',
  cal: 'M4 6h16v14H4zM4 10h16M8 3v4M16 3v4', warn: 'M12 4l9 16H3zM12 10v4M12 17v.1', chev: 'M9 5l7 7-7 7', down: 'M7 10l5 5 5-5',
};
const ic = (n, s = 24) => { const f = P[n][0] === 'F'; return `<svg class="i" width="${s}" height="${s}" viewBox="0 0 24 24" aria-hidden="true"><path d="${f ? 'M' + P[n].slice(1) : P[n]}" ${f ? 'fill="currentColor"' : 'fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"'}/></svg>`; };
const ib = (n, label, cls = '', s = 24) => `<button class="ib ${cls}" aria-label="${label}">${ic(n, s)}</button>`;

const CSS = `
*{box-sizing:border-box}body{margin:0;background:#e4ebee;color:#17364a;font:16px/1.45 "Liberation Sans","DejaVu Sans",Arial,sans-serif;width:1180px;padding:16px 20px 24px}
body>header h1{font-size:27px;margin:0;line-height:1.2}body>header p{margin:4px 0 14px;color:#3f5663}
.g{display:grid;gap:18px 20px;align-items:stretch}.g2{grid-template-columns:1fr 1fr}.g3{grid-template-columns:repeat(3,360px);justify-content:space-between}
section{display:grid;grid-row:span 3;grid-template-rows:subgrid;row-gap:0;min-width:0}section>h2{font-size:16px;margin:0 0 6px;color:#17364a}section>h2 b{display:inline-block;min-width:44px}
.cap{margin-bottom:0;font-size:14px;line-height:1.4;color:#33495a;margin:7px 2px 0}
.s{--bg:#fafafa;--card:#fff;--tx:#141414;--t2:#5e5e5e;--fill:#f3f3f3;--line:#d9d9d9;--field:#7a7a7a;--pri:#009ac7;--link:#009ac7;--err:#db4437;--errbg:#fbe9e7;--cb:#dff3fc;--cf:#009ac7;
 flex:1;background:var(--bg);color:var(--tx);border-radius:14px;padding:20px;position:relative;display:flex;flex-direction:column;gap:14px;font-size:calc(14px*var(--z,1));line-height:1.45;overflow:hidden}
.s.d{--bg:#111;--card:#1c1c1c;--tx:#e1e1e1;--t2:#9b9b9b;--fill:#282828;--line:#444;--field:#989898;--link:#37c8fd;--errbg:#33211f;--cb:#002e3e;--cf:#37c8fd}
.s.p{padding:12px 10px}.scrim{background:#8b9094}.s.d.scrim{background:#050505}.s.scrim{justify-content:center}.s.p.scrim{padding:0;justify-content:stretch}
.dl{background:var(--card);border-radius:24px;box-shadow:0 4px 18px #0004;display:flex;flex-direction:column;width:100%;max-width:520px;margin:0 auto}
.p .dl{border-radius:0;flex:1;max-width:none;box-shadow:none}.dl>.h{display:flex;align-items:center;gap:4px;padding:10px 12px;min-height:64px}
.dl>.h .tt{flex:1;min-width:0;font-size:calc(20px*var(--z,1));font-weight:500;line-height:1.25;overflow-wrap:anywhere}.dl>.h .tt small{display:block;font-size:calc(14px*var(--z,1));color:var(--t2);font-weight:400}
.dl.br>.h{border-bottom:1px solid var(--line);padding-left:20px}.dl.br>.h.hb{padding-left:8px}.dl.br .tt{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.c{padding:4px 24px 8px;flex:1}.p .c{padding:4px 18px 8px}.c p{margin:0 0 12px}.c ol,.c ul{margin:0 0 12px;padding-left:1.5em}.c li{margin-bottom:6px}.f{display:flex;justify-content:flex-end;gap:8px;padding:12px 20px 18px}
code{font:calc(13px*var(--z,1))/1.4 "Liberation Mono",monospace;background:var(--fill);padding:1px 5px;border-radius:4px;overflow-wrap:anywhere}
button{font:inherit;color:inherit;border:0;background:none}.bt{background:var(--pri);color:#fff;border-radius:99px;min-height:40px;padding:8px 18px;font-weight:600}.bt.pl{background:none;color:var(--link)}
.ib{width:48px;height:48px;display:inline-grid;place-items:center;border-radius:50%;flex:none;padding:0}.i{display:block;flex:none}
.fd{margin-bottom:14px}.fd .bx{background:var(--fill);border-radius:10px 10px 0 0;border-bottom:1px solid var(--field);min-height:56px;padding:7px 14px;display:flex;align-items:center;gap:6px}.fd .bx>div{flex:1;min-width:0}
.fd label{display:block;font-size:calc(12px*var(--z,1));color:var(--t2)}.fd .v{font-size:calc(16px*var(--z,1));min-height:1.4em;white-space:nowrap;overflow:hidden}.fd .hp{font-size:calc(12px*var(--z,1));color:var(--t2);padding:4px 14px 0;line-height:1.4}
.al{background:var(--errbg);border-radius:10px;padding:12px 14px;display:flex;gap:10px;margin-bottom:14px;color:var(--tx)}.al .i{color:var(--err)}
.pg{text-align:center;padding:44px 40px}.sp{width:44px;height:44px;border-radius:50%;border:5px solid var(--line);border-top-color:var(--pri);margin:0 auto 18px}
.dv{border:1px solid var(--line);border-radius:14px;padding:14px}.dv .top{display:flex;gap:12px;align-items:center;margin-bottom:12px}
.mc{background:#009ac7;color:#fff;border-radius:12px;padding:16px;position:relative;display:flex;flex-direction:column;justify-content:space-between;gap:12px}.mc.off{background:#7d7d7d}
.mc .n{display:flex;gap:8px;align-items:center;padding-inline-end:44px;font-size:calc(14px*var(--z,1));min-height:24px}.mc>.ib{position:absolute;top:4px;inset-inline-end:4px}
.mc .ti{font-size:calc(17px*var(--z,1));white-space:nowrap;overflow:hidden;text-overflow:ellipsis;padding-top:4px}.mc .ct{display:flex;align-items:center;margin-left:-10px;direction:ltr}.mc .ct .big{width:56px;height:56px}.mc .ct .x{margin-left:auto}.mc .ct .ib{width:44px;height:44px}.mc .ct .big{width:56px;height:56px}.p .mc .ct .ib{width:40px;height:40px}.p .mc .ct .big{width:50px;height:50px}.p .mc .sl{display:none}
.sl{height:8px;border-radius:9px;background:#ffffff66;position:relative;overflow:hidden;direction:ltr}.sl i{position:absolute;inset:0 auto 0 0;background:#fff;border-radius:9px}
.mi{padding:0 24px 20px;display:flex;flex-direction:column;gap:18px;flex:1}.p .mi{padding:0 18px 18px}.cw{height:320px;display:grid;place-items:center}.p .cw{height:120px}.cv{width:240px;height:240px;border-radius:8px;background:var(--fill);color:var(--t2);display:grid;place-items:center;font-size:calc(18px*var(--z,1));text-align:center}
.p .cv{width:100px;height:100px}
.mi .ti{font-size:calc(20px*var(--z,1));font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.pb .sl{background:var(--line);overflow:visible}.pb .sl i{background:var(--pri)}.pb .sl u{position:absolute;top:-6px;width:20px;height:20px;margin-left:-10px;border-radius:50%;background:var(--pri)}.pb .tm{display:flex;justify-content:space-between;color:var(--t2);margin-top:10px;direction:ltr}.pb.dis .sl i{background:var(--field)}
.mn{display:flex;justify-content:space-between;align-items:center;width:320px;max-width:100%;margin:0 auto;direction:ltr}.mn .bt{background:var(--cb);color:var(--cf);height:56px;min-width:72px;display:grid;place-items:center}.rw{display:flex;justify-content:space-around;width:320px;max-width:100%;margin:0 auto}.rw .ib{background:var(--fill);color:var(--t2)}
.cd{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:12px 16px}.cd h3{margin:0 0 4px;font-size:calc(18px*var(--z,1));font-weight:500}.r{display:flex;align-items:center;gap:14px;min-height:48px;padding:6px 0}.r .i{color:var(--t2)}.r .k{flex:1;min-width:0}.r .w{text-align:end;max-width:58%;overflow-wrap:anywhere}.r small{display:block;color:var(--t2);font-size:calc(12px*var(--z,1))}
.r+.r{border-top:1px solid var(--line)}
.bh{padding:14px 20px;border-bottom:1px solid var(--line)}.bh h3{font-size:calc(26px*var(--z,1));line-height:1.2;margin:0;overflow-wrap:anywhere}.bh p{margin:2px 0 10px;font-size:calc(16px*var(--z,1))}.bh .bt{display:inline-flex;gap:6px;align-items:center}
.ls{padding:4px 0;flex:1}.ls .it{display:flex;align-items:center;gap:14px;min-height:64px;padding:4px 18px;font-size:calc(14px*var(--z,1));width:100%;text-align:start}.ls .it span{min-width:0;overflow-wrap:anywhere}.ls .gi{width:56px;height:48px;display:grid;place-items:center;flex:none;color:var(--t2)}.ls .it .pl{color:var(--tx)}
.mid{flex:1;padding:16px 16px 16px 32px;color:var(--t2);font-size:calc(16px*var(--z,1))}.flt{margin:12px 18px 0;border:1px solid var(--field);border-radius:10px;min-height:48px;padding:12px 14px;color:var(--t2)}
.to{background:#2b2b2b;color:#fff;border-radius:10px;padding:13px 14px;display:flex;gap:10px;align-items:center;box-shadow:0 3px 12px #0006;margin-top:auto}.d .to{background:#e6e6e6;color:#141414}.to div{flex:1}
.ovl{position:absolute;left:10px;right:10px;bottom:12px}.adl{background:var(--card);border-radius:24px;padding:22px 24px 12px;margin:auto 12px;box-shadow:0 4px 18px #0004}.adl h3{margin:0 0 10px;font-size:calc(20px*var(--z,1));font-weight:500}.adl .f{padding:12px 0 6px}
.dl.mo .tt{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.dl.mo .mi .ti{text-overflow:clip}.wn{color:#ffa600}
.gh{margin:14px 0 4px;font-weight:600;color:var(--t2)}.gl{border:1px solid var(--line);border-radius:12px;padding:0 14px}.gl .r{min-height:40px;gap:10px}.gl .k{color:var(--t2)}.gl .r .w{max-width:62%}
.rp{display:flex;gap:14px;align-items:center;padding:8px 0;min-height:64px}.rp .lg{width:40px;height:40px;border-radius:8px;background:var(--cb);color:var(--cf);display:grid;place-items:center;flex:none}.rp small{display:block;color:var(--t2);font-size:calc(12px*var(--z,1))}
.sch{background:var(--card);border:2px dashed var(--field);border-radius:12px;padding:12px 14px}.sch>b{display:block;margin-bottom:10px}.sch p{margin:0 0 8px}.sch .te{color:var(--err)}.big2{--z:2}.big2 .r{flex-wrap:wrap}.big2 .r .k{flex:1 0 60%}.big2 .r .w{max-width:100%;margin-left:auto}.pill{font-size:12px;color:var(--t2)}
`;
const page = (no, title, sub, cols, panels) => `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>${no} ${title}</title><style>${CSS}</style></head><body>
<header><h1>${no}&nbsp; / &nbsp;${title}</h1><p>${sub}</p></header><main class="g g${cols}">
${panels.map((p, i) => `<section><h2><b>${no}${'ABCDEFGHI'[i]}</b> ${p.h}</h2><div class="s ${p.c || ''}">${p.b}</div>${p.n ? `<p class="cap">${p.n}</p>` : ''}</section>`).join('\n')}
</main></body></html>
`;
// Home Assistant's own dialogs
const SUB = '<small><span class="wn">Warning</span> · Reported by Cassist</small>';
const dialog = (title, body, foot, help = true) => `<div class="dl"><div class="h">${ib('close', 'Close')}<div class="tt">${title}</div>${help ? ib('help', 'Help') : ''}</div>${body}${foot ? `<div class="f">${foot}</div>` : ''}</div>`;
const alert = text => `<div class="al">${ic('warn')}<div>${text}</div></div>`;
// Home Assistant shows a field error as an alert above the field and does not colour the field
const field = (k, step, v, e, secret) => `${e ? alert(t(`config.error.${e}`)) : ''}<div class="fd"><div class="bx"><div><label>${t(`config.step.${step}.data.${k}`)}*</label><div class="v">${v}</div></div>${secret ? ib('eye', 'Show') : ''}</div><div class="hp">${t(`config.step.${step}.data_description.${k}`)}</div></div>`;
const form = (step, { addr = '', code = '', base, ea, ec, help = true } = {}) => dialog(t(`config.step.${step}.title`),
  `<div class="c">${md(`config.step.${step}.description`)}${base ? alert(t(`config.error.${base}`)) : ''}${step === 'connect' ? '' : field('address', step, addr, ea) + field('code', step, code, ec, true)}</div>`,
  `<button class="bt">${t(`config.step.${step}.submit`)}</button>`, help);
const ADDR = 'https://player.example:8443', CODE = Buffer.from(JSON.stringify({ version: 1, origin: 'https://player.example:8443', spkiSha256: 'Z'.repeat(42) + 'U', grant: 'A'.repeat(43) })).toString('base64url');
if (CODE.length < 200) throw new Error('The sample code should be as long as a real one');
const abort = (key, help = true) => dialog('Cassist', `<div class="c">${md(`config.abort.${key}`)}</div>`, '<button class="bt pl">Close</button>', help);
const fix = (key, err) => dialog(t(`issues.${key}.fix_flow.step.confirm.title`) + SUB, `<div class="c">${md(`issues.${key}.fix_flow.step.confirm.description`)}${err ? alert(t(`issues.${key}.fix_flow.error.${err}`)) : ''}</div>`, `<button class="bt">${t(`issues.${key}.fix_flow.step.confirm.submit`)}</button>`, false);
const NAME = t('device.player.name');
// Media card, following Home Assistant's rules for which buttons appear
const card = ({ title, ctl, len, at = 0, off, name = NAME }) => `<div class="mc ${off ? 'off' : ''}"><div class="n">${ic('cast')}<span>${name}</span></div>${ib('dots', 'Show more information')}${title || ctl ? `<div>${title ? `<div class="ti" >${title}</div>` : ''}${ctl ? `<div class="ct">${ib('prev', 'Previous track')}${ib(ctl, ctl, 'big', 38)}${ib('next', 'Next track')}${ib('browse', 'Browse media', 'x')}</div>` : ''}</div>` : ''}${len ? `<div class="sl"><i style="width:${at}%"></i></div>` : ''}</div>`;
const admin = ib('hist', 'History') + ib('cog', 'Settings') + ib('dots', 'Menu');
const more = ({ title, ctl, pos, len, at = 0, view, idle, state }) => `<div class="dl mo"><div class="h">${ib('close', 'Close')}<div class="tt">${NAME}</div>${admin}</div><div class="mi"><div class="cw"><div class="cv">${state || ic('note')}</div></div>${title ? `<div class="ti" >${title}</div>` : ''}${len ? `<div class="pb ${view ? 'dis' : ''}"><div class="sl"><i style="width:${at}%"></i>${view ? '' : `<u style="left:${at}%"></u>`}</div><div class="tm"><span>${pos}</span><span>${len}</span></div></div>` : ''}${ctl ? `<div class="mn"><span style="width:0"></span>${ib('prev', 'Previous track')}<button class="bt" aria-label="${ctl}">${ic(ctl)}</button>${ib('next', 'Next track')}<span style="width:0"></span></div>` : ''}${ctl || idle ? `<div class="rw">${ctl ? ib('stop', 'Stop') : ''}${ib('browse', 'Browse media')}</div>` : ''}</div></div>`;
const row = (icon, k, v, sub) => `<div class="r">${icon ? ic(icon) : ''}<div class="k">${k}${sub ? `<small>${sub}</small>` : ''}</div><div class="w">${v}</div></div>`;
const st = k => t(`entity.sensor.status.state.${k}`);
const diag = (k, ends = '21 January 2027') => `<div class="cd"><h3>Diagnostic</h3>${row('info', t('entity.sensor.status.name'), st(k))}${row('cal', t('entity.sensor.approval_ends.name'), ends)}</div>`;
const A = k => t(`entity.media_player.player.state_attributes.${k}`);
const DETAILS = { 'Content type': 'Music', 'Duration': '0:04:05', 'Friendly name': NAME, 'Position': '92', 'Position updated': '22 December 2026 at 14:05:09',
  'Supported features': 'Pause, Seek, Previous Track, Next Track, Play Media, Stop, Play, Browse Media', 'Title': '03 Harbour lights',
  [A('queue_position.name')]: '3', [A('queue_length.name')]: '12', [A('queue_cut.name')]: A('queue_cut.state.false') };
const details = extra => `<div class="dl mo"><div class="h">${ib('back', 'Back to info')}<div class="tt"><small>${NAME}</small>Details</div>${ib('yaml', 'Toggle YAML mode')}</div><div class="c"><div class="gh">Entity</div><div class="gl"><div class="r"><div class="k">ID</div><div class="w">media_player.cassist_player</div>${ic('copy', 20)}</div>${row('', 'State', 'Playing')}${row('', 'Last changed', '22 December 2026 at 14:03:37')}${row('', 'Last updated', '22 December 2026 at 14:05:09')}</div><div class="gh">Attributes</div><div class="gl">${Object.entries({ ...DETAILS, ...extra }).sort((x, y) => new Intl.Collator('en').compare(x[0], y[0])).map(([k, v]) => row('', k, v)).join('')}</div></div></div>`;
const schematic = (name, action, k) => `<div class="sch"><b>Schematic, not a Home Assistant screen</b><p>Automation “${name}”, step “${action}”</p><p class="te">Error: ${t(`exceptions.${k}.message`)}</p></div>`;
const toast = k => `<div class="to"><div>${t(`exceptions.${k}.message`)}</div>${ic('close', 20)}</div>`;
// Media browser
const it = (kind, name) => `<button class="it"><span class="gi ${kind === 'play' ? 'pl' : ''}">${ic(kind)}</span><span dir="auto">${name}</span></button>`;
const browser = (title, { back, play, filter, items, mid }) => `<div class="dl br"><div class="h ${back ? 'hb' : ''}">${back ? ib('back', 'Back') : ''}<div class="tt">${title}</div>${ib('dots', 'Menu')}${ib('close', 'Close')}</div>${filter ? `<div class="flt">Filter ${title}</div>` : ''}${play ? `<div class="bh"><h3>${title}</h3><p>Library</p><button class="bt">${ic('play', 20)}Play</button></div>` : ''}${mid || `<div class="ls">${items.map(x => it(...x)).join('')}</div>`}</div>`;
const ROOT = t('common.library_root');
const LONG = 'Lantern Bay Radio Orchestra - Suite for a very long evening by the harbour, second movement, full rehearsal with spoken introduction';

const TOOLONG = browser('All recordings', { back: 1, filter: 1, play: 1, items: [['folder', t('common.folder_cut')], ['play', '0001 Tuning'], ['play', '0002 Opening'], ['play', '0003 Rain on glass']] });

export const boards = {
'01-setup': page('01', 'Pair with a player', 'Settings &gt; Devices &amp; services &gt; Add integration &gt; Cassist · desktop width · Home Assistant’s own colours', 2, [
  { h: 'Enter the address and the code', c: 'scrim', b: form('user'), n: 'The privacy sentence comes before the fields, because the contract requires it before access is given.' },
  { h: 'Checking', c: 'scrim d', b: dialog(t('config.step.user.title'), `<div class="pg"><div class="sp"></div>${md('config.progress.pairing')}</div>`), n: 'Usually under a second, at most about 15 seconds. No Cancel button: closing the window cannot undo a code that was already sent.' },
  { h: 'Success', c: 'scrim', b: dialog('Name and assign', `<div class="c">${md('config.create_entry.default')}<div class="dv"><div class="top">${ic('speaker', 32)}<div>Cassist</div></div><div class="fd"><div class="bx"><div><label>Device name</label><div class="v">${NAME}</div></div></div></div><div class="fd" style="margin:0"><div class="bx"><div><label>Area</label><div class="v">&nbsp;</div></div>${ic('down')}</div></div></div></div>`, '<button class="bt">Skip and finish</button>'), n: 'Only the first sentences are ours. Home Assistant adds the name, the area and the button.' },
  { h: 'Paired, but the player did not open', c: 'scrim d', b: form('connect', { base: 'still_closed' }), n: 'Shown after one more failed try. The code is used up, so this step does not ask for a new one.' },
  { h: 'Address and long code pasted', c: 'scrim', b: form('user', { addr: ADDR, code: '•'.repeat(CODE.length) }), n: 'The code has about 220 characters. The field stays one line, and Home Assistant hides the code.' },
  { h: 'The same, code shown with the eye', c: 'scrim d', b: form('user', { addr: ADDR, code: CODE }), n: 'An invented code. It contains the address, the player’s fingerprint and the one-time secret.' },
]),
'02-setup-problems': page('02', 'Pairing problems', 'Phone width, 360 px · the form returns with the address filled in and the code empty', 3, [
  { h: 'Wrong or old code', c: 'p scrim', b: form('user', { addr: ADDR, ec: 'code_refused' }) },
  { h: 'No answer', c: 'p scrim d', b: form('user', { addr: ADDR, ea: 'cannot_reach' }) },
  { h: 'Not the expected player', c: 'p scrim', b: form('user', { addr: ADDR, ea: 'not_confirmed' }) },
  { h: 'Pairing uncertain', c: 'p scrim d', b: abort('pairing_uncertain'), n: 'Home Assistant never sends the same code twice.' },
  { h: 'Already set up', c: 'p scrim', b: abort('already_configured'), n: 'Found before anything is sent, so the code can still be used in Reconfigure.' },
  { h: 'Paired, but no music player', c: 'p scrim d', b: abort('no_player'), n: 'The player gives one answer for “no player” and “no access”, so the text covers both.' },
  { h: 'Address not valid', c: 'p scrim', b: form('user', { addr: 'player.example', ea: 'invalid_address' }) },
  { h: 'Address and code do not match', c: 'p scrim d', b: form('user', { addr: 'https://other.example:8443', ea: 'address_mismatch' }), n: 'The code contains the address too. Found before anything is sent.' },
  { h: 'Code from a different player', c: 'p scrim', b: form('reconfigure', { addr: ADDR, ec: 'other_player' }), n: 'Only when pairing again. Found before anything is sent.' },
]),
'03-approval': page('03', 'Approval ends or is removed', 'Phone width · approval normally lasts 30 days', 3, [
  { h: '7 days before: Repairs', c: 'p', b: `<div class="cd"><h3>1 repair</h3><div class="rp"><span class="lg">${ic('speaker')}</span><div>${t('issues.approval_ending.title')}<small>1 minute ago by Cassist</small></div></div></div>${diag('working')}`, n: 'The device page always shows the date, written in the reader’s own language and format.' },
  { h: 'Opened from Repairs', c: 'p scrim d', b: fix('approval_ending') },
  { h: 'After “Pair again”', c: 'p scrim', b: form('reconfigure', { addr: ADDR, help: false }), n: 'Opened from Repairs, these windows have no Help button.' },
  { h: 'Approval has ended', c: 'p scrim d', b: form('reauth_expired', { addr: ADDR, help: false }), n: 'Home Assistant announces this itself as “Authentication expired for Cassist player”.' },
  { h: 'The player refused access', c: 'p scrim', b: form('reauth_removed', { addr: ADDR, help: false }), n: 'Same Home Assistant notice as 03D. It appears if the saved end date has not passed.' },
  { h: 'Paired again', c: 'p scrim d', b: abort('reauth_successful', false), n: 'The old pairing stays listed on the player until it ends.' },
]),
'04-repairs': page('04', 'Player not confirmed, leftover pairing', 'Repairs that stay until someone deals with them', 3, [
  { h: 'Player not confirmed', c: 'p scrim', b: fix('not_confirmed'), n: 'Never offers “trust anyway”. Home Assistant stops connecting until someone selects Try again.' },
  { h: 'After “Try again” failed', c: 'p scrim d', b: fix('not_confirmed', 'still_not_confirmed'), n: 'If nothing answers at all, the message says so instead.' },
  { h: 'Setup was not finished', c: 'p scrim', b: fix('pairing_uncertain'), n: 'Appears only if the window closed, or Home Assistant restarted, after the code may have been sent. After a restart the repair can be much newer than the pairing, so its age does not help.' },
]),
'05-player': page('05', 'Playing, paused, stopped', 'Dashboard card above, opened player below · desktop width, window higher than 750 px', 2, [
  { h: 'Playing', c: '', b: card({ title: '03 Harbour lights', ctl: 'pause', len: 1, at: 38 }) + more({ title: '03 Harbour lights', ctl: 'pause', pos: '01:32', len: '04:05', at: 38 }), n: 'On the card, Home Assistant hides Stop when Pause is there. Stop takes two taps: the three dots, then Stop. In the opened player only administrators see Settings and the three dots. Everyone sees History.' },
  { h: 'Paused', c: 'd', b: card({ title: '03 Harbour lights', ctl: 'play', len: 1, at: 38 }) + more({ title: '03 Harbour lights', ctl: 'play', pos: '01:32', len: '04:05', at: 38 }) },
  { h: 'Stopped', c: '', b: card({}) + more({ idle: true }), n: 'Nothing to resume, so there is no Play button. Home Assistant then also hides Browse media on the card. It stays behind the three dots. Home Assistant’s word for this state is Idle.' },
  { h: 'View only', c: 'd', b: card({ title: '03 Harbour lights', len: 1, at: 38 }) + more({ title: '03 Harbour lights', pos: '01:32', len: '04:05', at: 38, view: true }) + diag('view_only'), n: 'Paired with --view-only. No buttons, no Browse media, and the position cannot be moved.' },
]),
'06-player-problems': page('06', 'When something is wrong', 'Phone width · the card and the Status line on the device page · on cards narrower than 350 px Home Assistant hides the position bar', 3, [
  { h: 'Loading for a long time', c: 'p', b: card({ title: '07 Night ferry', ctl: 'pause', len: 1, at: 54 }) + diag('working'), n: '<b>Not shown, because the player does not report it.</b> In the opened view the time keeps running, and jumps back when sound returns.' },
  { h: 'Failed', c: 'p d', b: card({ title: '07 Night ferry' }) + diag('failed_storage'), n: 'The title stays, so people see which file it was. The Status line gives the reason. To go on: three dots, Browse media.' },
  { h: 'Some files skipped', c: 'p', b: card({ title: '09 Low tide', ctl: 'pause', len: 1, at: 12 }) + diag('skipped'), n: 'Music goes on. Details are in 12B.' },
  { h: 'Reconnecting', c: 'p d', b: card({ off: true }) + diag('reconnecting'), n: 'The title is cleared because it may be out of date. Home Assistant retries after 2 to 3 seconds, then more slowly, in the end about once a minute.' },
  { h: 'Unavailable, opened', c: 'p scrim', b: more({ state: 'Unavailable' }), n: 'Home Assistant’s own view and word, on a screen up to 750 px high. On a higher one the box is larger.' },
  { h: 'Access ended', c: 'p d', b: card({ off: true }) + diag('pair_again'), n: 'The day after 21 January 2027. No more retries. Home Assistant asks for pairing in Repairs, see 03D.' },
  { h: 'Player needs an update', c: 'p', b: card({ off: true }) + diag('update_needed'), n: 'Found when Home Assistant connects. No more retries.' },
  { h: 'The same, opened from Repairs', c: 'p scrim d', b: dialog('Repair' + SUB, `<div class="c"><h3 style="margin:0 0 10px;font-weight:500">${t('issues.update_needed.title')}</h3>${md('issues.update_needed.description')}</div>`, '<button class="bt pl">Ignore</button>', false), n: 'Home Assistant adds Ignore.' },
]),
'07-titles': page('07', 'Titles and unknown length', 'A title is the file name without its ending · phone width, screen up to 750 px high: Home Assistant makes the empty picture smaller', 3, [
  { h: 'Unknown length', c: 'p', b: card({ title: 'Kitchen recording', ctl: 'pause' }) + more({ title: 'Kitchen recording', ctl: 'pause' }), n: 'Home Assistant then hides the time and the position bar. We do not invent a length.' },
  { h: 'Long title', c: 'p d', b: card({ title: LONG, ctl: 'pause', len: 1, at: 21 }) + more({ title: LONG, ctl: 'pause', pos: '04:10', len: '19:48', at: 21 }), n: 'Card: cut with three points, and moves while the mouse is on it. Opened player: no points. The title slides slowly to its end and back by itself.' },
  { h: 'Japanese title', c: 'p', b: card({ title: '港の灯り 第三番「夜の船」', ctl: 'pause', len: 1, at: 60 }) + more({ title: '港の灯り 第三番「夜の船」', ctl: 'pause', pos: '02:27', len: '04:05', at: 60 }), n: 'The rough letter shapes come from the only Japanese font on the drawing computer.' },
  { h: 'Arabic title, English Home Assistant', c: 'p d', b: card({ title: 'أضواء الميناء 3', ctl: 'pause', len: 1, at: 60 }) + more({ title: 'أضواء الميناء 3', ctl: 'pause', pos: '02:27', len: '04:05', at: 60 }), n: 'The words run from right to left, but the line starts at the left, as Home Assistant does it.' },
  { h: 'Home Assistant set to Arabic', c: 'p', b: `<div dir="rtl" style="display:flex;flex-direction:column;gap:14px;flex:1">${card({ title: 'أضواء الميناء 3', ctl: 'pause', len: 1, at: 60 }) + more({ title: 'أضواء الميناء 3', ctl: 'pause', pos: '02:27', len: '04:05', at: 60 })}</div>`, n: 'Everything is mirrored, the buttons too. Only the playback buttons and the position bar stay from left to right, and on the card also Browse media. Our name stays English until someone translates it.' },
]),
'08-browse': page('08', 'Browse media', 'Home Assistant’s own media browser · desktop width', 2, [
  { h: 'Start', c: 'scrim', b: browser(ROOT, { items: [['folder', 'Evening walks'], ['folder', 'Harbour lights'], ['folder', 'Radio plays'], ['folder', 'أغاني البحر'], ['folder', '港の歌']] }), n: 'Folder sign: a tap opens the folder.' },
  { h: 'A folder with tracks', c: 'scrim d', b: browser('Harbour lights', { back: 1, play: 1, items: [['folder', 'Extras'], ['play', '1 Morning tide'], ['play', '2 Slow train'], ['play', '10 Last boat']] }), n: 'Play sign: a tap plays that one file. The large Play button plays the tracks of this folder in this order, without the folder Extras. 2 comes before 10.' },
  { h: 'A folder that holds only folders', c: 'scrim d', b: browser('Radio plays', { back: 1, items: [['folder', 'Season 1'], ['folder', 'Season 2'], ['folder', 'Season 10']] }), n: 'No Play button, because the player does not enter folders inside a folder.' },
  { h: 'Playing a file that was removed meanwhile', c: 'scrim', b: browser('Harbour lights', { back: 1, play: 1, items: [['play', '1 Morning tide'], ['play', '2 Slow train']] }) + `<div class="ovl">${toast('item_gone')}</div><div style="height:70px"></div>`, n: 'The list is a picture of the moment it was opened. Home Assistant cannot refresh it by itself.' },
]),
'09-browse-limits': page('09', 'Browse media: limits and problems', 'Phone width', 3, [
  { h: 'Folder too long', c: 'p scrim', b: TOOLONG, n: 'The note is the first line, so nobody has to scroll to find it. A tap on it shows 09F. The first line has a folder sign because Home Assistant has no sign for notes. Home Assistant adds the filter field from 10 lines up.' },
  { h: 'Empty folder', c: 'p scrim d', b: browser('New folder', { back: 1, mid: '<div class="mid">No items</div>' }), n: 'Home Assistant’s own words.' },
  { h: 'Loading', c: 'p scrim', b: browser('Media', { back: 1, mid: '<div class="mid" style="padding:0"><div class="sp" style="margin:40px auto"></div></div>' }), n: 'Long folders load in up to 16 parts before anything appears. No progress can be shown.' },
  { h: 'The folder is gone', c: 'p scrim d', b: `<div class="adl"><h3>Media browsing error</h3><div>${t('exceptions.browse_gone.message')}</div><div class="f"><button class="bt pl">OK</button></div></div>`, n: 'Home Assistant closes the browser and shows this window.' },
  { h: 'The folder is too slow', c: 'p scrim', b: `<div class="adl"><h3>Media browsing error</h3><div>${t('exceptions.browse_slow.message')}</div><div class="f"><button class="bt pl">OK</button></div></div>` },
  { h: 'After a tap on the note', c: 'p scrim', b: TOOLONG + `<div class="ovl">${toast('folder_cut')}</div>` },
]),
'10-uncertain-command': page('10', 'A command without an answer', 'Someone selected Next, and the player’s answer did not come', 3, [
  { h: '1 · Right away', c: 'p', b: card({ title: '03 Harbour lights', ctl: 'pause', len: 1, at: 38 }) + diag('unconfirmed') + toast('command_unconfirmed'), n: 'The message stays for 10 seconds, only for the person who selected the button. The card shows what the player last reported. Nothing is sent again.' },
  { h: '2 · Someone selects a button', c: 'p d', b: card({ title: '03 Harbour lights', ctl: 'pause', len: 1, at: 38 }) + diag('unconfirmed') + toast('still_checking'), n: 'Only until the player has reported its state, usually under a second. Stop always works, and is behind the three dots. After that, buttons work again, unless the player is still busy with the first command. Then it says so.' },
  { h: '3 · An automation runs', c: 'p', b: schematic('Good night', 'Pause', 'automation_refused') + diag('unconfirmed'), n: 'The text really appears in the trace of the automation, in red under the step. Refused, not saved for later. The automation stops here unless it is set to continue after errors. This applies to every automation, also one started by a clock or a door.' },
  { h: '4 · After the quiet minute', c: 'p d', b: card({ title: '04 Slow train', ctl: 'pause', len: 1, at: 28 }) + diag('working'), n: 'Automations work again 60 seconds after the player reported its state, or as soon as it accepts a command from a person. A lost connection or a new command starts the 60 seconds again.' },
  { h: 'An automation picks music', c: 'p', b: schematic('Sunday breakfast', 'Play media', 'automation_cannot_choose'), n: 'Also in the trace. Always refused, also outside the quiet minute. Otherwise it would work until the player restarts and then fail.' },
  { h: 'Connection lost during a command', c: 'p d', b: card({ off: true }) + diag('reconnecting') + toast('command_unconfirmed'), n: 'The quiet minute starts when the player is back and has reported its state.' },
]),
'11-large-text': page('11', 'Text at 200%', 'Phone width, 360 px, all text at twice its size · texts wrap and the windows scroll · Home Assistant keeps field values and titles on one line', 3, [
  { h: 'Pairing, wrong code', c: 'p scrim big2', b: form('user', { addr: ADDR, ec: 'code_refused' }) },
  { h: 'Player and message', c: 'p d big2', b: card({ title: '03 Harbour lights', ctl: 'pause' }) + diag('unconfirmed') + toast('command_unconfirmed') },
  { h: 'Browse media', c: 'p scrim big2', b: browser('Harbour lights', { back: 1, play: 1, items: [['folder', 'Extras'], ['play', '1 Morning tide'], ['play', '2 Slow train']] }) + `<div style="background:var(--card);padding:10px">${toast('item_gone')}</div>` },
]),
'12-details': page('12', 'Details: place in the folder and skipped files', 'Opened player &gt; three dots &gt; Details · for administrators only · desktop width', 2, [
  { h: 'Details, normal folder', c: 'scrim', b: details({}), n: 'Home Assistant sorts the lines by the alphabet. A single file has no Folder lines.' },
  { h: 'Details, with skipped files', c: 'scrim d', b: details({ [A('skipped_count.name')]: '2', [A('last_skipped_title.name')]: '02 Old tape', [A('last_skipped_reason.name')]: A('last_skipped_reason.state.damaged') }), n: 'The same lines, and three more that start with Skipped.' },
]),
};
