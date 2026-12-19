# Local pairing redemption

The SDK-independent `PairingClient` runs one explicit v1 pairing redemption on
a caller-selected bound LAN network and address. The caller must already have
authenticated the complete envelope via an independent trusted handoff. NSD,
deep links and raw QR input do not authenticate a handoff. The client rejects
noncanonical origins and currently fails closed for IDNA A-labels. It supports
default HTTPS port syntax for redemption; this does not change the separate
session owner's binding requirements.
The supplied factory must promptly create an unconnected socket on the chosen
network, without implicit resolution or connection. The caller independently
owns address vetting and the lifecycle of that network binding.

The worker makes a full pinned TLS handshake and validates the exact origin
SAN before transmitting the grant via the fixed pairing POST. It never uses a
proxy, redirect, default network, cookies or REST data fallback. Only ambiguous
transport or explicit 429/503 responses can retry inside the same affirmative
exchange with the same grant and nonce, at most 60 seconds from first send. A
retryable status requires a complete, valid numeric `Retry-After` header; a
missing, malformed or truncated hint stops the exchange. A valid 403 is
terminal. Closing on network or foreground loss cancels the
socket and any delayed retry; a potentially committed request can be uncertain
and must be reconciled through trusted administration, not a fresh nonce.

The result is a credential receipt, not a session. No grants, nonce or receipts
are written to disk; this is not a claim of JVM heap zeroization. A future
platform caller must protect the bearer/pin at rest and discard stale receipts
after any handoff or selected-network change. A v1 receipt may contain the
issuing service's canonical `engineInstance`, authenticated by the pairing
connection. An explicit session startup can use that value to verify both the
hello and capabilities; the pairing worker never starts a session. Older
receipts with no instance remain credential-only and may not bind by adopting
the hello. A present malformed instance is uncertain. There is no stored
Android credential, trusted-handoff UI, or background re-pair on 401.
The fixed credential expiry is returned as supplied by the pinned engine; the
engine enforces expiry. This client does not qualify device wall-clock accuracy.

The JVM pinned TLS fixture checks same-request recovery after loss and physical
cancellation, accepts legacy receipt omission, and rejects malformed anchors.
The real Linux foreground fixture passes only an unconsumed envelope to Java.
It rejects wrong pin and reuse, and exercises the issued bearer and anchor
through WSS startup, then rejects stale identity across restart. These checks do not
qualify Android Conscrypt, permissions, lifecycle adapters or secure storage.
