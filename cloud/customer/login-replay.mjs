// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

// Private install-time schema. No deployment, migration runner or public route.
export const replaySchema = `CREATE TABLE login_replay (
  retire_at INTEGER NOT NULL CHECK(typeof(retire_at) = 'integer' AND retire_at > 0),
  tag BLOB NOT NULL CHECK(typeof(tag) = 'blob' AND length(tag) = 32),
  PRIMARY KEY(retire_at, tag)
) WITHOUT ROWID`;

// Use the same qualified primary clock for reclamation and current eligibility.
// The time window bounds a delayed statement's admission, not its completion.
const primaryNow = "CAST(round(unixepoch('subsec') * 1000) AS INTEGER)";
export const reclaimSql = `DELETE FROM login_replay WHERE (retire_at, tag) IN (
  SELECT retire_at, tag FROM login_replay WHERE retire_at <= ${primaryNow}
  AND ${primaryNow} BETWEEN ? AND ? ORDER BY retire_at, tag LIMIT 4
)`;
export const burnSql = `INSERT INTO login_replay(retire_at, tag)
SELECT ?, ? WHERE ${primaryNow} BETWEEN ? AND ? AND ${primaryNow} < ?
ON CONFLICT(retire_at, tag) DO NOTHING RETURNING 1 AS burned`;
// Recovery is confined to the same authoritative local database as sessions.
// Missing profile or uncertain pair eligibility cannot authorize a new claim.
export const recoveryBurnSql = `INSERT INTO login_replay(retire_at, tag)
 SELECT ?, ? WHERE ${primaryNow} BETWEEN ? AND ? AND ${primaryNow} < ?
 AND ${primaryNow} >= ? AND ${primaryNow} < ?
 AND EXISTS(SELECT 1 FROM portal_session_profile WHERE singleton=1 AND pin=?)
 AND NOT EXISTS(SELECT 1 FROM portal_session WHERE digest=? AND browser=? AND expires_at>?)
  ON CONFLICT(retire_at, tag) DO NOTHING RETURNING 1 AS burned`;

// Dedicated virgin local cohort. These statements never target legacy rows.
// The local owner executes the selected pair in one immediate transaction.
export const leasedReplaySchema = `CREATE TABLE portal_leased_replay (
  retire_at INTEGER NOT NULL CHECK(retire_at > 0),
  tag BLOB NOT NULL CHECK(length(tag) = 32),
  PRIMARY KEY(retire_at, tag)
) STRICT, WITHOUT ROWID`;
export const leasedReplayReclaim = `DELETE FROM portal_leased_replay WHERE (retire_at, tag) IN (
  SELECT retire_at, tag FROM portal_leased_replay WHERE retire_at <= ${primaryNow}
  AND ${primaryNow} >= ? AND ${primaryNow} < ? ORDER BY retire_at, tag LIMIT 4
) RETURNING 1 AS retired`;
const leasedBurn = `INSERT INTO portal_leased_replay(retire_at,tag)
  SELECT ?,? WHERE ${primaryNow} >= ? AND ${primaryNow} < ?
  AND EXISTS(SELECT 1 FROM portal_session_profile WHERE singleton=1 AND pin=?)
  AND EXISTS(SELECT 1 FROM portal_binding_lease WHERE digest=? AND expires_at=?)`;
const leasedBurnEnd = 'ON CONFLICT(retire_at,tag) DO NOTHING RETURNING 1 AS burned';
export const leasedReplayBurn = `${leasedBurn} ${leasedBurnEnd}`;
export const leasedRecoveryReplayBurn = `${leasedBurn}
  AND NOT EXISTS(SELECT 1 FROM portal_session WHERE digest=? AND browser=? AND expires_at>?)
  ${leasedBurnEnd}`;

const integer = (value, min = 0, max = Number.MAX_SAFE_INTEGER) =>
  Number.isSafeInteger(value) && value >= min && value <= max;
const epochLabel = value => typeof value === 'string' && value.length >= 1 && value.length <= 32 &&
  !/[^A-Za-z0-9_-]/.test(value);

function tagBytes(tag) {
  if (typeof tag !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(tag)) return null;
  const bytes = atob(tag.replaceAll('-', '+').replaceAll('_', '/') + '=');
  if (bytes.length !== 32 || btoa(bytes).replaceAll('+', '-').replaceAll('/', '_').replace(/=$/, '') !== tag) return null;
  return Uint8Array.from(bytes, c => c.charCodeAt(0)).buffer;
}

function sample(clock, epoch) {
  const value = clock();
  if (value?.epoch !== epoch || !integer(value.wall, 1) || !integer(value.elapsed)) return null;
  return {wall: value.wall, elapsed: value.elapsed};
}

