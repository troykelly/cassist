# Android #11 / #194 — simulated connection Gate 1 review supplement

**PASS, as relayed by the lead on 2026-12-19:** Claude Opus 5.5 visual craft **8.3/10**; GPT-6.2 Sol usability **8.3/10**. Both reviewers opened **all seven** PNG boards. This was independent static design review, not native QA, release approval, or live product verification. The verdict and follow-ups below are lead-reported; no original reviewer transcript is asserted here.

## Preserve the reviewed version

[SHA256SUMS](SHA256SUMS) covers the seven reviewed PNGs. Do not overwrite or re-render them in place. The [design notes](README.md) and [provenance](PROVENANCE.md) describe the evidence. The original #11 (`15c50bd04f32a54874336e3f685afcb2ce721ede7f8d4ee65ac211adcd1cc5fc`) and #24 (`f26c60547d96ec1a60a0fbec408e1c33ef8d92d3b969cd5be8f765e38f919524`) design records and earlier review results remain intact. Evaluate the following corrections against **built** UI rather than treating the approved board pixels as implementation sign-off.

## Gate 2 corrections and verification

| Area | Correction | Evidence to seek |
|---|---|---|
| Queue selection | Remove navigation arrows from selectable rows; use selected/checked state, not color alone. Include the affected item label in feedback, confirmations and accessible action names. Make **Back to Sessions** visible on queue screens. | Select, move, remove and return; retain focus on the moved item, restore focus sensibly after removal, and announce an item-specific result once. Test populated and empty queues. |
| Icons and action emphasis | Use neutral, action-specific icons. Do not use trust/security or alert icons to imply connection trust, verified success or elevated risk for incidental sample states. In reset/exit, emphasize **Keep exploring** and default focus to it; destructive actions remain explicit and visually secondary. Treat Next/Previous page as secondary navigation, not the screen's principal action. | Native themes and TalkBack: inspect copy, icon roles, order, focus and actual cancellation and confirmation outcomes. |
| Paging and Back | Show **Page 1 of 2** and **Page 2 of 2** in the sample album. Only offer next/previous when those pages exist. Provide a neutral **Back** in Simulation options that returns to the invoking screen, not a sessions-only target. | Both pages, no phantom action at boundaries, correct return row/scroll and correct Back from options opened at different depths. |
| Spacing and constrained layouts | Keep **8–12 dp** between the persistent simulated-mode chip/banner and the heading. In compact landscape give a visible, non-color-only cue that more options are below, while mode remains visible. | Native 320 dp and landscape at normal and 200% font sizes; demonstrate scroll reachability without clipping or losing the label. Verify 48 dp targets, IME where relevant, TalkBack and focus. |
| Mode and pairing copy | Avoid an ambiguous **LAN only** label on offline simulation entry or simulation screens. Use explicit offline/simulated wording, never a live-status claim. For live setup say pairing details come **from your engine**; preserve trusted acquisition and verify origin/identity before sending a grant. | Fresh launch without permissions, public entry path, offline simulation, and separate protected live flow; never advertise unavailable live functions. |

### Device and capture proof still required

Render **both Android themes and every applicable state** on a real physical Android phone, including entry, simulation start, queue actions/empty state, browsing both pages, read-only detail, reset/exit/cancel, platform-constrained states and live recovery. Verify real navigation, configuration changes and recreation, state reset, no permissions/network/credentials/entitlements touched on the simulation path, and no transfer from real route to simulation.

Use ordinary OS screenshots only for explicitly safe neutral/simulated windows; simulated screenshots must retain the visible mode label. Inspect protected live renders on-device without recording their contents. For protected states, record only that capture is blocked/refused and check task thumbnails, transition, dialogs, overlays and IME for leaks. Maintain `FLAG_SECURE` on every protected window from before rendering; never clear it, reuse its window for capture, or collect protected pixels by another means. Public Play assets, app launch and claims about live capabilities are separate decisions.
