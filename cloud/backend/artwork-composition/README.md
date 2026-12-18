# Headless protected artwork cache composition

This module connects the existing [proof gate](../remote-browse/README.md) and [sealed storage adapter](../artwork-storage/README.md). It does not install a route, configure Cloudflare, enable the remote WSS feature, provide production authority/key custody, or account for delivered quota. The standalone gate and storage entry points still copy and validate as before. Test ports are synthetic; SQLite, AES-GCM, HMAC, digest and PNG validation are real.

## Ownership and fences

- Construct one composition per trusted cache owner, with independent index, descriptor and encryption keys. Each conversation owns its private gate and storage record. Never construct from public inputs or export the installation callbacks. Only `challenge`, `accept` and `cancel` leave the conversation. A stored candidate is not a release permit.
- Cold: exact current-epoch absence is only a hint; the SQLite reservation must win. The gate snapshots untrusted incoming bytes, validates the page/PNG and verifies its digest against the fill proof. A second engine proof authorizes preparation of an immutable signed descriptor. The conversation removes its single-use candidate synchronously before invoking bound storage. Its buffer is inaccessible to inputs, custody, object or authority ports. AES-GCM takes that same buffer; only independent ciphertext is passed to the object port. On exact acknowledged PUT, the cache publication CAS and gate finish run inside the same synchronous fresh owner fence. No release challenge can run while publication is in flight. Unknown PUT remains charged; no new cleanup semantics are introduced.
- Warm: the hit is issued by owner SQL lookup and stays in its unique conversation closure. The gate verifies the signed descriptor; the same record is checked by exact SQL immediately before GET. After AEAD, fresh authority permits parking the decrypted bytes privately, not external handoff. The consuming gate checks the SHA and typed payload against a fresh release proof before send. No additional plaintext copy and no generic decrypted-body callback leave the composition.
- Both: after the final awaited work, the gate checks fresh scope and time, verifies exact current SQL record (generation, attempt and all signed fields) and calls the trusted synchronous delivery sink under the same fence. A same-generation withdrawal/replacement is not sufficient authority to send. `fence(action)` must invoke exactly once, synchronously under the owner authority/revocation fence with current `{snapshot,now,generation}`; callbacks that arrive late do nothing. `deliver(bytes,snapshot)` must atomically admit quota and synchronously enqueue to the bound client, returning `true` only for completed handoff. No Promise, persisted decision, deferred send, retry, or release permission. The headless module cannot qualify the future transport's fence or sink; do not wire it to one without independent proof.

Two concurrent conversation slots, at most five seconds from opening (also bounded by earlier authority cutoffs), and the existing storage limits apply. No queue, polling, periodic timer or background process; an operation timer exists only for a conversation and is cleared on completion/cancel. Provider quiescence and aggregate admission remain launch conditions. Existing 64 MiB / 1,024 objects / two fills (with quarantined writes still charged), 15-minute maximum absolute TTL, max 65,536 B plaintext and 29 B envelope overhead are unchanged. This module supplies no replacement for the existing request or delivered-byte admission/metering policy.

## Operation counts

Counts below cover successful work, compare straightforward standalone composition with the same final exact-record authority semantics, and exclude owner authority/quota work, schema creation and exceptional cleanup. A SQL check is two SELECTs (owner generation and exact row). Local suite instruments WebCrypto, PNG inflate, owner SQL and exact object calls; the baseline follows the corresponding standalone code paths.

| Work | Straightforward composition | Private composition |
| --- | --- | --- |
| Cold body SHA / PNG inflate | 2 / 1 | 1 / 1 |
| Cold descriptor HMAC sign / verify | 1 / 1 | 1 / 0 (signed by the gate in the same conversation) |
| Cold plaintext copies after incoming body | 3 (gate snapshot, publish copy, standalone storage snapshot) | 1 (gate snapshot) |
| Cold lookup/reserve/publish/release | 7 SELECTs, 4 writes, 1 conditional PUT | unchanged |
| Warm body SHA / PNG inflate | 2 / 1 | 1 / 1 |
| Warm descriptor HMAC verify | 2 | 1 |
| Warm body copies after AEAD | 1 (gate snapshot) | 0 |
| Warm indexed SELECTs | 10 = 2 initial + 6 standalone read + 2 final release (8 without final release check) | 6 = 2 initial + 2 pre-GET + 2 final release |

Both paths retain one index HMAC, one AEAD operation, the original 3 cold / 2 warm engine phases, and one synchronous eventual delivery. Warm reads issue one GET and no writes; no HEAD or LIST. Counts describe application-level calls and plaintext buffers, not native crypto scratch, Cloudflare billing, provider deadlines, or rollout performance.
