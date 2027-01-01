# Release identity primitives

This Python 3.10+ library (`release.engine_build` needs 3.11) implements the identity part of the [release policy](../docs/releases.md). It does not create tags, approve or publish releases, sign artifacts, or access any provider. It builds two kinds of artifact: the [Home Assistant package](#build-the-home-assistant-package) and the [engine archives](#build-the-engine-archives). There are no third-party runtime dependencies.

## Parse and map

Pass canonical CalVer text without a `v` prefix to `release.versions.Version.parse`. The calendar fields describe a Gregorian UTC day (year `0001`–`9999`); the parser checks the date, not the current time. Counters are canonical positive ASCII integers with no padding, bounded to unsigned 64-bit values so every accepted candidate can be mapped into Cargo's SemVer core. Compare `Version` objects numerically: a preview precedes its candidate's stable and preview 2 precedes preview 10. The releasing caller must determine and verify the UTC day for new authorized identities, not rename a retry to today's date.

Use `release.versions.platform_versions(version)` for the reversible text mappings:

| Field | Example preview | Example stable | Ordering |
| --- | --- | --- | --- |
| Canonical / OCI tag / Android `versionName` | `2026.01.09.2-preview.10` | `2026.01.09.2` | Parse as CalVer; tags and display strings do not define precedence. |
| `semver` (e.g. Cargo, and `version` in the Home Assistant integration's `manifest.json`) | `2026.109.2-preview.10` | `2026.109.2` | Core is `year.(100*month+day).candidate`. The numeric preview identifier sorts by number, before stable; dividing the minor by 100 recovers the month and day. |
| `pep440` (for consumers requiring PEP 440) | `2026.1.9.2rc10` | `2026.1.9.2` | Four numeric release fields plus an RC number for previews. Restore date padding to recover the canonical form. |

The canonical string is at most 60 ASCII characters and fits the [OCI tag syntax and 128-character limit](https://specs.opencontainers.org/distribution-spec/). Use the mapped strings with a [SemVer](https://semver.org/) or [PEP 440](https://peps.python.org/pep-0440/) parser as appropriate, never lexicographic sort. These are metadata representations, not evidence that any target accepts or serves an artifact: a future target must test its actual version parser and upgrade/distribution path.

## Build the Home Assistant package

`python3 -I -S -B release/ha_integration.py --version <CalVer> --commit <full commit> --output <existing folder>` writes `cassist-home-assistant.zip`. It publishes nothing. The [release build](../.github/workflows/release-build.yml) calls it.

- **Contents:** the integration's runtime files directly at the top of the ZIP, without a folder, plus the Apache-2.0 text as `LICENSE`. Tests and developer notes stay out. A file of a new kind is refused until someone decides in `ha_integration.py` whether it ships.
- **Source:** the files come from the commit, not from the working copy. Only `manifest.json` changes: it keeps `0.0.0` in the repository and gets the release's `semver` form in the ZIP. So Home Assistant shows release `2026.01.09.2` as `2026.109.2`. It refuses the canonical form of a preview, and, from the tenth candidate of a day on, does not order that candidate's previews and release in the `pep440` form.
- **Repeatable:** the same commit and version give the same bytes. An existing file is never replaced, and a failed write leaves no file, unless the process is killed; then delete the file before you try again.
- **HACS:** the root [`hacs.json`](../hacs.json) makes HACS install this file from a release and nothing else. Without it, HACS would install the unreleased `main` branch, with its tests, as version 0.0.0. Until a release exists, HACS refuses to install.

## Build the engine archives

The [release build](../.github/workflows/release-build.yml) makes `cassist-engine-<CalVer>-linux-arm64.tar` and `-linux-amd64.tar`, each on its own type of processor. It publishes nothing. Pull requests run it with a made-up version and keep no files. It passes on the SHA-256 of each file, taken right after packing, and fails if one is missing.

1. **Build:** `release.engine_build` builds the engine in a pinned Debian 12 image with Rust, offline after one fetch. It refuses an engine that needs a C library newer than 2.36. The engine learns the time of its commit (`CASSIST_BUILT`), never that of the build, so this value does not make two builds of the same commit differ.
2. **Pack:** `release.engine_archive` writes the archive, reads it back with separate code, and never replaces a file. The same input gives the same bytes. Two builds of the engine were compared once, on 24 December 2026, for arm64: the same commit in the same image gave the same bytes. No check repeats that, and x86-64 was not compared. The [installer](../tools/private-install/private_install.py) goes in unchanged as `install`. The [offline API playground](../api/v1/README.md) goes in as `cassist-playground.html`, rendered from the checkout; `check` renders it again and refuses an archive with another page. `network_control` in `release.json` is `true` only if the engine, started for this, answers `player capabilities` with schema 2 and says yes to everything.
3. **Try:** `release.engine_trial` runs the packed engine on a clean Debian 12 without a sound card. The engine must say the same about network control there as `release.json`. `./install check` must accept the unpacked folder, and refuse it with one changed byte in the engine. Then the trial lists a library and plays a FLAC file to the end with Debian's own `ffmpeg`, in two runs. Each run hears a fresh player first, which must say volume 50 and give every sample at an eighth, and then one at volume 100, which must give every sample unchanged:

| Run | Network control | Output | What it shows |
| --- | --- | --- | --- |
| A | Off | The real `aplay`. ALSA writes to a file, as a card with one fixed format would get it | The real `aplay` passes the sound on unchanged |
| B | On | The stand-in of the engine's tests, because `aplay` may write to no file now | The player gives an output with the real limits the right sound and format |

In both, the whole track must arrive in one piece, every sample as expected for the volume. Only silence may come before or after it, of any length; the output says how much. At volume 100, both are repeated with a wrong rate, channel count and byte order, and each must be noticed. With network control, `ffmpeg` must run with one more system-call filter than without, and the stand-in must find itself limited. The stand-in shows that the limits refuse it a socket, not that they refuse everything they should. What the filters forbid is tested in [`engine/tests/confined_helper.rs`](../engine/tests/confined_helper.rs), which `bin/check` runs, and [`confined-ffmpeg.yml`](../.github/workflows/confined-ffmpeg.yml) on both processors. A request without a pairing must be refused.

**What the trial does not show:** the real `aplay` with its limits. Without a card, ALSA has only its null sink, which opens `/dev/null` for writing alone. The limits refuse that, and a real card does not need it. [`real-player.yml`](../.github/workflows/real-player.yml) tests this with a virtual card, and a release needs it. Real cards, timing, other formats, pairing and other systems are not tried here either.

**Licences:** `THIRD-PARTY-NOTICES.txt` has the notices of every package that the build uses, except two (see below), of ring's Fiat code with its `AUTHORS`, and of Rust's standard library. It also has the copyright lines that stand only in source files. The build stops if the toolchain's own notices are not the reviewed ones.

The engine also holds small start-up files of GCC and of the GNU C library, whose terms allow that. For the function `_start` on arm64, glibc does so only since version 2.37. So the arm64 build takes `Scrt1.o` from Debian's glibc 2.41, pinned by hash, and everything else from the Debian 12 image. The build stops if the map shows another `Scrt1.o`, or if the program has that file's constant `_IO_stdin_used`, which has no such permission.

The released `rust-sbom.json` lists the build's packages and does not have the word `blocked`. **That is not a clearance.** The [source check](rights/README.md) still says `blocked`, and no build changes that. A reviewer checks the final commit, and the owner decides about publishing.

`zune-core` and `zune-jpeg` are left out of the notices, because the origin of parts of `zune-jpeg` (stb, libjpeg-turbo) is not settled. The build stops if the linker's map shows any code of theirs, if the map is not complete, or if the program contains their name. Neither can rule out code that the compiler copied into a function of another package. An arm64 build with line tables was searched for that once, on 23 December 2026, and named no source file of theirs. No build repeats that search.

## Bind an Android code to an immutable manifest

Trusted automation uses one `release.android.AndroidLedger(state_path)` for **both** tracks. Provision it once with `initialize()` on the authoritative durable local volume. If adopting an already-distributed app with no cassist ledger, initialize with `previous_code=` set to the verified maximum already assigned across all tracks. This is a code floor, not an import of earlier CalVers. Repeating initialization with the same baseline is non-destructive; ordinary allocation opens an existing ledger only. Never reset or reinitialize an authority to recover lost history.

1. Parse the authorized version and call `ledger.proposed_code(version)`. The result is advisory, not a lock or a reservation. Include it alongside the deterministic mappings in the exact immutable manifest bytes; also use it in any artifact whose digest depends on the code.
2. Once the manifest is complete, call `ledger.reserve(version, expected_code=code, commit=full_git_oid, manifest_sha256=digest)` with the lowercase SHA-256 hex digest of those bytes. Use the returned `version_name` and `version_code` only after it returns successfully. The caller supplies and verifies the manifest, digest, commit and authorization; the ledger binds values, not artifacts or provider state.
3. On an ambiguous write or duplicate request, repeat `reserve` with the original version, code, commit and digest. The exact tuple returns the original mapping, including after newer reservations and at code exhaustion. Mismatched tuples fail closed. If a concurrent reservation changed the proposed code **before** this identity was bound, discard the unbound manifest and any code-dependent builds and reconcile under the release coordinator; never rewrite a bound manifest. Delivery must still validate remote state and reject stale rollout events; this API can return historical bindings for audit/retry and does not authorize rolling them out.

For example, these are synthetic **identity fields only**, not complete or publishable release manifests. The proposed codes are 1 for the preview and 2 for stable on a newly initialized ledger; the stable and preview are separate identities even with the same reviewed commit.

```json
[
  {
    "version": "2026.01.09.1-preview.1",
    "channel": "preview",
    "commit": "1111111111111111111111111111111111111111",
    "platforms": {
      "oci_tag": "2026.01.09.1-preview.1",
      "semver": "2026.109.1-preview.1",
      "pep440": "2026.1.9.1rc1",
      "android_version_name": "2026.01.09.1-preview.1",
      "android_version_code": 1
    }
  },
  {
    "version": "2026.01.09.1",
    "channel": "stable",
    "commit": "1111111111111111111111111111111111111111",
    "platforms": {
      "oci_tag": "2026.01.09.1",
      "semver": "2026.109.1",
      "pep440": "2026.1.9.1",
      "android_version_name": "2026.01.09.1",
      "android_version_code": 2
    }
  }
]
```

New reservations increase in CalVer order across both tracks. A new day starts at candidate 1; on the same day the next candidate number is contiguous. Preview numbers are contiguous within a candidate starting at 1. Stable can follow its preview or be the first reservation of a candidate. Once stable is reserved, no new preview of that candidate can be reserved (so there can be none added after stable publication); any new reservation also makes lower unreserved identities stale. An invalid or failed transaction consumes no code. Fresh allocation starts at 1 by default and cannot exceed the [Google Play maximum of 2,100,000,000](https://developer.android.com/studio/publish/versioning).

SQLite acquires a writer lock before checking identity/order and commits the record with full sync before returning. Multiple processes may use the **same** database on a filesystem that provides SQLite's local locking and durability guarantees. Store the database and journal on the same durable volume, back up consistently (e.g. SQLite backup API), and protect it from deletion or mutation. The release coordinator must fail closed if it cannot prove this is current authoritative state; a fresh runner-local copy, stale restore, or copying only a database file mid-write is not supported. Cross-host coordination, provider reconciliation, and publication are outside this slice and must be added before enabling delivery.

## Verification and cost

From the repository root, run `python3 -B -m unittest discover -s release -v`. No SDK, private settings, or network access are used. The tests cover boundary dates, numeric precedence, mapping vectors, monotonic allocation, conflicts, concurrent writers, reopening and rollback.

Mapping is bounded formatting with constant memory. The canonical lookup uses a unique index; selecting the allocation high-water mark reads the end of the code primary-key index. Each newly bound identity retains one row and index entry, with no in-memory history or network calls. A successful new reservation costs one durable write transaction; retry and proposal do not write a reservation. Release frequency is low and correctness takes precedence over batching commits or relaxing sync. It is not an engine, device, or provider hot path; no media, battery or network throughput benchmarks apply.
