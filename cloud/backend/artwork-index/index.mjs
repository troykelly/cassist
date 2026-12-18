// Proprietary. One private SQLite-backed Durable Object per tenant/environment.
// This module does not authenticate, schedule alarms, access R2 or release bytes.
export const limits = Object.freeze({ bytes: 64 * 1024 * 1024, objects: 1024, fills: 2,
  ttlMs: 15 * 60 * 1000, page: 32, blobBytes: 65536 + 1024, descriptorCharge: 1024 });

const schema = [
  `CREATE TABLE IF NOT EXISTS art_budget (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    generation INTEGER NOT NULL CHECK(generation BETWEEN 1 AND 9007199254740991),
    objects INTEGER NOT NULL CHECK(objects BETWEEN 0 AND 1024),
    bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND 67108864),
    fills INTEGER NOT NULL CHECK(fills BETWEEN 0 AND 2)
  )`,
  `CREATE TABLE IF NOT EXISTS art_descriptor (
    attempt TEXT PRIMARY KEY, generation INTEGER NOT NULL, idx TEXT NOT NULL,
    state INTEGER NOT NULL CHECK(state BETWEEN 0 AND 2),
    charge INTEGER NOT NULL CHECK(charge BETWEEN 1025 AND 67584),
    reserved_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
    created_at INTEGER, digest TEXT, tag TEXT,
    UNIQUE(generation, idx),
    CHECK(expires_at > reserved_at AND expires_at - reserved_at <= 900000),
    CHECK((state = 1 AND created_at IS NOT NULL AND digest IS NOT NULL AND tag IS NOT NULL) OR
          (state != 1 AND created_at IS NULL AND digest IS NULL AND tag IS NULL))
  ) WITHOUT ROWID`,
  `CREATE INDEX IF NOT EXISTS art_cleanup ON art_descriptor(generation, expires_at, attempt)`,
  `INSERT INTO art_budget SELECT 1, 1, 0, 0, 0 WHERE NOT EXISTS (SELECT 1 FROM art_budget WHERE singleton = 1)`,
];
// Explicitly separate physical schema. A legacy handle cannot write a
// scheduled namespace (nor can a scheduled handle adopt legacy data).
const scheduledSchema = schema.slice(0,2).map(sql => sql.replace('IF NOT EXISTS ', '').replace('art_budget','art_scheduled_budget').replace('art_descriptor','art_scheduled_descriptor'));
scheduledSchema[1] = scheduledSchema[1].replace('tag TEXT,', `tag TEXT,
    cleanup_active INTEGER NOT NULL DEFAULT 1 CHECK(cleanup_active IN (0,1)),
    retry_due INTEGER, retries INTEGER CHECK(retries BETWEEN 0 AND 16),
    CHECK((state=0 AND retry_due IS NULL AND retries IS NULL) OR
          (state=1 AND cleanup_active=1 AND retry_due IS NULL AND retries IS NULL) OR
          (state=2 AND cleanup_active=0 AND retry_due IS NOT NULL AND retries IS NOT NULL)),`);
scheduledSchema.push(
  `CREATE INDEX art_scheduled_cleanup ON art_scheduled_descriptor(generation,expires_at,attempt)`,
  `CREATE INDEX art_scheduled_active ON art_scheduled_descriptor(generation,expires_at,attempt) WHERE cleanup_active=1`,
  `CREATE INDEX art_scheduled_retry ON art_scheduled_descriptor(retry_due,attempt,generation) WHERE retry_due IS NOT NULL`,
  `INSERT INTO art_scheduled_budget VALUES (1,1,0,0,0)`,
);
export const expiryHead = `SELECT * FROM (
  SELECT * FROM (SELECT attempt,generation,expires_at AS due,0 AS kind,0 AS priority FROM art_scheduled_descriptor
    WHERE cleanup_active=1 AND generation < ? ORDER BY generation,expires_at,attempt LIMIT 1)
  UNION ALL SELECT * FROM (SELECT attempt,generation,expires_at AS due,0 AS kind,1 AS priority FROM art_scheduled_descriptor
    WHERE cleanup_active=1 AND generation = ? ORDER BY expires_at,attempt LIMIT 1)
  UNION ALL SELECT * FROM (SELECT attempt,generation,retry_due AS due,2 AS kind,1 AS priority FROM art_scheduled_descriptor
    WHERE retry_due IS NOT NULL ORDER BY retry_due,attempt LIMIT 1)
) ORDER BY CASE WHEN priority=0 THEN MIN(due,?) ELSE due END,priority,attempt LIMIT 1`;

