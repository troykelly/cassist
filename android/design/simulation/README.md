# Android — public simulated connection, approved Gate 1 boards

Static design, not native screenshots, implementation or release approval. Predecessors: #11 `15c50bd04f32a54874336e3f685afcb2ce721ede7f8d4ee65ac211adcd1cc5fc`, seven approved LAN boards (UX 8, art 8.8); #24 `f26c60547d96ec1a60a0fbec408e1c33ef8d92d3b969cd5be8f765e38f919524`, thirteen approved library boards (UX 8, art 8.5). Preserve their trust, failure, queue, and accessibility semantics. The [review supplement](REVIEW-SUPPLEMENT.md) records independent review of all seven PNGs and follow-ups for native UI. Art and copy in these PNGs are original; no production data or media.

| Board | What to inspect |
|---|---|
| [01 Entry](01-entry.png) | Clean launch, discoverability under More options, accurate explanation, explicit Start |
| [02 Queue](02-queue.png) | Real sample actions, label persists, confirmation and focus |
| [03 Browse](03-browse.png) | Library, album paging, read-only detail without provider claims |
| [04 Reset and exit](04-reset-exit.png) | Explicit destructive boundary, safe default, no persistence |
| [05 Live recovery](05-live-recovery.png) | Protected permission, unsupported capability and revocation; conceptual only |
| [06 Accessibility](06-accessibility.png) | Compact large text, landscape scroll, focus and announcement semantics |
| [07 Boundaries](07-boundaries.png) | Sample album entry, last page, truly empty queue |

Cards mix both palettes to show their equivalence; every route supports both themes, following Android system light/dark. Colors, sizing and status bars are proposals, not native rendering evidence.

## Interaction decisions

- **Connection** is the neutral launch hub. Find local engine enters the protected real route; More options offers manual protected pairing entry when effective LAN access allows it, alongside **Try simulated connection**. Before selection the neutral screens perform no discovery, requests or credential lookup. Manual entry is not a way around Android permission. Show generic denial before any pairing; do not imply all versions expose separate permission switches. On a fresh install no permission prompt is fired to reach the simulation. Intro explains sample content and no engine, speakers, account or permissions before **Start simulation**. Android Back returns to the invoking step, without side effects.
- **Public and isolated.** Same path and behavior for everyone. No hidden reviewer route, special build, alternate endpoint, permission request, network access, discovery, Android credentials/Keystore, provider access, device commands, entitlement, real route, telemetry or data import. Start creates a new bounded in-memory sample owner. Reuse actual controller components where semantics match; inject a distinct simulation-only data owner with no live dependency, not alternate behavior in production transport. Never seed an engine, bypass pairing or copy cached metadata into simulation. Use no third-party provider branding, thumbnail, sound or live data. The visible **Simulated connection** header is always present on simulated routes, dialogs and landscape; place it above the scrolling content. Do not display a green live connection state, play/pause/seek/resume, enqueue, search, output controls or fake grants. Local-only is not a claim of connection.
- **Fixture and queue:** two explicitly selectable stopped sessions: Listening session starts as Morning light → Harbor notes → Quiet orbit; Reading session is truly empty. Select a row, use Move up, Move down or Remove from queue; no drag required. Only available directions are shown and the boundary is apparent from order with an accessible position. Each action is genuine, local, immediately committed and reflected in ordering/count. No fictitious receipt, pending wire state, undo, or automatic repeat. Keep the same entry/focus through a move; on removal announce once and focus the next surviving row, otherwise the previous row or empty heading. Also announce empty state once if the last row is removed. Do not invent a current playing entry.
- **Library:** Library → Sample music → Early tide album → first page Morning light (track 1, 3 min 12 sec), Quiet orbit; last page Harbor notes. Next page only when a continuation exists; Back, Previous page and Up have distinct outcomes. Previous page restores remembered row focus and scroll. Detail is explicitly opened, read-only, allows back to exact originating page and never changes the queue. Provide actual eligible details for both other tracks, with authored static metadata from the same fixture, not guessed provider titles or fabricated runtime availability. No empty skeleton or card for a second source. If pagination is not shipped, remove Next/Previous and show all three rows.
- **Reset and exit:** The Options button in the simulated toolbar opens Simulation options on every content route; give it the accessible name Simulation options. While in options or confirmation it is selected or omitted rather than opening a duplicate route. Confirmation defaults focus to Keep exploring; cancel/system Back restores invoker. Reset drops the entire current owner and all record/cursor/focus handles, restores canonical fixture with fresh identities, returns to Sessions, and announces once. Exit destroys sample state and returns to clean neutral Connection; no automatic transition to live. At simulation root system Back follows the same Exit confirmation. Configuration changes can retain the in-memory owner, but process death safely returns to neutral (no disk state or resume of a pending action). No live settings are changed by simulation.
- **Live:** Keep certificate/paired fingerprint and exact origin verification before one-use grant or bearer; discovery is a hint. Pairing input, expiry, identity conflict and IME follow approved #11 boards. Show loading until a validated snapshot; only emitted empty list means no authorized sessions. Pin/instance failure fails closed; separate transient loss, verified-but-unsupported and revocation, clear protected projections on route or authority loss, retry only explicitly; no polling, downgraded connection, replay or fallback. Re-pair via authorized details only; no request to reveal a secret or bypass a trust error. Live controls are hidden unless actually supported and authorized. At #193 `93d8c79840e2733141f901af4106c1ed882f6158400194adb30a02e63ae91b95`, foreground qualification was TLS and refusal of missing watch capability, not successful native live browsing or playback. This design must not be used to claim product capability or close independent live/Play readiness gates.

