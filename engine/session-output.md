# Session output binding

`session::output::SessionOutput` binds one [owning session](session.md) to one in-process [PCM fan-out](fanout.md). It is a serialized output boundary, not a graph editor, service, transport or synchronization protocol. Authorize the fixed receiver/profile roster and scope first. Input format and start frame are derived once for both stages. A different authorization generation or mix needs a fresh instance. Seeks rotate the primary content epoch without replacing the output or resetting its clock; deferred work also carries its original session owner and programme start.

- Render the session, then publish its **exact nonempty** prefix with the original private producer. A zero-length prefix does not publish. Equivalent profiles share one L16 encode, and channel maps may differ. A timer close seals the producer even when its final result is empty. No final padding, replay, stale-producer relabelling or extra PCM buffer. The existing L16 encoder is the format boundary; this instance must only be used for one already-resolved contribution.
- Each endpoint identifies one incarnation of a slot in the presentation roster. `next` borrows shared bytes for a bounded, nonblocking adapter; it advances an offered upper bound, **not** actual evidence. Only independently authenticated and mapped actual presentation is accepted through `presented`, and it cannot exceed that endpoint's offered frontier. `Empty`, `Drained`, writes, packet arrival and estimated time never create evidence. Queue cursors may retire before the same endpoint reports the final actual presentation.
- An overrun fences the whole presentation roster rather than dropping the slow member from the evidence intersection. Healthy queues can continue during the live session; the lost endpoint sees resync and cannot produce a checkpoint. A delivery failure clears that endpoint's cursor. `reset_receivers` replaces all queues at the same live head and rotates the entire evidence generation; discard old adapter state before resetting. To prevent skipping unconfirmed content, explicitly reseek from the saved checkpoint. This slice does not replace the fixed logical roster while a session is live.
- During timer shutdown, healthy queues may drain even when the evidence history has already been lost. An overrun at close or a delivery failure abandons the drain and revokes queues; timeout or an authorized stop also revokes queues. The dispatcher owns a bounded timeout, discards its own pending adapter copies and verifies ownership before closing external resources. For graceful shutdown, retain the output until queues and presentation are resolved; a terminal evidence state alone is not a queue-drained signal. `stop` is explicit revocation, not graceful drain.
- RTP is separate. A fixed-duration packetizer must handle a short final L16 prefix explicitly: carry a compatible short block into a subsequent contiguous programme block if available; never pad a terminal prefix and infer presentation. If it discards a final partial packet, report delivery failure for that endpoint; the missing frames cannot confirm a timer deadline. This boundary adds no wire transport or receiver clock.

`SessionRtp::rebind_failed` is delivery-only. On a live output, a trusted caller
retires the failed transport and authorizes a replacement for the same slot,
scope and profile with fresh RTP identifiers. The replacement starts at the
current head with a new slot incarnation. The old handle cannot read, report
presentation or retire that replacement. Healthy adapters keep their handles,
unread audio and partial packets. This adds no new queue or render work.

Credit stays frozen: rebind neither re-arms the cohort nor credits queued or
new audio. A timer ending without qualifying presentation remains unconfirmed.
Only a later full `reset_receivers` rotates the evidence cohort and re-arms
tracking, replacing all cursors after the caller discards old adapter state.
Reservations carry the roster token alone, so a rebound slot is ineligible
until that full reset. No runtime retry, group management or timing guarantee
is installed by this API.

## Local WAVE selection (#12, #16)

The private LAN `sessions::intent` code checks a stopped queue selection and
the current owner ACL before preparation and again before a nonblocking claim.
It holds one intent per slot. Cancellation wins only before claim; it does not
free the slot until the worker/token actually retires. The claim is not an
accepted command and does not change the stopped session or its receipt/watch
streams. There is no render or transport call in this path.

Production composition still needs a real slot registry, physical owner and
trusted generation witnesses, authenticated direct binding, deadline from the
first request byte, and a replay/receipt/watch capacity reservation. It must
hold authority before acquiring sessions without waiting, and make final
mutation, receipt and publication infallible after claiming the real owner.
The initial play request and active transport need distinct cancellation and
revocation fences. No v1 playback or v2 positional start is exposed by this
precommit code.

