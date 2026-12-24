// Settings, adding streams, the secure address and the first visit.
import { icon, mark } from './look.js';
import { esc } from './app.js';
import { shead } from './rooms.js';
const act = (name, ...args) => `data-act="${name}" data-args="${esc(JSON.stringify(args))}" data-k="${name}-${args.join('-')}"`;
const btn = (label, a, cls = '', ic = '') => `<button class="btn ${cls}" ${a}>${ic && icon(ic)}<span>${label}</span></button>`;
const net = { key: 'interface', label: 'Network', type: 'choice', choices: ['Studio network (port 2)', 'Home network (port 1)'], help: 'Where the sound comes in.' };
const addr = { key: 'address', label: 'Multicast address', type: 'text', value: '239.0.0.1:5004', help: 'It is in the settings of the sending device.' };
const bits = { key: 'encoding', label: 'Format', type: 'choice', choices: ['24 bit', '16 bit'], advanced: true }, delay = { key: 'delay', label: 'Delay in milliseconds', type: 'number', value: 60, advanced: true, help: 'More, if the sound breaks up.' };
// In the product, the engine sends this description. The page only draws it.
export const KINDS = {
  url: { short: 'Web radio', name: 'Web address or radio', help: 'A radio station or a file on the internet', fields: [{ key: 'url', label: 'Web address', type: 'url', value: 'https://radio.example/stream' }] },
  aes67: { short: 'AES67', name: 'AES67', help: 'For most studio devices', warn: 'open', fields: [net, addr, bits, delay] },
  ravenna: { short: 'RAVENNA', name: 'RAVENNA', help: 'For devices that name RAVENNA in their settings', warn: 'open', fields: [net, addr, bits, delay] },
  st2110_30: { short: 'ST 2110-30', name: 'SMPTE ST 2110-30', help: 'For broadcast devices', warn: 'open', fields: [net, addr, bits] },
  milan: { short: 'Milan', name: 'AVB or Milan', help: 'Needs switches that support it', off: 'No AVB network card in the computer that plays' },
  vban: { short: 'VBAN', name: 'VBAN', help: 'Sound from another computer', warn: 'open', fields: [{ key: 'sender', label: 'Address of the other computer', type: 'text', value: '192.0.2.20' }, { key: 'stream', label: 'Stream name', type: 'text', value: 'Stream1', help: 'Exactly as on the other computer.' }, delay] },
  webrtc: { short: 'WebRTC', name: 'WebRTC', help: 'Sound from a web browser', fields: [net] },
};
const field = (f) => `<div class="field"><label for="f-${f.key}">${f.label}</label>${f.type === 'choice' ? `<select id="f-${f.key}" name="${f.key}">${f.choices.map((c) => `<option>${c}</option>`).join('')}</select>` : `<input id="f-${f.key}" name="${f.key}" type="${f.type}" value="${esc(f.value ?? '')}" required>`}${f.help ? `<small>${f.help}</small>` : ''}</div>`;
const rows = (l) => `<ul class="rows">${l.join('')}</ul>`, go = (a, x, dir) => `<li><button class="row ${x.off ? 'dead' : ''}" ${x.off ? 'disabled' : act('open', 'kind', a, dir)}><span class="t"><b>${x.name}</b><span>${x.off ? `<span class="state warn">${icon('warn')}<span>${x.off}</span></span>` : x.help}</span></span>${x.off ? '' : icon('go')}</button></li>`;
const STUDIO = ['aes67', 'ravenna', 'st2110_30', 'milan'];
export const addAny = () => `${shead('Add sound or place')}${rows([['live', 'Add a sound', 'Radio, another computer, a studio stream', 'add'], ['speaker', 'Add a place', 'Where sound can go: a studio device, another computer', 'addout']].map(([i, a, b, c]) => `<li><button class="row" ${act('open', c)}>${icon(i)}<span class="t"><b>${a}</b><span>${b}</span></span>${icon('go')}</button></li>`))}`;
export function setupForm(k, dir) {
  const inn = dir === 'in', kinds = (f) => rows(Object.entries(KINDS).filter(([a]) => (inn || a !== 'url') && f(STUDIO.includes(a))).map(([a, x]) => go(a, x, dir)));
  if (!k) return `${shead(inn ? 'Add a sound' : 'Add speaker')}${inn ? `<section><h2>Found in your network</h2>${rows([['aes67', 'Studio C'], ['ravenna', 'Mobile desk']].map(([a, n]) => `<li><button class="row" ${act('found', a, n)}>${icon('live')}<span class="t"><b>${n}</b><span>${KINDS[a].name}</span></span>${icon('plus')}</button></li>`))}</section>` : `<p>Cast speakers appear by themselves, when they use the same Wi-Fi.</p><p class="btns block">${btn('Speaker not showing?', act('open', 'help'), 'tone')}</p>`}
    <section class="block"><h2>${inn ? 'At home' : 'Another computer'}</h2>${kinds((st) => !st)}</section><section class="block"><h2>Studio</h2>${kinds((st) => st)}</section>`;
  const x = KINDS[k], more = x.fields.filter((f) => f.advanced);
  return `${shead(x.name)}<form data-form="stream" data-kind="${k}" data-dir="${dir}">${field({ key: 'name', label: 'Name', type: 'text', value: '', help: 'As you want to see it in Cassist.' })}${x.fields.filter((f) => !f.advanced).map(field).join('')}${more.length ? `<details><summary>More settings</summary>${more.map(field).join('')}</details>` : ''}
    ${x.warn ? `<div class="note warn">${icon('warn')}<p><strong>This sound is not protected.</strong>Anybody in this network can listen to it, or send in its name.</p></div>` : ''}<button class="btn pri"><span>Add</span></button></form>`;
}
export const settings = () => `<div class="head"><h1>Settings</h1></div><ul class="rows" style="max-inline-size:44rem">${[
  ['lock', 'Secure address', 'Open Cassist without a browser warning', act('open', 'secure', 'form')], ['live', 'Add a sound', 'Radio, studio streams, another computer', act('open', 'add')], ['speaker', 'Add speaker', 'Also studio devices and other computers', act('open', 'addout')],
  ['group', 'New group', 'A name for rooms you use together', act('open', 'group')],
].map(([i, a, b, c]) => `<li><button class="row" ${c}>${icon(i)}<span class="t"><b>${a}</b><span>${b}</span></span>${icon('go')}</button></li>`).join('')}</ul>
  <section class="block"><h2>Colours</h2><p class="btns" style="margin-block-start:.6rem">${btn('Light', act('theme', 'light'))}${btn('Dark', act('theme', 'dark'))}</p></section>`;

