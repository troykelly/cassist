# Engine Rust dependency and notice evidence

This is an offline source evidence generator for the **current Rust library and foreground binary**. It is not linked-executable evidence, packaging, a publication workflow, or permission to distribute. All engine inventory entries retain their existing status under the [release policy](../../docs/releases.md).

Trusted automation runs from a clean checkout at the exact candidate commit with Python 3.11+ and the candidate build's Cargo/rustc on `PATH`. Use the already populated crates.io cache (`CARGO_HOME`, or the default `~/.cargo`). The command never fetches, accepts terms, executes crate build scripts, or accesses a provider. Generate on the actual build host; no host override is provided. Example:

```sh
python3 -B -m unittest -v release.rights.test_engine
python3 -B -m release.rights.engine --commit "$(git rev-parse HEAD)" \
  --target aarch64-unknown-linux-gnu --output /trusted-staging/engine-linux-arm64-rights
```

The current selectors are `cargo build --locked --offline --workspace --release --target <triple>` with default features and the first-party package `cassist-engine`. The workspace may also hold the packages of our own that `OWN` in [`engine.py`](engine.py) names, today `cassist-raw-ethernet` (Linux only): Apache-2.0, a library without a build script. The SBOM lists them under `own_packages` once the engine uses them; any other member is refused. Packages of this workspace that only tests, benches, examples or an unused member need are checked too and need a row, but appear in neither the SBOM nor the notices, because they do not ship. The fixture in `tools/phc-association-fixture` is a workspace of its own and is not checked here. The engine's production targets must be exactly one `lib` named `cassist_engine` at `engine/src/lib.rs` and one `bin` named `cassist-engine` at `engine/src/main.rs`, with matching crate types and no feature-gated targets. Cargo resolves normal/build dependencies at the package level, so both production targets use the same pinned package graph; no new dependency or license selection is required. Tests, benches and examples remain outside that release selector. The verifier refuses absent, duplicate or altered production targets, extra binaries, build scripts, alternative crate types, other workspace members, sources and configuration/compiler overrides. All four CI triples are accepted. Per-target linker overrides are tolerated only because no linker runs and no linked-byte claim is made. Use an isolated, trusted checkout, toolchain and cache, with no concurrent writers to those inputs. The verifier compares Cargo's extracted file bytes and membership to the locked archives; it is not a sandbox or a guarantee against concurrent mutation during a later build.