The private authorized-stream integration resolves the real stopped queue
entry to one registered WAV and physical owner, and checks graph access in
addition to full queue and target access. The runner stages an isolated
output, render graph, initial PCM and bounded RTP sink outside LAN locks.
The staged type cannot poll or lend decode work. Only a fresh LAN precommit
claim can transfer the already-built stream to the runner; publication is a
linear move, not a LAN acceptance. Rejected staged output is torn down off
the authority path. Synthetic tests verify exact nonzero-start PCM, paced
RTP and fail-closed publication, with no presentation inferred from sends.
The internal transaction reserves the bounded canonical receipt key before
staging, revalidates current authority, owner, clock and queue, then updates
commanded state, revision, change cursor and watch wake before transferring
the isolated stream. Receipt release is one-shot and separately fenced; a
lost receipt is not retried. The same fence lives in the canonical active
record. Stop or authority loss closes send admission before acknowledgement;
if a previously admitted send is in flight, terminal acknowledgement must
wait outside the locks. A bounded owner reconciliation tick clears the exact
terminal generation after EOF, error or drop (never reports presentation).
The private worker now drives that publication with a single scoped decoder,
one loan and one completion slot. It sleeps on a capture, completion, drain
event or one absolute packet/observation deadline. No repeating render timer,
unspaced burst, alternate clock, network retry or detached decoder is used.

Packets are paced from their schedule, not from the previous actual send. The
first send starts the schedule, each later due time is 950,000 ns after the
previous due time, and no packet leaves before its due time or its packet
window opens. Media periods are 999,000 to 1,001,002 ns over the accepted clock
rates, so the schedule always gains on the media and the window's opening edge
then sets the long-term rate. A packet that wakes late is sent at once if its
window is still open. Later packets then catch up in order, with `min_gap_ns`
as the least time between send admissions. The gap must be 250,000 to
500,000 ns; `start_stream` refuses anything else as `InvalidCadence`, since a
gap near the period cannot recover wake latency.

With gap `g` and constant wake latency below about `1 ms - g`, lateness does not
accumulate. At the nominal rate, a stall that leaves a packet `D` late makes at
most `D / (1 ms - g - wake latency) + 1` packets run closer than 950,000 ns.
There is no separate cap: `D` is limited only by the packet window, so a wider
window permits a longer catch-up run. A late first send does not cause such a
run. It is worked off at 49 to 51 µs per packet, depending on the clock rate,
and until then that much less of the window is left to absorb a stall. Beyond
the window the stream still ends as `Late`, with no skipped, repeated or
reordered packet. Seek and URL-switch boundaries keep the same schedule and gap.
These bounds cover send admission only, with no claim about wire spacing or
presentation accuracy.

One measurement, as evidence and not a promise: a single 5 s release run of
`kernel_timer_paces_a_sustained_loopback_stream` with a 500,000 ns gap, on an
idle aarch64 virtual machine (Linux 7.0.14-linuxkit, 24 CPUs) over loopback.
All 5,000 packets were sent and received.

| Lateness | p50 | p99 | p99.9 | max |
| --- | --- | --- | --- | --- |
| Alarm | 0.315 ms | 0.379 ms | 0.457 ms | 0.900 ms |
| Send after its window opened | 0.354 ms | 0.464 ms | 0.589 ms | 0.992 ms |

Typical lateness left little room under the 0.5 ms (`1 ms - g`) condition for
lateness not to accumulate. Rare worse wakes were absorbed. Target hardware,
behaviour under load, wire spacing and audible output are unmeasured.

