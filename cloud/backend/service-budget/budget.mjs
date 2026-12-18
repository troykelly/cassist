// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Private owner-side allocator. No authority, timers, network, or billing API.
export const meters = Object.freeze([
  'worker_requests', 'worker_cpu_ms', 'do_http_rpc_alarms', 'do_ws_incoming',
  'do_active_ms', 'do_rows_read', 'do_rows_written', 'do_peak_bytes',
  'r2_a', 'r2_b', 'r2_standard_peak_bytes',
]);
const MAX_OWNERS = 1024;
const MAX_WINDOW_MS = 31 * 86_400_000;
const opaque = value => typeof value === 'string' && /^[a-f0-9]{64}(?![\s\S])/.test(value);
const integer = value => Number.isSafeInteger(value) && value >= 0;
const shape = (value, keys) => value && typeof value === 'object' &&
  Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value,key));
const zeros = () => meters.map(() => 0);
const encoded = vector => JSON.stringify(vector);
function vector(input) {
  if (!shape(input,meters)) return null;
  const result = meters.map(key => input[key]);
  return result.every(integer) ? result : null;
}
const certified = new WeakSet();

// Trusted commissioning validates an entire externally authenticated, pinned
// inventory at once. A validated object does NOT authenticate its provenance.
export function allocationFor(manifest, environment, owner) {
  if (!opaque(environment) || !opaque(owner) ||
      !shape(manifest,['environment','epoch','start','end','total','owners']) ||
      manifest.environment !== environment || !opaque(manifest.epoch) ||
      !integer(manifest.start) || !integer(manifest.end) || manifest.start >= manifest.end ||
      manifest.end - manifest.start > MAX_WINDOW_MS || !Array.isArray(manifest.owners) ||
      manifest.owners.length === 0 || manifest.owners.length > MAX_OWNERS) return null;
  const unallocated = vector(manifest.total);
  if (!unallocated) return null;
  const seen = new Set();
  let result;
  for (const grant of manifest.owners) {
    if (!shape(grant,['owner','work','cleanup','step']) || !opaque(grant.owner) || seen.has(grant.owner)) return null;
    seen.add(grant.owner);
    const work = vector(grant.work), cleanup = vector(grant.cleanup), step = vector(grant.step);
    if (!work || !cleanup || !step) return null;
    for (let i=0; i<meters.length; i++) {
      if (work[i] > unallocated[i]) return null;
      unallocated[i] -= work[i];
      if (cleanup[i] > unallocated[i] || step[i] > Math.max(work[i],cleanup[i])) return null;
      unallocated[i] -= cleanup[i];
    }
    if (grant.owner === owner) result = {environment, owner, epoch:manifest.epoch, start:manifest.start,
      end:manifest.end, work:Object.freeze(work), cleanup:Object.freeze(cleanup), step:Object.freeze(step)};
  }
  if (!result) return null;
  Object.freeze(result);
  certified.add(result);
  return result;
}

const TABLE = `CREATE TABLE service_budget (
  singleton INTEGER PRIMARY KEY CHECK(singleton=1), grant TEXT NOT NULL,
  work TEXT NOT NULL, cleanup TEXT NOT NULL, observed INTEGER NOT NULL CHECK(observed>=0),
  disabled INTEGER NOT NULL CHECK(disabled IN (0,1))
) STRICT`;
const SELECT = 'SELECT grant,work,cleanup,observed,disabled FROM service_budget WHERE singleton=1';
const immutable = grant => JSON.stringify([grant.environment,grant.owner,grant.epoch,grant.start,grant.end,grant.work,grant.cleanup,grant.step]);
const query = (storage, sql, ...args) => storage.sql.exec(sql,...args).toArray();

// Commissioning ONLY, under external proof of virginity / exclusive ownership.
// No CREATE IF NOT EXISTS, top-up, install-on-wake, or reuse of a spent grant.
export function provisionBudget(storage, grant, now) {
  if (!certified.has(grant) || !integer(now) || now > grant.start) return false;
  try {
    return storage.transactionSync(() => {
      query(storage,TABLE);
      query(storage,'INSERT INTO service_budget VALUES (1,?,?,?,?,0)',immutable(grant),encoded(grant.work),encoded(grant.cleanup),now);
      return true;
    });
  } catch { return false; }
}