export const queries = Object.freeze({
  budget: `SELECT generation, objects, bytes, fills FROM art_budget WHERE singleton = 1`,
  byIndex: `SELECT attempt, generation, idx AS "index", expires_at AS expiresAt,
      created_at AS createdAt, digest, tag FROM art_descriptor
      WHERE generation = ? AND idx = ? AND state = 1 AND expires_at > ?`,
  exists: `SELECT attempt FROM art_descriptor WHERE generation = ? AND idx = ?`,
  lookupState: `SELECT b.generation AS ownerGeneration, d.idx AS "index", d.attempt, d.generation,
      d.expires_at AS expiresAt, d.created_at AS createdAt, d.digest, d.tag, d.state
      FROM art_budget b LEFT JOIN art_descriptor d
        ON b.generation = ? AND d.generation = ? AND d.idx = ? WHERE b.singleton = 1`,
  exact: `SELECT state, charge, reserved_at, expires_at FROM art_descriptor
      WHERE attempt = ? AND generation = ?`,
  due: `SELECT generation, expires_at AS expiresAt, attempt FROM art_descriptor
      WHERE generation = ? AND (expires_at, attempt) > (?, ?) AND expires_at <= ?
      ORDER BY expires_at, attempt LIMIT ?`,
  stale: `SELECT generation, expires_at AS expiresAt, attempt FROM art_descriptor
      WHERE generation < ? AND (generation, expires_at, attempt) > (?, ?, ?)
      ORDER BY generation, expires_at, attempt LIMIT ?`,
  next: `SELECT expires_at AS expiresAt FROM art_descriptor WHERE generation = ?
      ORDER BY expires_at, attempt LIMIT 1`,
});

const opaque = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
const millis = value => Number.isSafeInteger(value) && value >= 0 && value <= Number.MAX_SAFE_INTEGER - limits.ttlMs;
const generationIsValid = value => Number.isSafeInteger(value) && value > 0;
const exact = value => value && opaque(value.attempt) && generationIsValid(value.generation);
const quantity = (value, max) => Number.isInteger(value) && value >= 1 && value <= max;
const newAttempt = () => Array.from(crypto.getRandomValues(new Uint8Array(32)), byte => byte.toString(16).padStart(2, '0')).join('');

