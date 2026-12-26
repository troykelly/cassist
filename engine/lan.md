# Local pairing and controller authority

`cassist_engine::lan` is the in-process trust and authorization core for [Local HTTP control v1](../api/v1/README.md). It is not a listener or an administration UI. Except for the optional store of player controllers described below, it has no storage. It has no application network, account, telemetry, or entitlement dependency and does not allocate or call into playback. Revoking a controller removes authority without mutating a session or stopping its output.

## Handoff, receipt, and expiry

Run exactly one `LanAuthority` for the process's local engine identity and bind it to exactly one configured origin/key; replacing the engine identity, origin, or key must invalidate the authority. One exception: stored player controllers belong to the key alone, so a start with another origin and exactly the same key keeps them. A client still sends its bearer only where that key and the address that it connects to both verify, so nobody without that key can receive it. Only trusted local administration may issue a grant, see its administration identifier, alter controller ACLs, share a session, or revoke a grant/controller. The trusted handoff must independently authenticate the grant, origin and TLS SPKI fingerprint as one envelope. Discovery provides none of that trust. Only the TLS-verified local pairing route may hand the two canonical secrets to `redeem`; there is no public mint/revoke path and no plaintext or anonymous fallback.

The OS CSPRNG produces a 256-bit grant and a separate 256-bit per-receipt derivation key. On the first redemption, the engine reserves capacity and prepares all fallible inputs before consuming the grant and creating one controller. HMAC-SHA-256 binds a versioned domain to the fixed-length tuple (grant, retry nonce, controller ID). The authority retains digests, not plaintext grants, nonces or bearer tokens. The same grant and nonce recover the same credential within the half-open window `[0, 60 s)` measured from first commit, even if the original grant's five-minute lifetime has expired. Recovery can succeed at 59.999 seconds but not at 60 seconds. Revocation, controller expiry or any permission/ACL replacement invalidates recovery; restoring an old ACL never re-enables it. The administration grant ID can revoke a controller with a lost response even after the receipt has expired. Without the store, a process restart discards all state, including bearer credentials, and fails closed without allowing a second redemption of an old grant.

