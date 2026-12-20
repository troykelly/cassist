# Shared external broadcast clock

This is the engine correlation increment of [issue #74](https://github.com/troykelly/cassist/issues/74), not a supported network audio endpoint. The correlation core does not send packets, open clock devices, read or step host clocks, implement a PTP protocol or control a servo. The separate Linux sampler below can read clocks. The same `BroadcastClock` instance and opaque epoch gate RX placement and TX presentation references for one programme. The programme itself is never moved, reseeded or stopped by this component.

| Identity family | Intended adapter | Qualification input, not an implementation claim |
| --- | --- | --- |
| AES67 PTP | AES67 media clock | IEEE 1588 PTPv2 media profile precisely matched to the negotiated stream |
| RAVENNA PTP | RAVENNA | Actual negotiated PTPv2 profile/transport/domain; not inferred from an AES67-compatible media format |
| SMPTE ST 2059 | ST 2110 professional media | ST 2059-2 profile and associated media-epoch handling |
| IEEE 802.1AS/gPTP | AVB/TSN or Milan | Matching 802.1AS profile/domain and link timing; never substitute UDP PTP |

The profile enum is a conservative boundary, not a conformance matrix. Required adapter inputs are a profile, its domain number, grandmaster identity and a backend time-base generation incremented on discontinuities even if the grandmaster stays the same. Compare complete identity; simultaneous independent RX/TX can share this reference only if the adapter has proven a common profile, timescale and frame phase. No silent conversion between domains. For RTP, negotiate the phase/rate binding outside the core (for example via applicable [RFC 7273](https://www.rfc-editor.org/rfc/rfc7273) signalling); check timeline, SSRC and source/stream generation separately, then refresh the reference from qualified clock evidence before it leaves the bounded window. Never rebase from packet arrival. A 32-bit timestamp alone cannot identify a full wrap; the adapter must enforce its stream continuity and packet age, including old packets whose low bits alias a current timestamp.

## Admission and failure semantics

1. Arm at the current monotonic instant, then present two distinct, recent correlations spaced by at least the configured minimum. The backend must obtain these from a common clock capture and the programme scheduler, and report trustworthy lock, traceability and phase uncertainty. Never pass raw peer flags or timestamps off as backend evidence. Every sample in the epoch must match identity, advance the programme and network clocks, and fit the configured rate against monotonic time. The latest sample must also fit the fixed epoch mapping within the phase budget; do not cumulatively re-anchor to hide a slow walk. The caller provides consistent integer nanoseconds from a nondecreasing monotonic clock, independently of the external epoch.
2. TX maps a programme frame to nearest integer network nanoseconds. RX inverts the same reference to the nearest programme frame. Mappings are fixed in the epoch, epoch-bound, checked for representability, and allowed only from the first correlated frame and within the configured window of the latest sample. RTP wraps modulo 32 bits with signed nearest extension about a live stream reference; the exact half-cycle is ambiguous and the configured window is strictly smaller than a quarter cycle. RTP ticks must equal programme frame rate in this slice. TX send lead time, host/NIC send-clock translation, RX jitter and deliberate playout delay are separate adapter concerns.
3. The configured error budget must cover measurement error, integer rounding and conservative drift over observation age and mapping horizon. A bounded observation rate is not proof of clock behaviour between observations: the backend must report tracking loss/steps immediately, including when a failure cannot be represented as a correlation, by calling `suspend`. There is no holdover after lock loss or expiration; budget and sample freshness remain configurable within hard limits. Recoverable reordered/duplicate sampling does not refresh freshness. Incompatible identity, failed traceability, phase/rate step, time regression or expiry suspends both directions. Delayed work with an old epoch cannot invalidate or use the new epoch.
4. Quarantine ingress and discard unsent scheduling work on suspension; handle or cancel already submitted device work as the backend permits. Re-arm explicitly and re-preroll at or after the running programme position. A rearmed binding cannot rewind the core's last accepted programme correlation. New mappings never retroactively validate old packets or change existing programme timestamps. Bursts, fades, silence and seeking still use the engine's continuous timeline. Qualified means eligible to map, **not** verified audible synchronisation or actual playback.

## AES67 follower admission, not hardware lock

[`ptp::Admission`](src/broadcast_clock/ptp.rs) narrows the existing correlation
API to 48 kHz AES67 PTPv2 follower evidence. This is an **in-process trust
boundary**, not a collector or authentication mechanism. Never build captures
from client messages, SDP, peer flags or readouts from independent instants.
Only a trusted collector and the programme scheduler together can provide:

- A specific interface index, PHC index, collector generation, matching
  profile, domain, grandmaster and time-base generation. Rotate the collector
  generation on namespace, link, device, collector or scheduler replacement,
  even if numeric indices match. Rotate the time base on steps.
- Hardware timestamping, locked follower state, PTP timescale and both time
  and frequency traceability at the instant of capture. No holdover. A
  simultaneous programme frame latch and PHC TAI reading must be bracketed
  in the same monotonic domain used for all calls. Neither a render head nor
  an unconverted raw/real-time clock reading is such a latch.
- Conservative nonzero clock and latch uncertainty bounds. Charge these plus
  absolute residual master offset and the full bracket duration, with checked
  arithmetic. Use the earlier edge for freshness and rate comparison. Never
  subtract observed offset to conceal a step or broaden a budget to force lock.

Use one serialized owner. `arm` issues a new epoch. Only `submit` can feed
this binding; a raw `observe` for that epoch suspends it. The general-purpose
clock API remains available for other trusted backends in separate epochs.
Require two spaced captures and the same fixed-anchor checks as above. On
loss or collector teardown call `lost` immediately, not on the next sample.
Dropping the handle alone does not suspend the clock. Continue polling for
expiry. Fence queued work, withdraw the old route and re-preroll with a new
epoch and roster. [Session RTP](rtp-packed.md) will reject an unqualified
handoff, including a packet assembled across the loss. It cannot revoke
bytes already handed to an independent scheduler.

### Advisory opportunity for one packet

[`packet_window`](src/broadcast_clock/ptp/window.rs) computes **when to recheck**
an exact 48-frame packet, not permission to transmit. It requires a live typed
PTP epoch and verifies both endpoint frames in the qualified mapping horizon.
The first programme frame fixes the presentation reference `P` in TAI ns.
Neither an RTP offset, packet arrival, render head nor a subsequent observation
changes that phase. The most recent accepted capture `L` estimates current TAI;
it can move the advice even while the epoch and phase stay fixed.

All absolute monotonic values, including the observation bracket, decision
sample `M` and any owner deadline, must share one origin and rate (on Linux,
`CLOCK_MONOTONIC`). Never mix raw, wall, `Instant` or TAI epochs. A collector
using `CLOCK_MONOTONIC_RAW` needs an independently bounded translation before
admission. A continuously enforced rate bound and immediate step/loss reporting
are required; comparisons of periodic samples alone do not prove either.

The trusted route owner supplies strictly positive, measured bounds. Lead is
from a specified wire boundary to `P`, not the last frame. `Dwire` and `Dmono`
cover the **same** worst-case interval from sampling through computation,
permit, queue and that wire boundary, in TAI and monotonic ns respectively.
Include serialization if the boundary is the last bit. `r` covers read error.
There are no defaults. Without proven bounds the route is unavailable.

```text
A = max_age_ns
R = L.error_ns + ceil(A * max_rate_error_ppb / 1e9) + r
U = max_error_ns + R
B = L.monotonic_ns + P - L.network_ns
wire lead at M lies in [B - M - U - Dwire, B - M + U]
earliest = max(M, L.monotonic_ns + r, B + U - max_lead_ns)
latest   = min(L.monotonic_ns + A - r - Dmono, B - U - Dwire - min_lead_ns)
```

`R` includes full capture uncertainty and outward-rounded worst-age drift.
The independent presentation bound is the full configured error, **not** the
smaller admission allowance. Do not assume cancellation. Signed arithmetic
avoids wrap; the resulting inward-bounded interval includes both endpoints.
One tick can be usable. An empty intrinsic budget is `Infeasible`; a missed
wire opportunity is `Late`. `NeedsRefresh` means an otherwise possible window
is beyond the remaining freshness of a still-qualified observation. Wait for
new evidence, never extrapolate through expiry. Already expired, stale or
out-of-horizon requests fail the underlying clock checks.

Discard advice on any observation or route/authority change. At the decision
recompute and require `earliest_ns() == now_ns`, then independently fence the
original owner deadline, roster, route, packet order, spacing and send permit.
Overlapping windows never authorize bursts or retries. Already submitted work
cannot necessarily be revoked. No timer, queue, network I/O, heap allocation,
clock read or changes to the session handoff are part of this calculation.

```sh
cargo test --locked --offline --test ptp_admission window::
python3 tools/arm-lab/lab.py --memory-mib 512 check --test ptp_admission --ignored window::measure_packet_window --repeat 3
```

Tests sweep 14,262 frame/delay combinations against independent error corners
and exercise exact edges, expiry, loss, refresh and integer limits. Native
LinuxKit ARM64 VM, CPU 0, 512 MiB address space, Rust 1.100.0 release,
`5396741`: medians across three runs of seven alternating 500,000-call trials
were 10 ns for both endpoint conversions and 21 ns for the complete advisory
check. Synthetic fixed time; this is neither scheduling jitter nor wire timing.

### Linux negative preflight

[`linux::preflight`](src/broadcast_clock/ptp/linux.rs) is a separate blocking
control-path diagnostic. It checks only an explicitly selected simple netdev
name and expected index, one unambiguous `device/ptp` entry matching the
expected PHC and a non-symlink character node with the same device number as
the registered PTP device's sysfs `dev` attribute. The kernel's
[PTP class](https://docs.kernel.org/driver-api/ptp.html) uses the Linux
[sysfs device-number ABI](https://www.kernel.org/doc/Documentation/ABI/testing/sysfs-dev).
Preflight checks the interface index and compares interface, PHC and node
metadata across two snapshots. It assumes trusted kernel sysfs and `/dev`
mounts in the caller's namespace; following intermediate sysfs links and
checking the opened attribute are not defenses against hostile mounts. Byte
and entry limits bound the amount read, not syscall latency. No enumeration
of other interfaces, PHC device opens, settings, network operations or host
identifiers in results.
It reports **unavailable in every case**, including `UnverifiedHardware` on a
structural match. The snapshots are not atomic and cannot exclude hotplug,
same-number or inode reuse, or changes that revert before the second snapshot.
They do not prove descriptor identity, access, active timestamp modes,
scheduling capability, profile or servo lock.
No live collector is wired in. Future work must validate the actual association
and capabilities using the [Linux PHC](https://docs.kernel.org/driver-api/ptp.html)
and [timestamping](https://docs.kernel.org/networking/timestamping.html) APIs.

### Linux association acquisition (test-only)

The private `linux::association` module implements the read-only generic
netlink acquisition path. Only the excluded fixture workspace compiles the
actual module and its shared monotonic clock helper, as Linux unit tests. An explicit
future trusted caller must supply a selected simple netdev name, index and
expected PHC index in its already selected network namespace. These are
selectors, not grants. The implementation owns one fresh close-on-exec socket,
subscribes to no groups, resolves `ethtool` with the kernel controller, then
uses `TSINFO_GET` and `TSCONFIG_GET` on that socket. It makes no SETs, dumps,
retries, device opens, namespace changes or timestamp configuration changes.
The active-configuration query requires Linux 6.14+ support and driver support;
missing data or unsupported commands fail closed, with no fallback to advertised
capabilities.

The safe `nix` socket API supplies the actual per-datagram `sockaddr_nl` sender
address and verifies its family and length. Accept only kernel port ID zero
and group mask zero. Match the response family, command, sequence, exact
datagram length and selected device name/index; message header PID is not
sender evidence. Reject ambiguous/malformed attributes, unexpected replies,
missing address and a fully filled receive buffer (possible truncation).
Controller and ethtool receive buffers are fixed at 4096 and 1024 bytes. A
shared absolute 250 ms monotonic budget includes socket setup and all three
transactions. Timeouts are bounded waits, not guaranteed interruption of kernel
driver work. The caller must independently expire any future active route.

The result retains only numeric interface/PHC indices and a conservative
monotonic interval. It cannot establish continuous association, distinguish
numeric ID reuse, prove an actual open PHC file's identity, or attest hardware
capability, TAI, follower lock or presentation. No code constructs a clock
`Capture` from it. This path does not use the metadata-only preflight.

The excluded fixture has its own locked dev-only `nix` socket and
`memoffset` graph. It neither depends on the engine crate nor adds features to
its production or integration-test graphs. This allows the post-link activation
witness to reuse the unchanged, observed production binary. The synthetic
transaction tests supply replies and sender metadata, not
hardware evidence. They verify all three GETs, attribution, parsing and bounds.
The real acquisition entry is exercised only with invalid selections rejected
before socket creation. No live netlink, NIC, PHC or PTP query is made in tests.

### Linux raw clock sampling

[`linux::sample`](src/broadcast_clock/ptp/linux/sample.rs) takes a borrowed
file from a trusted collector, never a path, raw descriptor or caller-selected
clock ID. The collector must already hold a dedicated, read-only PHC file
with independently verified identity. Keep it open and never replace the
underlying descriptor during a call. Linux-only `nix` provides the safe
[clock_gettime](https://man7.org/linux/man-pages/man2/clock_gettime.2.html)
interface. A checked, ephemeral dynamic clock ID stays inside the call. No
device configuration, privilege change, automatic probes or fallback clock.

Read `CLOCK_MONOTONIC`, the dynamic clock, then `CLOCK_MONOTONIC` again in
the same time namespace. Reject malformed or overflowing timestamps, a zero
device reading, regressing brackets and excessive span. A successful sample
is **not** a kernel cross-timestamp, TAI proof, programme frame latch or
`Capture`. Before admission a trusted backend must establish all of those
correlation requirements, including clock scale, traceability, continuous
lock, PHC association and the bound on driver/read latency. Charge the full
bracket plus independent device resolution and latch errors. Invalidate on
collector failure, suspend/resume, device replacement, time namespace change
or discontinuity. Never use render position as the latch.

Use an isolated collector, not a render or send callback. The span check
only rejects a completed read; it cannot interrupt a blocked driver. The
owner must independently expire stale evidence and fence unsent work. No
collector or hardware access is activated by the engine. See the [Linux
dependency evidence](../release/rights/README.md#linux-phc-source-closure).

```sh
cargo test --locked --offline --lib broadcast_clock::ptp::linux::sample
python3 tools/arm-lab/lab.py --memory-mib 512 check --lib --ignored broadcast_clock::ptp::linux::sample::tests::measure_linux_clock --repeat 3
```

Native LinuxKit ARM64 VM, CPU 0, 512 MiB address space, Rust 1.100.0 release,
`9b8bf55`: medians across three runs of five alternating 200,000-call trials
were 18 ns for one real monotonic read, 36 ns for a bracket with an injected
device value and 172 ns for failure on a real non-clock descriptor (anonymous
Unix socket pair, no traffic). A bracket occupies 24 bytes; no per-sample heap
or network traffic. These numbers do not measure PHC latency or establish
driver support. No PHC was opened or read.

### Regression evidence

```sh
cargo test --locked --offline --lib metadata_never_establishes_hardware_support
cargo test --locked --offline --test ptp_admission --test broadcast_clock --test session_rtp
python3 tools/arm-lab/lab.py --memory-mib 512 check --test ptp_admission --ignored measure_ptp_admission --repeat 3
python3 tools/arm-lab/lab.py --memory-mib 512 check --test session_rtp --ignored measure_session_loopback --repeat 3
```

Native LinuxKit ARM64 VM, CPU 0, 512 MiB address space, Rust 1.100.0 release,
`5b98c33`: medians across three runs of seven alternating 500,000-sample
trials, 11 ns/direct observation vs 14 ns/typed submission. Binding 56 bytes,
capture 112 bytes; no per-sample heap, device I/O or network work. Synthetic
clock only. Separate unpaced host-only UDP loopback (TTL 0) with synthetic
admission verified 100,000 packets and 20,400,000 RTP bytes per run; median
191,191 µs elapsed, 0.193 s process CPU. This measures neither a PHC nor
synchronisation. No platform, physical timing or interoperability claim.

## Hardware and evidence boundary

A future Linux backend needs a profile-capable NIC, driver with trustworthy hardware RX/TX timestamping and a PHC, compatible grandmaster/switch/timing topology, reliable cross-timestamps and a matching programme scheduler, plus measured capabilities for scheduled egress. AVB/Milan needs verification of the 802.1AS path and the relevant bridge, traffic-class and reservation capabilities. Verify equivalent timestamps/scheduling per platform before claiming macOS support. No software wall-clock substitute, universal supported domain number, default switch/driver claims or automatic PTP/gPTP interoperability. Capture ingress and egress against an independent clock and verify physical sync, supported limits, adapters and client status under the associated qualification work. No such hardware or physical loopback was used here.

The correlation path uses fixed storage, bounded integer operations, and no network I/O, heap allocation or new dependencies. Deterministic integration tests drive the public API with synthetic observations, and the paired cost test compares four equivalent RX/TX conversions with/without qualification/window checks. These are CPU microbenchmarks, not packet, clock-servo or physical results. Run the individual selectors with the [constrained ARM lab](../tools/arm-lab/README.md): `--test broadcast_clock` and `--test broadcast_clock_cost --ignored measure_broadcast_clock`.