## Capture and data boundaries

**Capture eligible by construction:** clean Connection, More options and intro containing only built-in copy; dedicated simulation surface containing only authored sample data and mode header. Suggested native screenshot candidates: 01 Connection, 02 simulation sessions / changed queue and 03 sample library/detail, showing the visible simulated label on each simulated shot. Not a list of permissions granted to publish. Use ordinary OS capture on a real physical phone, actual candidate UI and system bars, with synthetic sample content and no private notification/profile data. Do not substitute boards, re-render screenshots, crop the mode label, inject fake live data, use external camera/recording or any workaround for protected screens. Store only the resulting eligible captures after checking contents; no screenshots collected here.

**Protected without exception:** real route, discovered names and counts, addresses, manual form (including empty form and keyboard), pairing, credentials, loading/error/denied/unsupported/revoked pages, sessions/queue/library/art and data-derived dialogs/toasts. Even synthetic fixtures do not make a live-path window eligible. Separate protected Activity/window entered with `FLAG_SECURE` before any content; never clear it to capture, repurpose one window between domains, or lift it on Back/return. Fail closed for unknown routes. Qualify multi-window, app-switch/Recents, transitions, process restore and task thumbnails, underlying surfaces and dialogs so secure data never enters unprotected rendering, view state, logs or capture.

## Accessibility and measured design contrast

Use native heading and selection semantics, readable labels and positions rather than color/icon alone, no redundant glyph descriptions, 48dp minimum hit targets, logical Back and focus restoration. Ordinary fonts scale and reflow without clipping; dialog focus order, keyboard insets and scroll remain native. Sticky mode header wraps as needed; no orientation lock. Screens use English copy; verify supported locales separately. On actual phones test 200% and other system font sizes, 320dp width, landscape, rotation, TalkBack and switch/key navigation, continuous mode label, one-time announcements, no reliance on swipe/drag, and real protected IME. The large-type boards indicate layout intent and are not literal Android 200% proof.

Measured ratios from opaque sRGB design tokens using WCAG relative luminance, light/dark respectively:

| Pair | Light | Dark |
|---|---:|---:|
| Primary text on canvas | 15.12 | 16.58 |
| Secondary text on panel | 7.72 | 8.23 |
| Secondary text on tinted card | 6.62 | 6.56 |
| Mode label on tint | 8.15 | 8.56 |
| Primary action text on fill | 7.57 | 14.12 |
| Control outline on canvas | 3.94 | 6.00 |
| Control outline on panel | 4.22 | 5.11 |
| Focus ring on canvas | 8.90 | 12.63 |
| Warning on tint | 5.72 | 8.78 |
| Trust error on tint | 6.21 | 7.41 |

Gate 2 must prove exact native output, live local-path behavior and negatives, absence of permissions/network or leaks in simulation, reset/exit isolation, and standard OS capture succeeds only on eligible windows. Treat verified rejection of protected capture as evidence without retaining protected pixels. No Play submission permission is implied by any gate.

These approved PNGs are frozen. See [provenance](PROVENANCE.md) for the original renderer digest and why it is not included here.
