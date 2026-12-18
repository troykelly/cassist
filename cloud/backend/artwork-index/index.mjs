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
  #storage;
  constructor(storage) { this.#storage = storage; }
  #rows(sql, ...args) { return this.#storage.sql.exec(sql, ...args).toArray(); }
  #tx(op) { return this.#storage.transactionSync(op); }

  // Run once per namespace schema version (not on requests). On wake a new
  // handle can attach to existing schema without any storage operation.
  initialize() { this.#tx(() => schema.forEach(sql => this.#rows(sql))); }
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
        WHERE attempt = ? AND generation = ? AND idx = ? AND state = 0 AND reserved_at <= ? AND expires_at ${sameExpiry ? '=' : '>='} ? AND charge >= ?
        RETURNING attempt`, descriptor.createdAt, descriptor.digest, descriptor.tag, ...(sameExpiry ? [] : [descriptor.expiresAt]),
      handle.attempt, handle.generation, descriptor.index, descriptor.createdAt, descriptor.expiresAt,
      storedBytes + limits.descriptorCharge)[0];
      if (!row) return false;
      this.#rows(`UPDATE art_budget SET fills = fills - 1 WHERE singleton = 1`);
      return true;
    });
  }

  // CAS invalidation is O(1) and does not refund, remove or inspect descriptors.
  invalidate(generation) {
    if (!generationIsValid(generation) || generation === Number.MAX_SAFE_INTEGER) return false;
    return this.#rows(`UPDATE art_budget SET generation = ? WHERE singleton = 1 AND generation = ?
      RETURNING generation`, generation + 1, generation).length === 1;
  }

  // Only after PUT quiescence (guaranteed never to arrive later). Retiring
  // fences new use before the caller starts deletion. Retire does not refund.
  retireQuiesced(handle) {
    if (!exact(handle)) return false;
    return this.#tx(() => {
      const row = this.#rows(queries.exact, handle.attempt, handle.generation)[0];
      if (!row || row.state === 2) return false;
      this.#rows(`UPDATE art_descriptor SET state = 2, created_at = NULL, digest = NULL, tag = NULL
        WHERE attempt = ?`, handle.attempt);
      if (row.state === 0) this.#rows(`UPDATE art_budget SET fills = fills - 1 WHERE singleton = 1`);
      return true;
    });
  }

  // Trusted callback only; caller must prove deletion of this exact private
  // attempt key, after retirement, including absence if upload never began.
  // An uncertain delete must not call this method.
  confirmDeletion(handle) {
    if (!exact(handle)) return false;
    return this.#tx(() => {
      const row = this.#rows(`DELETE FROM art_descriptor WHERE attempt = ? AND generation = ? AND state = 2
        RETURNING charge`, handle.attempt, handle.generation)[0];
      if (!row) return false;
      this.#rows(`UPDATE art_budget SET objects = objects - 1, bytes = bytes - ? WHERE singleton = 1`, row.charge);
      return true;
    });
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
