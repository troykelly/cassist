# Offline simulated connection

The public simulated connection lets users explore bounded sample sessions,
library navigation and queue editing without any engine, network, credentials,
account, entitlement or Android permission. It is not a fallback for a failed
connection and never returns live-protocol responses. The production domain
slice is implemented; the Android entry, shared presentation and protected
window split are still pending. This does not change [live routing](routing.md).

## Domain contract

Create one `SimulatedWorkspace` per explicit **Start simulation**. Its first
snapshot has two stopped sessions with neither selected. Selecting Listening
shows Morning light, Harbor notes and Quiet orbit in that order; Reading is
empty. Queue edits require a current snapshot and a member entry in the
selected queue. A move swaps one adjacent entry and keeps entry identity for
focus. Boundaries, missing entries and stale snapshots fail without mutation.
Removal never affects the library.

Browse **Sample music → Early tide**. First page: Morning light and Quiet orbit;
second page: Harbor notes. Each track has read-only detail with a track number
and exact duration. Reads neither change the queue nor authorise edits. The
page token is opaque and repeatable during its workspace generation. Previous
page calls the first-page method again. The future presenter owns navigation,
page number, scroll and focus; the domain does not retain these histories.

Reset restores the authored data, clears selection and replaces all handles.
Exit closes the workspace, clears all references it owns and makes its methods
unavailable except repeatable close. Returning starts a fresh workspace. A
presenter must discard its old snapshots, callbacks and focus handles at these
boundaries. No object is serialisable by contract or intended for saved state.
Process death returns to neutral; configuration changes can retain the same
in-memory owner. The future presenter must return to idle Connection on exit
without triggering discovery. Do not offer play, pause, seek, enqueue, cast,
other sources or a real connection status in simulation.

The domain has no external client, injected effect, shared mutable state, I/O,
timer, executor or app dependency. All operations are bounded by two sessions,
five library nodes, one continuation token and three queue entries. Reads use
fixed-size lookups; a successful queue edit copies at most three row references,
plus a snapshot. Rejected operations keep the current snapshot, and no history
is retained. There is no periodic CPU work, storage, audio or network overhead.
This type boundary is not evidence that future Activity transitions are isolated.

## Draft Play App Access instructions — do not submit yet

> Open Cassist. From **Connection**, choose **More options → Try simulated
> connection → Start simulation**. No sign-in, engine, permission or internet
> connection is required for this mode. Select **Listening session** to try
> **Move up**, **Move down** or **Remove from queue**, or open **Library → Sample
> music → Early tide** and open any track's details. The persistent **Simulated
> connection** label distinguishes sample data from a real engine. In
> **Simulation options**, choose **Reset simulation** to restore the sample
> state, or **Exit simulation** to return to Connection. This mode does not play
> media or control devices.

Use these instructions only after verified packaged UI implements that path for
everyone. No review account, hidden path, real engine or protected pixels are
needed for this mode. Do not claim that instructions qualify live product access.

## Verification and capture gates

Run `android/check-simulation` (Java 17 target, no Android SDK or dependencies).
It exercises genuine state transitions, paging and detail, stable focus IDs,
immutability, isolation between workspaces, stale handles, reset and exit. A
production bytecode dependency allow-list guards against adding I/O, Android,
transport or credential API links. It is not a runtime sandbox or device test.

Gate 1: [approved boards and review](design/simulation/REVIEW-SUPPLEMENT.md),
[design decisions](design/simulation/README.md) and
[frozen PNG provenance](design/simulation/PROVENANCE.md). Gate 2 is **pending**:
link the exact candidate commit, signed APK digest and device/test evidence
after the public entry, actual UI, accessibility and boundary tests pass.
On a physical Android phone, verify offline first launch with no permission,
network, credential or telemetry calls; no data crossing from live into sample
screens; reset, exit, Back, process death, rotation, TalkBack, large text and
both themes. Use only standard OS capture of explicitly eligible neutral and
simulated windows, retaining the mode label and excluding private system data.
Keep all live routes in a separately protected window with `FLAG_SECURE` set
before rendering; verify capture is blocked without retaining its pixels. Do
not publish boards, JVM renders or protected screen workarounds as Play assets.
