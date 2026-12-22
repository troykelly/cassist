// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { BrowseRelay } from './relay.mjs';
import { verifyUpgradeProof } from './upgrade-proof.mjs';

const MAX_APPS = 16;
const STATE_LIMIT = 24576;
// Not a lease, grant, or revision. Used only if retirement cannot invalidate
// the runtime attachment. Its scope is the exact currently spent engine lease.
const RETIRED_ENGINE = '!engine-retired';
const INIT = `CREATE TABLE browse_authority (
  singleton INTEGER PRIMARY KEY CHECK (singleton BETWEEN 1 AND 4),
  environment TEXT NOT NULL, tenant TEXT NOT NULL, registration TEXT NOT NULL, route TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 0), observed_at INTEGER NOT NULL CHECK (observed_at > 0),
  projection TEXT NOT NULL CHECK (length(projection) <= ${STATE_LIMIT}),
  consumed TEXT NOT NULL CHECK (length(consumed) <= 2048)) STRICT`;
const LOAD = `SELECT environment, tenant, registration, route, revision, observed_at AS observedAt, projection, consumed
  FROM browse_authority WHERE singleton = ?`;
const keys = ['environment','tenant','registration','route'];
const opaque = x => typeof x === 'string' && /^[A-Za-z0-9_-]{16,96}(?![\s\S])/.test(x);
const instance = x => typeof x === 'string' && /^[A-Za-z0-9_-]{1,64}(?![\s\S])/.test(x);
const natural = x => Number.isSafeInteger(x) && x > 0;
const sequence = x => Number.isSafeInteger(x) && x >= 0;
const shape = (x, fields) => x && typeof x === 'object' && Object.keys(x).length === fields.length && fields.every(k => Object.hasOwn(x,k));
const appFields = ['authority','lease','device','session','member','role','deviceApproved','sessionLive','paid','optedIn','canRead','expires'];
const engineFields = ['authority','lease','generation','instance','connection','registered','attested','expires'];
const appFlags = ['member','deviceApproved','sessionLive','paid','optedIn','canRead'];
const tenantAppFields = [...appFields.filter(k=>k !== 'paid'),'entitlement'];
const tenantAppFlags = appFlags.filter(k=>k !== 'paid');
const same = (left, right) => keys.every(k => left?.[k] === right?.[k]);
function leaseRevision(value) {
  if (!opaque(value)) return NaN;
  const match = /^([1-9][0-9]{0,15})_([A-Za-z0-9_-]{16,64})(?![\s\S])/.exec(value);
  return match ? Number(match[1]) : NaN;
}
function canonical(x, fields) { return Object.fromEntries(fields.map(k=>[k,x[k]])); }

function validateProjection(value, revision, tenant = false) {
  if (!shape(value,['engine','apps']) || !Array.isArray(value.apps) || value.apps.length > MAX_APPS) return null;
  const {engine,apps} = value;
  const lease = x => natural(leaseRevision(x)) && leaseRevision(x) <= revision;
  if (engine === null) return apps.length === 0 ? {engine:null,apps:[]} : null;
  if (!shape(engine,engineFields) || !['authority','generation','connection'].every(k=>opaque(engine[k])) || !instance(engine.instance) ||
      !lease(engine.lease) || engine.registered !== true || engine.attested !== true || !natural(engine.expires)) return null;
  const seen = new Set([engine.lease]);
  const fields = tenant ? tenantAppFields : appFields;
  const flags = tenant ? tenantAppFlags : appFlags;
  for (const app of apps) {
    if (!shape(app,fields) || !['authority','device','session','role'].every(k=>opaque(app[k])) ||
        !flags.every(k=>app[k] === true) || !lease(app.lease) || seen.has(app.lease) || !natural(app.expires) ||
        (tenant && !natural(app.entitlement))) return null;
    seen.add(app.lease);
  }
  return {engine:canonical(engine,engineFields), apps:apps.map(app=>canonical(app,fields)).sort((a,b)=>a.lease < b.lease ? -1 : 1)};
}

