// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { createAuthorizedBrowseRelay, provisionRegistrationRows, verifyRegistrationRows } from './authority.mjs';

export const tenantLimits = Object.freeze({ registrations: 4, appsPerRegistration: 16 });
const fields = ['environment','tenant','registrations'];
const opaque = x => typeof x === 'string' && /^[A-Za-z0-9_-]{16,96}(?![\s\S])/.test(x);
const positive = x => Number.isSafeInteger(x) && x > 0;
const shape = (x, keys) => x && typeof x === 'object' && Object.keys(x).length === keys.length && keys.every(k=>Object.hasOwn(x,k));
const INIT = `CREATE TABLE browse_tenant (
  singleton INTEGER PRIMARY KEY CHECK(singleton = 1), environment TEXT NOT NULL, tenant TEXT NOT NULL,
  roster TEXT NOT NULL, revision INTEGER NOT NULL CHECK(revision >= 0), generation INTEGER NOT NULL CHECK(generation >= 0),
  paid INTEGER NOT NULL CHECK(paid IN (0,1)), expires INTEGER NOT NULL CHECK(expires >= 0),
  observed_at INTEGER NOT NULL CHECK(observed_at > 0)) STRICT`;
const LOAD = `SELECT environment,tenant,roster,revision,generation,paid,expires,observed_at AS observedAt FROM browse_tenant WHERE singleton=1`;

function roster(scope) {
  if (!shape(scope,fields) || !opaque(scope.environment) || !opaque(scope.tenant) ||
      !Array.isArray(scope.registrations) || !scope.registrations.length || scope.registrations.length > tenantLimits.registrations) throw Error('invalid tenant allocation');
  const registrations = new Set(), routes = new Set();
  return scope.registrations.map(({registration,route}, i) => {
    if (!shape(scope.registrations[i],['registration','route']) || !opaque(registration) || !opaque(route) ||
        registrations.has(registration) || routes.has(route)) throw Error('invalid registration allocation');
    registrations.add(registration); routes.add(route);
    return Object.freeze({environment:scope.environment,tenant:scope.tenant,registration,route});
  });
}

function decode(rows, scopes) {
  const row = rows[0];
  if (rows.length !== 1 || row.environment !== scopes[0].environment || row.tenant !== scopes[0].tenant ||
      row.roster !== JSON.stringify(scopes) || !Number.isSafeInteger(row.revision) || row.revision < 0 ||
      !Number.isSafeInteger(row.generation) || row.generation < 0 || row.generation > row.revision || !positive(row.observedAt) ||
      ![0,1].includes(row.paid) || (row.paid ? !positive(row.expires) || !positive(row.generation) : row.expires !== 0)) throw Error('invalid tenant authority');
  return row;
}

// Private allocation only. No constructor/wake provisioning; namespace
// virginity and restore fencing must be established externally.
export function provisionTenantRelay(storage, scope, now, lifecycle) {
  try {
    const scopes = roster(scope);
    if (!positive(now) || !['verified-virgin','existing'].includes(lifecycle)) return false;
    const sql = (q,...p) => storage.sql.exec(q,...p).toArray();
    return storage.transactionSync(() => {
      if (lifecycle === 'verified-virgin') {
        sql(INIT);
        sql(`INSERT INTO browse_tenant VALUES (1,?,?,?,0,0,0,0,?)`,scopes[0].environment,scopes[0].tenant,JSON.stringify(scopes),now);
        provisionRegistrationRows(storage,scopes,now);
      }
      return decode(sql(LOAD),scopes).observedAt <= now && verifyRegistrationRows(storage,scopes,now);
    });
  } catch { return false; }
}

