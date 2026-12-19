# Constrained ARM64 engine lab

This is an unprivileged developer check, not a hardware qualification or release
budget. It runs synthetic workloads from trusted committed engine snapshots on
native Linux AArch64. Use Python 3.12+, Git, Rust/Cargo and locally cached locked
Cargo dependencies. Never use it to execute unreviewed refs, private settings or
fixtures, provider requests, device tests, or tests requiring a non-loopback
interface. This tool is not a sandbox and does not enforce network isolation;
review prospective tests before running them. `--offline` controls Cargo only.

```sh
L=tools/arm-lab/lab.py
python3 -B -m unittest discover -s tools/arm-lab
python3 "$L" --cpu 1 --memory-mib 512 compare
python3 "$L" --cpu 1 check --test timeline
python3 "$L" --cpu 1 check --test file_source
python3 "$L" --cpu 1 check --test processing
python3 "$L" --cpu 1 check --lib --exact graph::tests::retired_snapshots_are_reclaimed_by_control_after_boundary --repeat 3
```

Choose a permitted, quiet logical CPU (omit `--cpu` to use the first permitted
one) and record the CPU, cap, Rust version, kernel and source commit. Compare on
the same CPU, host and profile, without competing load. Run the comparison more
than once when assessing a regression; save stdout **and** stderr because some
Rust probes report on stderr. `--ref` selects a commit reachable in `--repo`
(default: HEAD in the current directory); the runner executes an exported
snapshot, not working-tree changes. `--scratch-root` accepts an existing
canonical, caller-owned directory that is not group- or world-writable. The
runner creates a private disposable child there (or beside the script by
default). Compiler output, build/target directories and test temporary files
stay in that child. Cargo builds outside the measured envelope, offline and
locked, with `--cargo-jobs 1` or `2` (default `2`, also printed in the receipt).
The job limit is separate from the workload's CPU affinity; it is not a
filesystem quota or a limit on every compiler thread.

The runner pins only the worker to one permitted logical CPU and sets and reads
back both `RLIMIT_AS` values before `exec`. These settings survive exec; worker
threads inherit affinity and limits. Affinity is not CPU reservation, a CPU
frequency cap, or a simulation of Pi memory bandwidth. Virtual address space is
not RSS or a shared memory budget across workers. Standalone, each child runs
in an owned process group; timeout or SIGINT/SIGTERM/SIGHUP stops that group.
`--guarded` is for an external supervisor and requires an explicit scratch
root and an inherited supervisor session. The lab leaves signalling that
group to its owner. The lab reaps adopted descendants and fails without
removing scratch if a live descendant remains; it does not signal separate
sessions or guarantee cleanup after SIGKILL. A guarded caller must quarantine
a failed run if cleanup cannot be proved. `wait4` reports whole-process CPU time, peak RSS (including its brief
Python pre-exec phase) and scheduler context switches. The Python high-water
mark (~11 MiB here) sets a measurement floor. Each RSS is a single whole-process
value, including setup and both modes, not a per-mode RSS comparison or a precise
Rust memory reading. Context switches are not wakeups; neither allocation counts
nor cycles are measured. No CPU governor, cgroup, scheduler, hardware, or routing
settings are changed.

## What to compare

- **Timeline:** same PCM render and loop with presentation tracking off/on;
  1/2/16 synthetic sinks, 1M blocks × 5 alternating pairs, 480 stereo frames at
  nominal 48 kHz, 32 history blocks. Report medians across the five runs per
  mode. Observations are synthetic, not audible.
- **Graph:** read the existing snapshot vs check for a pending plan on a block
  boundary, without pending edits; 5M calls × 3 pairs, baseline first in all
  three pairs. Report the ranges of loop means. Graph reclamation is a separate
  test, not timed by this comparison.
- **PCM reuse:** isolated vs shared equivalent gains with the same tap work;
  1/2/32 taps, 10k blocks, 256 stereo frames at nominal 48 kHz. One run per
  cell, fixed order (isolated, then shared; increasing taps); report each loop
  mean, not medians. This measures PCM kernels and lookup, not decoder/encoder
  reuse or active fades.
- **File ingest:** render identical PCM from decoded memory vs reading and
  decoding a warm, locally generated PCM16 WAV, 4,096 blocks × 8 passes × 5
  alternating pairs, 480 stereo frames at 48 kHz. Report medians across five
  runs per mode. Both modes retain the same decoded baseline buffer (~15 MiB)
  and live WAV descriptor. Fixture generation, validation, initial WAV parse,
  selection, and teardown are outside the timed loop. Unlink while the granted
  descriptor is live, verify every decoded sample and exact EOF in an untimed
  warmup pass, and check only the last rendered output block per pass outside
  the measured interval. Then check that the descriptor count falls by one
  when dropped. The
  file reads happen serially *before* render, not on a real-time thread. Cold
  storage, worker scheduling, I/O cancellation, and a real sink are untested.

## Repeatable checks for individual slices

Use a commit with the corresponding fixture, e.g. `--ref e315f48 --cpu 1`
**before** `check`; the pinned snapshots measured below are not a promise that
these selectors exist on every revision. For new slices, use a test target with
synthetic inputs, assertions about outputs and teardown, and a separate ignored
release-profile paired workload. The runner rejects selectors that would run
zero tests. For unit tests, use the full module-qualified test name.