function remaining(blob, maximum) {
  if (typeof blob !== 'string' || blob.length > meters.length * 17+1) throw Error('invalid budget ledger');
  const values = JSON.parse(blob);
  if (!Array.isArray(values) || values.length !== meters.length || encoded(values) !== blob ||
      !values.every((value,i) => integer(value) && value <= maximum[i])) throw Error('invalid budget ledger');
  return values;
}

const instances = new WeakMap();
// One composition per actual owner; no independently active adapter over an
// alias of storage. Reconstruction burns predecessor balances, not refunds.
export function openBudget(storage, grant, clock) {
  if (!certified.has(grant) || typeof clock !== 'function') throw TypeError('invalid budget binding');
  const instance = {};
  instances.set(storage,instance);
  const active = () => instances.get(storage) === instance;
  const pin = immutable(grant);
  let work = zeros(), cleanup = zeros(), loaded = false, disabled = false, fault = false, last = 0;
  const upper = {work:[...grant.work], cleanup:[...grant.cleanup]};
  function read(now) {
    const rows = query(storage,SELECT);
    const row = rows[0];
    if (rows.length !== 1 || row.grant !== pin || !integer(row.observed) || row.observed > now ||
        ![0,1].includes(row.disabled)) throw Error('invalid budget binding');
    const funds = {work:remaining(row.work,grant.work), cleanup:remaining(row.cleanup,grant.cleanup)};
    if (row.disabled && funds.work.some(Boolean)) throw Error('invalid disabled ledger');
    return {row,funds};
  }
  function sample() {
    const now = clock();
    if (!integer(now) || now < last) throw Error('invalid budget clock');
    last = now;
    return now;
  }
  function burn() { work = zeros(); cleanup = zeros(); }
  function run(lane, charge, action) {
    if (!active() || fault || (lane === 'work' && disabled) || typeof action !== 'function') return false;
    const cost = vector(charge);
    if (!cost || !cost.some(Boolean)) return false;
    try {
      const now = sample();
      if (now < grant.start) return false;
      if (now >= grant.end) { burn(); return false; }
      let local = lane === 'work' ? work : cleanup;
      if (!loaded || cost.some((value,i) => value > local[i])) {
        if (cost.some((value,i) => value > local[i] && value-local[i] > upper[lane][i])) return false;
        const result = storage.transactionSync(() => {
          const {row,funds} = read(now);
          if (lane === 'work' && row.disabled) return {disabled:true,allow:false};
          const source = funds[lane];
          if (cost.some((value,i) => value > local[i] && value-local[i] > source[i]))
            return {disabled:!!row.disabled,allow:false,remaining:source};
          // Never precharge a dimension that this operation does not need.
          const added = cost.map((value,i) => value <= local[i] ? 0 : Math.min(source[i],Math.max(value-local[i],grant.step[i]-local[i])));
          const next = source.map((value,i) => value-added[i]);
          const changed = query(storage,`UPDATE service_budget SET ${lane}=?,observed=? WHERE singleton=1 AND grant=? AND ${lane}=? RETURNING singleton`,
            encoded(next),now,pin,row[lane]);
          if (changed.length !== 1) throw Error('budget ledger changed');
          return {disabled:!!row.disabled,allow:true,added,remaining:next};
        });
        loaded = true;
        disabled ||= result.disabled;
        if (disabled) work = zeros();
        if (result.remaining) upper[lane] = result.remaining;
        if (!result.allow) return false;
        local = local.map((value,i) => value+result.added[i]);
      }
      local = local.map((value,i) => value-cost[i]);
      if (lane === 'work') work = local;
      else cleanup = local;
      // Invoke only after commit; no ticket to save or replay. The trusted
      // caller must initiate bounded work here under its own authority fence.
    } catch { fault = true; burn(); return false; }
    if (!active()) return false;
    try { action(); return true; }
    catch (error) { fault = true; burn(); throw error; }
  }
  function disableWork() {
    if (!active()) return false;
    disabled = true;
    work = zeros();
    try {
      const now = sample();
      return storage.transactionSync(() => {
        const {row} = read(now);
        if (row.disabled) return true;
        return query(storage,`UPDATE service_budget SET disabled=1,work=?,observed=? WHERE singleton=1 AND grant=? AND disabled=0 RETURNING singleton`,
          encoded(zeros()),now,pin).length === 1;
      });
    } catch { fault = true; burn(); return false; }
  }
  return Object.freeze({
    work: (charge, action) => run('work',charge,action),
    cleanup: (charge, action) => run('cleanup',charge,action),
    disableWork,
  });
}