The [scaffold workflow](../../.github/workflows/scaffold.yml) checks source evidence before the corresponding release-mode builds: the Linux build job runs the two GNU targets and the macOS build job runs the two Darwin targets. These are build hosts, not four native target executions. One locked fetch per host seeds the four supported triples needed for same-host union validation, without fetching for unrelated target platforms. The verifier itself stays offline and checks the exact clean checkout commit (including a pull request's checked-out merge commit). Refusal fails the job; successful reports stay in private temporary runner storage. No uploads, manifest binding or publication. The root `bin/check` also runs the offline unit tests. A local four-target source run is not a substitute for the macOS build-host check.

## Evidence and release binding

- `rust-sbom.json` (schema 3, scope `rust-library-and-foreground-source-closure`) is the versioned Cassist JSON Rust **source** SBOM, not an SPDX or CycloneDX document. It records the exact production target identities, commit, target, actual host, tool versions, lock/policy digests, selectors, archive hashes and license evidence. The target-aware resolver-2 tree supplies actual build edges and features. The generator independently checks each edge against locked filtered metadata and `rustc --print cfg` for the relevant triple, using the host for build edges and descendants of host units. A normal dependency on a proc macro is selected for the parent's platform before the macro itself runs on the host. A build script on a dependency crate is additionally marked on the component. Test/dev edges and inactive platform branches are not inventoried. The policy must cover exactly the union of the four supported closures resolved on the current host; stale and missing rows fail, and archive contents are verified for the selected target's closure. A cross-target run does not substitute for a run on a different host, even if its resulting dependency names happen to match. A future host-specific package membership difference will need an explicit host-aware policy rather than suppressing this check.
- `third-party-notices.txt` includes the project's Apache-2.0 text and byte-for-byte upstream notice contents, including alternative licenses and build-only dependency texts. Selections bind exact crate name/version, lock checksum, declaration, and one text path per selected obligation. Selecting MIT among upstream alternatives does not remove the other packaged texts. The version-check exception records the legacy Cargo `MIT/Apache-2.0` equivalent, not a waiver. Two specific compound declarations are supported as described below; all other compound declarations, unknown licences, non-crates.io sources, absent notice bytes, and unrecognised Cargo `links` packages fail closed. Review upgraded archives (including third-party source/header notices) before recording a new pin; never copy the old selection blindly.
- `SHA256SUMS` covers the exact bytes of evidence outputs. The complete output directory appears only after validation. An identical retry is safe; differing bytes are never intentionally replaced. Use distinct private staging directories and a single writer per destination.

Final binary/archive names and link evidence, toolchain/runtime/OS libraries, native code embedded or generated by build scripts, container layers and base images, packaging/signature/provenance, and artifact-specific distribution obligations require separate review and evidence. Neither cross-target resolution nor these notices establish executable links, physical smoke tests, or permission to publish. There are no engine hot-path changes or dependencies; generation adds only local Cargo resolution, checksum reads, and the staged reports.

## Same-job post-link observations

The existing four release builds each run once through `python3 -B -m release.rights.link --target <triple>`. The command retains the locked/offline/workspace/release/default-feature selector; no second evidence link or new runner. A fresh temporary Cargo target directory for each invocation prevents choosing a stale test/build cache or an unrelated archive. It uses the same populated Cargo registry cache but does not share compiled host tools with prior tests or the other target. The directory is removed immediately after inspection; this trades some repeat host-tool compilation for unambiguous same-invocation evidence without retaining another copy of all target outputs.

The private Cargo JSON receipt must identify the exact engine foreground executable and pinned registry `ring@0.17.14` build-script output, both in the current target's release directory, with the expected static library/search declarations. Inspection uses only the production ring core archive (not the adjacent test archive), without extracting files. It rejects malformed archive framing, unsafe or duplicate member names, thin archives, missing symbols and mismatched ELF/Mach-O object headers. It checks a thin 64-bit executable's machine and declared dynamic library entries and counts defined ring-prefixed symbols using the host's native `nm` tool. A stripped result or unavailable symbol tool fails rather than reporting an invented zero. Only checkout identity, fixed evidence labels, SHA-256 digests (including ordered per-object content digests), coarse counts and the fixed runtime result/timing described below enter the job log. Raw Cargo receipts/diagnostics, tool output, paths, names, binaries and archives are not printed or uploaded. Refusal identifies the failed stage without echoing private inputs. The default runs no engine; Linux ARM64 cross-link and both Darwin links remain inspection-only.

The Linux ARM64 cross-link also exercises `private-linux-arm64-ustar-v1`
inside the existing private Linux build directory. Hosted GitHub Actions must
have the exact event SHA checked out. The one Cargo-selected, observed
ELF is held open; the writer and independent readback each check its bytes
against the same job's post-link SHA-256. The uncompressed ustar contains only
one regular `cassist-engine` member (0755, uid/gid zero, empty owner names,
mtime zero, zero padding, exactly two end blocks). Readback verifies the raw
layout, header checksum, embedded executable digest and exact EOF without
extracting or executing anything. This is deterministic for identical input
bytes, not a claim that builds are bit-for-bit reproducible. Added scratch is
at most 64 MiB plus 2 KiB, with transfers in at most 1 MiB chunks and no extra
link. The Linux job requires anonymous unlinkable `O_TMPFILE` and trusted
procfs to reopen read-only; failures do not fall back to creating a named file.
There is no destination, persistent checkpoint or recovery of prior bytes:
an interrupt closes the descriptors (or the kernel closes them on process
death). Only after cleanup do the private format label, archive digest and
length appear alongside the existing commit, target and linked observation.
The bytes are never retained or exported. This is not a release archive,
release reservation, SBOM/provenance attestation, native runtime proof or
redistribution approval. Rights remain blocked, including the ring and JPEG
obligations below; inventory and delivery status do not change.

The dedicated mandatory Linux x64 step additionally supplies `--native-activation --commit "$GITHUB_SHA"`. After the ordinary release link and inspection, it compiles only the existing `lan_service` integration harness in the same private target directory, with locked offline dependencies, and requires Cargo to report the original engine as fresh. The checker selects the harness from the pinned Cargo 1.100 package/unit layout (`release/build/cassist-engine/<unit>/out/lan_service-<unit>`). The test asserts that Cargo's embedded child path names the original engine at the root of that release profile and emits a fixed witness after success. Both executable identities (including link count and timestamps) and bytes are checked before and after running one exact synthetic loopback activation test in a bounded, scrubbed subprocess. The same test covers both the private boot consumer and the production Linux `--supervise` entry, against that exact release executable. It checks pinned TLS across restarts and reaps the known orphan after the supervisor-death case. A metadata change or a replacement, even with identical bytes, refuses; there is no retry or alternate executable. Exit, the witness, explicit one-test success, and process cleanup are required before the receipt is printed. The harness and dev dependencies are not part of the production rights record; there is only one ordinary release build. The incremental cost is the harness compilation and a short loopback run; the receipt reports elapsed runtime, not compile cost. This is not a release smoke test, a system-manager test, an ARM64/target-host qualification, rights clearance, or proof of ring correctness.

The fixture owns and reaps its engine children without detaching them. On failure the checker can kill its private process group while it still owns the unreaped leader, then verify retirement with a separate short deadline. It never signals a released group or treats group emptiness as proof about independently detached processes. If cleanup is inconclusive, the step fails and leaves private scratch for disposable-runner cleanup rather than deleting files an unconfirmed process might still access. Nothing is uploaded.

When the same Linux x64 step requests `--native-ha-client`, the same exact
harness also launches the inspected executable with `--supervise-read-custody`.
The synthetic owner supplies an in-memory key, waits for readiness, expressly
requests one empty-scope Read grant and checks its whole envelope against the
independently pinned loopback identity. Only the unchanged envelope crosses
the existing private EOF pipe to the isolated Python client, which pairs and
reads capabilities. Exact positive terminal revoke, child reap, clean outer
exit/EOF and listener release precede the fixed custody witness. The bounded
collector rejects the older fixture-bootstrap witness, missing, duplicate or
out-of-order records, and any custody witness in activation-only mode. No new
job, harness build, wheel, artifact or production authority is added. The
`runtime_ha_client_profile` value `linux-read-custody-v1` names this particular
synthetic success path; timing still measures the Python leg, not supervisor
startup/retirement. It is not proof of the custody failure matrix, real HA
Core setup, secure durable storage, owner enrollment or installed service.

A refusal while preparing the client's pinned wheels adds fixed detail after the
stage name:

- A command failure names its step (`download <package>`, `create environment`,
  `install wheels` or `check wheels`) and one of `exit status N`, `signal N`,
  `could not start`, `timed out` (the step's own limit) or
  `total time limit reached` (the shared 90-second limit, including when it
  expires before the step starts).
- A rejected wheel names its `download <package>` step and `size mismatch`
  (including when curl stops at the pinned size), `checksum mismatch` or
  `file unreadable`.
- `unsupported interpreter` names no step, because no command has run.
- Any other local file error, such as failing to create a private directory or
  write the requirements file, reports the stage name alone.

These never include command output, paths, URLs or exception text, and nothing
is retried. If removing private scratch also fails, the original cause is still
the one reported. If only that removal fails, the refusal is
`private build cleanup` and no evidence is printed.

The additional `--native-player-client` opt-in requires both native flags. In the
same private target directory it compiles the `local_player` integration harness,
with the same receipt checks, and again requires Cargo to report the original engine
as fresh. It then runs one exact test, which Cargo ignores everywhere else. That test
starts the inspected engine as `player serve` on loopback, with stand-ins for the
decoder and the sound output. It gives two codes from `player pair` to
`tools/ha-client/player_link_driver.py` over a pipe. The driver uses Home Assistant's
own client modules in the Python environment prepared above. It pairs, browses folders
of many pages without a pause, controls the player, watches it for more than a minute
of silence, and notices a restart and a removal. The test requires every step in order,
and the checker requires its fixed line. So this run cannot be skipped unnoticed. If the
client stops early, the refusal adds only its last step, the type of its error, and file
names with line numbers, never a message, code, token or title.
`no report from the client` does not mean that the client failed: the test or the player
can have failed first, for example while restarting the player.
`runtime_player_client_waited` counts how often the engine asked the client to come
again later, which is allowed. The run takes about a minute and a half, with a limit of
200 seconds. This proves neither Home Assistant itself, a real device, a real decoder
nor sound.

The additional `--native-eligible-exec` opt-in requires both native flags and
the same exact Linux x64 checkout. It reuses the linked executable, collector,
and prepared Python environment (cryptography only for a fresh in-memory TLS
key and public certificate). In an isolated **synthetic** recovery store it
stages the exact held Cargo bytes through real native stage/observe, selects
that completed fixture slot, and explicitly authorizes the exact baseline
scope before borrowing the read-only close-on-exec descriptor. External
provenance and the other coordinator participants are simulated. The original
Cargo executable remains untouched. Private scratch temporarily contains the
input copy and one newly staged inode; the input is unlinked after exact stage
readback. Both are limited to the native slot's existing binary size budget;
no fixture asset or scratch is exported. A single-threaded trusted helper calls
only `execveat(AT_EMPTY_PATH)` on the selected descriptor, with no fallback,
then verifies the real legacy supervisor and its child share the selected
inode and proves pinned loopback TLS without issuing any grant. The key crosses
only the private legacy socket to the executable, not disk, argv, environment,
or output; the trusted fork child temporarily inherits the fixture's memory
before exec. The witness is for the known inspected binary, not confinement of
arbitrary executable code or tracking of independently detached processes.
Separate fresh scopes cover orderly termination and adopted-child cleanup
after an intentional stop and supervisor loss. A dedicated strict receipt
(`runtime_eligible_exec_profile=linux-eligible-execveat-v1`) requires exact
image/checkout continuity, bounded operation, and empty group; it does not
replace the activation or HA receipts. No additional build, dependency,
cross-target execution, runner privilege, release rights, installed manager,
or authorization for real launch, distribution, or publication is implied.

The Mach-O executable must also declare macOS as its platform. If present, the GNU build ID or Mach-O UUID is parsed and hashed for comparison; `null` means absent, not verified or unavailable. The executable SHA-256 remains the byte identity. An archive object digest covers the stored member payload (including any in-member padding); the archive symbol index is not interpreted.

These observations establish neither a link map nor complete object-to-linked-byte provenance. Archive membership and defined symbol counts do not identify precisely which archive objects, code, compiler-generated bytes, or system libraries the executable contains. Dependency counts are declarations only, not a runtime closure or system licence audit. `release_rights` remains `blocked`; no manifest binding, binary packaging or redistribution clearance follows from a successful observation.

## URL closure: Unicode data and native TLS

- The source closure after #68 includes Unicode-3.0 ICU crates and their generated normalization and property data. The report hashes the exact packaged data files and selected notice bytes. For host-build `unicode-ident`, the selection is **MIT AND Unicode-3.0** from `(MIT OR Apache-2.0) AND Unicode-3.0`; both texts remain mandatory. Generated tables are hashed even for a build-only component. This records packaged inputs, not proof of which tables or bytes a standalone executable embeds. Preserve the applicable copyright and permission notices with covered data/software or associated documentation; no acceptance of terms is performed by this tool.
- The sole supported Cargo `links` entry for inventory purposes is `ring@0.17.14`, pinned to its audited checksum and exact `ring_core_0_17_14_` value. Both **Apache-2.0 AND ISC** must be preserved. Notices also include the BoringSSL/ISC selection sources, nested once_cell and Fiat Crypto license texts; source packages contain further per-file attributions. The report hashes candidate native inputs including C, headers, target-specific pregenerated assembly/objects, and vendored inputs. Presence in a crate does not make a Windows object, test, or other inactive file a shipped dependency. The registry package refers to a Fiat Crypto `AUTHORS` file it does not include, and the crate's VCS info marks its source dirty; do not substitute an unverified upstream tag/branch for the packaged bytes or invent attribution.
- For the pinned ring archive only, every regular file under `third_party/fiat/` (the license, seven headers and two assembly files) matches its Git blob in the exact [ring revision recorded in the archive](https://github.com/briansmith/ring/tree/2723abbca9e83347d82b056d5b239c6604f786df/third_party/fiat). The four Git-tree files absent from the archive are `.gitattributes`, `AUTHORS`, `METADATA` and `README.md`. The verifier checks the archive pin, exact dirty VCS record and complete Fiat file allowlist with SHA-256 digests. It reports the exact [AUTHORS source](https://github.com/briansmith/ring/blob/2723abbca9e83347d82b056d5b239c6604f786df/third_party/fiat/AUTHORS) Git blob and SHA-256 digest only; the text itself is [committed](upstream/ring-0.17.14/AUTHORS), checked against that digest, and part of the notices. This byte match applies to that subtree, **not** to the entire dirty crate or to final linked bytes. Do not reuse the reference for another pin without fresh upstream and archive checks.
- The ring native status remains **unverified** and overall release rights remain **blocked**. Before binary redistribution, verify the per-file attributions in the intended distribution (the notices list the copyright lines of every package's sources); record the active target-specific native sources, compiler/assembler/archiver and sysroot, generated and static archive members and hashes, final links and system/runtime evidence. Verify actual intended hosts and signed package contents. No source reference or checksum grants native rights or attests which objects were linked.

## JPEG source evidence only

The exact `zune-jpeg@0.5.17` and `zune-core@0.5.5` archive pins select the
packaged MIT text and preserve all three packaged alternatives. No vendored
dependency source, binary, release package or distribution permission is
provided. The JPEG SBOM entry and notice report explicitly block redistribution:
the pinned [decoder source](https://github.com/etemesi254/zune-image/tree/eea06300e1f50ad31f7ca8e3ee99a936d2e6d18c/crates/zune-jpeg/src)
credits stb-derived code in `bitstream.rs`, `mcu.rs`, and `worker.rs`, but no
separate stb terms are packaged. The [stb repository](https://github.com/nothings/stb/blob/master/LICENSE)
currently offers MIT (Sean Barrett) and a public-domain alternative; that does
not establish the exact revision, applicable terms or attribution for the
code in this archive. Preserve in-source credits, resolve exact provenance
with upstream, and independently verify obligations and notices before source
or binary redistribution. Source checksum evidence does not waive this gate.

## LAN closure: exact upstream texts and the memchr selection

The `asn1-rs-impl@0.2.0` registry package is a host proc macro. Its manifest declares legacy `MIT/Apache-2.0` but its archive omits both license files. The locked archive identifies upstream [revision `a20e5f7`, path `impl`](https://github.com/rusticata/asn1-rs/tree/a20e5f7319c896737ad0f2557037817b91ad854f/impl). We verified the exact upstream Git tree and raw blobs: its complete `impl` file set (`Cargo.toml`, `src/lib.rs`, `tests/test_oid.rs`) matched the registry archive's original manifest and source/test bytes. This revision's repository root contains `LICENSE-MIT` and `LICENSE-APACHE`, with no `impl`-specific replacement. Both exact upstream texts are tracked under `upstream/asn1-rs-impl-0.2.0`; the SBOM distinguishes these texts from registry archive notices and records their revision and SHA-256 digests. The generator checks the archive checksum, VCS metadata, source correspondence, and both verbatim license files offline from the candidate commit. It selects MIT. This is not a waiver or general fallback for missing notices.

For `memchr@2.8.4`, `jiff@1.1.1` and `jiff-core@1.1.1`, only the exact pinned `Unlicense OR MIT` declaration with `LICENSE-MIT` selected is recognised; `COPYING` and `UNLICENSE` are still retained. Unlicense is not a generally supported selection. The other legacy slash declarations for `minimal-lexical` and `rusticata-macros` include both texts in their archives. These are source obligations, not release approval.

## Linux helper limits: seccompiler

Only Linux activates `seccompiler@0.5.0` (default features, without `json`), pinned to the
registry archive with SHA-256 `a4ae55de56877481d112a559bbc12667635fdaf5e005712fd4e2b2fa50ffc884`.
Its declaration is `Apache-2.0 OR BSD-3-Clause`; **Apache-2.0** is selected, and both packaged
texts, `LICENSE-APACHE` and `LICENSE-BSD-3-Clause`, are retained. Its only active dependency is
`libc`, which is already in the closure. The player uses it to limit which system calls a
helper program can make: installing such a filter needs unsafe code, which the engine does
not contain. The project's lead agent made this engineering selection on 22 December 2026,
and an independent review agent checked the record against the archive. It is not a legal or
redistribution approval; release rights remain **blocked** as described above.

## Linux PHC source closure

Only Linux activates `nix@0.32.0` (`time`, defaults off), its host build
dependency `cfg_aliases@0.2.2` and `libc`'s `extra_traits` feature for this
edge. Both added archives select their own MIT `LICENSE`. Preserve the original
`cfg_aliases` `NOTICES.md`: its macro adapts `tectonic_cfg_support`. Its MIT
excerpt omits the upstream copyright line. The pinned [source excerpt](upstream/tectonic-cfg-support/COPYRIGHT)
is exactly [lines 1–2](https://github.com/tectonic-typesetting/tectonic/blob/f2439b936470ad27bdf92882064bc4702ee01899/cfg_support/src/lib.rs#L1-L2);
the [MIT text](upstream/tectonic-cfg-support/LICENSE) is the unmodified
[root license at that revision](https://github.com/tectonic-typesetting/tectonic/blob/f2439b936470ad27bdf92882064bc4702ee01899/LICENSE).
Both supplement the archive notices in the output and are separately hashed
under `upstream_notices` in the source SBOM. No source-equivalence, generic
exception, runtime device access or redistribution approval follows.

## Artwork closure: narrowly pinned MIT selections

The [engine artwork increment](../../engine/artwork.md) adds nine active registry packages to the LAN source closure. Only the exact pinned `adler2@2.0.1` declaration `0BSD OR MIT OR Apache-2.0`, and `miniz_oxide@0.8.9` and `miniz_oxide@0.9.1` declarations `MIT OR Zlib OR Apache-2.0`, receive the explicit MIT-only selection rule. All packaged alternative notices remain mandatory. Neither 0BSD nor Zlib becomes a generally selectable licence. The lock-only `zlib-rs` is inactive for these default-feature builds. The policy covers the exact 115-crate source union on the development host; final binary evidence and provider artwork rights remain separate.

## WebRTC and Opus closure

`str0m` (WebRTC), `ropus` (Opus) and what they need bring 29 packages. `zerocopy-derive` is only
locked and has no row. On 23 December 2026, an independent review agent read the licence files of
all 29, searched their sources for notes of others, and compared single parts with their origin.
It did not read the packages completely. That is an engineering review, not legal advice, and not
a release approval.

**Texts that the packages do not carry.** `ADDED_TEXTS` in [`engine.py`](engine.py) adds them to
the notices, each bound to the exact archive, its source revision and the SHA-256 of the text:

| Package | Added | Why |
| --- | --- | --- |
| `is`, `str0m-proto` | MIT text of their [repository](https://github.com/algesten/str0m) | They have no licence file |
| `ropus` | Three file headers of [Opus](https://github.com/xiph/opus/tree/788cc89ce4f2c42025d8c70ec1b4457dc89cd50f): Google Inc., Koen Vos, Arm Limited | It is a port of Opus. Neither its `LICENSE` nor that of Opus names them |
| `str0m` | `LICENSE` and `PATENTS` of [Google's WebRTC](https://webrtc.googlesource.com/src/+/bd3d2d31501d3acabd9bd54a7bb1f615f6e1345b), and the MIT texts of webrtc-rs and Pion | `src/bwe` is a port from WebRTC, and `src/packet` has code of webrtc-rs, a rewrite of Pion |
| `sctp-proto` | The MIT text of Pion | It comes from webrtc-rs |
| `rsa` | The BSD text of [Go](https://github.com/golang/go) | Parts are a port of Go's `crypto/rsa`. The package does not say so |
| `crypto-primes` | The MIT text of [uutils](https://github.com/uutils/coreutils), the licence of libm and Sun's lines from its `log2.rs` | `gcd.rs` comes from uutils, `libm.rs` from libm |
| `crypto-bigint` | The BSD text of [jedi-pairing](https://github.com/ucbrise/jedi-pairing) | Its squaring is a translation from there. The author allowed MIT and Apache-2.0; the text removes any doubt |
| `der` | The MIT text of [humantime](https://github.com/tailhook/humantime) | `datetime.rs` comes from there |
| `jiff` | The licence of libm and the MIT text of [temporal-polyfill](https://github.com/fullcalendar/temporal-polyfill) | `util/libm.rs` comes from libm; rounding in `span.rs` follows temporal-polyfill |
| `jiff-core` | The MIT text and the holders' lines of [Neri and Schneider](https://github.com/cassioneri/eaf/tree/684d3cc32d14eee371d0abe4f683d6d6a49ed5c1) | Two functions in `civil/date.rs` are theirs. The package names the file, but not its terms |

**Selections.** `bytemuck`, `safe_arch` and `zerocopy` offer Zlib or BSD-2-Clause too; exact pins
select MIT. `wide` offers three licences, but has only the text of Zlib, so Zlib is selected there
and nowhere else.

**Opus and patents.** The three patent licences that `ropus` names hold for an implementation that
conforms to the specification. So the official test vectors have to pass in our build. DRED is
newer than the specification: keep it off. `ropus` carries no neural weights into our build.

**Making an RSA key.** `rsa` 0.10.0 and 13 more packages, all of RustCrypto or close to it, are only
there to make one key for Google Cast. `ring` is to sign with it, but cannot make one: do not sign or
decrypt with `rsa`. All offer MIT or Apache-2.0 and carry both texts. MIT is selected. Older versions
of `rsa` have a known timing fault
([RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html)): never go below 0.10.0.
`base16ct` and `serdect` are in the lock file too, but no target builds them, so they have no row.

## Certificates by ACME: DNS answers

Only Linux builds `domain@0.13.1` (without features), which reads the answers of DNS servers. It brings
`octseq@0.6.1`, `jiff@1.1.1` and `jiff-core@1.1.1`. `domain` and `octseq`
have BSD-3-Clause and carry its text. `jiff` and `jiff-core` offer the Unlicense or MIT; exact pins
select MIT.
