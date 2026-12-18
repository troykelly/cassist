// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Internal storage adapter; no public request entry, engine proof or release API.
import { limits } from '../artwork-index/index.mjs';

export const MAX_PLAINTEXT = 65536;
export const ENVELOPE_OVERHEAD = 29;
export const MAX_CIPHERTEXT = MAX_PLAINTEXT + ENVELOPE_OVERHEAD;
const version = 1;
const hex = x => typeof x === 'string' && /^[0-9a-f]{64}$/.test(x);
const epoch = x => Number.isSafeInteger(x) && x > 0;
const deadline = x => Number.isSafeInteger(x) && x > 0;
const bounded = (body, min, max) => body instanceof Uint8Array && body.buffer instanceof ArrayBuffer &&
  body.byteLength >= min && body.byteLength <= max;
const exact = handle => handle && hex(handle.attempt) && epoch(handle.generation);
const unavailable = () => ({ kind: 'unavailable' });
const descriptorFields = d => ({ index: d.index, digest: d.digest, tag: d.tag, createdAt: d.createdAt, expiresAt: d.expiresAt });
const recordValid = d => d && hex(d.index) && hex(d.digest) && hex(d.tag) && deadline(d.createdAt) &&
  deadline(d.expiresAt) && d.expiresAt > d.createdAt && d.expiresAt - d.createdAt <= limits.ttlMs;
const sameRecord = (a,b) => exact(a) && exact(b) && a.attempt === b.attempt && a.generation === b.generation &&
  a.index === b.index && a.digest === b.digest && a.tag === b.tag && a.createdAt === b.createdAt && a.expiresAt === b.expiresAt;
const keyValid = key => key?.type === 'secret' && key.extractable === false && key.algorithm?.name === 'AES-GCM' &&
  key.algorithm.length === 256 && Array.isArray(key.usages) && key.usages.includes('encrypt') && key.usages.includes('decrypt');

// A timeout ends waiting, not a backing store write. No periodic timers;
// a timer exists only while its operation is waiting.
function waiter(external, wallMs) {
  const controller = new AbortController();
  const stop = () => controller.abort();
  const timer = setTimeout(stop, wallMs);
  if (external?.aborted) stop();
  else external?.addEventListener('abort', stop, {once:true});
  function wait(pending) {
    if (controller.signal.aborted) {
      void Promise.resolve(pending).catch(() => {});
      return Promise.reject(new Error('operation ended'));
    }
    return new Promise((resolve, reject) => {
      const abort = () => reject(new Error('operation ended'));
      controller.signal.addEventListener('abort',abort,{once:true});
      void Promise.resolve(pending).then(value => {
        controller.signal.removeEventListener('abort',abort);
        resolve(value);
      }, error => {
        controller.signal.removeEventListener('abort',abort);
        reject(error);
      });
    });
  }
  return { signal:controller.signal, wait, close(){ clearTimeout(timer); external?.removeEventListener('abort',stop); } };
}

async function digest(bytes) {
  return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)), b => b.toString(16).padStart(2, '0')).join('');
}

// The storage port is private and qualified by the future integration. The
// actual stream is bounded independent of advertised metadata. No HEAD/LIST.
async function readExact(result, active, wait) {
  if (!result || result.kind !== 'stream' || !result.body || typeof result.body.getReader !== 'function') return null;
  const reader = result.body.getReader();
  let done = false;
  try {
    if (!Number.isInteger(result.size) || result.size <= ENVELOPE_OVERHEAD || result.size > MAX_CIPHERTEXT) return null;
    const bytes = new Uint8Array(result.size);
    let offset = 0;
    // Limits both retained bytes and number of asynchronously delivered chunks.
    for (let count = 0; count <= 256; count++) {
      if (!active()) return null;
      const next = await wait(reader.read());
      if (!active()) return null;
      if (next.done) { done = true; return offset === bytes.length ? bytes : null; }
      if (!bounded(next.value, 1, bytes.length - offset)) return null;
      bytes.set(next.value, offset);
      offset += next.value.byteLength;
    }
    return null;
  } finally {
    // Cancellation may be asynchronous; never await an unbounded cancel.
    if (!done) { try { void reader.cancel().catch(() => {}); } catch {} }
    try { reader.releaseLock(); } catch { /* cancelled custom port stream */ }
  }
}

/**
 * The trusted composition supplies one owner, an opaque namespace specific to
 * environment+tenant, and a key-generation-specific custody object. Custody
 * independently verifies tenant/provenance and guarantees unique IVs per key;
 * this module never generates default keys, random fallback IVs, or verifies
 * an ACL. The fence must synchronously invoke the operation under freshly
 * checked authority and owner generation (never return a later permit).
 * fence(binding, op) -> op({now, validUntil}) | undefined on denial.
 * binding is a trusted {namespace,keyGeneration,index,generation,validUntil},
 * not request JSON. Port calls must have finite deadlines; a timed-out PUT's
 * outcome is unknown, even if local cancellation stopped the caller's wait.
 */