export function createTenantRelay(ctx,{storage,scope,...deps}) {
  const scopes = roster(scope);
  if (typeof deps.wallClock !== 'function' || typeof deps.monotonicClock !== 'function') throw Error('missing clock');
  const byRegistration = new Map(), byTag = new Map();
  const sql = (q,...p) => storage.sql.exec(q,...p).toArray();
  let current, fault = false, last = 0, updating = false;
  function load() {
    if (fault) return false;
    if (current) return true;
    try { current = decode(sql(LOAD),scopes); return true; }
    catch { fault = true; return false; }
  }
  function clock() {
    const now = deps.wallClock();
    if (!positive(now) || now < Math.max(last,current?.observedAt ?? 0)) { fault = true; return null; }
    last = now; return now;
  }
  function check(leg,grant,at,expires) {
    if (!load()) return false;
    const now = clock();
    if (now === null || now < at) return false;
    return leg === 'engine' || (leg === 'app' && !!grant && current.paid === 1 &&
      current.expires > now && grant.entitlement === current.generation && expires <= current.expires);
  }
  for (const [i,childScope] of scopes.entries()) {
    // Slot tags are runtime-owned hints, not client IDs or authority. Use a
    // scoped context to retain the child's original independent caps/recovery.
    const tags = {engine:`r${i+1}:engine`,app:`r${i+1}:app`};
    const shard = {
      getWebSockets: role => ctx.getWebSockets(tags[role]),
      acceptWebSocket: (socket,[role]) => ctx.acceptWebSocket(socket,[tags[role]]),
    };
    const child = createAuthorizedBrowseRelay(shard,{...deps,storage,scope:childScope},
      {slot:i+1,current:check});
    byRegistration.set(childScope.registration,{scope:childScope,child});
    for (const tag of Object.values(tags)) byTag.set(tag,child.relay);
  }
  function invalidate() {
    for (const {child} of byRegistration.values()) child.relay.invalidateAuthority();
  }
  function applyEntitlement(event) {
    if (updating || !shape(event,['environment','tenant','revision','paid','expires']) ||
        event.environment !== scopes[0].environment || event.tenant !== scopes[0].tenant || !positive(event.revision) ||
        typeof event.paid !== 'boolean' || (event.paid ? !positive(event.expires) : event.expires !== 0)) return 'denied';
    updating = true;
    try {
      if (!load()) { invalidate(); return 'denied'; }
      const now = clock();
      const paid = Number(event.paid);
      if (now === null) { invalidate(); return 'denied'; }
      if (event.revision < current.revision) return 'denied';
      if (event.revision === current.revision) {
        if (paid !== current.paid || event.expires !== current.expires) return 'denied';
        invalidate(); return 'duplicate';
      }
      if (paid && event.expires <= now) return 'denied';
      // Conservative: any effective expiry or payment change rotates the
      // epoch; a new revision with identical live terms retains it.
      const generation = paid !== current.paid || event.expires !== current.expires || !current.generation
        ? event.revision : current.generation;
      const rows = storage.transactionSync(()=>sql(`UPDATE browse_tenant SET revision=?,generation=?,paid=?,expires=?,observed_at=?
        WHERE singleton=1 AND revision=? RETURNING revision`,event.revision,generation,paid,event.expires,now,current.revision));
      if (rows.length !== 1) throw Error('tenant owner changed');
      current = {...current,revision:event.revision,generation,paid,expires:event.expires,observedAt:now};
      invalidate(); return 'applied';
    } catch { fault = true; invalidate(); return 'denied'; }
    finally { updating = false; }
  }
  function applyRegistration(event) {
    const entry = byRegistration.get(event?.registration);
    if (updating || !entry || event.environment !== entry.scope.environment || event.tenant !== entry.scope.tenant ||
        event.route !== entry.scope.route) return 'denied';
    if (!load()) { invalidate(); return 'denied'; }
    return entry.child.applyVerified(event);
  }
  function relayFor(socket) {
    try {
      const tags = ctx.getTags(socket);
      if (tags.length === 1) return byTag.get(tags[0]);
    } catch { /* unowned socket */ }
    return undefined;
  }
  function dispatch(socket, action,...args) {
    const relay = relayFor(socket);
    if (relay) return relay[action](socket,...args);
    try { socket.serializeAttachment(null); } catch { /* no shard lists or recovers it */ }
    try { socket.close(1008); } catch { /* never dispatch unknown socket */ }
  }
  // Private host ports only: a verified registration is still checked by the
  // child verifier, and no untrusted path can manufacture an actual DO route.
  return Object.freeze({applyEntitlement,applyRegistration,
    upgrade(registration,input) { return byRegistration.get(registration)?.child.relay.fetch(input) ?? new Response(null,{status:403}); },
    webSocketMessage:(socket,message)=>dispatch(socket,'webSocketMessage',message),
    webSocketClose:socket=>dispatch(socket,'webSocketClose'),
    webSocketError:socket=>dispatch(socket,'webSocketError'),
  });
}
