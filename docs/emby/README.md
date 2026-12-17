# Emby Server API parity baseline

This is the public contract inventory for [issue #23](https://github.com/troykelly/cassist/issues/23). The [matrix](parity.json) describes the local user workflows the issue requires, not every Emby Server operation. All rows are **not implemented**. There are no synthetic adapter passes or tested server versions. A working stream alone does not close parity.

## Reference and scope

- **Pinned API artifact:** the [official public Swagger JSON](https://swagger.emby.media/openapi.json), advertised version **4.1.1.0**, SHA-256 in the matrix. The digest identifies the raw response bytes and is not a claim of server conformance. Do not use any server address advertised in that artifact.
- **Server conformance target:** the official [stable release 4.10.3.0](https://github.com/MediaBrowser/Emby.Releases/releases/tag/4.10.3.0). The older public artifact is a route baseline, not the schema of this release. The [developer REST reference](https://dev.emby.media/reference/RestAPI.html) and prose guides add context but are not pinned to the target release. Verify disagreements on the selected release before enabling support.
- **Parity boundary:** local per-user library, search, item metadata, collection, queue, playback, tracks and resume workflows. Keep collection edits and persistent playlist edits separate from automatic playback. Emby Connect, admin/library provisioning, plugins, Live TV and live-stream open/close, downloads/sync, server-side delivery controls for other clients, and metadata scraping/editing are outside this issue's baseline. Unsupported codecs or track delivery, video presentation beyond the audio-first MVP, and nonseekable sources must not look supported. Do not silently exclude an issue workflow due to an API gap: keep its row open and record the capability limit.

The pinned Swagger and developer docs disagree on some permissions and DTOs. For example, `/Users/{UserId}/Views`, byte routes and the login authorization header do not have consistent declarations across sources. Use the restrictive policy in the matrix, not anonymous probes or privilege escalation. The [check-ins guide](https://dev.emby.media/doc/restapi/Playback-Check-ins.html) describes `EventName`; the pinned progress DTO does not list it. Do not guess an undocumented seek event or assume that pinned `200` descriptions specify the exact response body for each no-content write. Verify accepted fields, statuses, permission boundaries and effects on 4.10.3.0. Preserve unresolved differences in the relevant rows until verified.

## Local ownership and check-ins

Use the engine for source identity, authentication, negotiation, media reads and Emby reports. Treat base URL and server ID as separate from the user and device identity. Keep the credentials, source URLs and raw provider responses at the engine. Use trusted transport for authentication because `Pw` is not hashed by the protocol. Validate resolved destinations, including manifest contents and redirects; never apply provider authorization to another origin. Provide only bounded typed results and opaque references to the controller. Any LAN artwork delivery stays local; no cassist cloud byte path for media or artwork. See the [architecture](../architecture.md#trust-boundary) and Emby's [authentication guide](https://dev.emby.media/doc/restapi/User-Authentication.html).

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

Optionally confirm all inventoried method/path pairs and the pinned digest against official bytes. This reads documentation only, not a deployed Emby instance:

```bash
set -o pipefail
curl -fsSL https://swagger.emby.media/openapi.json |
  python3 docs/emby/check_parity.py --reference-stdin
```

If the digest changes, review the upstream artifact, reconcile operation and contract changes, and update the pin deliberately. Do not commit its raw bytes. The offline guard checks required workflow and behavior IDs, key routes, citations, and the absence of unsupported status claims. Its tests mutate matrix data and use a small synthetic schema; they do not implement an Emby client. The subtree-only slice does not wire these commands into `bin/check` or CI.

Treat the row's `obligations` keys as stable acceptance IDs. Contract tests must use original synthetic payloads, deny cases and fault injection. Before a later status change, extend the guard to require traceable implementation and per-obligation test evidence; differentiate synthetic passes from authorized server runs. A sanitized conformance result records server version, candidate SHA, obligation ID(s), date, role category, pass/fail, and any unsupported condition without hostnames, credentials, media, library data, packet logs or captured responses. Leave gaps open where anything required is unimplemented, unverified on target, or unsupported. Changes to the baseline, contract, and evidence belong in the same review.

## Upstream terms

The [Emby Terms of Service](https://emby.media/terms.html) reserve rights in docs, software and marks and restrict the use and redistribution of Emby software. The [Emby Software License](https://emby.media/license.html) also applies when obtaining or installing the software. Public availability is not permission to redistribute documentation or bundle upstream software. This slice uses original analysis, facts about wire identifiers and source links; it imports no upstream code, generated client, schema, assets or copied descriptions. The [repository licence map](../../LICENSE) applies to cassist's own work only. Obtain separate clearance before any software redistribution or use of a new third-party component; this inventory grants no rights to Emby marks, software, hosted services or media.