The engine supplies system and monotonic clocks, not client timestamps. The Unix expiry uses whole seconds and is 90 days after the wall clock at first commit; a monotonic deadline independently bounds use. [Uses](#a-use-moves-the-end) move both. A rollback below the Unix high-water mark cannot restore old credentials. In a memory-only authority it also blocks new ones until the clock catches up. An authority with a store instead shortens new ones by the gap, and refuses them only if it is over 83 days: see [Time while the clock is wrong](#time-while-the-clock-is-wrong). Sample clocks after acquiring the lock. Invalid clock samples fail closed as `Unavailable` (HTTP `503` with `Retry-After` for a network operation), not `401`. Drive `maintain` periodically off the render path so an idle authority also retires expired recovery keys; each key lives in a separate zeroizing allocation so vector compaction does not copy it. Serialization and logging must still treat request and response buffers as secrets; best-effort zeroing is not a guarantee against crash dumps or compiler/library intermediates.

## Scope and integration

The local listener's one-second watchdog still samples both clocks under the authority lock. When clock and TLS identity are valid and neither a record nor a WebSocket invalidation is due, it does not walk the record, output, or socket tables. Expiry hints can be stale only in the early direction; a due pass refreshes them. Controller expiry observed by a request remains pending for socket invalidation until the registry is swept. The separate one-shot pending-output deadline, immediate trusted revocation, and ownership of already committed playback are unchanged. Registration reclaims dead or drained output slots before allocating one, so idle reclamation is not needed for capacity. This reduces scanning, not timer wakeups; no timing or hardware gain is implied.

The handler must derive target, source and graph references from authoritative engine state, not from the caller's asserted ACL. Require complete visibility before disclosing a resource; an invisible resource returns `404` whereas a visible resource without write permission returns `403`. Translate absent, malformed (for Bearer), unknown, expired and revoked credentials to `401` without echoing credentials. Sessions are readable by the owner or an explicit read-only share; a writer must currently be the owner and have `control`. Graph writes require explicit edit grants over the target and effective graph dependencies, and must separately prove the edit cannot affect someone else's live output. Unknown effect is not an empty scope and must fail closed. The same control-plane lock covers ACL/revocation, complete resource read or commit, and replay receipt disclosure. `Authorized` is a result, not a reusable capability. In particular, a write replay must supply both the submitted and the original operation's resource references and recheck them before exposing success or a diagnostic.

The [local transport](lan-service.md) provides an explicitly configured HTTPS listener for pairing and capability reads. Still required before exposing the full API: authenticated local operator administration/handoff, session/output/graph handler integration (including ACL derivation, atomic commit, and normal write idempotency), protected client credential storage, and an explicit persistent-state, rotation and restart design if credentials are to survive a restart. Restarting a memory-only authority intentionally invalidates every grant, receipt and controller. Validate against real clients (TLS, reconnect, no opt-out traffic) before claiming v1 conformance.

## Stored controller records

On Linux, `PairingStore::open` starts an authority whose player controllers survive a restart. Every other constructor stays memory-only. `LocalService::bind_with_pairings` and `start_with_pairings` use it: see [Stored player pairings](lan-service.md#stored-player-pairings). The [local player](../docs/local-player.md#pairing-devices) starts that service if its owner turns network control on.

Only grants with exactly the `local_player` right are stored. That right allows `ReadLocalPlayer` and, with `control`, `ControlLocalPlayer`, and nothing else, not even `ReadEngine`. No other right allows those two. A stored record names no right, so each restored controller gets exactly this one, to read or to control. A stored controller's rights cannot be replaced: revoke it and pair again.

A start drops expired records, keeps the original expiry of the others, and saves once before it succeeds. Grants and receipts are never stored. The higher of the current and the stored time counts, so a clock set back cannot revive a controller whose expiry was already stored. Two implausible times stop the start and change nothing:

| Category | Meaning | Way out |
| --- | --- | --- |
| `pairing_clock_ahead` | The clock is over ten years after the stored time, or beyond what the API can express | Correct the clock. If it is right, start with a new, empty directory. For the player, the owner [renames `pairings`](../docs/local-player.md#pairing-devices). |
| `pairing_stored_clock_ahead` | The stored time is over a year after the clock | Correct the clock. If it is right, start with a new, empty directory. For the player, the owner [renames `pairings`](../docs/local-player.md#pairing-devices). |

To reset, drop the running store and its authority, correct the clock, then call `PairingStore::reset`. If that fails, call it again, never `open`: the old content may still be there.

### A use moves the end

A controller ends 90 days after its last use. A use is a bearer that `authenticate` has accepted, or an open connection: the service counts those once an hour, for a client that watches and says nothing. A refused bearer, a replayed receipt and the owner's list are no use.

A use moves the wall expiry and the monotonic deadline to 90 days from the authority's own time, in memory. The save that runs once a day anyway takes all of them along, so devices that are used at least every few days cause no more writes than none. Only if the stored end of a controller is seven days behind, a use makes a save due by itself, so a device that is used once a week or less often costs up to one save for each use. That is for a player that loses its power every evening, which never gets to the daily one. There is no write for each request and no new field in the file. A controller stored by an earlier version, with 30 days, is extended in the same way.

- A use is counted in the same step that found the bearer valid, under the same lock as a revocation. So a use never brings back a removed or expired controller.
- A use that was not saved before a power cut is forgotten: up to about a week of them. The controller then ends earlier, never later.
- `last_used` is the expiry less 90 days, and at least the time of pairing. While the player runs it is right to about an hour; after a power cut it can be about a week too early. It is no evidence of who used the bearer.
- A stolen bearer stays valid for as long as somebody uses it. Only removal ends it.
- An app socket keeps the deadline that it had when it opened, so it closes after at most 90 days. The client connects again.

### Time while the clock is wrong

With a store, time never goes back, and is the largest value, over all accepted wall readings, of the reading plus the running time since that reading. A start counts from the higher of the stored time and the clock. So a pairing's remaining life shrinks while the player runs, even if the clock is behind. Memory-only authorities do not do this.

A new pairing expires 90 days after the wall clock at that moment, in the store and on the wire, so a client whose clock is right accepts it. The authority's own time ends it at that expiry too. If the clock is behind that time, the pairing lives shorter by the gap. New pairings are refused as `pairing_clock_behind` only if less than 7 days would remain, which is a gap of over 83 days. `PairingStore::clock_behind` says so beforehand. Correct the clock. If it is right, start with a new, empty directory, as above.

The time is saved with every save, at least daily, and hourly while the clock is over an hour behind and a controller is stored. Call `maintain` about once a minute, and `stop` last in a clean shutdown.

What remains:

- A machine that boots in 1970 each time refuses new pairings whenever the stored time is over 83 days ahead of its clock. That time may be a real one, or just the running time added up. Existing pairings expire by running time only. Such a machine needs a correct clock, not a reset: after a reset it would pair again, but those pairings expire once the clock is corrected.
- A pairing made **or used** while the clock was ahead, before its correction, has an expiry that is too late by that error. Without another use it still runs for at most 90 days, but time spent off can stretch it to 90 days plus the error. For example, one use with a clock 80 days ahead can keep it for 170 days if the player is off meanwhile. Removing it ends it at once.
- Time spent off or suspended does not count while the clock is wrong.
- A power cut loses up to about an hour of running time if the clock is over an hour behind, and up to about a day otherwise. The latter includes systems that restore a recently saved clock at boot, because that clock looks correct. Failed saves lose more. Running time that is cut off before a save never counts, and this can repeat without limit. So a token can stay valid for as long as someone keeps the clock wrong and cuts the power early. Revoking it is the remedy.
- If a controller expires while the player is off, or after the last save before a power cut, and the clock is then set back, it returns to whoever holds its token. It has at most the life left at the last saved time. Nothing on disk shows that more time passed.
- A clock that jumps far ahead while the player runs expires pairings. If that time is saved, correcting the clock does not undo it.

### The list of paired controllers

`paired_controllers` lists the stored controllers from memory, newest first: number, name, controller ID, grant ID, permission, time of pairing and expiry, whether it is a browser and at which address, what it says it is, who made its code, and whether it was ever used, never a token or digest. The time of pairing is wrong if the clock was wrong at that moment.

The number is the short ID for the owner. A controller keeps it for life, and no other one gets it: the next number is stored with the controllers and only rises. A pairing whose save failed uses one up, so numbers can have gaps. Numbers start again from an earlier point, so that an old number can then mean another device, after a reset, if `controllers.json` was deleted, in a new or empty directory, and if an older copy of the store was restored.

The name is what the client calls itself when it pairs. It comes from outside, so it is only text to show, and never decides anything. It can be empty, and two clients can have the same one. It never makes a pairing fail: control and text-direction characters are taken out, and it is cut to 128 bytes at a whole character. The same holds for `claims`, what the client says it is.

This is version 3 of the store. For each controller it also holds the right (`view`, `control` or `setup`), `outputs` (always `all`), the address of a browser, `claims`, who made the code, whether the token was ever used, and `movedAt`, when a browser moved to another address. This version cannot move one: it always writes null there, and takes any other value for damage. The first use costs one more save, once in the life of a pairing. A file of version 1 or 2 is refused as `pairing_store_unsupported_version`, left as it is, and not converted, because neither was ever published. A word in the file that this version does not know is damage: no right is ever guessed.

### Browsers

A person types a short code into a browser: 8 of 32 characters that are hard to confuse, so 40 random bits. It lives five minutes and works once; a newer one ends it, and so does a restart. The engine derives an ordinary grant from it with HMAC-SHA-256 under a key that it makes at each start, and keeps only the digest of that grant. So the receipt, the 60 seconds for a lost answer and the save are those of every other pairing. Nobody can redeem such a grant at `/v1/pairing`.

Wrong tries do not end a code, or any device at home could prevent every pairing. Instead the authority takes at most 4 tries a second from one address and 32 over all connections from the network, and as many again from this computer itself. Somebody who tries all the time finds a living code in one of about 114 million cases. One device at home cannot use up the tries of the others. One that takes many addresses, which is easy with IPv6, can; then no other device can pair a browser while it does that, but a browser on this computer still can. A try over the limit is answered with `429`, says nothing about the code and does not use it up. A browser that repeats its request because the answer was lost, with the same code and nonce and within the 60 seconds, gets its pairing before any limit is looked at. Without the nonce, which only that browser knows, nobody learns more by that. **A `429` to a pairing request, also at `/v1/pairing`, says only that this try did nothing.** An earlier one with the same code and nonce may still be waiting for the disk, or may have worked more than 60 seconds ago. So a client keeps both and asks again. A connection counts as from this computer if it comes from loopback or from the address that it was made to. That can also be somebody else: another user of this computer, a program in a container that shares its network, or whoever comes through a proxy or an SSH forwarding on it. So it only decides whose tries are counted together, and never gives a right.

The token of a browser is accepted only as a cookie, only under `/v1/browser/`, and only at the host at which it was paired, on any port of it, since a cookie belongs to all ports of a host and the owner can change ours; the token of any other client only in `Authorization`. Both hold after a restart too, and a refused token does not count as used.

A browser session is only as safe as the other HTTPS services at the same host, on any port, for example Home Assistant itself if it uses HTTPS. The browser sends them our cookie when it opens them, and their program can then use it here like the browser itself. They can also delete it, or replace it with a session of their own that is really paired here. Nothing in the engine prevents that, and neither does the `__Host-` prefix. A name that is used for Cassist alone does, as long as nobody opens another service by that name. Once the owner has set up such a name and the page can move the browser there, which is not built yet, the cookie at the old address ends with that move, so this gap is closed for that browser. What the parts do protect against: the exact `Origin`, against a foreign page in the person's browser, also one on another port; the exact `Host`, against DNS rebinding; the random value, against guessed and invented sessions; the `__Host-` prefix, against other names such as a sister subdomain, and against plain HTTP. Two engines at one host share the name of the cookie, so pairing with one signs the browser out of the other.

A browser that is paired already and enters a new code gets a new pairing, and its old one ends in the same save. If the code would take a right away from it, it is refused, and the code stays good.

`issue_browser_code` with `only_first` gives a code only if nobody was ever paired here. The store has a field of its own for that, `everPaired`, checked with the authority locked in the step that makes the code.

- It becomes true together with the first pairing that is saved and complete. If that save fails, it stays false, although the number is used up: the browser gets `503 not_saved`, the same code can be tried again, and later a new first code can be made, without a restart.
- While any device is being saved, no first code is made (`pairing_now`, exit status 1). A first code that waits ends in the same step in which any device is paired, so there is never a second first one.
- Removing every pairing does not make it false again, and neither does the end of the last one. Otherwise a guest could be the first one.
- A backup that was made after the first pairing brings it back as true, with its pairings. A restore without the pairings begins a new, empty store, and so does a reset: then the first set-up is open again. Both need somebody at this computer.

The page for administrators in Home Assistant uses `access` and `issue_access_code`. It never ends a code that was made at this computer or by that page, only one that a device made.

A device with the right to set up can make a code too (`issue_device_code`), for a browser or for a client. That is checked in the step that makes it. The code never gives that right on, and ends with its maker: when it is removed, or its pairing ends. Only one code waits then. A new one of the same device ends its own; if somebody else's waits, there is none; and a code that is made at this computer, or by the page in Home Assistant, always goes first and ends it. So a stolen device can not keep the owner out. No network path offers this yet.

### Removed, but not saved

A removed controller has no access from that moment. If its removal is not on the disk, or the save is not where the next start looks, a restart would bring it back. So `removed_controllers` lists it until a save without it is complete and the directory was found again by its path. That list is kept only in memory.

If a thread fails while it changes the pairings, nobody gets in any more. The service then ends by itself within about a second, and its owner starts it again from the disk. However a service ends, the next one in the same process leaves out everybody whom an earlier one removed, also if that could not be saved, and its first save takes them off the disk. Once a save without them is complete and was found by its path, they are forgotten here: no start can find them there any more. If the disk refuses that first save too, nobody gets in, and the player tries again by itself, after a second at first and then at growing intervals of up to a minute, for as long as it takes. Only the end of the whole player forgets that: after it, a removal that was never saved comes back, as the list of removals has said until then.

A browser leaves with `POST /v1/browser/leave`. Its access and its connections end at once in every case. Only the answer `saved` deletes the cookie. With `not_on_disk` and `still_saving` it stays in the browser: it opens nothing, but only it tells the engine who asks again, and `/v1/browser/session` says `leaving` meanwhile. Without that, a browser could be told that it has left for good, and a stolen copy of its cookie would work again after a restart.

### Waiting for the disk

Two pairings can be saved at a time. A right code that finds no free place waits for up to a second, in the order in which the codes came, and then keeps the place that it was given. If that is not enough, the answer is `429`. Before every `429` the engine looks once more whether this code was used meanwhile, for example by an earlier try of the same client. Then it answers with that pairing instead, or with `503` if it cannot tell.

### Locks and slow disks

Lock order: the store lock, then the authority lock. Each snapshot is taken with both held, and only the store lock is held during disk I/O, so an older snapshot is never saved after a newer one. The store's methods block, so call them from a thread that may wait, never from an async, render or output thread. If the disk hangs, authentication, expiry, replay of a receipt, other grants and playback continue. New player pairings wait. A revocation takes effect and closes sockets at once, but its result waits. Limit how many calls may wait.

### Rules for the caller

- Revoke only through `PairingStore`. The authority's own methods do not report whether a revocation was saved.
- Keep capacity for revocations apart from redemptions. Otherwise redemptions that wait for a slow disk can keep a revocation from starting.
- The callback of a revocation runs with the authority locked. Close the sockets of revoked controllers there. Do not lock the authority, call the store, wait or panic.
- Answer `NotSaved`, `ClockBehind` and `Unavailable` with `503`, never `401`. Otherwise a client gives up a valid grant or credential.
- Answer `Capacity` and `NoPlace` like a rate limit, with `429` and `Retry-After`. `NoPlace` means that all 32 stored places are taken: only an expiry or a revocation helps.
- `stop` can wait forever, for a disk that hangs or for redemptions that wait before it. Stop new work first, and limit how long the shutdown waits for it. `clock_behind` never waits for the disk.
- After a revocation was saved, open the directory path again and check it with `is_directory` before reporting it as saved.

### Failures and crashes

| Event | In memory | After a restart |
| --- | --- | --- |
| Redeem: save failed, old content certain | Grant still usable, no controller | No controller |
| Redeem: save failed, content unknown | Grant still usable, no controller; removal saved at once, then retried by `maintain` | Until a save succeeds, perhaps one controller whose token nobody received |
| Redeem: grant revoked or expired during the save | No controller; removal saved as above | As above |
| Redeem: crash during the save | - | No controller, or one whose token nobody received |
| Redeem: crash after the save, before the reply arrives | - | One controller whose token perhaps nobody received; the receipt is gone |
| Revoke: save failed, old content certain | Revoked | The controller is back until a save succeeds |
| Revoke: save failed, content unknown | Revoked | The controller may be back until a save succeeds |
| Revoke: crash before the save completes | - | The controller may be back |

A controller whose token nobody received cannot be used. It takes one of 32 places until it expires, and the administration grant ID still revokes it. One grant never leaves two controllers. Repeating a revocation always saves everything again, even if the controller is already gone, and only a complete save is reported as saved.

These limits also apply:

- The file's checksum detects damage, not tampering. Whoever can write the file can also write a matching checksum.
- A start with another origin saves it with its first save, in the same way, so a crash leaves the old or the new one. `PairingStore::moved_with` tells that start which clients may look for another origin. It is a hint: no later start repeats it, even if this one fails after its first save.
- The store cannot tell that it was copied to another computer together with the key. Two players then have the same identity, and a revocation reaches only one of them. This is a mistake of the owner, which the store does not detect.
- The store cannot tell that an older copy was restored. Restoring one can bring back a revoked controller until its stored expiry, and for as long as it is used.
- Stop the player before restoring a copy. A running player does not read the file again, and its next save overwrites it.
- Do not replace the directory while the player runs. Saves then go to the old directory, not to the one that the path names now. The store can check whether a newly opened directory is still the one it holds, but the caller must ask.
- A damaged file, or one for another identity or version, is an error and is left unchanged. A separate, explicit reset discards all records and the stored wall-clock high-water mark. It is never automatic, and refuses a file that is not a private file of the player's own user.

## Bounds and dependencies

The engine has separate bounds of 64 pending grants, 64 unexpired recovery records, 256 consumed markers and 256 active controllers. Capacity failures never consume a grant, evict a usable receipt, or extend any deadline. Revoked recovery entries remain reserved until their original expiry but their key is erased immediately. Each paired controller has one ACL moved from its grant, not duplicated in a receipt: up to 64 target IDs, 64 source IDs, 16 graph IDs and 16 editable graph IDs of up to 64 bytes each. At peak 320 ACLs, that's at most 3.125 MiB of identifier bytes plus approximately 800 KiB of 64-bit string descriptors, excluding allocator overhead and the bounded record tables. Session shares are independently bounded by controller capacity. Digest lookup hashes the one incoming credential and scans at most 256 fixed-size bearer digests; no allocation per auth read. Recovery adds HMAC, two digests and bounded lookups. There is no per-frame work and no wire traffic in this module. These are design bounds, not physical Pi performance evidence.

The locked public libraries supply RFC 4648 base64url (`base64`), OS entropy (`getrandom`), RFC 2104 HMAC and SHA-256 (`hmac`, `sha2`), fixed-length comparisons (`subtle`) and best-effort zeroing (`zeroize`). Reviewed upstream crate terms:

| Locked dependency | Published terms |
| --- | --- |
| `base64`, `getrandom`, `hmac`, `sha2`, `zeroize`, `block-buffer`, `cfg-if`, `cpufeatures`, `crypto-common`, `digest`, `libc`, `typenum` | MIT or Apache-2.0 |
| `subtle` 2.6.1 | BSD-3-Clause |
| `generic-array` 0.14.7 | MIT only |
| `version_check` 0.9.5 (build-time only) | `MIT/Apache-2.0` in manifest; both license files supplied |
| `r-efi` 5.3.0 (UEFI only) | MIT or Apache-2.0 or LGPL-2.1-or-later, also recorded in its packaged README |
| `wasip2`, `wit-bindgen` (WASI only) | Apache-2.0 with LLVM exception or Apache-2.0 or MIT |

A lockfile entry is not proof of inclusion in a binary. Release automation must enumerate the actual target dependency closure and bundle the selected upstream license and copyright notices; under BSD-3-Clause include the conditions and disclaimer with both source and binary redistributions. If electing Apache-2.0, include its license and applicable upstream notices. For target-specific packages, verify inclusion and obtain corresponding upstream license text and notices before enabling a new target. This slice does not ship binaries or a third-party notice bundle. Pins are not a claim of an external security audit.

## Constrained ARM64 probe

The ARM lab ran `check --lib --ignored lan::tests::control_plane_cost_probe --repeat 3` on committed snapshot `8db086f2b43e626cc1136808d955c130001e03fa1912cb4dd4e8da2576718f09`. Native AArch64 LinuxKit `7.0.14-linuxkit`, Rust 1.100.0 release profile, worker affinity CPU `[3]`, 512 MiB soft/hard `RLIMIT_AS`. Each run alternated five pairs of 50,000 authorized resource reads and 10,000 exact pairing recoveries in sparse and saturated authorities (1 vs 256 controllers, 1 vs 64 receipts). Setup and expiry/teardown assertions were outside the timed loops. Three runs passed:

| Operation | Sparse | Saturated |
| --- | ---: | ---: |
| Authorize | 199.5 ns/op | 5,551.1 ns/op |
| Recover original pairing receipt | 1,473.8 ns/op | 3,164.6 ns/op |

Values are medians of run medians. Worker peak RSS ranged 10,972–11,064 KiB (includes brief pre-exec phase). This measures control-state saturation, not a before/after render regression. The probe uses a minimal ACL and no HTTP, TLS, contention, physical Pi or wire; RSS is a whole-process observation, not a measured allocation or retained-byte count for the authority.