export class ArtworkIndex {
  #storage; #alarm; #authoritative;
  /** The alarm port is the transaction owner, not an independent side effect.
   * It MUST synchronously commit/roll back the callback's SQL and alarm work
   * together. peekPending must report only a durable unconsumed wake, not
   * the delivered event. Delivery consumes its own wake before the handler,
   * in the same serialization order, and must not clear a newer wake.
   * Only the trusted headless composition may install this port. */
  constructor(storage, alarm = null, mode = 'pending') {
    if (!['pending','sql-authoritative'].includes(mode) || (mode !== 'pending' && alarm === null)) throw TypeError('invalid expiry mode');
    this.#authoritative = mode === 'sql-authoritative';
    const required = this.#authoritative ? ['transactionSync','replace'] : ['transactionSync','peekPending','replace'];
    if (alarm !== null && required.some(k=>typeof alarm[k] !== 'function')) throw TypeError('invalid pending atomic alarm port');
    this.#storage = storage; this.#alarm = alarm;
  }
  get scheduledExpiry() { return this.#alarm !== null; }
  get authoritativeExpiry() { return this.#authoritative; }
  #rows(sql, ...args) {
    if (this.#alarm) sql = sql.replaceAll('art_budget','art_scheduled_budget').replaceAll('art_descriptor','art_scheduled_descriptor');
    if (this.#authoritative) sql = sql.replaceAll('art_scheduled_','art_authoritative_');
    return this.#storage.sql.exec(sql, ...args).toArray();
  }
  #tx(op) { return (this.#alarm ?? this.#storage).transactionSync(op); }

  // Run once per namespace schema version (not on requests). On wake a new
  // handle can attach to existing schema without any storage operation.
  initialize() {
    if (this.#alarm) throw Error('use explicit scheduled virgin provisioning');
    this.#tx(() => {
      if (this.#rows(`SELECT name FROM sqlite_schema WHERE name GLOB 'art_scheduled_*' OR name GLOB 'art_authoritative_*' OR name='art_work' LIMIT 1`).length)
        throw Error('different lifecycle schema');
      schema.forEach(sql => this.#rows(sql));
    });
  }
  // Offline, externally verified virgin owner only; no migration or adoption.
  initializeLifecycle() {
    if (!this.#alarm) throw Error('no lifecycle alarm');
    this.#tx(() => {
      if ((!this.#authoritative && this.#pending() !== null) || this.#rows(`SELECT name FROM sqlite_schema WHERE name GLOB 'art_*' LIMIT 1`).length)
        throw Error('nonvirgin owner');
      for (const sql of scheduledSchema) this.#rows(sql);
    });
  }
  #soon(candidate, generation, now) {
    if (this.#authoritative) { this.#syncAlarm(generation,now); return; }
    const before = this.#pending();
    if (before === null || candidate < before) this.#alarm.replace(candidate);
  }

  #pending() {
    const before = this.#alarm.peekPending();
    if (before !== null && !millis(before)) throw Error('invalid durable alarm');
    return before;
  }

  // Only trusted local evidence that this exact reservation never wrote.
  abandonUnwritten(handle, now) {
    if (!exact(handle) || !this.#alarm || !millis(now)) return false;
    return this.#tx(() => {
      const row = this.#rows(`DELETE FROM art_descriptor WHERE attempt=? AND generation=? AND state=0
        RETURNING charge`,handle.attempt,handle.generation)[0];
      if (!row) return false;
      this.#rows(`UPDATE art_budget SET objects=objects-1,bytes=bytes-?,fills=fills-1 WHERE singleton=1`,row.charge);
      this.#syncAlarm(this.usage().generation,now);
      return true;
    });
  }
  #next(generation, now) {
    const row = this.#rows(expiryHead,generation,generation,now)[0];
    if (!row) return null;
    if (!millis(row.due)) throw Error('invalid work deadline');
    return row.priority === 0 ? Math.min(now,row.due) : row.due;
  }
  #syncAlarm(generation, now) {
    const next = this.#next(generation,now);
    if (this.#authoritative || this.#pending() !== next) this.#alarm.replace(next);
  }

  #syncClaimAlarm(generation, now) {
    const next = this.#next(generation,now);
    const pending = this.#pending();
    // The exact ordering of two overdue timestamps no longer affects when
    // work becomes eligible. A consumed wake is null and never qualifies.
    if (pending !== null && next !== null && pending <= now && next <= now) return;
    if (pending !== next) this.#alarm.replace(next);
  }

  // Removal cannot introduce earlier work. If the current durable alarm is
  // strictly before the removed item's effective deadline, keep it.
  #afterRemoval(work, generation, now) {
    if (this.#authoritative) { this.#syncAlarm(generation,now); return; }
    const before = this.#pending();
    const due = work.kind === 0 && work.generation < generation ? Math.min(now,work.due) : work.due;
    if (before === null || before >= due) this.#syncAlarm(generation,now);
  }
  usage() {
    const row = this.#rows(queries.budget)[0];
    if (!row) throw new Error('artwork index not initialized');
    return row;
  }

  // Expected generation comes from the caller's current authority fence, not
  // a client or a restored descriptor. A hit is only a storage hint.
  lookup(index, generation, now) {
    if (!opaque(index) || !generationIsValid(generation) || !millis(now)) return null;
    return this.#tx(() => this.usage().generation === generation
      ? this.#rows(queries.byIndex, generation, index, now)[0] ?? null : null);
  }

  // Only a current-generation absent row is a cache miss. Incomplete, expired
  // and retiring descriptors cannot become a replacement opportunity.
  lookupOutcome(index, generation, now) {
    if (!opaque(index) || !generationIsValid(generation) || !millis(now)) return { kind: 'blocked' };
    const row = this.#rows(queries.lookupState, generation, generation, index)[0];
    if (!row) throw new Error('artwork index not initialized');
    const { ownerGeneration, state, ...record } = row;
    if (ownerGeneration !== generation) return { kind: 'blocked' };
    // idx is NOT NULL and identifies a joined row even if other columns are
    // malformed. Only the synthetic unmatched LEFT JOIN row means absence.
    if (record.index === null) return { kind: 'confirmedAbsent' };
    if (state !== 1 || row.expiresAt <= now || !opaque(row.attempt) || !opaque(row.digest) ||
        !opaque(row.tag) || !millis(row.createdAt) || row.createdAt > now || !millis(row.expiresAt) ||
        row.expiresAt - row.createdAt > limits.ttlMs) return { kind: 'blocked' };
    return { kind: 'hit', record: Object.freeze(record) };
  }

  // Cleanup only: exact state lookup is not a read grant or proof of absence.
  attemptState(handle) {
    if (!exact(handle)) return null;
    return this.#rows(queries.exact, handle.attempt, handle.generation)[0]?.state ?? null;
  }

  reserve({ index, generation, now, rightsUntil, maxStoredBytes }) {
    if (!opaque(index) || !generationIsValid(generation) || !millis(now) || !millis(rightsUntil) ||
        rightsUntil <= now || !quantity(maxStoredBytes, limits.blobBytes)) return null;
    const charge = maxStoredBytes + limits.descriptorCharge;
    const expiresAt = Math.min(now + limits.ttlMs, rightsUntil);
    return this.#tx(() => {
      const current = this.usage();
      if (current.generation !== generation || current.objects === limits.objects ||
          current.bytes + charge > limits.bytes || current.fills === limits.fills ||
          this.#rows(queries.exists, generation, index).length) return null;
      const attempt = newAttempt();
      this.#rows(`INSERT INTO art_descriptor (attempt, generation, idx, state, charge, reserved_at, expires_at)
        VALUES (?, ?, ?, 0, ?, ?, ?)`, attempt, generation, index, charge, now, expiresAt);
      this.#rows(`UPDATE art_budget SET objects = objects + 1, bytes = bytes + ?, fills = fills + 1 WHERE singleton = 1`, charge);
      if (this.#alarm) {
        this.#soon(expiresAt,generation,now);
      }
      return Object.freeze({ attempt, generation, expiresAt, maxStoredBytes });
    });
  }

  // Only after a completed private PUT and fresh live authority. Bind the
  // exact application's signed descriptor and allow no deadline extension.
  publish(handle, descriptor, storedBytes, now) {
    if (!exact(handle) || !descriptor || !opaque(descriptor.index) || !opaque(descriptor.digest) ||
        !opaque(descriptor.tag) || !millis(descriptor.createdAt) || !millis(descriptor.expiresAt) ||
        !millis(now) || descriptor.createdAt > now || descriptor.expiresAt <= now ||
        !quantity(storedBytes, limits.blobBytes)) return false;
    return this.#tx(() => {
      if (this.usage().generation !== handle.generation) return false;
      // The normal publish keeps the reservation's expiry. Do not rewrite the
      // cleanup index in that case. The equality is also checked against SQL.
      const sameExpiry = descriptor.expiresAt === handle.expiresAt;
      const row = this.#rows(`UPDATE art_descriptor SET state = 1, created_at = ?, digest = ?, tag = ?${sameExpiry ? '' : ', expires_at = ?'}
        WHERE attempt = ? AND generation = ? AND idx = ? AND state = 0${this.#alarm ? ' AND cleanup_active=1' : ''} AND reserved_at <= ? AND expires_at ${sameExpiry ? '=' : '>='} ? AND charge >= ?
        RETURNING attempt`, descriptor.createdAt, descriptor.digest, descriptor.tag, ...(sameExpiry ? [] : [descriptor.expiresAt]),
      handle.attempt, handle.generation, descriptor.index, descriptor.createdAt, descriptor.expiresAt,
      storedBytes + limits.descriptorCharge)[0];
      if (!row) return false;
      this.#rows(`UPDATE art_budget SET fills = fills - 1 WHERE singleton = 1`);
      if (this.#alarm && !sameExpiry) this.#soon(descriptor.expiresAt,handle.generation,now);
      return true;
    });
  }

  // CAS invalidation is O(1) and does not refund, remove or inspect descriptors.
  invalidate(generation, now) {
    if (!generationIsValid(generation) || generation === Number.MAX_SAFE_INTEGER) return false;
    const apply = () => this.#rows(`UPDATE art_budget SET generation = ? WHERE singleton = 1 AND generation = ?
      RETURNING generation`, generation + 1, generation).length === 1;
    if (!this.#alarm) return apply();
    if (!millis(now)) return false;
    return this.#tx(() => {
      if (!apply()) return false;
      this.#syncAlarm(generation + 1,now);
      return true;
    });
  }

  // Only after PUT quiescence (guaranteed never to arrive later). Retiring
  // fences new use before the caller starts deletion. Retire does not refund.
  retireQuiesced(handle, now) {
    if (!exact(handle)) return false;
    if (this.#alarm && !millis(now)) return false;
    return this.#tx(() => {
      const row = this.#rows(queries.exact, handle.attempt, handle.generation)[0];
      if (!row || row.state === 2) return false;
      if (this.#alarm) this.#rows(`UPDATE art_descriptor SET state=2,created_at=NULL,digest=NULL,tag=NULL,
        cleanup_active=0,retry_due=?,retries=0 WHERE attempt=?`,now,handle.attempt);
      else this.#rows(`UPDATE art_descriptor SET state = 2, created_at = NULL, digest = NULL, tag = NULL
        WHERE attempt = ?`, handle.attempt);
      if (row.state === 0) this.#rows(`UPDATE art_budget SET fills = fills - 1 WHERE singleton = 1`);
      if (this.#alarm) {
        this.#soon(now,this.#authoritative ? this.usage().generation : null,now);
      }
      return true;
    });
  }

  // Trusted callback only; caller must prove deletion of this exact private
  // attempt key, after retirement, including absence if upload never began.
  // An uncertain delete must not call this method.
  confirmDeletion(handle, now) {
    if (!exact(handle)) return false;
    if (this.#alarm && !millis(now)) return false;
    return this.#tx(() => {
      const row = this.#rows(`DELETE FROM art_descriptor WHERE attempt = ? AND generation = ? AND state = 2
        RETURNING charge${this.#alarm ? ',retry_due AS due,generation,2 AS kind' : ''}`, handle.attempt, handle.generation)[0];
      if (!row) return false;
      this.#rows(`UPDATE art_budget SET objects = objects - 1, bytes = bytes - ? WHERE singleton = 1`, row.charge);
      if (this.#alarm) {
        this.#afterRemoval(row,this.usage().generation,now);
      }
      return true;
    });
  }

  // Reconcile one bounded candidate, including stale generations. Durable
  // retry time moves BEFORE any object call (also acts as a crash guard).
  claimExpiry(now) {
    if (!this.#alarm || !millis(now)) return null;
    if (this.#authoritative) throw Error('authoritative expiry requires batch coordinator');
    return this.#tx(() => {
      const {generation} = this.usage();
      const work = this.#rows(expiryHead,generation,generation,now)[0];
      if (work && !millis(work.due)) throw Error('invalid work deadline');
      if (!work || (work.priority !== 0 && work.due > now)) {
        const next = work?.due ?? null;
        if (this.#pending() !== next) this.#alarm.replace(next);
        return null;
      }
      const result = this.#claimWork(work,now);
      this.#syncClaimAlarm(generation,now);
      return result;
    });
  }

  #claimWork(work, now) {
    const {attempt,generation:epoch} = work;
    const row = this.#rows(`SELECT state,expires_at,cleanup_active,retry_due FROM art_descriptor WHERE attempt=? AND generation=?`,attempt,epoch)[0];
    if (!exact(work) || !millis(work.due) || !row ||
        (row.state === 2 ? work.kind !== 2 || row.retry_due !== work.due || row.cleanup_active !== 0
          : work.kind !== 0 || row.expires_at !== work.due || row.cleanup_active !== 1)) throw Error('invalid expiry work');
    if (row.state === 0) {
      this.#rows(`UPDATE art_descriptor SET cleanup_active=0 WHERE attempt=? AND generation=? AND state=0`,attempt,epoch);
      return {kind:'quarantined'};
    }
    if (now > Number.MAX_SAFE_INTEGER - limits.ttlMs - 300000) throw Error('expiry clock out of range');
    if (row.state === 1) this.#rows(`UPDATE art_descriptor SET state=2,created_at=NULL,digest=NULL,tag=NULL,
      cleanup_active=0,retry_due=?+6000,retries=1 WHERE attempt=? AND generation=? AND state=1`,now,attempt,epoch);
    else this.#rows(`UPDATE art_descriptor SET retry_due=?+MIN(300000,6000*(1<<retries)),retries=MIN(16,retries+1)
      WHERE attempt=? AND generation=? AND state=2`,now,attempt,epoch);
    return Object.freeze({kind:'delete',attempt,generation:epoch});
  }

  // SQL-only scheduling: no runtime alarm sample can authorize skipping a
  // rearm. Coordinator must await native settlement before using any handle.
  claimExpiryBatch(now, {maxExamined=limits.page,maxDelete=8}={}) {
    if (!this.#authoritative || !millis(now) || !quantity(maxExamined,limits.page) || !quantity(maxDelete,8)) throw TypeError('invalid authoritative claim');
    return this.#tx(() => {
      const {generation} = this.usage(), handles = [];
      let examined=0, quarantined=0;
      while (examined<maxExamined && handles.length<maxDelete) {
        const work=this.#rows(expiryHead,generation,generation,now)[0];
        if (work && !millis(work.due)) throw Error('invalid work deadline');
        if (!work || (work.priority!==0 && work.due>now)) {
          this.#alarm.replace(work?.due ?? null);
          return {examined,quarantined,handles};
        }
        const claim=this.#claimWork(work,now);
        examined++;
        if (claim.kind==='quarantined') quarantined++;
        else handles.push(claim);
      }
      this.#syncAlarm(generation,now);
      return {examined,quarantined,handles};
    });
  }

  // Only trusted, freshly fenced exact definitive-absence receipts belong
  // here. Duplicate/stale handles cannot refund twice; unknowns are omitted.
  confirmDeletionBatch(handles, now) {
    if (!this.#authoritative || !millis(now) || !Array.isArray(handles) || handles.length>8 ||
        [...handles].some(handle=>!exact(handle))) throw TypeError('invalid authoritative receipts');
    if (!handles.length) return 0;
    return this.#tx(() => {
      let objects=0, bytes=0;
      for (const handle of handles) {
        const row=this.#rows(`DELETE FROM art_descriptor WHERE attempt=? AND generation=? AND state=2 RETURNING charge`,handle.attempt,handle.generation)[0];
        if (row) { objects++; bytes+=row.charge; }
      }
      if (objects) {
        this.#rows(`UPDATE art_budget SET objects=objects-?,bytes=bytes-? WHERE singleton=1`,objects,bytes);
        this.#syncAlarm(this.usage().generation,now);
      }
      return objects;
    });
  }

  reconcileExpiry(now) {
    if (!this.#authoritative || !millis(now)) throw TypeError('invalid authoritative reconciliation');
    this.#tx(() => this.#syncAlarm(this.usage().generation,now));
  }

  // Plan a bounded event-driven batch. Results name exact attempts, not
  // permission to delete: quiesce then retire first. No persistent cursor or
  // writes on a read, and caller starts a new traversal when its fence changes.
  cleanupPage({ generation, now, type, after = null, limit = limits.page }) {
    if (!generationIsValid(generation) || !millis(now) || !quantity(limit, limits.page) ||
        !['due', 'stale'].includes(type) || (after !== null && (!exact(after) || !millis(after.expiresAt) ||
        (type === 'due' ? after.generation !== generation : after.generation >= generation)))) return null;
    return this.#tx(() => {
      if (this.usage().generation !== generation) return null;
      return type === 'due'
        ? this.#rows(queries.due, generation, after?.expiresAt ?? -1, after?.attempt ?? '', now, limit)
        : this.#rows(queries.stale, generation, after?.generation ?? 0, after?.expiresAt ?? -1, after?.attempt ?? '', limit);
    });
  }

  nextExpiry(generation) {
    if (!generationIsValid(generation)) return null;
    return this.#tx(() => this.usage().generation === generation
      ? this.#rows(queries.next, generation)[0]?.expiresAt ?? null : null);
  }
}
