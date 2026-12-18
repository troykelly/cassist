# Emby Server API parity baseline

This is the public contract inventory for [issue #23](https://github.com/troykelly/cassist/issues/23). The [matrix](parity.json) describes the local user workflows the issue requires, not every Emby Server operation. All rows remain **not implemented** as complete workflows. The [read-only catalogue adapter](catalogue.md) covers a subset with synthetic tests; no Emby server versions have been tested. A working stream alone does not close parity.

## Reference and scope

- **Pinned API artifact:** the [official public Swagger JSON](https://swagger.emby.media/openapi.json), advertised version **4.1.1.0**, SHA-256 in the matrix. The digest identifies the raw response bytes and is not a claim of server conformance. The artifact's `servers` metadata contains an untrusted address: it is inert input, ignored by the checker and never used for routing, requests or authentication. Its presence does not invalidate the official artifact.
- **Server conformance target:** the official [stable release 4.10.3.0](https://github.com/MediaBrowser/Emby.Releases/releases/tag/4.10.3.0). The older public artifact is a route baseline, not the schema of this release. The [developer REST reference](https://dev.emby.media/reference/RestAPI.html) and prose guides add context but are not pinned to the target release. Verify disagreements on the selected release before enabling support.
- **Parity boundary:** local per-user library, search, item metadata, collection, queue, playback, tracks and resume workflows. Keep collection edits and persistent playlist edits separate from automatic playback. Emby Connect, admin/library provisioning, plugins, Live TV and live-stream open/close, downloads/sync, server-side delivery controls for other clients, and metadata scraping/editing are outside this issue's baseline. The exact operation set excludes public login-user enumeration (`GET /Users/Public`) and optional `HEAD` probes; the baseline uses explicit username entry and `GET` for byte delivery. Unsupported codecs or track delivery, video presentation beyond the audio-first MVP, and nonseekable sources must not look supported. Do not silently exclude an issue workflow due to an API gap: keep its row open and record the capability limit.

The pinned Swagger and developer docs disagree on permissions and DTOs. Use the restrictive policy in the matrix, not anonymous probes or privilege escalation. Keep these differences open until verified on 4.10.3.0:

- **Login and user tokens:** the guide uses `Username` and `Pw` for login; the pinned DTO also lists `Password` without establishing that it can replace `Pw`. The pin declares `X-Emby-Authorization` for client identity, while the guide shows `Authorization` with the `Emby` scheme. For subsequent requests the guide uses `X-Emby-Token`; the pin describes an HTTP bearer scheme with an Emby-format value. Do not infer interchangeable headers or password fields, send both fields, or silently try another credential format.
- **Media:** the newer [PlaybackInfo reference](https://dev.emby.media/reference/RestAPI/MediaInfoService/postItemsByIdPlaybackinfo.html) lists `DirectStreamUrl` and `AddApiKeyToDirectStreamUrl`; the pinned schema has neither. Validate any negotiated URL and its auth requirements on the target. An upstream key hint does not authorize copying tokens into URLs, applying a static API key, or forwarding credentials to another origin. On an unrecognized credential requirement, fail closed. Do not interpret omitted auth on views and byte routes as public access.
- **Reporting:** the [check-ins guide](https://dev.emby.media/doc/restapi/Playback-Check-ins.html) describes `EventName` but not a seek-specific value; the pinned progress DTO does not list `EventName`. Do not invent one. The guide also describes stop as reusing the start payload, while the pinned stop DTO has distinct fields (`Failed`, `NextMediaType`) and excludes start/progress fields such as `PlayMethod` and `IsPaused`. Verify accepted fields, statuses and persistence independently; do not infer a response body from a missing or generic `200` description.
- **Tracks and playlists:** audio-only output cannot present subtitles. Report that limitation without interfering with audio. Keep persistent playlist move unsupported until evidence distinguishes entry IDs from media IDs and verifies index behavior with duplicate media.

## Local ownership and check-ins

Use the engine for source identity, authentication, negotiation, media reads and Emby reports. Bind tokens to the configured origin and base path, verified server ID, user and device. Do not learn a credential destination from an embedded reference server, `LocalAddress` or `WanAddress`. Use authenticated TLS for credentials because the protocol sends `Pw` unhashed. Keep credentials, source URLs, provider-supplied headers and raw responses in the engine; do not log them or expose them to controllers, receivers or cloud services. Validate negotiated URLs, manifests and redirects before issuing requests. Do not send Emby authorization outside the configured origin and approved path scope. Provide only bounded typed results and opaque references to the controller. LAN artwork stays local. Only the [protected asset service](../remote-browse.md) may carry separately authorised engine-derived renditions, never source files. See the [architecture](../architecture.md#trust-boundary) and Emby's [authentication guide](https://dev.emby.media/doc/restapi/User-Authentication.html).

Keep the local engine generation, Emby `SessionId`, negotiated `PlaySessionId`, media source ID, queue occurrence and library item ID separate. The intended progression is:

1. Resolve the item and any resume offset, negotiate a playable source and prime the engine. Send no start for a queue edit, request, buffering, or cancellation before actual playout.
2. At the first eligible presentation, record a start intent with the actual play method and presented content position. Progress uses the shared synchronized timeline, not a receiver's fastest clock or bytes fetched. Pause or starvation freezes the content position even if the output timeline advances in silence.
3. Report approximately every ten seconds and after effective player changes. For seek, report the first qualifying position after the discontinuity, including backward jumps. Track server acknowledgment separately from local progress. Serialize intents for a playback generation and bound the pending work.
4. Stop periodic progress on termination. Report final presented position for an owned started playback, then release its transcode resources as applicable. Local stop must not wait for Emby. A dropped reply means unconfirmed server state, not success or guaranteed failure. Do not replay obsolete progress or stop into a replacement session.

A reporting failure is distinct from lost playout. Engine policy must bound memory, retries, pending updates and per-request work, without adding receiver-count-dependent provider reporting. No production code or request overhead changes in this slice; the offline checker reads only the small local matrix.

## Maintenance and evidence

Run from the repository root with Python 3:

```sh
python3 docs/emby/check_parity.py
python3 -B docs/emby/test_check_parity.py
```

Optionally confirm all inventoried method/path pairs, selected payload/auth/status facts and the pinned digest against official bytes. This reads documentation only. The checker does not resolve OpenAPI references over the network, use embedded server addresses, or contact a deployed Emby instance:

```bash
set -o pipefail
curl -fsSL https://swagger.emby.media/openapi.json |
  python3 docs/emby/check_parity.py --reference-stdin
```

If the digest changes, review the upstream artifact, reconcile operation and contract changes, and update the pin deliberately. Do not commit its raw bytes. The offline guard checks the exact capability and method/path sets, required behavior IDs, citations, and the absence of unsupported status claims. Its prose heuristic flags blank, very short, repetitive and common placeholder text. It cannot determine whether prose is correct, complete or relevant; that still requires review and contract tests. Checker tests mutate matrix data and use synthetic OpenAPI objects. They are not semantic or runtime tests of Emby and do not implement an Emby client. The root check and CI run both offline commands, without fetching the upstream reference.

Treat the row's `obligations` keys as stable acceptance IDs. Contract tests must use original synthetic payloads, deny cases and fault injection. Before a later status change, extend the guard to require traceable implementation and per-obligation test evidence; differentiate synthetic passes from authorized server runs. A sanitized conformance result records server version, candidate SHA, obligation ID(s), date, role category, pass/fail, and any unsupported condition without hostnames, credentials, media, library data, packet logs or captured responses. Leave gaps open where anything required is unimplemented, unverified on target, or unsupported. Changes to the baseline, contract, and evidence belong in the same review.

## Upstream terms

The [Emby Terms of Service](https://emby.media/terms.html) reserve rights in docs, software and marks and restrict the use and redistribution of Emby software. The [Emby Software License](https://emby.media/license.html) also applies when obtaining or installing the software. Public availability is not permission to redistribute documentation or bundle upstream software. This slice uses original analysis, facts about wire identifiers and source links; it imports no upstream code, generated client, schema, assets or copied descriptions. Cassist's original documentation and matrix are [CC BY 4.0](../LICENSE): credit cassist contributors, link the licence and identify changes. The CC BY notice does not cover Emby content, marks, documentation or software. See the [repository licence map](../../LICENSE) for repository tooling. Obtain separate clearance before any software redistribution or use of a new third-party component; this inventory grants no rights to Emby marks, software, hosted services or media.
