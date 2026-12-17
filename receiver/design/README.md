# Cast receiver · Gate 1 design candidate

A room display should answer two questions at a glance: **what am I hearing, and do I need to do anything?** Keep it read-only. Use the authorised controller for playback and display settings; this screen has no focusable controls, seek thumb, pairing prompt, account, group editor or diagnostics. The quiet, dark palette and original tidal graphic give the display a recognizable look without a visualizer, motion, external art or device photos. The graphic conveys no playback, timing or connection evidence.

## Review these images

The labelled sheets are review materials, not additional UI. The warm borders and labels are outside the receiver frames.

| Image | What to review |
| --- | --- |
| [01 · TV now playing](01-playing-tv.png) | 1280×720. Title, creator, chapter, read-only content position. |
| [02 · Compact German](02-playing-compact-de.png) | 640×480. Long title and secondary metadata, elapsed and total times over an hour. |
| [03 · Compact Arabic](03-playing-compact-ar.png) | 480×320. Mirrored layout, right-to-left ellipsis, no trusted position. |
| [04 · Compact reconnecting](04-reconnecting-compact.png) | 480×320. Status and recovery message replace stale playback detail. |
| [05 · Playback states](05-playback-states.png) | Idle, paused, live, playing without metadata or position. |
| [06 · Connection states](06-connection-states.png) | Connecting, buffering/underrun, automatic reconnect, retries ended. |
| [07 · Playback errors](07-error-states.png) | Secure LAN/access failure; unsupported format; unavailable audio; unclassified failure. |
| [08 · Privacy and screen power](08-privacy-states.png) | Metadata hidden; unsupported backlight-off; unverified request outcome; confirmed return to on. |
| [09 · Prioritized large type](09-reconnecting-large-type.png) | 480×320. Drop the header and decorative elements rather than compress the recovery message. Illustrative, not evidence of 200% text resize. |
| [10 · Rendered black](10-rendered-black.png) | 1280×720. Intentionally all black (`#000000`). Shows no metadata, status or overlays. It makes no claim about hardware. |
| [11 · Unknown and pending states](11-unconfirmed-states.png) | Unknown playback, pending backlight change, observed backlight failure, and paused with details hidden. |

All media titles, authors, progress and fixtures are invented. Images and graphics were drawn for this review; no device/provider logos, external illustrations, external requests, recordings or font files. Mockup text was rasterized with locally installed Liberation Sans and DejaVu Sans (Arabic); no typeface binaries are included. The design follows the repository's [receiver licence](../../LICENSE), Apache-2.0. These files are review artifacts only, not receiver assets or part of any release inventory.

## State and copy rules

| Evidence available | Visible result |
| --- | --- |
| No current session, or an authorised stop/natural end | **Ready to play**. Clear prior session details. |
| Initial local handshake in progress; session not ready | **Connecting**. No old metadata or elapsed time. |
| Connection alive, but waiting for playable audio | **Buffering audio** only while waiting for audio; omit the track and position. “Playback will continue when ready” applies only while automatic continuation is expected. If verified audio is still playing, do not paint this state. |
| Current session confirmed playing or intentionally paused | **Playing** or **Paused**. Keep a paused position fixed. Display progress only with trustworthy content position and duration for that item; use consistent item scope for chapter and timing labels. Do not infer it from bytes downloaded, device clocks or fastest sink. Do not claim any sync status. |
| Live, or missing/invalid position or duration | Only use **Live audio** when known live; an unknown duration does not imply live. No invented times or empty bar. Use **Audio** if the title is absent and omit other absent fields. |
| Delivery disrupted and audio known interrupted | **Sound interrupted** while bounded, automatic retries run. If audio cannot be confirmed, say **Playback status unavailable**, not “No audio playing.” If only the controller disconnects and audio still plays, do not interrupt audio or claim a media outage. |
| Fenced retry succeeds | Show the current authoritative **Playing** or **Paused** state after fresh session/permission and receiver state confirmation. No optimistic “Playing,” stale title, old seek, replay or new programme timeline. Respect cancellation, source change and privacy; never fall back to a cloud route. |
| Retries exhausted | **Connection lost** with a single next step on the controller. No automatic retry promise. For classified media failures use the specific short recovery line in the error sheet; only expose a known cause. |
| Static page cannot start, receiver process is gone, or the receiver has no display | There is no reliable branded frame. Use platform behavior and report receiver unavailable via the authorised controller if known. Never paint “ready” on its behalf. A static host outage is not proof that a running receiver lost its engine stream. |

