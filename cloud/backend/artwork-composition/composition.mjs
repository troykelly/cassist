// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { ArtworkStorage } from '../artwork-storage/storage.mjs';
import { limits } from '../artwork-index/index.mjs';
import { openLookup } from '../remote-browse/gate.mjs';

// One headless composition per trusted owner. No provider, route or socket
// is installed here. fence(action) supplies {snapshot, now, generation}
// synchronously under the live owner authority/revocation fence. The same
// fence must serialize final synchronous delivery, including quota admission.
export function createArtworkComposition(options, {indexKey, descriptorKey}) {
  let adapter;
  const storage = new ArtworkStorage(options, port => { adapter = port; });
  const { namespace, keyGeneration } = options;
  let slots = 0;

  async function open({input, fence, signal, deliver, deadline, onClose}) {
    if (typeof fence !== 'function' || typeof deliver !== 'function' || slots >= limits.fills || signal?.aborted) return null;
    slots++;
    let binding, gate, cancelled = false, active = false, phase, record, candidate, decoded, sampleInStage;
    let released = false, opening = true, requestDeadline;
    const local = new AbortController();
    const timer = setTimeout(() => cancel(), 5000);
    function releaseSlot() {
      if (!released && cancelled && !active && !opening) { released = true; slots--; onClose?.(); }
    }
    const cancel = () => {
      cancelled = true;
      phase = record = candidate = decoded = undefined;
      local.abort();
      gate?.cancel();
      clearTimeout(timer);
      signal?.removeEventListener('abort', cancel);
      releaseSlot();
      return false;
    };
    signal?.addEventListener('abort', cancel, {once:true});
    function under(act, stage = 'phase', bytes = 0, proofCutoff = Infinity) {
      if (cancelled || signal?.aborted) return undefined;
      let open = true, called = false, result;
      try {
        fence(sample => {
          if (!open || called || cancelled || signal?.aborted || !sample?.snapshot ||
              !Number.isSafeInteger(sample.now) || sample.now <= 0 ||
              (requestDeadline !== undefined && sample.now >= requestDeadline) ||
              !Number.isSafeInteger(sample.generation) || sample.generation <= 0 ||
              (binding && binding.generation !== sample.generation)) return;
          called = true;
          result = act(sample);
        }, {stage, bytes, cutoff: stage === 'release'
          ? Math.min(requestDeadline, proofCutoff, record?.expiresAt ?? 0) : requestDeadline});
      } finally { open = false; }
      return result;
    }
    const storageFence = (_, act) => under(sample => {
      const {snapshot, now} = sample;
      if (gate && !gate.check(snapshot, now)) return undefined;
      // This is scoped to synchronous callback execution only. In particular
      // PUT acknowledgement does not authorize finishPublish outside a fence.
      const previous = sampleInStage;
      sampleInStage = sample;
      try { return act({now, validUntil:snapshot.validUntil}); }
      finally { sampleInStage = previous; }
    });
    try {
      const initial = under(({snapshot, now, generation}) => ({snapshot:{...snapshot}, now, generation}));
      if (!initial) { cancel(); return null; }
      requestDeadline = Math.min(initial.now + 5000, deadline ?? Infinity);
      let gatePort;
      const lookup = await openLookup(input, initial.snapshot, indexKey, initial.now, port => { gatePort = port; });
      if (!lookup) { cancel(); return null; }
      binding = Object.freeze({ index:lookup.index, generation:initial.generation, namespace, keyGeneration,
        validUntil:initial.snapshot.validUntil });
      let startSample;
      const lookupResult = storage.lookup(binding, (_, act) => under(({snapshot, now}) => {
        if (!gatePort.sameScope(snapshot, now)) return;
        startSample = {snapshot:{...snapshot}, now};
        return act({now,validUntil:snapshot.validUntil});
      }));
      if (!['hit','confirmedAbsent'].includes(lookupResult.kind)) { cancel(); return null; }
      // The exact record and decoded candidate never leave this conversation
      // closure. A caller can supply engine proofs but cannot inject a record.
      record = lookupResult.record;
      gate = await gatePort.start(record ?? null, startSample.snapshot, startSample.now, descriptorKey, {
        fence: (act, stage, bytes, cutoff) => under(({snapshot,now}) => act(snapshot,now), stage, bytes, cutoff),
        prepare(bytes, descriptor) {
          if (candidate) return false;
          candidate = {bytes, descriptor};
          return true;
        },
        takeDecoded() {
          const body = decoded;
          decoded = undefined;
          return body;
        },
      });
      if (!gate || under(({snapshot,now}) => gate.check(snapshot,now)) !== true) { cancel(); return null; }
    } catch { cancel(); return null; }
    finally { opening = false; releaseSlot(); }

    function challenge() {
      if (active || phase) { cancel(); return null; }
      try {
        const next = under(({snapshot,now}) => gate.challenge(snapshot,now));
        if (!next) { cancel(); return null; }
        phase = next.phase;
        return next;
      } catch { cancel(); return null; }
    }

    async function accept(reply, channel, body) {
      if (active || !phase || cancelled || signal?.aborted) return cancel();
      active = true;
      const expected = phase;
      phase = undefined;
      try {
        const accepted = await gate.accept(reply, channel, undefined, body, (which, bytes, snapshot, _descriptor, now) => {
          if (which !== expected) return false;
          if (which !== 'release') return true;
          if (!adapter.current(binding, record, now)) return false;
          // This is the only plaintext port, invoked for the final authorized
          // delivery only. The trusted sink must send synchronously, not queue
          // an async send or treat this callback as a reusable grant.
          return deliver(bytes, snapshot) === true;
        });
        if (!accepted || cancelled || signal?.aborted) return cancel();
        if (expected === 'publish') {
          if (!candidate) return cancel();
          const {bytes, descriptor} = candidate;
          // Consume before calling storage; no reusable handle or caller vault.
          candidate = undefined;
          const result = await adapter.stage({binding, descriptor, bytes, fence:storageFence, signal:local.signal}, (signed, exact) => {
            if (!sampleInStage || !gate.finishPublish(signed, sampleInStage.snapshot, sampleInStage.now)) return false;
            record = exact;
            return true;
          });
          if (result.kind !== 'published' || cancelled) return cancel();
        } else if (expected === 'decrypt') {
          const result = await adapter.read({binding, record, fence:storageFence, signal:local.signal, consume(bytes) {
            if (decoded) return false;
            decoded = bytes;
            return true;
          }});
          if (result.kind !== 'consumed' || cancelled) return cancel();
        } else if (expected === 'release') {
          cancel(); // Drop state after the single synchronous delivery.
        }
        return true;
      } catch { return cancel(); }
      finally { active = false; releaseSlot(); }
    }
    return Object.freeze({challenge, accept, cancel});
  }
  return Object.freeze({open});
}
