const failures = new Map([['access', 'access'], ['format', 'format'], ['source', 'source']]);
const powerNotices = new Set(['unsupported', 'pending', 'unverified', 'stayedOn']);
const safeText = value => typeof value === 'string' && value.length <= 512
  ? value.replace(/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/gu, ' ').trim() : '';
const positive = value => Number.isSafeInteger(value) && value > 0;

// Only separate, current receiver evidence may assert playback or no audio.
function playbackState(observation) {
  if (observation.audio === 'playing') return 'playing';
  if (observation.audio === 'paused') return 'paused';
  if (observation.audio !== 'silent') return 'unknown';
  switch (observation.phase) {
    case 'idle': return 'ready';
    case 'connecting': return 'connecting';
    case 'waiting': return 'buffering';
    case 'retrying': return 'reconnecting';
    case 'exhausted': return 'lost';
    case 'failed': return failures.get(observation.failure) ?? 'failed';
    default: return 'unknown';
  }
}

function details(raw, live) {
  const chapter = positive(raw?.chapter) ? raw.chapter : null;
  const chapters = chapter && positive(raw.chapters) && raw.chapters >= chapter ? raw.chapters : null;
  const sample = raw?.position;
  const position = !live && (sample?.scope === 'book' || sample?.scope === 'item')
    && Number.isSafeInteger(sample.elapsed) && sample.elapsed >= 0
    && positive(sample.total) && sample.elapsed <= sample.total
    ? {scope: sample.scope, elapsed: sample.elapsed, total: sample.total} : null;
  return {title: safeText(raw?.title), author: safeText(raw?.author), secondary: safeText(raw?.secondary), chapter, chapters, position};
}

// Single ordered ingress. The adapter must reject stale asynchronous work before
// assigning a revision, and must submit a new snapshot on revocation or evidence loss.
export function createPresentationState() {
  let revision = -1;
  let black = false;
  let off = false;
  let needsFreshPermission = false;
  let pausedSample;
  return snapshot => {
    if (!Number.isSafeInteger(snapshot?.revision) || snapshot.revision < 0 || snapshot.revision <= revision) return null;
    revision = snapshot.revision;
    const wasBlack = black;
    const wasOff = off;
    switch (snapshot.displayEvent) {
      case 'showBlack': if (!off) black = true; break;
      case 'confirmedOff': off = true; break;
      case 'authorizedUnblank': if (!off) black = false; break;
      case 'confirmedAuthorizedWake': off = false; break;
      default: break;
    }
    if (black || off) {
      needsFreshPermission = true;
      pausedSample = undefined;
      return {kind: 'blank'};
    }
    const observation = snapshot.observation ?? {};
    const audioState = playbackState(observation);
    if (wasOff) return {kind: 'backOn', audioState};
    if (wasBlack) return {kind: audioState, live: isLive(observation, audioState), details: null, audioState,
      automatic: observation.automatic === true};
    if (powerNotices.has(snapshot.powerNotice)) {
      needsFreshPermission = true;
      pausedSample = undefined;
      return {kind: snapshot.powerNotice, audioState};
    }
    const live = isLive(observation, audioState);
    const active = audioState === 'playing' || audioState === 'paused';
    const current = active && snapshot.detailsPermission === 'granted' && snapshot.detailsEpoch === observation.mediaEpoch
      && positive(observation.mediaEpoch);
    if (!current) needsFreshPermission = true;
    const allowed = current && (!needsFreshPermission || snapshot.freshPermission === true);
    if (allowed) needsFreshPermission = false;
    const visible = allowed ? details(snapshot.details, live) : null;
    // Do not turn ticking or invalid position evidence into a paused seek.
    if (visible?.position && audioState === 'paused') {
      const key = observation.mediaEpoch;
      if (pausedSample?.key === key && pausedSample.position.scope === visible.position.scope
          && pausedSample.position.total === visible.position.total) visible.position = pausedSample.position;
      else pausedSample = {key, position: visible.position};
    } else pausedSample = undefined;
    return {kind: audioState, live, details: visible, audioState,
      automatic: observation.automatic === true};
  };
}

function isLive(observation, state) {
  return (state === 'playing' || state === 'paused') && observation.live === true;
}