“Local player” means the engine. “Controller” means the authorised device used to start or manage playback. Prefer the local name of the controller role in translation, not a device name. No network troubleshooting details on the room display. Keep playback/error status based on receiver-confirmed playback where knowable, not an acknowledgement of a sender command.

## Privacy and display power

- Default to **Details hidden** when display permission is absent, revokes, or cannot be confirmed. Redact before first paint and through loading, retries, session changes and wake; remove hidden details from DOM/accessibility text as well as pixels. Don't show source/provider names, endpoints, room names, library identifiers, account data, codes, notifications or logs. Apply the same privacy policy to receiver-controlled platform metadata; verify what the device/system may show independently before claiming privacy. Don't fetch provider artwork. Metadata itself comes only from the local engine when authorised; the composition uses generic art instead.
- **Show black** changes pixels only. It must be an explicit choice, never an automatic substitute reported as power-off. In black or backlight-off modes, don't wake or unblank for a reconnect, new item or error. Restore only on authorised wake/unblank, originally hidden unless visibility is freshly authorised. Confirm via the controller; don't flash a success toast over a black or unpowered frame. Do not call a black frame backlight-off, including on OLED.
- **Turn off backlight** exists only on a device/firmware combination with verified support. It has no success screen on the off display. Use “Turning off the backlight…” only during a pending request; report “Backlight is off” only through the controller with confirmed physical outcome. Distinguish **unsupported** (“Can’t turn off the backlight”), **unknown** (“Backlight off not confirmed”) and a verified failure where it stayed on (“Backlight stayed on”). Never imply audio has stopped or continues unless independently known; the privacy sheet depicts one case where audio is verified playing. If the display is back on and visible, show **Display back on** only after confirmed wake. No hardcoded model support, no inferred power state from black pixels.
- Headless speakers have no rendered state, no art work, and no spoken errors or privacy announcements injected into the programme. Send the same bounded playback status to the authorised controller; report screen power as not applicable. This is separate from a display that can show black but cannot turn its backlight off.

## Layout and access

- **Room first.** At 1280×720 use 64px horizontal insets (5%) and keep meaningful content within the inner 90% on both axes. Main text is 64–84px (larger for short fallback titles), guidance 30px, and progress labels 24px. Check the real screen at room distances, e.g. a 55-inch display at 3m and a compact display at 1m. Verify visual size and usable margins under device scaling and overscan. No static image can establish legibility on those devices.
- **Keep the message, drop decoration.** Use the two-column layout only while the media text fits; on narrower or shorter viewports remove the graphic, then optional details and brand, before reducing type. In recovery, show the status and its next step ahead of ancillary detail. Stress text enlargement and localised error copy without clipping critical guidance. Do not marquee, scroll automatically, pulse, or flash. Use one static theme for Gate 1; use native font fallbacks without remote font requests.
- **Localise the frame, not user metadata.** Two visible title lines and one secondary line on compact displays, ellipsized at word boundaries when possible and without splitting grapheme clusters. No ellipsis for core state or recovery instructions: wrap or reorder. Use RTL layout and logical start/end; isolate bidirectional metadata and formatted times. Localise elapsed/total labels, units and numbers rather than concatenating sentences. Make untruncated *authorised* metadata available via the accessible semantic text and authorised controller. Arabic and German here are stress cases, not approved translations.
- **State is text first.** Decorative icons and art are hidden from assistive tech. Foregrounds on `#141B1F` in these mocks are at least 8.64:1 (secondary status/footer); primary text `#FFF3DF` is 15.86:1. The progress track `#65787A` is 3.75:1 against the background; the play/pause fill is above 3.3:1 against the track. Colour alone never identifies a state. Playback progress is a read-only measure with spoken elapsed/total when requested, not a slider. Use an orderly accessible name and content structure, polite announcements for meaningful transitions only, no repeating announcements on timer ticks, and no dummy focus targets. Allow system text scaling, reduced motion and high-contrast settings where supported. Use read-only receiver semantics without assuming TV accessibility API availability.

## Not evidence of implementation or hardware qualification

This candidate has no deployable files, provider access or runtime overhead. Gate 1 needs independent reviewers to open these images. Gate 2 needs renders from an actual build, including compact/overscan, large text, RTL, privacy and error recovery. Validate receiver semantics, announcements, real remote/controller and keyboard behavior where applicable, plus what platform surfaces expose while blanked or failed. Before asserting support: measure secure LAN transport, CORS/codecs, buffering/clock visibility, failure and rejoin, headless playback and actual power/backlight behavior on the device/firmware matrix; audit the media byte route under cloud and receiver failure. Any static-host checks, release preview isolation and rollback belong to the unified release target. This work does not qualify audible sync; see [architecture](../../docs/architecture.md).