export class ArtworkStorage {
  #index; #objects; #namespace; #keyGeneration; #custody; #wallMs; #active = 0; #deleting = false;
  #expiry;
  constructor({ index, objects, namespace, keyGeneration, custody, wallMs = 5000, expiry }, installPrivate) {
    if (!hex(namespace) || !hex(keyGeneration) || !index || !objects || !custody ||
        typeof custody.key !== 'function' || typeof custody.nextIv !== 'function' ||
        typeof objects.putOnce !== 'function' || typeof objects.getExact !== 'function' || typeof objects.deleteExact !== 'function' ||
        !Number.isInteger(wallMs) || wallMs < 1 || wallMs > 5000)
      throw new TypeError('invalid private storage composition');
    if (index.authoritativeExpiry) throw new TypeError('authoritative expiry requires a durability-aware coordinator');
    this.#index = index; this.#objects = objects; this.#namespace = namespace;
    this.#keyGeneration = keyGeneration; this.#custody = custody;
    this.#wallMs = wallMs;
    if (index.scheduledExpiry && (!expiry || typeof expiry.fence !== 'function')) throw new TypeError('missing expiry owner fence');
    this.#expiry = index.scheduledExpiry ? expiry.fence : null;
    // The composition constructs this instance and keeps these capabilities
    // private. No caller-asserted verified flag on the standalone methods.
    installPrivate?.(Object.freeze({
      stage: (options, finish) => this.#stage(options, finish),
      read: options => this.#read(options, true),
      current: (binding, record, now) => this.#current(binding, record, now),
    }));
  }
  #path(handle) { return `art/1/${this.#namespace}/${handle.generation}/${handle.attempt}`; }
  #aad(handle, descriptor) {
    return new TextEncoder().encode(JSON.stringify(['art/1', this.#namespace, this.#keyGeneration, handle.generation,
      handle.attempt, descriptor.index, descriptor.digest, descriptor.createdAt, descriptor.expiresAt, descriptor.tag]));
  }
  #under(binding, fence, act) {
    if (!binding || binding.namespace !== this.#namespace || binding.keyGeneration !== this.#keyGeneration ||
        !hex(binding.index) || !epoch(binding.generation) || !deadline(binding.validUntil)) return undefined;
    let open = true, called = false, result;
    try {
      fence(binding, sample => {
        if (!open || called) return undefined;
        called = true;
        if (!sample || !deadline(sample.now) || !deadline(sample.validUntil) ||
            sample.now >= Math.min(sample.validUntil, binding.validUntil)) return undefined;
        result = act({now: sample.now, validUntil: Math.min(sample.validUntil, binding.validUntil)});
        return result;
      });
    } finally { open = false; }
    return result;
  }
  lookup(binding, fence) {
    try { return this.#under(binding, fence, ({now}) => this.#index.lookupOutcome(binding.index, binding.generation, now)) ?? unavailable(); }
    catch { return unavailable(); }
  }

  /** Reserve before encryption or PUT. descriptor is signed by trusted gate
   * preparation, and verified by the supplied verifier. This adapter does not
   * create that preparation or decide a gate phase. A publish result is not
   * a release permit. A cold caller cannot reach client send via this method. */
  stage(options) { return this.#stage(options); }

  async #stage({ binding, descriptor, bytes, fence, verify, signal }, finish) {
    let handle = null, putStarted = false, quiesced = false, noWrite = false, published = false;
    // Copies bind all mutable inputs before crossing an await.
    binding = binding && Object.freeze({...binding});
    if (!recordValid(descriptor) || !bounded(bytes, 1, MAX_PLAINTEXT) || descriptor.index !== binding?.index ||
        (!finish && typeof verify !== 'function')) return unavailable();
    if (!finish) descriptor = Object.freeze(descriptorFields(descriptor));
    // Also bound work before the durable fill reservation, including hashing.
    if (this.#active >= limits.fills) return unavailable();
    this.#active++;
    const plain = finish ? bytes : new Uint8Array(bytes);
    const operation = waiter(signal, this.#wallMs);
    let last = 0;
    const live = act => this.#under(binding, fence, sample => {
      if (operation.signal.aborted || sample.now < last || sample.now >= descriptor.expiresAt || descriptor.expiresAt > sample.validUntil) return undefined;
      last = sample.now;
      return act(sample);
    });
    try {
      if (!live(() => true)) return unavailable();
      if (!finish && (await operation.wait(verify(descriptor, binding)) !== true || !live(() => true) ||
          await operation.wait(digest(plain)) !== descriptor.digest)) return unavailable();
      handle = live(({now, validUntil}) => {
        if (descriptor.createdAt > now || descriptor.expiresAt > Math.min(now + limits.ttlMs, validUntil)) return null;
        return this.#index.reserve({index: binding.index, generation: binding.generation, now: descriptor.createdAt,
          rightsUntil: descriptor.expiresAt, maxStoredBytes: plain.byteLength + ENVELOPE_OVERHEAD});
      });
      if (!handle) return unavailable();
      const key = await operation.wait(this.#custody.key(this.#namespace, this.#keyGeneration));
      if (!keyValid(key) || !live(() => true)) return unavailable();
      const suppliedIv = await operation.wait(this.#custody.nextIv(this.#namespace, this.#keyGeneration, key));
      if (!bounded(suppliedIv, 12, 12) || !live(() => true)) return unavailable();
      const iv = new Uint8Array(suppliedIv);
      const cipher = new Uint8Array(await operation.wait(crypto.subtle.encrypt({name:'AES-GCM', iv, additionalData:this.#aad(handle, descriptor), tagLength:128}, key, plain)));
      const envelope = new Uint8Array(1 + iv.length + cipher.length);
      envelope[0] = version; envelope.set(iv, 1); envelope.set(cipher, 13);
      if (envelope.length !== plain.length + ENVELOPE_OVERHEAD || envelope.length > MAX_CIPHERTEXT) return unavailable();
      // The invocation (not the eventual reply) is under current authority.
      const pending = live(() => { putStarted = true; return this.#objects.putOnce(this.#path(handle), envelope, {ifAbsent:true,signal:operation.signal}); });
      if (!putStarted) return unavailable();
      const result = await operation.wait(pending);
      noWrite = result?.kind === 'provablyNoWrite';
      quiesced = noWrite || result?.kind === 'committed';
      if (!quiesced || noWrite) return unavailable();
      published = live(({now}) => {
        if (!this.#index.publish(handle, descriptor, envelope.length, now)) return false;
        return !finish || finish(descriptor, Object.freeze({...descriptor, attempt:handle.attempt, generation:handle.generation})) === true;
      }) === true;
      return published ? { kind: 'published' } : unavailable();
    } catch { return unavailable(); }
    finally {
      operation.close();
      // Unknown write outcome is NOT quiescence, including thrown/rejected
      // promises. Keep the durable reservation including its fill charge.
      if (handle && !published && (!putStarted || quiesced)) {
        try {
          if (!putStarted || noWrite) {
            if (this.#expiry) this.#expiryUnder(now => this.#index.abandonUnwritten(handle,now));
            else if (this.#index.retireQuiesced(handle)) this.#index.confirmDeletion(handle);
          } else await this.#retireCommitted(handle);
        } catch { /* durable charges remain; no logging of identities */ }
      }
      this.#active--;
    }
  }

  /** Warm exact read. A verified signed descriptor and successful AEAD plus
   * digest do not validate a media payload. The trusted consume callback
   * runs under fresh authority and must hand bytes into the reviewed gate,
   * not send externally. It must be synchronous, not retain mutable state
   * as an authorization permit. No fallback/refill after error or absence. */
  #current(binding, record, now) {
    const lookup = this.#index.lookupOutcome(binding.index, binding.generation, now);
    return lookup.kind === 'hit' && sameRecord(record, lookup.record);
  }

  read(options) { return this.#read(options, false); }

  async #read({binding, record, fence, verify, consume, signal}, composed) {
    binding = binding && Object.freeze({...binding});
    if (!exact(record) || !recordValid(record) || record.index !== binding?.index || record.generation !== binding?.generation ||
        (!composed && typeof verify !== 'function') || typeof consume !== 'function') return unavailable();
    record = Object.freeze({...descriptorFields(record), attempt:record.attempt, generation:record.generation});
    if (this.#active >= limits.fills) return unavailable();
    this.#active++;
    const operation = waiter(signal, this.#wallMs);
    let last = 0;
    const live = act => this.#under(binding, fence, sample => {
      if (operation.signal.aborted || sample.now < last || sample.now >= record.expiresAt) return undefined;
      last = sample.now;
      return act(sample);
    });
    const stillCurrent = now => this.#current(binding, record, now);
    try {
      if (composed ? !live(() => true) : (!live(({now}) => stillCurrent(now)) ||
          await operation.wait(verify(descriptorFields(record), binding)) !== true || !live(() => true))) return unavailable();
      const key = await operation.wait(this.#custody.key(this.#namespace, this.#keyGeneration));
      if (!keyValid(key)) return unavailable();
      const pending = live(({now}) => stillCurrent(now) ? this.#objects.getExact(this.#path(record), {signal:operation.signal}) : undefined);
      if (!pending) return unavailable();
      // Close even a stream that arrives after we stopped waiting for GET.
      const result = await operation.wait(Promise.resolve(pending).then(value => {
        if (operation.signal.aborted && value?.kind === 'stream') {
          try { void value.body?.cancel().catch(() => {}); } catch {}
        }
        return value;
      }));
      const bytes = await readExact(result, () => live(() => true) === true, operation.wait);
      if (!bytes || bytes[0] !== version || !live(() => true)) return unavailable();
      const plain = new Uint8Array(await operation.wait(crypto.subtle.decrypt({name:'AES-GCM', iv:bytes.subarray(1,13), additionalData:this.#aad(record, record), tagLength:128}, key, bytes.subarray(13))));
      if (!bounded(plain, 1, MAX_PLAINTEXT) || !live(() => true) ||
          (!composed && await operation.wait(digest(plain)) !== record.digest)) return unavailable();
      // Composed handoff parks plaintext in the private gate only. It will
      // check the body digest and exact current record before external send.
      const accepted = live(({now}) => (composed || stillCurrent(now)) && consume(plain, descriptorFields(record)) === true);
      return accepted === true ? {kind:'consumed'} : unavailable();
    } catch { return unavailable(); }
    finally { operation.close(); this.#active--; }
  }

  async #retireCommitted(handle) {
    if (this.#expiry) return this.#expiryUnder(now => this.#index.retireQuiesced(handle,now)) === true;
    if (!this.#index.retireQuiesced(handle)) return false;
    return this.retryDeletion(handle);
  }
  /** A state-1 descriptor proves the write completed before publish. State-0
   * after restart (or uncertain PUT) is quarantined, never presumed quiesced.
   * Caller must have independently selected expired/fenced/withdrawn work. */
  async retirePublished(handle) {
    if (!exact(handle)) return false;
    handle = Object.freeze({attempt:handle.attempt,generation:handle.generation});
    try { return this.#index.attemptState(handle) === 1 && await this.#retireCommitted(handle); }
    catch { return false; }
  }
  /** Retry only immutable attempts already durably retired after quiescence. */
  async retryDeletion(handle) {
    if (this.#expiry || !exact(handle) || this.#deleting) return false;
    handle = Object.freeze({attempt:handle.attempt,generation:handle.generation});
    this.#deleting = true;
    const operation = waiter(undefined, this.#wallMs);
    try {
      if (this.#index.attemptState(handle) !== 2) return false;
      const result = await operation.wait(this.#objects.deleteExact(this.#path(handle), {signal:operation.signal}));
      return result?.kind === 'definitelyAbsent' && this.#index.confirmDeletion(handle);
    } catch { return false; }
    finally { operation.close(); this.#deleting = false; }
  }

  #expiryUnder(act) {
    let open = true, called = false, result;
    try {
      this.#expiry(this.#namespace,this.#keyGeneration,now => {
          if (open && !called && Number.isSafeInteger(now) && now >= this.#expiryLast) {
            called = true; this.#expiryLast = now; result = act(now);
          }
      });
    } finally { open = false; }
    return result;
  }
  #expiryLast = 0;

  /** Private alarm entry. No authorization is carried across object awaits.
   * The alarm port owns delivery/consumption of the old wake; each claim
   * and its next deadline are committed before contacting the provider. */
  async expire(signal) {
    if (!this.#expiry) return {examined:0,deleted:0,quarantined:0};
    if (this.#deleting || signal?.aborted) throw Error('expiry delivery not reconciled');
    this.#deleting = true;
    const operation = waiter(signal,this.#wallMs);
    const result = {examined:0,deleted:0,quarantined:0};
    let attempts = 0;
    let reconciled = false;
    try {
      while (result.examined < limits.page && attempts < 8 && !operation.signal.aborted) {
        let receipt;
        const work = this.#expiryUnder(now => {
          const claim = this.#index.claimExpiry(now);
          reconciled = true;
          if (claim?.kind === 'delete') {
            attempts++;
            try { receipt = this.#objects.deleteExact(this.#path(claim),{signal:operation.signal}); }
            catch { /* durable retry was already armed */ }
          }
          return claim;
        });
        if (!work) break;
        result.examined++;
        if (work.kind === 'quarantined') { result.quarantined++; continue; }
        let removed;
        try { removed = await operation.wait(receipt); } catch { continue; }
        if (removed?.kind === 'definitelyAbsent' && !operation.signal.aborted &&
            this.#expiryUnder(now => this.#index.confirmDeletion(work,now))) result.deleted++;
      }
      if (!reconciled) throw Error('expiry delivery not reconciled');
      return result;
    } finally { operation.close(); this.#deleting = false; }
  }
}
