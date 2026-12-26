# Simulated player

It is for the reviewers of Google Play, who have no Cassist: **New to Cassist? Start here > About this app >
Demonstration without Cassist > Start the demonstration**. The [requirements](../docs/README.md#audio-mvp) want it
out of ordinary use, so no start page shows it. But it is no secret: Google Play allows no "hidden, dormant, or
undocumented features" ([policy](https://support.google.com/googleplay/android-developer/answer/17006354)), so whoever
looks finds it, and the store text names it. It needs no player, network, account or permission, and makes no sound.

- `SimulatedPlayer` takes the place of the connection to a player. The screens and the rules
  around it are those of the real app, so what people see is what they get.
- It has two folders with five made-up tracks. Play, pause, next, previous, moving in a track and stop
  work. If you come back through the list of recent apps, time has gone on, but nothing runs in the
  background. The icon of the app leads to the start screen and ends the simulation.
- `SimulatedPlayerActivity` is a window of its own. It is never reached from outside. The label
  "Simulated player. No sound." is above everything that scrolls. It shows only made-up data, so
  screenshots are allowed there. The other window forbids them in a release build.
- It opens no socket, and reads and writes no file. The real pairing and the simulation know nothing
  of each other. If the user leaves the simulation, or Android ends the app, its state is gone.
- It is offered only while no player is paired.

It differs from the [approved boards](design/simulation/README.md) in these points. They show
sessions and a queue that can be edited, which the app does not offer, and no
play, pause or seek, which it does. The app has a newer mark, and its label says "Simulated player"
and stands above the first line. They put the entry under "More options". And leaving and restarting ask no
question, because nothing of value is lost. The options are on the player screen only: from a
folder, **Back to the player** leads there.

## Draft Play App Access instructions — do not submit yet

> Open Cassist and choose **New to Cassist? Start here**. At the end of that page choose **About this app**, then
> **Demonstration without Cassist** and **Start the demonstration**. No sign-in, music player, permission or internet
> connection is needed. Choose **Choose music**, open **Early tide**
> and choose **Play these tracks**. **Back to the player** shows the controls. The label "Simulated
> player. No sound." marks sample data. This mode makes no sound and controls no device.

Use these instructions only after the release build was checked with them. They do not give access
to a real player. Pairing, removing a player and connection problems need one, and the simulation does
not show them. Whether Google accepts that is not known yet; say it openly in the form.

## Checks by hand

The JVM tests cover the simulated player. The windows need a look on a device, without any network:

1. Start it, play, open **Simulation options**, **Leave the simulation**, and start it again at once.
   Nothing must play. Turn the phone: the simulation must stay open.
2. **Restart the simulation** while a track plays. It must begin with nothing playing.
3. Leave the app and come back, through the recent apps and through its icon.
4. Turn on "Don't keep activities" in the developer options, and repeat 1 and 3.
5. Look at every screen in both themes, with 200% text, and in landscape. The label must stay visible.

This was done on an Android 16 emulator, with steps 2, 3 and 5 only in part. In a release build, starting,
playing, restarting and leaving were tried there too. A real phone and TalkBack are open.

# Earlier model

The rest of this page is about `SimulatedWorkspace`, an earlier model for those boards. The app does
not use it.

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
