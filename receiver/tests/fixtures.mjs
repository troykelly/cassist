import {mountReceiver} from '../presentation/receiver.mjs';

const query = new URLSearchParams(location.search);
const locale = query.get('locale') || 'en';
const scene = query.get('scene') || 'playing';
const root = document.querySelector('#receiver');
const receiver = mountReceiver(root, {locale});
document.documentElement.lang = root.lang;
document.documentElement.dir = root.dir;
if (query.has('large')) document.documentElement.style.fontSize = '200%';
const titles = {
  en: {title: 'A map of quiet water', author: 'Robin Vale', chapter: 4, chapters: 12, position: {scope: 'book', elapsed: 754, total: 2320}},
  de: {title: 'Das Geräusch der Gezeiten im verlassenen Hafen und andere Geschichten', author: 'Maren Feld', secondary: 'Küstenaufzeichnungen von gestern und heute', chapter: 12, chapters: 24, position: {scope: 'book', elapsed: 5524, total: 8118}},
  ar: {title: 'على ضفاف المدينة الهادئة في نهاية الطريق الطويل', author: 'Noor Vale', chapter: 12},
};
let revision = 0;
function show({audio = 'playing', details = titles[locale], permission = 'granted', ...extra} = {}) {
  const {phase, failure, live, automatic, epoch = 1, detailsEpoch = epoch, ...outer} = extra;
  receiver.update({revision: ++revision, observation: {audio, phase, failure, live, automatic, mediaEpoch: epoch},
    detailsPermission: permission, detailsEpoch, freshPermission: true, details, ...outer});
}
const state = (phase, extra = {}) => show({audio: 'silent', phase, ...extra});
switch (scene) {
  case 'ready': state('idle'); break;
  case 'paused': show({audio: 'paused'}); break;
  case 'live': show({live: true, details: {title: 'Bay weather', secondary: 'Field reports'}}); break;
  case 'no-metadata': show({details: {}}); break;
  case 'connecting': state('connecting', {automatic: true}); break;
  case 'buffering': state('waiting', {automatic: true}); break;
  case 'reconnecting': state('retrying', {automatic: true}); break;
  case 'lost': state('exhausted'); break;
  case 'access': case 'format': case 'source': case 'failed': state('failed', {failure: scene}); break;
  case 'hidden': show({permission: 'denied'}); break;
  case 'hidden-paused': show({audio: 'paused', permission: 'denied'}); break;
  case 'hidden-live': show({live: true, permission: 'denied'}); break;
  case 'unsupported': case 'unverified': show({powerNotice: scene}); break;
  case 'pending': case 'stayedOn': show({audio: 'unknown', powerNotice: scene}); break;
  case 'unknown': show({audio: 'unknown', phase: 'retrying'}); break;
  case 'black': show(); show({displayEvent: 'showBlack'}); state('exhausted'); break;
  case 'off': show(); show({displayEvent: 'confirmedOff'}); state('exhausted'); break;
  case 'backOn': show(); show({displayEvent: 'confirmedOff'}); show({displayEvent: 'confirmedAuthorizedWake'}); break;
  case 'unblank': show(); show({displayEvent: 'showBlack'}); show({displayEvent: 'authorizedUnblank'}); break;
  default: show(); break;
}

// Test-only handle; not imported or exported from the presentation.
window.receiverTest = {show, receiver, root};