The private Linux composition reads checked `CLOCK_MONOTONIC` in the
collector's time namespace for semantic checks, including the recheck before
handoff. The worker sleeps on one reusable `CLOCK_MONOTONIC` timer descriptor
per stream, armed at the exact absolute deadline. Its runtime must have Tokio
I/O enabled. A failure to create, arm or read the timer ends the stream; there
is no coarser fallback. Other platforms have no production schedule. A timer
wake does not authorize egress: the owner rechecks the clock and packet window.
A bounded (50 µs maximum) monotonic/`Instant` bracket still converts the
authority preparation deadline, not packet alarms or media timestamps. Its
lower edge makes the preparation cutoff no later than the authority deadline.
Regression, failed reads or unusable brackets cannot produce a send right.
The 50 µs cutoff deliberately trades availability for bounded conversion:
preemption can retire an otherwise healthy route. The historical synthetic
clock cost probe measures neither these Linux clock and timer calls nor
scheduling latency.
Linux `CLOCK_MONOTONIC` and `Instant` do not measure suspended time;
the trusted owner and collector still have to fence on suspend/resume,
namespace or scheduler replacement, and stale or lost qualified captures.
The nonblocking loopback fixture checks real RTP bytes and ownership teardown;
clock captures and budgets in it are synthetic and establish neither physical
timing nor receiver presentation. Controller-only revocation cannot stop an
engine-owned committed stream; resource-owner loss closes the exact fence.
No production clock collector, destination registration, worker activation,
startup advertisement or LAN start dispatch is installed.

Parse a pre-opened, authorized regular PCM WAVE descriptor on the ingest side.
The trusted caller must authorize the exact descriptor and existing output
scope; process-local owner and content identities are not credentials. Prepare
the position with `LocalWave::prepare_output`. The preparation borrows the
descriptor, validates the configured rate, channel count and exact frame, and
records the live output owner and prior content epoch. It does not read PCM,
reserve a target, or change the current selection. Discard it on cancellation
or an authorization change.

Recheck live authorization before `PreparedWave::commit` at the render
boundary. It rejects a different, ended, or reselected output. On success it
sets the exact frame and returns a decoder selection bound to the new content
epoch. The programme head, receiver endpoints and other queued programme
intervals do not change. The caller manages any external transport copies.
Old decode completions retain their original epoch and cannot publish through
the new selection. Seek and EOF do not imply any presentation.

Decode into a bounded caller-owned buffer off render with `WaveSelection::read`;
offer only the actual PCM span and render a distinct silence span on a gap.
Retain the expected source frame across gaps; advance it only by the source
frames the render operation consumed. A frame at the exclusive end selects
EOF. The bridge adds no worker, queue or buffer: an integration must bound
its ingress slots, discard stale completions, and stop scheduling reads on
revoke. It cannot interrupt a current blocking descriptor read; wait or retire
the descriptor off render. This is neither the LAN command dispatcher nor the
v2 atomic start proof system. No URL/provider resolver, storage inventory,
service startup or audio device is enabled by the bridge.

## Bounds and verification

The binder adds one bounded receiver record per configured slot and constant state, and reuses caller-owned PCM. It does not allocate, lock, block or access the network on render, read or evidence paths. Evidence validation adds a token and frontier check per operation; reset is control-path work over the bounded roster. Fan-out stores one fixed payload ring per unique profile; it is shared by all identical readers and reclaimed when the output is dropped. No sink tasks, sockets or timers are created.

Run `cargo test --locked --offline --test session_output`. The ignored `session_output_cost` probe compares equivalent manual Session + Fanout wiring and the binder on 16,384 stereo blocks per trial at nominal 48 kHz, with 1/2/16 synthetic readers and exact synthetic presentation. It rotates which variant runs first. Timing is unpaced CPU-side work, not actual transport/presentation latency or a hardware claim.

Run `cargo test --locked --offline --test file_source` for the descriptor bridge.
It adds no bytes to `SessionOutput`, and keeps the existing per-read maximum
of 4,096 frames, also limited by the output's maximum block size. Read scratch
is at most 16 KiB on the ingest stack plus the caller's decoded PCM (at most
32 KiB for stereo). Control validation and commit do not allocate, read, or
copy PCM; the render and output read paths are unchanged.

## Precommit reservation (#12, #16)

`PreparedWave::preroll` decodes one nonempty prefix before rotation of the
content epoch. The token immutably borrows caller-owned PCM and binds it to the
same descriptor, frame and previous selection. There is no public operation to
tag unrelated PCM as that prefix. Commit rechecks preparation and cancellation
and returns the new selection together with the exact first input. Caller code
must serialize the commit decision against revocation; the cooperative flag is
not a cross-thread transaction. No new memory is retained by `SessionOutput`.

