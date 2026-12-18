// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Fixture-only producer. Never add this to a deployable module closure.
export async function syntheticProof(scope, leg, revision, until) {
  const b64 = bytes => btoa(String.fromCharCode(...bytes)).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
  const entropy = crypto.getRandomValues(new Uint8Array(32));
  const token = `cv1.${revision}.${until}.${b64(entropy)}`;
  entropy.fill(0);
  const material = new TextEncoder().encode(JSON.stringify(['cassist-wss-lease-v1',scope.environment,scope.tenant,scope.registration,scope.route,leg,token]));
  try {
    return {token,lease:`${revision}_${b64(new Uint8Array(await crypto.subtle.digest('SHA-256',material)))}`};
  } finally { material.fill(0); }
}