function checkedResult(result, maxChanges, maxReads, maxBytes) {
  const m = result?.meta;
  return result?.success === true && m?.served_by_primary === true && m.total_attempts === 1 &&
    integer(m.changes, 0, maxChanges) && integer(m.rows_read, 0, maxReads) &&
    integer(m.rows_written, m.changes, maxChanges) && integer(m.size_after, 1, maxBytes);
}

// One port per callback. Installer supplies an independently fenced epoch,
// clock and irrevocable aggregate reservation. No in-memory admission fallback.
// No live implementation of these trusted ports is supplied by this module.
export function bindLoginReplay(db, profile, {clock, reserve}) {
  return bindReplay(db,profile,{clock,reserve},false);
}

// Only the private local authority may provide the sampled recovery fence.
export function bindLoginRecoveryReplay(db,profile,ports) {
  return bindReplay(db,profile,ports,true);
}

function bindReplay(db, profile, {clock, reserve}, recovery) {
  const {epoch, clockSkewMs, arrivalMs, replyMs, minRetentionMs, maxRowsRead, maxBytes} = profile;
  if (!epochLabel(epoch) || !integer(clockSkewMs, 0, 300_000) || !integer(arrivalMs, 1, 300_000) ||
      !integer(replyMs, arrivalMs, 300_000) || !integer(minRetentionMs, arrivalMs + 2 * clockSkewMs, 300_000) ||
      !integer(maxRowsRead, 1, Math.floor(Number.MAX_SAFE_INTEGER / 2)) || !integer(maxBytes, 1) ||
      typeof clock !== 'function' || typeof reserve !== 'function')
    throw new TypeError('invalid replay profile');
  let used = false;
  const burnReads=maxRowsRead+(recovery?2:0);
  if (recovery && !integer(maxRowsRead+burnReads,1)) throw TypeError('invalid recovery budget');
  return async function claim(marker,fence) {
    if (used) return false;
    used = true;
    try {
      // Ordinary completion can pass its existing request guard as argument
      // two. Never silently downgrade a recovery fence to an ordinary burn.
      if (recovery ? marker?.mode!=='recover' || fence?.mode!=='recover' :
          marker?.mode!==undefined || fence?.mode!==undefined) return false;
      const {tag, expiresAt, retireAt} = marker;
      const bytes = tagBytes(tag);
      const before = sample(clock, epoch);
      if (!bytes || !before || !integer(expiresAt, 1) || !integer(retireAt, 1) ||
          retireAt - expiresAt < minRetentionMs || retireAt - expiresAt > 300_000 ||
          expiresAt <= before.wall || expiresAt - before.wall > 300_000) return false;
      const lower = before.wall - clockSkewMs, upper = before.wall + arrivalMs + clockSkewMs;
      if (!integer(lower, 1) || !integer(upper, lower)) return false;
      let recoveryArgs;
      if (recovery) {
        const {low,high,pin,session,binding}=fence??{};
        if (!integer(low,1) || !integer(high,low+1) || high>expiresAt || high<=lower || low>upper ||
            typeof pin!=='string' || pin.length===0 || pin.length>4096 ||
            !(session instanceof Uint8Array) || session.length!==32 || !(binding instanceof Uint8Array) || binding.length!==32) return false;
        recoveryArgs=[retireAt,bytes,lower,upper,expiresAt,low,high,pin,session,binding,low];
      }
      // Precharge even if the query fails/commits ambiguously. The trusted
      // external owner must account for storage headroom and all attempts.
      if (reserve(Object.freeze({epoch, batches: 1, statements: 2, rowsRead: maxRowsRead + burnReads,
        rowsWritten: 5, maxBytes})) !== true) return false;
      const results = await db.batch([
        db.prepare(reclaimSql).bind(lower, upper),
        recoveryArgs?db.prepare(recoveryBurnSql).bind(...recoveryArgs):db.prepare(burnSql).bind(retireAt, bytes, lower, upper, expiresAt),
      ]);
      const after = sample(clock, epoch);
      if (!after || after.wall < before.wall || after.elapsed < before.elapsed || after.wall >= expiresAt ||
          after.elapsed - before.elapsed > replyMs || after.wall - before.wall > replyMs + clockSkewMs ||
          Math.abs((after.wall - before.wall) - (after.elapsed - before.elapsed)) > clockSkewMs) return false;
      if (!Array.isArray(results) || results.length !== 2) return false;
      const [cleanup, insert] = results;
      if (!checkedResult(cleanup, 4, maxRowsRead, maxBytes) || !checkedResult(insert, 1, burnReads, maxBytes) ||
          !(cleanup.results === null || Array.isArray(cleanup.results) && cleanup.results.length === 0) ||
          insert.meta.changes !== 1 || !Array.isArray(insert.results) || insert.results.length !== 1) return false;
      const row = insert.results[0];
      return row !== null && typeof row === 'object' && Object.keys(row).length === 1 && row.burned === 1;
    } catch { return false; }
  };
}
