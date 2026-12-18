# Public local API

Specify contracts before handlers. Use OpenAPI for HTTP and document event
ordering, clock units, idempotency, cancellation, capability negotiation and
RFC 9457 errors. Keep playground assets local, with synthetic examples and an
explicit confirmation for state changes. Test compatibility with generated
clients and deny cyclic graph edits atomically. Never embed a cloud credential.

Follow [app routing](../docs/ws-routing.md). Specify versioned WSS bindings
before app handlers; HTTP operation examples are not an app fallback.
