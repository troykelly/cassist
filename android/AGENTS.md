# Android controller

Local discovery, pairing and control must work offline without registration or
payment. Keep media and provider credentials at the engine. Test browse, queue,
resume, reconnection and permission denial on-device. Use the verified Gradle
wrapper once created; run lint, unit and connected tests. Check TalkBack, large
text and landscape. Never put signing keys or SDK paths in source control.

Require [local-first WSS](../docs/ws-routing.md), including browsing. Verify
the selected local engine before remote admission; test return, cancellation,
stale messages and unconfirmed writes without replay. No REST fallback.
