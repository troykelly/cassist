# Sample-clock sleep timer

The timer is an envelope on one session's PCM contribution, not a timer on a
receiver or bus. The render caller passes contiguous half-open programme ranges
with interleaved PCM. Render continues on the same sample clock across seeks,
primary input gaps and receiver disconnects. Do not map receiver status, wall
clock or input position to the timer. A paused content source can supply zeros
without pausing this clock. A clock that does not render does not advance here.

## Envelope and ownership

The [owning session](session.md) applies this envelope and fences its teardown
against both stale commands and unconfirmed presentation.

- A deadline `D` is the first fully transitioned frame. A fade of `F > 0`
  frames starts at `D - F`. At frame `f` during the fade, primary gain is
  `(D - f) / F`; ambience gain, if available, is its complement. This is a
  linear-amplitude blend, not equal power. It does not increase peak amplitude
  above the higher input peak for normalized PCM. All channels share each
  frame's gains. No per-sink fade nodes or render-clock reset are required.
- The render owner mints one session identity per session lifetime. The timer
  has one current generation. Control commands use the authorized session ID
  resolved by the control layer; cancellation also requires the timer ID.
  Cancellation restores the stage to unity over the configured recovery frames,
  at the current render boundary's envelope value. Replacement uses the same
  recovery and rejects a new fade that overlaps it. While that recovery is
  unfinished, cancelling the replacement keeps the original recovery end and
  does not run the cancelled fade. Up to two borrowed local PCM
  inputs suffice when different old and new ambience legs share a render block.
- A successful crossfade keeps the session active on ambience. Cancel it to
  recover the primary contribution; this stage neither seeks nor chooses a
  source position. A disconnect of active ambience gives silence at the first
  unavailable block. An unavailable, stale or invalid local input during a fade
  latches the fallback to silence on the original deadline; it cannot revive
  the old generation. Missing decoded samples cannot themselves be faded.
- A fade to silence emits one completion with the session ID, timer ID and
  exact sample coordinate. The stage stays silent. A new session must use a
  fresh identity and supersedes pending work. Revalidate and claim completion
  as part of the serialized session teardown decision. Do not stop the current
  session by sink address. This signal is a render milestone, not proof of
  audible presentation. The service must allow queued fade PCM to drain before
  upstream/sink teardown where required, without blocking the render path.
- Apply this stage to the owning contribution, then apply the independent duck
  envelope to that programme contribution, then add announcements and other
  unaffected contributions. Do not mutate a shared bus's base gain to restore
  either envelope. The attribution path must not credit muted primary frames
  or substituted ambience as primary playback; lift this stage into the mixer
  with appropriate span-level attribution. Do not place it after an existing
  primary mapping and then assume that mapping describes the modified audio.

No Google Voice Delight media, including thunder, is eligible here. A public URL
is not a grant of retrieval, redistribution or playback rights. No media is
included, fetched, mirrored or cached by this module. The local input capability
is a typed assertion by the control side, not a path parser, decoder or licence
check. Connect it only to authorized, rights-cleared local PCM that matches the
session, programme frame range and channel layout. The separate rights inventory
and local input resolver own their respective verification and authorization.

## Cost and evidence

The stage retains 192 inline bytes on the tested ARM64 ABI, measured with
`size_of::<SleepTimer>()`. This includes the optional plan, recovery and
completion state, but excludes caller-owned PCM and render stack storage. The
stage uses no heap, locks, blocking I/O, threads or network. The configured
block/sample bounds cap work;
idle blocks do not read or write PCM. The control path computes reciprocals,
while transition frames perform fixed arithmetic and channel loops. The bypass
baseline and active stage both copy one preallocated stereo PCM block in the
isolated release probe:

```sh
cargo test --manifest-path engine/Cargo.toml --release --test sleep_timer_cost -- --ignored --nocapture
```

On the Linux aarch64 Apple-hosted worker, Rust 1.100.0, synthetic 48 kHz stereo,
480 frames per block, 20,000 blocks per trial, median of seven trials in one
execution of the probe. These measurements describe that run, not guarantees
or worst-case limits:

| Path | ns/stereo frame (median) | Trial range |
| --- | ---: | ---: |
| Copy baseline | 0.152 | 0.144–0.164 |
| Copy + idle timer | 0.168 | 0.162–0.176 |
| Copy + fade to silence | 1.400 | 1.393–1.428 |
| Copy + two-leg crossfade | 3.102 | 3.003–3.130 |

Synthetic tests check deadline samples, recovery, ownership, input loss and
receiver suspension without wall-clock sleeps. Linux ARM64 and x86-64 test
binaries linked; the Linux ARM64 suite ran natively. Both Darwin targets passed
type checking only. No Apple SDK links, physical sink/loopback results, Pi Zero
2 W measurement, integrated graph attribution, or physical session drain evidence
is claimed. The probe reports elapsed render cost, not CPU cycles or an output
underrun bound. No release or target changes are introduced.