const PROVIDERS = [{ id: 'cloudflare', name: 'Cloudflare' }];
const STEPS = ['Check the token', 'Write the DNS record', 'Wait until the record can be seen', 'Get the certificate'];
export function secure(st = 'form') {
  const steps = (n, bad) => `<ol class="steps block">${STEPS.map((t, i) => `<li class="${i < n ? '' : i === n ? (bad ? 'bad' : 'doing') : 'todo'}">${icon(i < n ? 'check' : i > n ? 'round' : bad ? 'x' : 'work')}<span>${t}<small>${i < n ? 'Done' : i === n ? (bad ? 'Did not work' : 'Now') : 'Not started'}</small></span></li>`).join('')}</ol>`;
  const facts = (r) => `<dl class="block"><dt>Address</dt><dd class="mono">https://cassist.example.com:8443</dd><dt>DNS provider</dt><dd>Cloudflare, token stored</dd><dt>Valid until</dt><dd>23 March 2027</dd><dt>Renewal</dt><dd>${r}</dd></dl>`;
  if (st === 'working') return `${shead('Secure address')}<p>Cassist is getting a certificate for <b class="mono">cassist.example.com</b>. This takes a few minutes. You can close this page. The music plays on.</p>${steps(2)}`;
  if (st === 'ready') return `${shead('Secure address')}<div class="note">${icon('lock')}<p><strong>Your secure address is ready.</strong>This browser can reach it.</p></div>${facts('By itself, around 21 February')}<p class="btns block">${btn('Open the secure address', act('close'), 'pri', 'lock')}${btn('Change', act('swap', 'secure', 'form'))}</p><p class="mut block">You pair this browser once more there. Without internet, use <span class="mono">https://192.0.2.10:8443</span>. It always works.</p>`;
  if (st === 'renew') return `${shead('Secure address')}<div class="note warn">${icon('warn')}<p><strong>The last renewal did not work.</strong>Cloudflare no longer accepts the token. Your address still works until 23 March 2027. Make a new token and enter it here.</p></div>${facts('Next try today at 18:40')}<p class="btns block">${btn('Enter a new token', act('swap', 'secure', 'form'), 'pri')}${btn('Try now', act('swap', 'secure', 'working'))}</p>`;
  if (st === 'failed') return `${shead('Secure address')}<div class="note err">${icon('warn')}<p><strong>Cloudflare did not accept the token.</strong>Check that it has the right “DNS: Edit” for example.com, then enter it again. Nothing was changed. Cassist works at its present address.</p></div>${steps(0, true)}<p class="btns block">${btn('Enter the token again', act('swap', 'secure', 'form'), 'pri')}</p>`;
  return `${shead('Secure address')}<p>With a domain of your own, browsers open Cassist without a warning. Cassist gets a free certificate and renews it by itself.</p><form data-form="secure" class="block">
    <fieldset><legend>Who manages your domain?</legend><div class="pick">${PROVIDERS.map((p) => `<label><input type="radio" name="provider" checked><span>${p.name}</span></label>`).join('')}<label><input type="radio" name="provider" disabled><span>Others<small>Not yet. They will come later.</small></span></label></div></fieldset>
    <div class="field"><label for="dn">Name for Cassist</label><input id="dn" name="name" class="mono" value="cassist.example.com" required autocapitalize="none" spellcheck="false" aria-describedby="dn-h"><small id="dn-h">A name in your domain. It becomes public in the lists of all certificates.</small></div>
    <div class="field"><label for="tk">Cloudflare API token</label><input id="tk" name="token" type="password" autocomplete="off" required aria-describedby="tk-h"><small id="tk-h">In Cloudflare: My Profile, API Tokens, Create Token, “Edit zone DNS”, and choose only this domain.</small></div>
    <div class="note warn">${icon('warn')}<p><strong>Keep this token safe.</strong>Whoever has it can change every DNS record of this domain, and so take over its websites and e-mail. Cassist stores it only on the computer that plays and never shows it again.</p></div>
    <label class="row tick"><input type="checkbox" checked><span class="t">Let the name point to this computer that plays<span style="display:block">Cassist keeps it right when the address changes. Everybody on the internet can look up this home address, but not reach it.</span></span></label>
    <label class="row tick"><input type="checkbox" name="terms" required><span class="t">I accept the <a href="https://letsencrypt.org/repository/" target="_blank" rel="noopener" style="color:var(--acc)">terms of Let’s Encrypt</a>, who issue the certificate.</span></label><button class="btn pri">${icon('lock')}Get the certificate</button></form>`;
}
export const first = () => `<p class="brand gap">${mark}Cassist</p><h1>Your browser will show a warning. That is expected.</h1>
  <p class="block">Your browser shows a warning, because Cassist made its certificate itself. It can come again, for example after a week. Continue only if you are at home and the address is the one shown here.</p>
  <p class="note block">${icon('lock')}<b class="mono">https://192.0.2.10:8443</b></p>
  <ol class="num block"><li><p>Tap <b>Continue</b>. The warning appears.</p></li><li><p>Check the address. Then tap <b>Advanced</b>.</p></li><li><p>Tap <b>Proceed</b>.</p></li></ol>
  <button class="btn pri wide-btn" onclick="location.search='?open=pair'"><span>Continue</span></button>
  <details class="block"><summary>More</summary><p>Safari says <b>Show details</b> and <b>Visit this website</b>. Firefox says <b>Advanced</b> and <b>Accept the risk</b>.</p><p>On other websites, such a warning is a reason to leave. With an address of your own, it goes away.</p><p>To be quite sure, compare the fingerprint of the certificate with the one that the computer that plays shows.</p></details>`;
