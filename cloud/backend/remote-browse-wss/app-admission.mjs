// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Private composition only. The caller must separately qualify its ingress
// profile and provide trusted, independently scoped admission and routing.
import { parseUpgradeProof } from './upgrade-proof.mjs';

const subprotocol = 'cassist.app.v1';
const nonce = /^[A-Za-z0-9+/]{21}[AQgw]==(?![\s\S])/;
const protocolFields = new Set(['sec-websocket-key','sec-websocket-version','sec-websocket-protocol']);
const deny = () => new Response(null,{status:403,headers:{'cache-control':'no-store'}});

function candidate(request, target, now) {
  if (request.method !== 'GET' || request.url !== target || request.body !== null) return false;
  const headers = request.headers;
  const upgrade = headers.get('upgrade'), connection = headers.get('connection');
  if (upgrade?.length !== 9 || upgrade.toLowerCase() !== 'websocket' ||
      connection?.length !== 7 || connection.toLowerCase() !== 'upgrade' ||
      headers.get('sec-websocket-version') !== '13' || headers.get('sec-websocket-protocol') !== subprotocol ||
      !nonce.test(headers.get('sec-websocket-key') ?? '') || headers.has('origin') || headers.has('cookie') ||
      headers.has('content-length') || headers.has('transfer-encoding')) return false;
  let fields = 0;
  for (const name of headers.keys()) {
    if (++fields > 64 || (name.startsWith('sec-websocket-') && !protocolFields.has(name))) return false;
  }
  return parseUpgradeProof(headers.get('authorization'),now) !== null;
}

export function createPrivateAppAdmission({origin, qualifyHttp1, wallClock, acquire, resolve}) {
  // Canonical configured origin only. No route before a caller establishes the
  // independently qualified HTTP/1.x ingress profile (never client headers).
  const trusted = new URL(origin);
  if (trusted.protocol !== 'https:' || trusted.origin !== origin ||
      ![qualifyHttp1,wallClock,acquire,resolve].every(fn=>typeof fn === 'function')) throw TypeError('invalid private app ingress');
  const target = `${origin}/v1/app`;
  return async request => {
    let release;
    try {
      if (!candidate(request,target,wallClock()) || qualifyHttp1() !== true) return deny();
      const budget = acquire();
      if (typeof budget !== 'function') return deny();
      release = budget;
      // These functions are bound to trusted local context by the installer.
      // The resolver gets no untrusted request, credential, target or headers.
      const dispatch = await resolve();
      if (typeof dispatch !== 'function') return deny();
      // Resolver/admission must have bounded latency. A delayed result may not
      // start a lease verification after the proof window has already elapsed.
      if (!parseUpgradeProof(request.headers.get('authorization'),wallClock())) return deny();
      const response = await dispatch(request);
      return response?.status === 101 ? response : deny();
    } catch { return deny(); }
    finally { if (release) try { release(); } catch { /* trusted cleanup must not throw */ } }
  };
}