| Slice | Selectors after `check` |
| --- | --- |
| Graph attachment | `--test processing_publication`; `--lib --ignored graph::tests::processing_boundary_cost_probe --repeat 3` |
| RTP | `--test rtp`; `--test rtp --exact sends_ipv4_multicast_at_ttl_zero_and_rejoins_after_a_stall --repeat 3`; `--test rtp --ignored measure_packetization_and_playout --repeat 3` |
| Announcements | `--test announcement`; `--test announcement_cost --ignored measure_announcement_cost --repeat 3` |
| Audiobookshelf progress | `--test abs_progress`; `--test abs_progress --ignored abs_progress_cost_probe` |
| Sleep timer | `--test sleep_timer`; `--test sleep_timer_cost --ignored stereo_timer_cost --repeat 3` |

The attachment probe always times 5M idle boundaries first, then 100k prepared
plan swaps, three pairs per process. The RTP cost probe alternates 100k-block
loops (baseline always first) three times per process; 240 stereo frames at
48 kHz, PCM copy vs in-memory packetize/insert/pull (no socket). Announcements
report medians across five runs per mode, rotating which mode goes first; two
active overlays include admission, playback and release. ABS reports medians
across five pairs with alternating first mode, 1M blocks of 480 stereo frames
at 48 kHz, presentation tracking active in both modes. Sleep timer reports
medians of seven 20k-block runs per mode (480 stereo frames/block), with modes
in fixed copy/idle/fade/crossfade order. A `--repeat` starts a fresh process each
time; it does not change a probe's internal ordering.

RTP is a software loopback: IPv4 multicast on the loopback interface at TTL 0,
covering packet delivery, stall/rejoin and socket teardown in the test. No Cast,
physical audio playback, non-loopback traffic, or private service is needed for
these commands. The merged timeline simulates stalled, lost and asynchronous
receivers and timestamp wrap; it does not implement a drift estimator.

## Observations (2026-12-17)

Native AArch64 LinuxKit VM, kernel `7.0.14-linuxkit`, Rust 1.100.0, release profile;
CPU `[1]` except Audiobookshelf `[3]`; soft and hard address-space caps both
`536870912` bytes. Merged source `2a947d2c7e8bd2f5a97f3d3ad9ed597008cdb971a99c7e511ab3de02768a537f`.
These are elapsed microbenchmark results, not regressions between Git revisions.

| Merged paired probe | Baseline → feature | Peak process RSS (KiB) |
| --- | --- | ---: |
| Timeline, tracking inactive → active | 77.2 → 82.6; 78.6 → 84.2; 79.3 → 103.9 ns/block (medians at 1/2/16 sinks) | 10,988 |
| Graph, borrowed read → idle boundary | 0.34–0.37 → 3.44–3.48 ns/call (ranges) | 10,920 |
| PCM reuse, isolated → shared | 195.0 → 209.2; 388.4 → 197.2; 6,430.0 → 340.7 ns/block (1/2/32 taps); 2,048/4,096/65,536 → 2,048 B scratch | 10,932 |
| Ingest, decoded memory → warm WAV | 74.3 → 555.0 ns/block (medians); sample, EOF and descriptor assertions passed | 17,052 |

An initial successful run on CPU `[0]` was appreciably noisier (27,392
involuntary context switches in the timeline process, versus 7 on `[1]`);
16-sink baseline/tracking medians were 88.0/136.7 ns on `[0]`. Record scheduler
noise rather than turning these readings into thresholds.

| Exact candidate | Fixture result and additional cost observations |
| --- | --- |
| `e315f48e5859f034b8c4daf57b6110006045b7e33540779192e8cd28fbf86e3b` | 4 publication tests passed. Idle boundaries 3.11–3.40 ns; full compile/publish/activate/collect 145.01–160.47 ns (different operations, not overhead of idle versus active render). |
| `9dc4ebf05316f77acae1547293592c03157953aed121a06e2672dee20392f697` | 8 RTP tests passed; standalone TTL-0 loopback/rejoin/teardown passed 3/3 more times. PCM-only 20.4–24.3 vs packetize/playout 66.7–82.8 ns/block. |
| `e75aa93feb37e20bc65ec590a2a4434911496cff844efab044ad2574ae52a3a9` | 6 announcement tests passed. Copy/idle/two overlays with admission: 77.2/78.1/1,158.7 ns/block (medians of 3 run medians). |
| `25b648e857a501dbc17b6b4fb089ddddddcf318eab7ba70fe165bba76efd7379` | 9 progress fixtures passed. Observation off/on 80.23/81.92, 80.33/82.06, 94.83/99.11 ns/block (medians, 1/2/16 sinks). Runs by ABS slice owner on the same lab VM. No real provider. |
| `a870cf14a851d5d31c5b2f1fdd57a5ae00d2afb1b6b0f24603cdd7b3a7f23f40` | 11 timer tests passed. Copy/idle/fade/crossfade: 0.160/0.180/1.468/3.173 ns/stereo frame (medians of 3 run medians); timer size 192 B. |

**Gaps:** not a Zero 2 W or Pi 4/5; no physical capture or skew/drift claims,
real receivers, IPv6 or LAN multicast test, comparable workstation/Zero pair,
measured cycles/allocations/wakeups, integration queue depth/wire bytes,
underruns/deadline distributions, paced loads, or sustained memory and service
teardown soak. These are needed before relevant support claims, as explained in
[ADR 0001](../../docs/architecture.md). Workload-specific synthetic checks are
not substitutes for a joined end-to-end pipeline test.
