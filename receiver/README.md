# Cassist receiver presentation

The [approved reference frames](design/README.md) define a read-only, full-screen
surface. The actual component is the unbundled, dependency-free ES module
[receiver.mjs](presentation/receiver.mjs) and [receiver.css](presentation/receiver.css).
It is not a Cast application, service, release asset, or device capability test.

## Integration contract

A future receiver target loads the stylesheet and calls `mountReceiver(root,
{locale})` on its dedicated full-screen element. Its shell supplies the viewport
and owns navigation; mount no presentation at all on headless devices. Supported
presentation locales are `en`, `de` and `ar` (language fallback to English).
German and Arabic are design stress cases, not professionally approved locales.
The adapter sends a **complete** trusted observation to `update(snapshot)`; it
must not pass a CAF event, sender message, or provider metadata object verbatim.

- `revision`: monotonically increasing non-negative safe integer for this mount.
  Reject late work for a canceled, old or revoked session **before** assigning a
  revision. Publish evidence loss and revocation immediately. Stale revisions
  are ignored. `destroy()` erases the view and stops further updates.
- `observation.audio`: independently confirmed `playing`, `paused`, `silent`,
  or `unknown`. When confirmed silent, use `phase` (`idle`, `connecting`,
  `waiting`, `retrying`, `exhausted`, `failed`) and optionally `failure` (`access`,
  `format`, `source`). Mark `automatic: true` only while bounded automatic
  continuation is expected. `live` is independent of whether duration is known.
- `observation.mediaEpoch`: positive safe integer for the current media identity
  and position generation. Rotate it at source/session replacement or fenced
  seek. Disclose only allowlisted fields (`title`, `author`, `secondary`,
  `chapter`, `chapters`, `position`) with current `detailsPermission: 'granted'`
  and matching `detailsEpoch`. Never provide network URLs, account/provider
  metadata, device names or diagnostics this way. `freshPermission: true` is
  required after loss of evidence/permission, power notices and unblank/wake.
  Only the adapter can attest freshness. Without evidence, redact by default.
  `position` carries both `elapsed` and `total` in integer seconds in a single
  `book` or `item` scope. Supply actual confirmed position, never fetch time.
- `displayEvent` is an optional committed event, not a transport command.
  `showBlack` and `authorizedUnblank` control pixels only. `confirmedOff` and
  `confirmedAuthorizedWake` require verified adapter evidence of physical outcome
  and authorisation. A pending request or unknown outcome never unblanks a screen.
  Use `powerNotice` (`unsupported`, `pending`, `unverified`, `stayedOn`) only
  when evidence supports that notice. A confirmed wake renders a redacted
  confirmation; subsequent metadata needs a fresh observation and grant.

The adapter owns authority, retries, current session/permission identity, device
power capability, and cancellation. The presentation sends no commands, requests,
media or telemetry, and adds no timers. The page never handles touch, key or remote
input. Playback safety and platform-controlled media surfaces remain the target's
responsibility. Do not install a preview, launch page, adapter or release target
from the test files. Do not distribute `design/` or `tests/`.

## Verification

From the repository root, with the current Node and system Chromium:

```sh
node --test receiver/tests/state.test.mjs
node receiver/tests/browser.mjs
node receiver/tests/browser.mjs /absolute/path/to/ignored/evidence
```

The last command captures English, German and Arabic across 25 scenarios at five
layouts, including 200% root text and an overscan-constrained viewport. The
harness asserts no horizontal or vertical viewport overflow in the test matrix.
It captures the viewport directly and validates decoded pixels: visible edges
must match the background for at least 5% of width and 3% of height, and a blank
frame must be entirely black. This also checks offsets that CSS bounds can miss.
In constrained layouts, the presentation omits secondary information and uses
concise equivalent recovery copy without relying on scroll input. Chrome accessibility
tree inspection is not equivalent to hardware assistive technology or remote validation.
The harness records bytes, one synthetic progress update burst, node retention,
external requests and errors. There is no media I/O, wall clock advancement, codec,
platform accessibility, backlight or actual synchronisation benchmark in this layer.

No deployment is enabled. Real devices, platform metadata isolation, secure LAN
transport, supported input/power capabilities, audible sync and unified release
verification are still separate gates.
