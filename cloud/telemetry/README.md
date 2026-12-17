# Opt-in diagnostics policy

This is a local consent gate and a pure ingress validator for issue #31. It is
not a Worker, portal, transport or storage service. The Apache-licensed
[engine policy](../../engine/src/telemetry.rs) does not import this commercial
component. See the [licence map](../../LICENSE).

## Consent and delivery

Each new local policy starts with registration and telemetry off. The choices
are independent; neither implies the other. Registration state does not confer
entitlement or change telemetry behavior. While telemetry is off, the engine
policy does not accumulate observations or invoke the sink. Enabling it starts
empty. Revocation clears the pending report synchronously and leaves registration
unchanged. Consent is not persisted in this slice; restart resets both choices.

The policy holds one volatile aggregate with two saturating counters. Nothing
is collected automatically: a future application must explicitly record just
these fault categories, outside the render path. A flush removes the aggregate
before it offers a nonempty report to a synchronous sink. Failure drops it;
there is no scheduler, retry, disk queue or replay. A future transport must
serialize dispatch with revocation, must not defer or retry an accepted offer,
and cannot recall bytes already sent. Transport cancellation and packet-level
behavior require separate end-to-end tests; the current tests observe synthetic
sink calls, not packets.

## Version 1 data categories

The binary body is exactly three bytes, in order:

| Byte | Value |
| --- | --- |
| 0 | Schema version `1` |
| 1 | Local render underrun count bucket |
| 2 | Local scheduler reset count bucket |

Each bucket is `0` for none, `1` for 1–3, `2` for 4–15, or `3` for 16 or more
since the previous flush or opt-in. An all-zero aggregate is not sent and is
invalid at ingress. This format has no extensible fields, IDs (including
installation, account or device IDs), timestamps, endpoints, provider fields,
headers, media or artwork. No source data is needed to create a report. The
validator takes bytes already bounded by the caller; it does not read request
bodies or assert a remote client's consent. Network metadata is outside the
body: a real endpoint must not log or associate transport metadata, request
identifiers or credentials with telemetry. Traffic is not claimed anonymous.

## Retention, access and release prerequisites

This slice persists nothing, exposes no endpoint and grants no staff access.
Local pending state lasts at most until flush, revoke or process exit. For a
future hosted slice, do not retain raw reports, request metadata or ingress logs.
A successor proposal must define and enforce a finite retention limit, deletion
and role-scoped access for aggregate statistics before any hosted target is
eligible for release. Do not attach ingress to registered accounts or billing.

Before activation, prove bounded request reads and validate the exact deployed
route in an isolated preview. Verify independent controls, offline startup,
revocation, network destinations, rejected malformed bodies, no media or IDs,
and no prohibited storage or logs. Fail closed on validation or privacy-check
failure; the delivery target must automate disabling ingress and verification
without affecting local playback. The [release policy](../../docs/releases.md)
requires authorised publication; this slice adds no deployable target.

## Cost and limits

The [cost probe](../../engine/tests/telemetry_cost.rs) measures a no-call
baseline and record-and-flush pairs with a synthetic in-process sink. Three
Rust 1.100 release runs under the ARM64 lab (LinuxKit 7.0.14, CPU 0, 512 MiB
address-space cap, 10 million iterations per mode) measured 0.55–0.62 ns per
baseline iteration, 0.84–0.88 ns with consent off, and 6.00–6.16 ns with consent
on. Each run made zero offers with consent off. Peak process RSS was
11,140–11,208 KiB for the whole three-mode process, not a per-mode delta. This
slice adds no render-path calls; the no-call mode models the absence of a
telemetry call rather than a distinct baseline binary.

The policy occupies 4 bytes on that target and allocates no heap memory. Each
nonempty offer carries 3 body bytes before transport overhead. In three tight
loops with preallocated inputs on the same host, Node 26.15 validation took
6.79–7.28 ns for a valid body and 4.23–4.80 ns for an oversized body. The
validator returns a fresh pair of scalar values only on success. These are
microbenchmarks, not cycle, physical Pi, warm Worker, allocation-profile or
on-wire measurements.

## Local tests

From the repository root:

```sh
cargo test -p cassist-engine --test telemetry
cargo test -p cassist-engine --doc
node --test cloud/telemetry/policy.test.mjs
```
