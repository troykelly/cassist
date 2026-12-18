# Audiobookshelf book browse

The engine adapter can request one authenticated, minified book page with
native title, author (first–last), publication-year or added-date ordering in
either direction. A request may have one native predicate: genre, author,
series, narrator, language, publisher, publication decade or account progress.
It validates response scope, paging and echoed query, and checks exact value
membership where minified rows carry it. For author, series, narrator and
progress it relies on the upstream predicate, not a reconstructed match from
display strings. Offset pages can change as the upstream library changes;
these offsets are not public cursors or snapshots.

Category suggestions are only observed values from the returned authorized
rows. They include genre, language, publisher and numeric publication year and
decade, without counts or completeness claims. The page's total is upstream's
result total for that request, not a count attached to each suggestion. An
explicit relationship lookup can get structured authors, series and narrators
for one authorized item. There is no automatic detail fan-out: minified
display credit strings cannot reliably recover IDs or split names.

Do not use the upstream library-wide `/filterdata` result for suggestions.
[ABS v2.39.0's controller](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/controllers/LibraryController.js#L879-L887)
calls a [library-keyed, not user-keyed, inventory](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/utils/queries/libraryFilters.js#L451-L480).
Use the [item query](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/utils/queries/libraryItemsBookFilters.js)
and the [item permission check](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/controllers/LibraryItemController.js#L40-L58)
instead. The future HTTP layer must bind values, offsets and resource IDs to the
authorized account and scope; do not accept raw provider IDs as public facet
tokens or log provider metadata and queries.

Publication and added dates are separate. Missing or malformed publication
year has no year or decade suggestion; upstream determines sort placement.
Upstream determines title normalization and collation. No alphabetical jump,
exact-year native filter, combined filters, tag, podcast/episode, search or
Continue Listening support is advertised by this adapter slice. No playback,
progress writes or render-path work is performed by these methods.