const leaseSet = value => new Set([value.engine?.lease,...value.apps.map(app=>app.lease)]);
function decodeOwner(rows, scope, tenant = false) {
  const row = rows[0];
  if (rows.length !== 1 || !same(scope,row) || !sequence(row.revision) || !natural(row.observedAt) ||
      typeof row.projection !== 'string' || row.projection.length > STATE_LIMIT ||
      typeof row.consumed !== 'string' || row.consumed.length > 2048) throw Error('invalid persisted owner');
  const parsed = validateProjection(JSON.parse(row.projection),row.revision,tenant);
  if (!parsed || JSON.stringify(parsed) !== row.projection) throw Error('invalid persisted projection');
  const used = JSON.parse(row.consumed);
  const leases = leaseSet(parsed);
  if (!Array.isArray(used) || used.length > MAX_APPS + 2 ||
      !used.every(x=>x === RETIRED_ENGINE ? parsed.engine !== null && used.includes(parsed.engine.lease) : opaque(x) && leases.has(x)) ||
      new Set(used).size !== used.length || JSON.stringify(used) !== row.consumed) throw Error('invalid persisted use');
  return {row,parsed,used:new Set(used)};
}

/** Off-path lifecycle only. The trusted allocator chooses virgin allocation
 * or existing-owner verification before invocation. A virgin allocation MUST
 * be independently fenced against prior use/restore; table absence is not
 * such proof. Never infer virgin status from a read error or missing row. */
export function provisionRelayAuthority(storage, scope, now, lifecycle) {
  if (!shape(scope,keys) || !keys.every(k=>opaque(scope[k])) || !natural(now) ||
      !['verified-virgin','existing'].includes(lifecycle)) return false;
  const sql = (query,...params) => storage.sql.exec(query,...params).toArray();
  try {
    return storage.transactionSync(() => {
      if (lifecycle === 'verified-virgin') {
        // No IF NOT EXISTS: even a lost singleton in an existing table
        // must never enter the initial epoch again.
        provisionRegistrationRows(storage,[scope],now);
      }
      const {row} = decodeOwner(sql(LOAD,1),scope);
      return now >= row.observedAt;
    });
  } catch { return false; }
}

// Internal allocation port. Caller holds the exclusive provisioning transaction
// and has independently established the entire namespace is virgin.
export function provisionRegistrationRows(storage, scopes, now) {
  if (!Array.isArray(scopes) || !scopes.length || scopes.length > 4 || !natural(now) ||
      !scopes.every(scope=>shape(scope,keys) && keys.every(k=>opaque(scope[k])))) throw Error('invalid registration allocation');
  const sql = (query,...params) => storage.sql.exec(query,...params).toArray();
  sql(INIT);
  for (const [index,scope] of scopes.entries()) {
    const rows = sql(`INSERT INTO browse_authority VALUES (?, ?, ?, ?, ?, 0, ?, ?, '[]') RETURNING revision`,
      index+1,...keys.map(k=>scope[k]),now,JSON.stringify({engine:null,apps:[]}));
    if (rows.length !== 1) throw Error('initialization failed');
  }
}

export function verifyRegistrationRows(storage, scopes, now) {
  return scopes.every((scope,i)=>decodeOwner(storage.sql.exec(LOAD,i+1).toArray(),scope,true).row.observedAt <= now);
}

