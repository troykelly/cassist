# Development and verification

Open the repository root with Dev Containers. Use only a trusted checkout:
the baseline mounts the Docker socket. Never pass private provider settings to
build contexts, labs or CI. Use `bin/check` from the root (Git, Python 3.13+,
Bash, Docker Compose v2.30+ with `--no-env-resolution`, Node 26, OpenSSL, uv and Rust
with rustfmt and Clippy). CI pins Node 26.15.0, Python 3.13.5, Rust 1.100.0 and
the uv install from the [tool versions](../.devcontainer/tool-versions.sh). Component
instructions follow the [scoped AGENTS.md convention](https://developers.openai.com/codex/guides/agents-md);
keep them short, executable and current.

Allow concurrent Rust builds, Home Assistant and development services on both
hosts. Inherit the host CPU allocation; cap memory at 32 GiB, shared memory
at 2 GiB and tasks at 20,000. These are ceilings, not reservations or measured
peak requirements. Set `CASSIST_DEV_CPUS` and
`CASSIST_DEV_MEMORY` in the host shell before launch if needed. Docker Desktop
VM limits still apply. Sibling Docker jobs have separate limits; include the
Supervisor lab and Android helper when assessing total host load. On headless
x86-64 use the native toolchain, not emulation. Check KVM availability before
choosing an emulator. Use a dedicated device runner if unavailable.

Use a project-only 1Password service account for development. Never share
the developer account with CI. The `cassist-ci` GitHub environment is restricted
to `main`; only trusted jobs that actually need credentials may select it.
The validation workflow needs none. Never inject credentials into PR builds.

## Required change checks

`bin/check` preserves the scaffold checks and runs the CalVer and Android
version reservation tests, release authority, recovery and inventory tests, synthetic
sync-lab tests, ARM lab Python unit tests, the offline Emby matrix checker and
its tests, OpenAPI/generated-client contract tests, Android routing policy and
cloud cost tests, and remote control, remote browse, WSS relay, artwork index and telemetry
Node tests. The Node tests use built-ins only and require a passing test in each
suite. The artwork index executes actual SQLite statements through `node:sqlite`
in memory; it needs no database service and does not qualify hosted storage.
ARM lab benchmarks and hardware checks are not part of CI.

Android routing runs without the Android SDK, Gradle or a device. Use a JDK
that supports `javac --release 17`, including the devcontainer JDK 21. Linux CI
selects the [GitHub Ubuntu 24.04 image's preinstalled JDK 17](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md#java)
with `JAVA_HOME_17_X64`. It verifies the compiler and runtime major versions
and logs the actual versions; patch updates follow the runner image. This adds
no JDK download, Android SDK setup, license acceptance or Maven/Gradle settings.

Engine formatting, Clippy (warnings denied), debug tests and release tests use
the workspace. Cargo lint, test and build commands use the committed lockfile
offline. The workspace runs all discovered unit, integration and doc tests,
including the integrated session and fanout suites. Separately, the root check
requires six named regression tests to be present and not ignored: timeline
intersection, graph visibility, file-source PCM seek, PCM reuse and LAN
restart/revocation, and TLS pairing/revocation. Those checks do not select or limit the suites Cargo
runs. Run
`cargo fetch --locked` before the root check on a cold development machine; CI
fetches only the targets it will test or build. The Emby checks never fetch the
upstream reference or contact a service.
The API runner may download locked public Python dependencies on a cold cache.
It compiles the local TLS fixture offline with Cargo and starts only a synthetic
loopback listener. It needs no external service, credentials or generated files
in the checkout.
CI also runs ShellCheck. Missing checks are errors; merge prerequisite features
before enabling their checks on `main`.

`bin/check-confined-ffmpeg` runs what depends on the processor. First come the tests in
`engine/tests/confined_helper.rs`: attacks that the player's limits must refuse. Then come the two
ignored tests that need a real `/usr/bin/ffmpeg`: it has to decode a FLAC, MP3, AAC and WAV file,
and M4A files with AAC and with ALAC, with these limits, and the player has to start network
control with it. A [hosted check](../.github/workflows/confined-ffmpeg.yml) runs it on x86-64 and
64-bit ARM.

`bin/check-multicast` runs the ignored RTP test `joined_ipv4_loopback_arrival`
in Linux CI, using the release test binary that `bin/check` built. It needs
passwordless sudo, util-linux and iproute2 to create private network, PID and
mount namespaces with only `lo` and one multicast route. The test runs as the
normal user without capabilities. The script fails if the namespace is not
isolated or the test does not run. `bin/check` does not call it because the
offline build container cannot create namespaces. This is loopback evidence,
not LAN, timing or audible playback evidence.

For focused checks from the repository root:

```sh
python3 -B -m unittest -v release.test_android release.test_versions
python3 -B -m unittest -v release.authority.test_policy
python3 -B -m unittest -v release.recovery.test_state
python3 -B -m unittest -v release.inventory.test_preflight
python3 -B -m unittest -v release.flow.test_start release.flow.test_flow release.flow.test_record
python3 -B -m unittest discover -s tools/sync-lab -v
python3 -B -m unittest discover -s tools/arm-lab -v
python3 -B docs/emby/check_parity.py
python3 -B docs/emby/test_check_parity.py
api/v1/tests/check
android/check-routing
node --test --test-forbid-only cloud/backend/remote-control/policy.test.mts \
  cloud/backend/artwork-index/index.test.mjs \
  cloud/backend/remote-browse/protocol.test.mjs \
  cloud/backend/remote-browse-wss/relay.test.mjs cloud/telemetry/policy.test.mjs
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace
cargo test --locked --offline --workspace --release
```

The focused `node --test` command runs the test files directly. Node can
report an empty file as a passing file-level test. The root check uses the
structured Node test runner's summary for each file to require actual passing
tests. Use the root check for the full CI gate.

The release tests use local fixtures, not live GitHub evidence or release
preflight. Sync-lab tests use synthetic measurements, not physical devices.
Neither those tests nor engine unit tests establish audible skew, drift, rejoin
or load performance.
Follow the [physical measurement gate](architecture.md#synchronisation-is-a-release-requirement)
before claiming synchronised hardware support.

## Google Cast SDK registration

Use the `Google Cast SDK Application Cassist` item in the `Cassist` 1Password
vault. The receiver application ID is in `id`, not the Android `package name`.

- Receiver: `id`, `name`, `Receiver Application URL`
- Android sender: `package name`, `intent to join`
- Website: `website`

Read only the fields you need at the point of use. Keep field values and
credentials out of the repository, logs, PRs and CI output.

## Toolchain probe

```sh
docker build -t cassist-dev .devcontainer
docker run --rm -i --network none --tmpfs /home/vscode/.local/share/pnpm/store \
  cassist-dev bash -s -- --image < bin/check-toolchain
```

This tests the image offline without a checkout, credentials or lifecycle hooks.
The image includes uv/uvx, pnpm, Claude Code, Wrangler and a Node 26 fallback.
Its tool store is separate from the project pnpm volume. The empty mount above
checks that replacing the volume cannot hide the tools. Dev Containers features
add the managed Node installation, GitHub CLI and Docker. The agent verifies
the rebuilt container with `bin/check-toolchain --devcontainer`. Post-create
checks the baseline and configures the user environment, but no hook or manual
bootstrap is required for the tools. Image builds use `--tools-only` to skip
account, Git and shell configuration. The [tool versions](../.devcontainer/tool-versions.sh)
are install pins and minimums: keep newer working versions on PATH. Provisioning
fails if required tools cannot be installed or verified.

Use system Chromium for browser work. Add Playwright or Puppeteer as a local
test dependency only when a project needs it. This avoids global CLI conflicts
and a second browser download on every fresh container.

CI runs release engine builds on Linux for `aarch64-unknown-linux-gnu` and
`x86_64-unknown-linux-gnu`, and on macOS for `aarch64-apple-darwin` and
`x86_64-apple-darwin`. For each target, install its Rust standard library with
`rustup target add <triple>`, fetch dependencies with
`cargo fetch --locked --target <triple>`, and run
`cargo build --locked --offline --workspace --release --target <triple>`.
Linux CI extracts an official [Arm GNU Toolchain](https://developer.arm.com/downloads/-/arm-gnu-toolchain-downloads)
archive into a temporary directory. The pinned SHA-256 covers the ARM64 GCC,
binutils and sysroot together. CI does not change host packages or PATH. It
sets the ARM64 C compiler and Cargo linker explicitly, verifies their toolchain
paths, and links C and Rust ELF probes for both Linux targets before the builds.
CI also executes release engine tests on the native macOS runner and links
standalone executable probes for both Darwin targets with `bin/check-toolchain`.

Library builds are not final product executable links. Use the matching Linux
linker and sysroot (including for Pi OS 64-bit), or a Mac with Xcode Command
Line Tools and the [Apple SDK](https://doc.rust-lang.org/rustc/platform-support/apple-darwin.html)
for the final links. Each native dependency needs matching target libraries.
Execute on target hardware before release.

## Android

JDK 21, Gradle, adb and command-line tools are available. Google distributes
Linux build-tools for x86-64. On an amd64 development machine run
`cassist-android install` for SDK 36, build-tools and platform-tools. Review the
[SDK licence](https://developer.android.com/studio) interactively. No automatic
acceptance. On ARM run these commands **on the Docker host** from the repo root
with amd64 emulation, then run the installer inside the shell:

```sh
docker build --platform linux/amd64 -f .devcontainer/Android.Dockerfile -t cassist-android .devcontainer
docker run --rm -it --platform linux/amd64 -v "$PWD/android:/project" -v cassist-sdk:/home/vscode/Android cassist-android
```

Use `cassist-android avd` once on native x86-64 Linux with KVM available to the
container (`--device /dev/kvm` and group access). Start `emulator -avd cassist
-no-window -no-audio` and check `adb devices`. Do not nest virtualisation under
emulation. On Apple Silicon use a host Android Studio ARM64 AVD or real device;
run instrumented tests from that host. Prefer real devices for discovery and
Cast.

`android/check-app` builds the app, runs lint and the JVM tests, and checks that the
app has no library, and no permission or component that nobody asked for. It needs JDK 17 or
later and `ANDROID_HOME` with platform 36 and build-tools 36.0.0. The Gradle wrapper and
every file that Gradle downloads must match a recorded SHA-256. The
[Android app job](../.github/workflows/android-app.yml) runs the same script.

`android/check-player PATH/cassist-engine` runs the app's pairing and connection code
against the real player, without Android. It needs Linux, JDK 17 or later, Python and Perl.
It uses a private network if the computer allows one, or else 127.0.0.1, and says which.
The sound card is a stand-in, and so is the decoder unless you add
`--ffmpeg /usr/bin/ffmpeg`, which makes and plays real FLAC, MP3 and M4A files. It ends with
`CASSIST_ANDROID_REAL_PLAYER_OK` and the number of cases, or with an error.

On ARM Linux, Gradle downloads its own `aapt2` for ARM, but the one in the SDK is for
x86-64. The script needs one to read the finished APK. So unpack all of
`aapt2-9.5.3-16666295-linux_arm64.jar` from Google Maven, make its `aapt2` executable, and
set `CASSIST_AAPT2` to the path of that program.

After a deliberate change of a version, record the new checksums and review them. This
command records `aapt2` only for the system it runs on. Add the others by hand: Linux on
x86-64, Linux on ARM, and macOS.

```sh
cd android
./gradlew --write-verification-metadata sha256 :app:lintDebug :app:testDebugUnitTest :app:assembleDebug
```

The app has its sources in two places. `android/app/src/main/java` holds plain Java that
compiles without Android resources, because the packaging probe below compiles every file
there. `android/app/src/player` holds the manifest, the resources and all new code.
The app pairs with the [local player](local-player.md#pairing-devices), shows what plays, controls
it and browses its folders. There is only a debug build so far. Its name in the repository,
`example.synthetic.cassist`, is made up.

The separate [diagnostic APK check](../android/native-build/README.md) is an
packaging probe on a preprovisioned x86-64 runner. It is not an app build, a
substitute for the Gradle workflow, or release evidence. Local `bin/check` only
checks synthetic verifier fixtures, without an SDK or package ID. The final
Linux Scaffold step also packages a synthetic-only diagnostic from a clean
copy of the tested commit. It requires already-installed API 36 (both the public
stubs and the core system module archive), build-tools
36.0.0 and the same preinstalled JDK 17 as the Linux protocol checks; the
standalone probe also supports JDK 21, but this hosted lane does not qualify
it. Missing or incompatible tools fail the step. The compiler system image is
built from and checked against the selected SDK stubs in private scratch; it is
not reused or distributed. The step installs nothing and uploads no APK, key,
system image, or worktree files.

## LAN listener under systemd

The [hosted listener check](../.github/workflows/lan-listener.yml) runs the installer's
own service file in the systemd user manager of two Ubuntu runners (24.04 and 26.04).
A small program lies where the installer puts the player, so its findings come from
the running main process, not only from the check at the start. The test covers:

- the protection: a network of its own with nothing in it, and no way to other
  programs' sockets, terminals or shared memory, or to write to the home, install or
  music folder;
- the same with network control on: also no way to other files of the home folders, no
  core files, and a system call filter that the player can set for `ffmpeg`;
- the TCP listener of the installer's own socket unit, and a start without one;
- stopping, crashing, and a start that must fail because a protection is missing;
- what the installer finds when it looks at the running player from outside, also with
  the music on a drive or behind a link.

On 24.04 the job also builds the engine and runs its launcher in the service: it must be
able to limit `ffmpeg`, and the installer's own trial before network control must agree.
A control shows whether that needs the `seccomp` line in the unit there. It covers
neither `aplay` nor the running player with network control.

It needs no secrets and refuses to run anywhere else. Before the test, the job installs
`ffmpeg` and `aplay` from Ubuntu's own packages, with one second try. It fails if that
fails too, and says that nothing was tested. The service starts
both, and `ffmpeg` must not reach the network. Runners have no sound card, so the job
makes an empty `/dev/snd`, which is all the service looks for. No sound is played. A
small file system below `/run/media` stands in for a stick with music.

Ubuntu 24.04 and later limit user namespaces through AppArmor, and the player's
service needs one. So the first step runs the installer's own check on the unchanged
runner and requires a refusal that names AppArmor. The run page shows that text as a
warning: **the player cannot be installed there as the system is**. Only then does the
job lift the limit on its throwaway machine. A pass does not show that the
installer works on a stock Ubuntu 24.04 or later, and it covers neither Debian,
Raspberry Pi OS, a sound card, sound nor the engine itself.

The [Debian 12 check](../.github/workflows/debian-12.yml) runs the same test in a virtual
machine with Debian's own cloud image, kernel and systemd 252. It is not a required
check. Debian does not sign that image: it is pinned by its SHA-512, which detects a
later change, but not a bad original. The engine and its launcher are not tested there.

## The real player, installed and heard

The [real player check](../.github/workflows/real-player.yml) uses no stand-in. In a
virtual machine with Debian 13 it does what an owner does: the real installer builds the
engine and installs it, and systemd runs it with the system's `ffmpeg` and `aplay`. The
sound goes into ALSA's loopback card, and its other end is recorded and compared with the
source, sample by sample: four formats, a folder without gaps, the part after a jump, and
a file after a restart of the service. After a pause of two
seconds, more than 0.8 seconds must be silent. With network control on, `ffmpeg` and `aplay`
must run with their limits, sound the same, and `aplay` must need nothing that is refused.
This player is started by hand. The same machine also runs the tests of the installer's
protection that need systemd 257, which GitHub's runners do not have.

Tests with a small program in the player's place cannot see that the real player is kept
from its music. That happened once: the install was called healthy and could not play a
single file.

A release can call this check for its own commit. It then gets the commit and the number of
tests that ran and were skipped, as the test program counted them. If the machine cannot
start, or a test is skipped, the check fails.

It is not a required check. Debian does not sign that image: it is pinned by its SHA-512,
as for Debian 12. A pass says nothing about a physical sound card, network control in the
installed player, a sound server, Raspberry Pi OS or a restart of the machine. The loopback
card loses up to 50 ms at the end of a file, also with `aplay` alone, so that part is not
judged.

## Home Assistant

`bin/ha-setup` installs isolated environments with uv; the test plugin pins an
older Core. Run `.venv-ha-core/bin/hass --version`, then `.venv-ha-core/bin/hass
-c .ha` in an isolated lab. The ignored configuration links the repository's
custom components. Run `.venv-ha-tests/bin/pytest` against future tests and
repeat installation on current stable Core; plugin coverage alone is insufficient.

The [hosted client check](../.github/workflows/ha-client.yml) uses independent
Linux x64 Python 3.14.10 jobs for stable Core 2026.12.2 and test plugin
0.13.375 (which selects Core 2026.10.4). It applies each tagged Core's
`boto3`/`botocore` pair from `homeassistant/package_constraints.txt` to limit
resolver backtracking, without adding them as requested roots. The gate also
downloads the whole `package_constraints.txt` from each tag's commit, checks its
SHA-256 and resolves with it, as Home Assistant does when it installs. After
installation that file must equal the copy inside the Core wheel. Both profiles
need PyRIC through the Bluetooth dependency chain. PyPI lacks its wheel, so
the gate verifies and stages one exact official Home Assistant universal wheel,
including its metadata and verbatim license notices. It does not add the Home
Assistant index or build PyRIC. The sole source-build exception is a test tool:
plugin 0.13.375 pins source-only `mock-open==1.4.0`. The gate verifies its official
archive/member hashes and builds a wheel with hash-pinned setuptools in an
empty network namespace as the unprivileged runner. It verifies the generated
wheel's modules, metadata and RECORD and retains the upstream MIT and paired
historical CPython PSF notices privately until scratch cleanup. There is no
generic source fallback, uploaded wheel or cache. The repository's reviewed
checksum-pinned uv resolves the binary closure without installation or build;
pip checks the complete exact hash-pinned selection and reports actual wheel
origins and hashes. It checks the primary upstream wheel digests, installs
that run's resolved wheels by hash, and runs the same synthetic direct-client
tests in both profiles. No HA server or discovery starts; the manager case
loads just the fixture integration below.
This checks compatibility with the resolved packages, not Marketplace
installability, protected credential storage, or a release dependency lock.

The existing native Linux x64 post-link proof additionally runs the real
Python client against the already-inspected release foreground process. It
uses the Scaffold job's exact CPython 3.13.5 and seven reviewed, hash-pinned
client-only wheels in private scratch (not the actual HA 3.14.10 profiles).
A distinct synthetic read grant passes directly through a bounded private
pipe to the client; pairing retains credentials only in memory, and the
client must complete a verified read-only capability exchange before the
ordinary engine lifecycle tests and cleanup witness finish. The same job
reports preparation and client elapsed times, requires the exact client
witness, and adds no extra Rust build, uploaded artifacts or local network
checks. This is not an owner handoff issuer, persistent connection, HA
config flow or physical-device qualification.

Both installed HA profiles also exercise real Core config-entry setup and
unload against the non-UI lifecycle hooks under the `ConfigEntry` lock.
An explicit caller must await entry setup in the approval's owning task,
not start it indirectly via component bootstrap. The scope consumes an
already authorized, entry-bound store/handle only once;
no grant provisioning, automatic retry, reconnect, polling or reauth flow
is started. A successful load retains only the sanitized capability
snapshot in Core runtime data, which Core deletes on unload. Failure and
cancellation retain no snapshot, and backend details are not propagated
in Core's setup error. Entry hooks use boolean success on Core 2026.10
and `None` on Core 2026.11 and later. The tests supply temporary Core loader
and migration metadata and injected volatile storage; they do not qualify a production
config flow, manifest, persistent credential provider or Marketplace install.

Each hosted profile runs four resolver checks, 28 direct-client tests, eight
low-level lifecycle tests and two manager cases, each in a fresh interpreter.
It also runs the tests of the [local player](home-assistant.md):

| File | Smallest number of tests | Proves |
| --- | --- | --- |
| `test_scenes_with_fake_engine.py` | 6 | What people do with two rooms, on a real Core against `tools/fake-engine`. Nothing plays there: never a proof for the real engine |
| `test_room_player.py`, `test_room_status.py` | 35, 7 | The media players of rooms and groups, and what a room says in words, on a real Core over a synthetic runtime |
| `test_router_stream.py` | 64 | The stream below the router: the pinned key, frames, limits, floods, deadlines and the end |
| `test_connection.py` | 54 | The way to an engine on a real Core: attempts, delays, repairs, tokens and every end |
| `test_router_runtime.py` | 22 | All rooms of an engine on a real Core: reconnecting, lost answers, volume and browsing, against a fake router |
| `test_router_order.py` | 19 | What came last counts: a Stop or a pause after a Play that was lost or still waits, each press of Next, two sliders in turn, one gap in the messages or many, and a new connection |
| `test_router.py`, `test_router_wire.py`, `test_router_link.py`, `test_router_rules.py` | 23, 11, 24, 4 | What a room plays, what its buttons change, the messages of the router, checked with the examples that the Android app checks too, the connection against a fake router, and all of it against `tools/fake-engine`, which keeps the router's rules |
| `test_texts.py` | 10 | One text for each outcome, all from `strings.json`; the brand images are whole and have the right sizes; the release can read the version of the pairing file |
| `test_repairs.py` | 52 | The repairs and what leads to them, with a clock that only the test moves |
| `test_storage.py`, `test_config_flow.py` | 77, 58 | The pairing file and the pairing window |
| `test_end_to_end.py` | 23 | All parts together on a real Core, from pairing to removal, against the fake engine |
| `test_interruptions.py` | 16 | The same after a crash, and after the pairing window was closed at each step |
| `test_pairing_again.py` | 9 | Double clicks, two pairing windows, a quick removal and a lost browser, while entities load slowly |
| `test_unreadable_file.py` | 4 | A pairing file that cannot be read: the way out and its repair |
| `test_orphaned_key.py` | 10 | Cassist's files deleted before the player: the key goes later, and a repair says so |
| `test_sound.py` | 7 | The judgement about sound in `test_real_engine.py` notices wrong, missing and repeated tracks |
| `test_plugin_setup.py` | 1 | Core loads the real manifest and platforms. Plugin profile only |

`bin/ha-client-check` names every test file with its smallest number of tests.
It fails if a `test*.py` file is missing there, so a new file cannot be left out by
accident. Write tests for `unittest`: the `core` profile has no pytest. Only
tests that need the plugin's `hass` go into `test_plugin_setup.py`.

The `core` profile lints the whole integration. It then runs `hassfest`, Home
Assistant's own validator, from the official image of that Core release, named by
its digest. The container has no network and a read-only view of the integration.
None of these tests uses a real engine, a browser or a Home Assistant server.

Home Assistant takes the icon and logo from `custom_components/cassist/brand/`.
`tools/ha-brand/render.py` draws them again from simple shapes and the colours of
the receiver, two of them made brighter. They are the project's own drawing, under the same licence as the
integration. The word is set in Liberation Sans Bold; no font file is included.

**Rooms and groups in Home Assistant are proven only against made-up engines so far.** No
engine speaks the router API yet. `test_real_engine.py` is the test that must change that:
it runs 31 of the end-to-end tests against the real engine, and the six scenes with two rooms.
Two more set the volume, and repeat and shuffle, and one plays real FLAC and MP3 files through the
installed `/usr/bin/ffmpeg`, checks what a speaker would get, and that the names in the files
are shown. It was written before such an engine existed, so nobody has seen it pass.
Without an engine it ends with an error, whoever starts it: tests that did not run
never count as passed. The check above builds no engine and says so.

It needs an engine built with the cargo feature `test-kinds`, which is planned: rooms without a
speaker that play at normal speed and write down what they would send. A release has no such
rooms, so even then it proves Home Assistant against the engine's own code, not the program
that people get, and no speaker. The
[hosted check](../.github/workflows/ha-real-player.yml) still builds an engine without that
feature, so on this version it can only fail; it is required, and that keeps this from landing too early.
By hand, from the top of the checkout:

```sh
CASSIST_SYNTHETIC_PLAYER=/path/to/cassist-engine \
  .venv-ha-core/bin/python -B -m custom_components.cassist.tests.test_real_engine
```

It ends with `CASSIST_HA_REAL_PLAYER_OK` and the number of tests, or with an error.
The tests that need a lost reply, a refusal at will or a certain moment inside the
engine stay with a made-up engine; the file lists them.

The manager fixture copies the unmodified hooks and client into a temporary
config directory and writes its own private manifest and minimal flow there.
The filesystem loader and native entry manager take the cold add, reload, failed
flow publication, final-write, reinitialization and remove paths. The cold
add cannot borrow the caller's approval across the Core task boundary; one
warm explicitly approved reload reaches the real client but stops at the
empty store. Neither path dials. Core can publish and save a failed entry;
the test checks empty data/options, no runtime authority, no reauth flow,
and that the removed entry stays out of storage. The second case uses the same
native manager with a volatile test-only credential and a synthetic loopback
TLS WebSocket peer. One explicitly approved warm reload loads the sanitized
capability snapshot through the real pinned client. The peer observes one
authenticated upgrade, one correlated `engine.capabilities` request and the
WebSocket close. Native unload drops the snapshot; an explicitly approved
reload with an expired credential and an unapproved reload cannot dial.
On a pinned stream, only a complete, well-framed v1 authentication denial
marks the bearer rejected; truncated or malformed denials, protected-store
failures and corrupt stored records fail verification without requesting
reauthentication. Missing scoped approval has its own fixed reason and also
cannot request reauthentication. An equally exact `429` or `503` refusal means
the engine is unavailable, with no automatic retry. The client tests take all
three responses from one
[synthetic fixture](../custom_components/cassist/tests/upgrade_denial.json)
that engine tests compare with real `/v1/app` output. The manager
fixture observes the native Core reauth decision without installing a reauth
step, and cancels a pending Upgrade to check peer retirement and absence of
retained runtime state.
Final-write, reinitialization and remove check that no handle, credential or
peer identifier is retained in entry storage. Both cases reuse the existing
installed profile and local certificate fixture; no new dependency, external
server, fixture download, second build or uploaded artifact is needed. This
is not a live engine, grant issuance or revocation witness, supported setup
route, or working installable integration.

The [Marketplace layout](https://contributors.home-assistant.io/marketplace/reference/repository-structure/)
requires one integration in `custom_components/cassist/`. Add root `hacs.json`,
a versioned manifest, brands and release checks with the [first functional
integration](https://contributors.home-assistant.io/marketplace/guides/integrations/).
Check distribution archive contents; do not install the monorepo as a component.

The **app** is a separate Supervisor package. Open `home-assistant/apps` alone
as a folder in Dev Containers on an isolated disposable host. This optional
[official-style lab](https://contributors.home-assistant.io/apps/guides/testing/)
requires privileged Docker-in-Docker, not privileges in the main container.
Run the **Start Home Assistant** task, then open http://localhost:7123.
Install/rebuild tasks require a real app with slug `cassist` and `config.yaml`.
Before publishing, export this subtree with its own `repository.yaml` at the
[app repository root](https://contributors.home-assistant.io/apps/guides/repository/).
Use `docker buildx build --platform linux/amd64,linux/arm64` from the future
app folder for image checks, then test Supervisor and real HA OS hardware.
Neither package is currently installable.
