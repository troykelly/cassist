// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Private discovery of an already installed one-time lease, not an issuer.
// Trusted routing supplies scope and leg. The bearer cannot select its owner.
const prefix = /^(cv1\.([1-9][0-9]{0,15})\.([1-9][0-9]{0,15})\.[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048])(?![\s\S])/;
const encoder = new TextEncoder();
export const maxProofLifetimeMs = 60_000;

export function parseUpgradeProof(header, now) {
  if (typeof header !== 'string' || header.length > 88 || header.slice(0,7).toLowerCase() !== 'bearer ' ||
      !Number.isSafeInteger(now) || now <= 0) return null;
  const parsed = prefix.exec(header.slice(7));
  if (!parsed) return null;
  const [, proof, revision, deadline] = parsed;
  const until = Number(deadline);
  if (!Number.isSafeInteger(Number(revision)) || !Number.isSafeInteger(until) || until <= now || until-now > maxProofLifetimeMs) return null;
  return {proof,revision,until};
}

export async function verifyUpgradeProof(request, scope, leg, now) {
  const parsed = parseUpgradeProof(request?.headers?.get('authorization'),now);
  if (!parsed) return null;
  const {proof,revision,until} = parsed;
  const data = encoder.encode(JSON.stringify(['cassist-wss-lease-v1',scope.environment,scope.tenant,scope.registration,scope.route,leg,proof]));
  try {
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256',data));
    const hash = btoa(String.fromCharCode(...digest)).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
    return {lease:`${revision}_${hash}`,until};
  } finally { data.fill(0); }
}