export const pair = () => {
  const bad = new URLSearchParams(location.search).has('badcode');
  return `<p class="brand gap">${mark}Cassist</p><h1>Connect this browser</h1><p class="block"><b>The first browser?</b> Cassist shows a code at the end of its installation, on the computer that plays.</p><p class="gap"><b>Another browser?</b> In one that is already connected: Settings, Paired devices, Add a browser.</p>
  <form onsubmit="event.preventDefault();event.stopPropagation();location.search='?world=empty'"><div class="field"><label for="pc">Code</label><input id="pc" class="code" value="${bad ? 'R3HW6NCD' : ''}" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" required aria-describedby="pc-h" ${bad ? 'aria-invalid="true"' : ''}>${bad ? `<p class="bad state err" role="alert">${icon('warn')}<span>This code does not work. It may be mistyped, used or too old. Check it, or make a new one.</span></p>` : ''}<small id="pc-h">Letters and digits, for example K7M4-X9TQ. It works once, for 5 minutes.</small></div>
  <div class="field"><label for="pn">Name of this browser</label><input id="pn" value="My phone" required><small>So that you can recognise it later and remove it.</small></div>
  <div class="note">${icon('rooms')}<p><strong>This browser can then</strong>see the names of all rooms and what plays in them, and change it.</p></div><button class="btn pri"><span>Connect</span></button></form>`;
};