// Private same-DO composition. applyVerified is an internal control-plane
// port, not an event verifier or an RPC handler. Upstream serializes all
// verified effects into complete snapshots for this one fixed registration.
// Nobody else may write this table while the owner is live.
export function createAuthorizedBrowseRelay(ctx, {storage, scope, verifyAppUpgrade, verifyEngineUpgrade, upgradeProof = false, ...deps}, tenant = null) {
  // Select exactly one trusted installation mode. A failed proof cannot reach
  // either legacy verifier, and a client cannot choose the mode or scope.
  if (!shape(scope,keys) || !keys.every(k=>opaque(scope[k])) ||
      (upgradeProof === true ? !tenant || verifyAppUpgrade !== undefined || verifyEngineUpgrade !== undefined
        : upgradeProof !== false || typeof verifyAppUpgrade !== 'function' || typeof verifyEngineUpgrade !== 'function') ||
      typeof deps.wallClock !== 'function' || typeof deps.monotonicClock !== 'function')
    throw new TypeError('invalid private relay authority composition');
  const slot = tenant?.slot ?? 1;
  if (!Number.isInteger(slot) || slot < 1 || slot > 4 || (tenant && typeof tenant.current !== 'function'))
    throw new TypeError('invalid tenant registration owner');
  scope = Object.freeze(canonical(scope,keys));
  let loaded = false, fault = false, locked = false, last = 0, lastMono = 0, revision = 0, observedAt = 0;
  let projection = {engine:null,apps:[]}, encoded = JSON.stringify(projection), grants = new Map(), consumed = new Set();
  const proofDeadlines = upgradeProof ? new WeakMap() : null;
  const sql = (query,...params) => storage.sql.exec(query,...params).toArray();
  function install(value, rev, at, blob, used) {
    projection = value; revision = rev; observedAt = at; encoded = blob;
    grants = new Map(projection.apps.map(app=>[app.lease,app]));
    consumed = used;
  }
  function load() {
    if (fault) return false;
    if (loaded) return true;
    try {
      const {row,parsed,used} = decodeOwner(sql(LOAD,slot),scope,!!tenant);
      install(parsed,row.revision,row.observedAt,row.projection,used);
      loaded = true;
      return true;
    } catch { fault = true; return false; }
  }
  function clock() {
    const now = deps.wallClock();
    if (!natural(now) || now < Math.max(last,observedAt)) return null;
    last = now;
    return now;
  }
  function matches(peer, now, upgrading = false) {
    const engine = projection.engine;
    if (!engine || consumed.has(RETIRED_ENGINE) || engine.expires <= now || !peer || peer.v !== 1 || peer.route !== scope.route ||
        (peer.leg !== 'engine' && peer.leg !== 'app') || peer.generation !== engine.generation || peer.instance !== engine.instance ||
        !natural(peer.expires) || peer.expires <= now) return false;
    const grant = peer.leg === 'engine' ? engine : grants.get(peer.lease);
    return !!grant && (!tenant || tenant.current(peer.leg, grant, now, peer.expires)) &&
      grant.authority === peer.authority && grant.lease === peer.lease &&
      consumed.has(peer.lease) !== upgrading &&
      peer.expires <= Math.min(engine.expires,grant.expires);
  }
  function recoverAuthority(peer, engine) {
    try {
      if (!load()) return false;
      const now = clock();
      return now !== null && matches(peer,now) && (peer.leg === 'engine' || (engine?.leg === 'engine' && matches(engine,now)));
    } catch { return false; }
  }
  function retireEngineLease(peer) {
    if (!load() || !projection.engine || projection.engine.lease !== peer.lease || !consumed.has(peer.lease)) return;
    if (consumed.has(RETIRED_ENGINE)) return;
    const next = new Set(consumed).add(RETIRED_ENGINE);
    try {
      // Transport failure can occur inside synchronous withAuthority release.
      // Preserve the projection and clock; compare the exact loaded use set.
      const rows = storage.transactionSync(() => sql(`UPDATE browse_authority SET consumed = ?
        WHERE singleton = ? AND revision = ? AND consumed = ? RETURNING revision`,
      JSON.stringify([...next]),slot,revision,JSON.stringify([...consumed])));
      if (rows.length !== 1) throw Error('authority owner changed');
      consumed = next;
    } catch { fault = true; }
  }
  function withAuthority({stage,peer,engine,op,deadline,verified}, release) {
    if (locked || !['upgrade','dispatch','result','error'].includes(stage)) return undefined;
    try {
      const upgrading = stage === 'upgrade';
      if (!load()) return undefined;
      const now = clock();
      if (now === null || !matches(peer,now,upgrading) ||
          (peer.leg === 'app' && (engine?.leg !== 'engine' || !matches(engine,now)))) return undefined;
      const cutoff = upgrading && proofDeadlines ? proofDeadlines.get(verified) : undefined;
      if (upgrading && proofDeadlines && !(now < cutoff)) return undefined;
      if (!upgrading) {
        const mono = deps.monotonicClock();
        if (!Number.isFinite(mono) || mono < lastMono) return undefined;
        lastMono = mono;
        // An error carries no engine data, so it needs current authority but
        // not an unexpired read: it is also how an expired read is reported.
        if (peer.leg !== 'app' || (stage !== 'error' && (op !== 'engine.capabilities' ||
            !Number.isFinite(deadline) || deadline <= mono))) return undefined;
      }
      locked = true;
      try {
        if (upgrading) {
          // The relay calls this once, synchronously, after its inventory
          // and directly before native allocation: a harmless refusal keeps
          // the lease, while no socket can exist before the durable burn.
          // Nothing refunds a burn, including expiry or allocation failure.
          return release(() => {
            const next = new Set(consumed).add(peer.lease);
            const rows = storage.transactionSync(() => sql(`UPDATE browse_authority SET consumed = ?, observed_at = ?
               WHERE singleton = ? AND revision = ? AND consumed = ? RETURNING revision`,
             JSON.stringify([...next]),now,slot,revision,JSON.stringify([...consumed])));
            if (rows.length !== 1) throw Error('authority owner changed');
            consumed = next; observedAt = now;
            const acceptAt = clock();
            return acceptAt !== null && (!proofDeadlines || acceptAt < cutoff) && matches(peer,acceptAt) &&
              (peer.leg !== 'app' || matches(engine,acceptAt));
          });
        }
        return release();
      } catch (error) {
        if (upgrading) { fault = true; relay.invalidateAuthority(); }
        throw error;
      } finally { locked = false; }
    } catch { return undefined; }
  }
  const verifiedFields = ['authority','lease','generation','instance','expires'];
  const registrations = [...keys,...verifiedFields];
  const relay = new BrowseRelay(ctx, {...deps,withAuthority,recoverAuthority,retireEngineLease,verifyUpgrade:async input => {
    // Trusted routing selects the private verifier, not an HTTP role header.
    const leg = input?.leg;
    if (leg !== 'engine' && leg !== 'app') return null;
    if (proofDeadlines) {
      const proof = await verifyUpgradeProof(input.request,scope,leg,deps.wallClock());
      if (!proof || !load()) return null;
      const now = clock();
      const engine = projection.engine;
      const grant = leg === 'app' ? grants.get(proof.lease) : engine;
      if (!engine || !grant || now === null || now >= proof.until) return null;
      const peer = {v:1,leg,route:scope.route,authority:grant.authority,lease:proof.lease,
        instance:engine.instance,generation:engine.generation,expires:Math.min(engine.expires,grant.expires)};
      if (!matches(peer,now,true)) return null;
      proofDeadlines.set(peer,proof.until);
      return Object.freeze(peer);
    }
    const claims = await (leg === 'engine' ? verifyEngineUpgrade(input.request) : verifyAppUpgrade(input.request));
    const fields = [...registrations,...(leg === 'app' ? ['device','session'] : ['connection'])];
    if (!shape(claims,fields) || !same(scope,claims) || !load()) return null;
    const now = clock();
    const peer = {v:1,leg,...canonical(claims,verifiedFields),route:scope.route};
    if (now === null || !matches(peer,now,true)) return null;
    const grant = leg === 'app' ? grants.get(peer.lease) : projection.engine;
    if (leg === 'app' ? (grant.device !== claims.device || grant.session !== claims.session) : grant.connection !== claims.connection) return null;
    return Object.freeze(peer);
  }});

  function applyVerified(event) {
    if (locked || !shape(event,[...keys,'revision','engine','apps']) || !same(scope,event) || !natural(event.revision)) return 'denied';
    try {
      const next = validateProjection({engine:event.engine,apps:event.apps},event.revision,!!tenant);
      if (!next) return 'denied';
      if (!load()) { relay.invalidateAuthority(); return 'denied'; }
      const now = clock();
      if (now === null || event.revision < revision || (tenant && !tenant.current('engine',next.engine,now))) return 'denied';
      const blob = JSON.stringify(next);
      if (event.revision === revision) {
        if (blob !== encoded) return 'denied';
        // A previous process may have committed but not completed local
        // invalidation. Repeat the fence before acknowledging the replay.
        locked = true;
        try { relay.invalidateAuthority(); return 'duplicate'; }
        finally { locked = false; }
      }
      // Old grants may survive an unrelated event, but never change or return
      // after removal. New grants belong to the newly committed sequence.
      const engineChanged = JSON.stringify(projection.engine) !== JSON.stringify(next.engine);
      if (next.engine && engineChanged && leaseRevision(next.engine.lease) !== event.revision) return 'denied';
      for (const app of next.apps) if ((engineChanged || JSON.stringify(grants.get(app.lease)) !== JSON.stringify(app)) &&
          (leaseRevision(app.lease) !== event.revision || (tenant && !tenant.current('app',app,now,app.expires)))) return 'denied';
      const leases = leaseSet(next);
      const used = new Set([...consumed].filter(x=>x === RETIRED_ENGINE ? !engineChanged : leases.has(x)));
      locked = true;
      try {
        storage.transactionSync(() => {
          const rows = sql(`UPDATE browse_authority SET revision = ?, observed_at = ?, projection = ?, consumed = ?
             WHERE singleton = ? AND revision = ? AND consumed = ? RETURNING revision`,
           event.revision,now,blob,JSON.stringify([...used]),slot,revision,JSON.stringify([...consumed]));
          if (rows.length !== 1) throw Error('authority owner changed');
        });
        install(next,event.revision,now,blob,used);
        relay.invalidateAuthority();
        return 'applied';
      } finally { locked = false; }
    } catch {
      fault = true;
      relay.invalidateAuthority();
      return 'denied';
    }
  }
  // Separate ports: the factory publishes no fetch route, credential verification
  // or generic event endpoint. The host is responsible for trusted invocation.
  return Object.freeze({relay,applyVerified});
}
