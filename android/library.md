# Direct library adapter (not a user-visible screen)

The foreground LAN connection also owns one library browse pane. It supports an explicit provider list, provider roots, children, back navigation, and next-page request. No new socket, HTTP fallback, polling, speculative read, provider URL/credential, artwork fetch, or write is used. Capability admission requires `providerLibrary: available`; the pane also refuses navigation if the selected provider does not advertise `browse: available` or the item does not advertise `children: available`. Unknown or unavailable state is not a retry override.

The read lane continues processing list/detail watch events while a provider read is in flight. The app holds one correlated request credit and a bounded serial send lane; it rejects additional intents instead of queuing catalogue work. Local cancellation retires the pane generation immediately, sends a bounded `cancel` for an admitted request, and consumes its eventual terminal frame without publishing it. A lost, late or invalid wire result closes the shared connection rather than replaying it. Results also validate closed projection shape, matching provider and parent, distinct IDs, and progression of an opaque cursor. The pane retains only one page of rows (32), a bounded ancestor stack, and bounded IDs/cursors to detect cycles or repeats within a single traversal. After a cursor failure, only explicit navigation can start a fresh traversal.

Navigation methods are foreground-only internal APIs. The future UI owns the display lifecycle: render only on the Activity thread after checking the current owner and view generation; clear displayed rows before reset/route change, do not retain or persist IDs, labels or cursors across connection closure, and never interpret a browse reference as a selection or playback grant. No UI registration occurs in this slice.

## Qualification

- `android/check-watch` tests the watch socket and adapter validation against malformed or stale projections.
- `android/check-library-engine` uses the actual Java transport and Rust LAN service with a synthetic TLS upstream. It verifies that inactivity and provider enumeration make zero upstream calls; explicit paging yields 32 then 1 item; a changed catalogue expires the old cursor; a stalled read does not block a watch ACK; and cancellation and revocation discard results. This check must fail if the server does not advertise browse/children support. HTTP is used only by the separate fixture owner to arrange state, never by the Java reader.
- The producer capability correction merged in #127. Older engines that advertise `unavailable` fail at the capability gate; the adapter does not bypass it.

This is neither a standalone Android library nor Android/device qualification. User-visible screens still require approved navigation and reviewed WSS search, detail, and selection semantics. This change adds none of those, and does not replace playback controls.
