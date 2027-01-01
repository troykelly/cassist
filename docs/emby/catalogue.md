# Emby read-only catalogue adapter

The [engine adapter](../../engine/src/emby.rs) accepts a trusted, provisioned
HTTPS origin and path prefix, explicit IP pin and TLS roots, expected server ID,
Emby user ID and device-issued user token. The caller must establish that binding
before constructing the adapter. This slice does not acquire or persist a token,
log in, log out, enumerate login users or accept LAN configuration. References
hold the identity of the exact in-process binding and an opaque source item ID;
they cannot be reused with another binding, including a replacement on the
same host. The future local API owns authorization, scoped stable application
IDs, cursor binding, presentation and deduplication across pages.

| Read | Public Emby contract and local policy |
| --- | --- |
| Identity | [Public system info](https://dev.emby.media/reference/RestAPI/SystemService/getSystemInfoPublic.html), checked without the token before each operation. Ignore advertised addresses. A mismatched ID retires the binding; TLS verifies the configured hostname. |
| Libraries | [User views](https://dev.emby.media/reference/RestAPI/UserViewsService/getUsersByUseridViews.html), `IncludeExternalContent=false`. The documented route does not paginate. Fetch one bounded result; do not silently truncate. |
| Item pages and collection discovery | [User items](https://dev.emby.media/reference/RestAPI/ItemsService/getUsersByUseridItems.html), with `ParentId`, `Recursive=false` and `Fields=ParentId`. Physical children and direct `BoxSet` discovery require a matching returned parent. Virtual membership in a collection, playlist or artist is unsupported. |
| Typed hierarchy | Request the expected child kind for a series, season or album. Validate the optional logical DTO IDs when present: a season needs a matching `SeriesId`, its episodes need both matching `SeasonId` and the series proven by the season listing, and a track needs matching `AlbumId`. The [pinned reference](https://swagger.emby.media/openapi.json) does not list these logical IDs as `Fields` values. Missing logical proof returns unsupported; contradictory IDs fail the page. A physical parent does not replace a missing logical link. |
| Search | For eligible library and physical folder references, first recheck the original view in the current authenticated view list. Use the documented recursive user-items query and validate hits with [item ancestors](https://dev.emby.media/reference/RestAPI/LibraryService/getItemsByIdAncestors.html), explicitly passing the bound `UserId` as well as its token. Ancestors must include the requested folder and original view, plus the hit's immediate parent if returned. Reject duplicates, self-ancestry and contradictory server IDs. Missing proof fails the whole page. An empty nested result instead validates the folder's ancestry under the view. Virtual scopes fail before requests; views that do not appear in provider ancestry cannot yield proven hits. |
| Detail | [User item detail](https://dev.emby.media/reference/RestAPI/UserLibraryService/getUsersByUseridItemsById.html), bound to the requested ID. Return projected metadata, chapter positions and variant-scoped audio streams. Keep variant IDs distinct from item IDs; the same stream index may occur in several variants. Top-level audio streams are descriptive only. |
| Resume | [User resume list](https://dev.emby.media/reference/RestAPI/ItemsService/getUsersByUseridItemsResume.html) and `UserData` on user items. Offsets retain nonnegative 100-ns ticks as integers; absent or negative offsets remain unknown. A marker, stream or variant does not establish seekability or playability. Re-read the selected detail before a later playback decision. |

The documented [token header](https://dev.emby.media/doc/restapi/User-Authentication.html)
is `X-Emby-Token`. Do not retry with other credentials, add a query key, send
media authorization, or follow redirects. An upstream 401 retires the local
binding; 403 and 404 both return unavailable, not an empty page or disclosure
that a hidden item exists. Errors contain categories and possibly an HTTP
status, not private URLs, tokens, headers, response bodies or serde diagnostics.
The wire layer does not project paths, required headers, artwork URLs or
stream URLs. A separate fresh connection is used for each request; the public
ID check can detect a replacement before a read but is not atomic with it.
Trust in the pinned, authenticated endpoint remains necessary.

This slice runs outside render. Per binding there is one in-flight operation
without a queue. An operation has one deadline (maximum 15 s), including all
network hops. Non-search reads send at most two GETs. Search requests up to eight
hits and at most eight sequential ancestor proofs, for at most eleven GETs including
identity, current views and query. Empty search takes three GETs at a view and four
at a nested folder. An extra TLS round trip per hit is the cost of checking scope
without retaining a cache. Separate reads are not a provider-atomic snapshot.
Each proof is capped at 64 KiB and 32 ancestors. No retries,
polling, extra dependencies or
catalogue cache. Identity JSON is capped at 16 KiB and catalogue JSON at 1 MiB,
with additional limits for views (256), pages (1–100), offsets (100,000),
search input (128 Unicode scalar values, no C0 or DEL), detail lists and projected strings. Normal browse
requests do not ask for images or heavy detail. Caps apply before or during
wire decoding where practical and owned results drop independently. Children,
collections, resume, search, and physical music album and track pages decode at
most the requested number of item models. An extra row returns a limit error
without decoding that row, even if its model is malformed. Oversized search
pages do not request ancestry. The bounded HTTP body still arrives in full.
The public ID check costs an additional TLS exchange and small envelope per operation;
this trade-off avoids accepting a cached identity on a later read. Offset pages
are not snapshots: duplicate IDs within one page or inconsistent counts fail,
but changes and ties between requests can cause gaps or repeats. The adapter
never fills pages via hidden extra requests. Callers should deduplicate across
pages by the engine-local binding and item ID and treat cursor navigation as a
live view, not a complete inventory.

Synthetic loopback TLS checks cover the reverse-proxy prefix and token placement,
identity changes, Unicode search and all-or-nothing scope proof, paging and collection discovery, item selection,
optional metadata, exact ticks, resume projection, redirects, response limits
and distinct categories for authorization and unavailability. They do not
establish behavior on any Emby version. The [parity matrix](parity.json)
remains open: latest items, global search hints, artwork, collection membership and edits,
playback negotiation/byte reads, queues, session reports and resume application
are not implemented here. No media service, device, external endpoint or real
account is required by the checks.
