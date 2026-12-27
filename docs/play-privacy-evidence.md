# Google Play privacy: source inventory and publication gates

**Internal review draft.** Baseline: `93e102b72f4fa47d92d585fabe8c4d095c74d96b01d524969474f63d9e0c9490`
([PR #194](https://github.com/troykelly/cassist/pull/194)). Pair this with the
[English privacy draft](privacy-policy.md). The baseline is not a Play
artifact. This inventory separates source behavior from future requirements;
it is not a completed Data Safety form or a live service audit.

## Android software and flow inventory

The baseline contains seven SDK-independent production Java classes under
[the controller source](../android/app/src/main/java/app/cassist/android/).
They use JVM standard libraries, including sockets, TLS, and a private bounded
wire parser. There are no third-party Android runtime imports in these classes.
The JVM checks use synthetic loopback and a Rust engine fixture; they do not
qualify Android platform behavior. The baseline has no Android app manifest,
Gradle app build, resolved Android dependency graph, or signed app bundle.
Android permissions, SDK versions, native or transitive libraries, backup,
Keystore, and platform egress therefore remain **unverified**, not absent from
an eventual release. The private portal's dependency inventory is not an Android
SDK inventory. Do not use non-ancestor prototypes or test tools as release evidence.

| Flow | Data, destination, and purpose | Source evidence and limit |
| --- | --- | --- |
| Pairing inputs and direct session | A caller supplies the engine address, pin, expected engine instance, bearer, and a socket bound to the chosen local network. The code verifies the TLS peer pin and exact subject alternative name before it sends the bearer to the engine. | [Direct session and socket](../android/session-watch.md). In-memory controller authority only. Android discovery, pairing UI, credential persistence and permission handling are not implemented here. No cloud dialing or REST fallback. |
| Playback and queue | Session and playback status, observed position, queue/source references and revisions arrive from the paired engine. Explicit move/remove sends the selected entry, revision and command key back to that engine. | [Session watch](../android/session-watch.md), [queue commands](../android/queue-commands.md). No automatic write replay. No claim about an actual Android display lifecycle, crash logs, or engine retention. |
| Library and provider data | An explicit request over the same connection retrieves a bounded page of provider projections, labels, opaque navigation references/cursors and, when negotiated, limited Emby Audio detail. The engine, not the controller, contacts the configured source. | [Library adapter](../android/library.md). Current pane data is held in memory; no speculative fetch, artwork fetch, provider credential transfer by the controller, or direct provider connection. Engine and external provider retention must be assessed separately. |
| Remote sign-in and registration | No Android browser OAuth, cloud session or registration in these sources. The planned Aperim Identity flow would provide a validated issuer/pairwise subject scoped to the approved environment and RP group; Cassist session issuance and role, device, tenant and subscription authority are separate. | [Identity contract](identity-contract.md), [private portal adapters](../cloud/customer/README.md), [remote control policy](../cloud/backend/remote-control/README.md). Verify actual client registration, recipients and records before disclosure. |
| Private portal session authority | The offline SQLite proof issues and checks local sessions. Its pinned authority scope is separate from the matching opaque subject stored with the session. It stores digests of the browser binding and bearer, not their raw values; the proof does not persist provider codes/tokens or raw cookies. A session row stays at most one day after the session has ended. | [Private SQLite session proof](../cloud/customer/portal-session.md#proof-and-ownership). Exact logout clears subject and browser digest at once. New sign-ins delete ended sessions, and one alarm deletes the rest within a day after their end, also when nobody signs in any more. Not covered: Cloudflare's recovery copies of up to 30 days. Neither local logout nor expiry implements account deletion, provider-session revocation or tenant revocation. Tested locally only: no hosted store and no claim of physical erasure. |
| Simulated player | Added after the baseline. A clearly labeled player with made-up folders and tracks, on the page "About this app" while no player is paired; no start page shows it. No credentials, real devices, network, storage or entitlements. | [Simulated player](../android/simulation.md). Tests cover its behavior on the JVM. It was tried by hand on an emulator without a network. Qualify the exact release bundle as specified below. |
| Remote browse, artwork, and previews | The planned paid remote service would process limited catalogue display data and engine-derived still artwork through Cloudflare after explicit engine registration and per-library enablement. No playback or provider credentials through cloud. Future bounded Android-only video previews are a separate scope, not an Audio MVP data flow. | [Remote browse design and cache limits](remote-browse.md). Adapter and storage tests are not live processing or a retention guarantee. Verify rights, recipients, access, retention and purge before any activation. |
| Payments | No checkout, app purchase or payment credentials in the Android source. Private offline Stripe verification accepts bounded authenticated snapshots and yields event type plus event, customer and subscription references for reconciliation. | [Stripe verifier scope](../cloud/customer/README.md#private-stripe-event-verification). No live route, account linkage, payment or entitlement authority, processor retention claim, or proof of Play-compliant purchase flow. |
| Diagnostics | No Android analytics or network sender found in these classes. Engine registration and telemetry are independent and off by default. The policy holds a volatile aggregate of two coarse fault counts and drops pending reports on revocation. | [Telemetry policy](../cloud/telemetry/README.md). No automatic collection, persistent consent, live ingress, or retained reports in this slice. A future transport has network metadata even if its body has no identifiers; verify it and any platform/provider logs. |
| Site and support | The repository specifies hosting and support targets. | [Public site scope](../cloud/landing/README.md), [support scope](../cloud/support/README.md). These do not establish a verified policy URL, working privacy contact, support-record practice, or external deletion workflow. |

## The app today

The table above describes the old baseline. The app has since got a manifest, pairing, storage and screens.
[android/play](../android/play/README.md) has its release build and the proposed answers for the forms. The
[privacy policy](privacy-policy.md) describes this app. Its sentences rest on `PairingFile`, `PairingClient`, `WatchSocket`,
`PlayerLink` and the data extraction rules in [the app](../android/app/src/player).

## Publication gates

1. **Qualify the exact app bundle.** Record the version/commit and reviewed build
   output. Inspect its merged manifest, permissions, SDK/runtime and native
   dependency inventory, storage, backup, logs, and every destination. Verify
   observed data and failures on Android using synthetic data. Compare offline
   paired use, revoked access, and opt-ins and cloud failure where applicable.
   Check distributed variants and SDK behavior. Do not equate LAN transfer with
   exclusively on-device processing. Evaluate collection, sharing, and any
   exceptions independently under [Play Data Safety](https://support.google.com/googleplay/android-developer/answer/10787469?hl=en);
   encryption in transit alone is not evidence for an exemption. Do not guess
   the live Console answers.
2. **Qualify the simulation separately.** On the exact app bundle, demonstrate that every
   user without a paired player can enter, restart and leave a clearly labeled simulation.
   Compare behavior with and without network access. Trace network and device-discovery
   activity; require none from the simulation. Require made-up folders, tracks and playback
   state only, with no credential lookup, account or entitlement check. Verify that entering,
   restarting and leaving cannot copy identifiers, data or commands in either direction
   between the simulation and a real connection. Do not declare this behavior supported
   based on the documentation alone.
3. **Finish and verify the policy.** Confirm the release data categories,
   purposes, recipients, safeguards, actual retention/deletion practices and a
   working privacy contact. Include support records, provider/service roles,
   logs, replicas and backups as applicable. Confirm the operator name agrees
   with the listing or identify Cassist as the app. Under [Play User Data policy](https://support.google.com/googleplay/android-developer/answer/10144311?hl=en),
   use an active, public, non-geofenced, non-editable, non-PDF URL and provide the
   link or text in the app. Use stable HTTPS English HTML and verify access
   without sign-in; approve the exact policy and declaration together. This
   Markdown draft is not that URL and does not authorize a release.
4. **Decide and verify account deletion by route.** Local pairing alone does
   not create a hosted account. For a LAN-only bundle, prove that no app account
   creation or app-directed web signup exists and answer the Console questions
   accurately. If the release offers account creation, including via a linked
   web signup, make the deletion request discoverable in-app and available at
   a functional external resource identified with Cassist and accessible
   without the installed app. Treat deleting the account and associated data
   as distinct from logout, deactivation, unpairing, subscription cancellation,
   and deletion of a separate provider identity. Verify the request, authority
   revocation, downstream deletion and any stated exceptions for retained data;
   make the applicable timelines and reasons clear. See [Play account deletion guidance](https://support.google.com/googleplay/android-developer/answer/13327111?hl=en).
5. **Keep inactive processing out of the release claim.** Approve each optional
   flow and its limits before activation. Confirm actual data, account and rights
   lifecycle for Identity and Cloudflare, including enforceable hosted session
   retention and erasure during inactivity and across restore; qualify
   end-to-end purge for any remote cache; and define finite retention and
   access for any telemetry aggregates. Verify the chosen subscription access and purchase/link flow
   against [Play Payments policy](https://support.google.com/googleplay/android-developer/answer/9858738?hl=en)
   before exposing it. Private code and synthetic tests do not authorize live
   processing. Follow the [release policy](releases.md) for delivery, verification
   and recovery. [Android issue #11](https://github.com/troykelly/cassist/issues/11)
   and [delivery issue #35](https://github.com/troykelly/cassist/issues/35) are
   separate from this review draft.

## For the policy of the hosted services, not of the app

For the planned sign-in to the customer portal the design is: the record of a sign-in
holds an identifier of the account and no name or e-mail address. It ends after one day at
most, or at once when the person signs out, and is deleted within one more day.
For a customer with a plan, Stripe also gets a random number for the customer and a
one-way digest of that identifier, so that the plan can be found again. That policy
must also name how people can ask for access, correction or deletion.