`session::reservation::Owner` admits at most one such preparation per configured
physical output. Trusted composition must map aliases to the same owner and
must not create parallel owners for the same egress. This first owner accepts
only an existing live stereo 48 kHz session with one identity-map L16 slot and
an engine-configured, qualified `Transmit`. It matches the exact visible and
accepted direct source-to-tap graph, its compiled source identity and anchor,
and the output head. It revalidates those bindings and the clock epoch after
pre-roll, including the final prepared frame. A pending graph edit or an
advanced head invalidates the reservation rather than relabeling data.

The owner has one atomic occupancy flag, no worker, no admission queue, and
no render-path interaction. Hold the slot until the worker and its borrowed
PCM leave, even after cancellation. The ingest side samples the trusted
monotonic clock before and after the bounded blocking read. Cancellation does
not interrupt a system call. The caller owns storage, descriptor lifetime,
authority and deadlines. `Ready` validates, but cannot publish, start, or send
anything. A subsequent owner integration must atomically hand off authority
and commit, and must fence stale transport immediately before egress. This
slice supplies neither a production clock backend nor a playback capability.

### One-shot first-block handoff

`Ready::commit_first` is a trusted engine operation, not a LAN command or
receipt. It requires the same accepted and visible graph, a fresh roster, no
active timer or announcement processing, and exactly 48 stereo frames. It
claims that roster's existing RTP cursor before selecting the pre-rolled WAV,
passes the exact selected input through the direct processing tap and publishes
one block. The returned token holds the graph, output and original target
lease until terminal teardown. A failed or abandoned attempt never replays the
block or rolls the programme coordinate back.

One terminal `handoff` borrows the packet from that cursor. It checks the
original monotonic upper admission deadline and the first and last frame in
the original Transmit clock epoch immediately before a one-shot atomic send
permit. The shared fence, not the worker-cancel flag, revokes active egress.
If revocation wins, nothing enters the emitter; if the permit wins, at most
that admitted synchronous nonblocking handoff can finish. No retry, userspace
queue, socket, presentation evidence or pacing is implemented here. Success,
failure or drop abandons the original claim before freeing the target lease.
A replacement needs a new roster and pre-roll; a packet already accepted by
the kernel cannot be recalled. The deadline is not a media-derived send
window. Synthetic loopback tests validate mechanics, not hardware PTP locking,
production socket authorization, paced transmission or receiver playout.

### Bounded continuous handoff

`Ready::start_stream` composes the same fixed graph, descriptor, output and
RTP claim with the PTP-admitted packet window. It rejects unsupported path
configuration and binds the nonblocking sink once. Only engine callers may
integrate it; there is no new LAN command or advertised capability. Each
`poll` does at most one render and synchronous handoff. A refreshed clock
observation changes the next advisory wake; sample the same trusted monotonic
domain again just before the atomic send permit. The minimum admission gap
also applies when checked windows overlap. `NeedsRefresh` requires a clock
event or expiry wake, not polling. The command deadline governs start only;
active authority loss must revoke the fence. The sink's contract forbids
deferring or retaining any packet.

The sealed pre-roll and one 48-frame stereo loan are the two decoded blocks.
`request_decode` loans the exact next descriptor frame; the authorized caller
dispatches it to a bounded ingest worker and returns its sealed completion.
Only one loan can exist per stream. No thread, timer or dynamic queue is
created by the owner. The worker is cooperative and cannot interrupt a
blocking file read. A shared reservation retains the physical slot until
both local cleanup and outstanding worker/completion teardown finish.

Clock loss, a missed window, missing input, revocation or transport backpressure
retires the RTP cursor without retry. EOF discards a final non-full
packet without padding. Graph/output borrows remain exclusive, and only
authenticated presentation evidence may advance a checkpoint. Synthetic clock
and loopback tests prove mechanics only; the owner does not qualify a PHC/NIC,
implement a production wake driver, or assert wire or receiver timing.
