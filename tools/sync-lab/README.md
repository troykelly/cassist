# Common-clock output sync lab

This repository-only, offline lab tool measures recorded impulse arrivals for
[#20](https://github.com/troykelly/cassist/issues/20). It does not start playback,
access a device, qualify a stereo route, or certify a protocol. It uses Python
3.10+ standard library only; no dependencies, network calls or install step.
[The test of two speaker programs](#two-speaker-programs-on-one-computer) starts playback and
uses devices. It needs Python 3.13. [The test with a microphone](#two-real-speakers-and-one-microphone)
listens.

```sh
python3 -B tools/sync-lab/analyze.py /local/capture.wav /local/run.json
python3 -B -m unittest discover -s tools/sync-lab -v
```

The CLI writes JSON to stdout, exits 2 for malformed input, and exits 0 for a
completed analysis even if no measurements were usable. Keep recordings and
private run metadata outside the checkout. Publish only sanitized results and
synthetic fixtures; captures are never uploaded by this tool.

## Physical capture protocol (not yet executed)

1. Use a single simultaneous-clock multichannel ADC/interface: one input for a
   wired source reference, and one per actual output (line-level tap where
   supported, otherwise a close microphone at a measured distance/orientation).
   Keep the ADC running through all scenarios. Record one interleaved signed
   16-bit PCM WAV at a known native rate (e.g. 48 kHz). No aggregated independent
   devices, resampling, time alignment, AGC, processing or edited/concatenated
   takes. Do not connect powered speaker outputs directly to line inputs.
2. Before and after each run, split the same pulse to every capture input to
   measure channel bias, repeatability and timebase stability. Preserve raw
   measurements; abort if the calibration uncertainty is material relative to
   tolerance. For microphones, account for unequal distance (roughly 0.29 ms
   per 10 cm in air at room temperature), capture-chain latency and bleed. Play
   each sink in isolation, including L-only then R-only for stereo candidates;
   verify channel identity, isolation/leakage and an above-noise impulse in the
   intended channel without triggering its neighbors. The analyzer does not
   estimate isolation, remove calibration offsets, or distinguish leakage and
   reflections from genuine arrivals. Report bias and uncertainty separately;
   choose equally calibrated channels/geometry or withhold a qualification.
3. Use a local synthetic click train of isolated, low-duty-cycle pulses through
   the real engine/transport path. Record one wired reference pulse per click
   from the same source, through a timing path verified not to change with sink
   buffering. Record the absolute capture frame of the expected reference for
   each click from the trigger schedule in the recorder timeline (not from the
   detected sink audio); include scheduled clicks even when they are missing.
   Use enough lead-in/tail and separation that the slowest plausible arrival
   plus reference jitter fits in disjoint windows. Check polarity/levels, ADC
   headroom, noise, ringing and window coverage on a separate baseline; fix the
   quality settings and a protocol/device-specific tolerance before test runs,
   not after seeing results. Do not use packet send times, playback logs or
   receiver-reported timestamps as physical output observations.
4. Repeat cold startup, steady-state soaks, under defined CPU/network loads, and
   device loss/rejoin with each relevant firmware/device pair: group-managed Cast
   (measure members separately without double-targeting), independently managed
   sinks, multicast, and simultaneous mixed Cast/multicast. Include required Cast
   speaker groups and displays when available. Label each marker by phase; mark
   intervention frames on the ADC timeline using a recorded trigger, not an
   unrelated wall clock. Keep marker cadence through recovery. Report cadence,
   event alignment uncertainty, test duration, repeats, versions, load and
   topology, ADC/rate and calibration, criteria, counts and limitations. Treat
   logger/ADC discontinuities with preserved frame numbering as explicit gaps;
   if lost frames were silently removed, discard the run or split at the break
   into independent captures. The tool cannot detect undeclared timebase faults.
5. Publish per pair/device/protocol limits, p50/p95/p99/max, drift segments,
   recovery and rejected counts alongside methodology and equipment. Compare
   against limits with measurement uncertainty; do not pass a pair based only on
   its good samples. Inspect traces when a marker is rejected. A missing or
   unmeasurable sink remains unverified, and a route outside tolerance is not
   qualified. Production stereo refusal/suspension and actual playback treatment
   remain follow-up work. Speaker groups/displays, target multicast and mixed
   hardware, common-clock capture equipment and access, isolation, and actual
   protocol/device limits are all as yet unverified here.

## Manifest

Example values are illustrative, **not** device limits. Frames are zero-based
sample frames in the WAV; channel numbers are one-based. All keys shown are
required; use empty lists for no events/gaps. Use unique channel and pair mappings.

```json
{
  "reference": 1,
  "outputs": {"cast": 2, "multicast": 3},
  "reference_radius": 240,
  "delay": [0, 96000],
  "threshold": 2000,
  "max_pulse_span": 24,
  "markers": [
    {"frame": 24000, "phase": "startup"},
    {"frame": 168000, "phase": "steady"},
    {"frame": 312000, "phase": "load"},
    {"frame": 456000, "phase": "rejoin"},
    {"frame": 600000, "phase": "rejoin"}
  ],
  "events": [{"frame": 420000, "label": "rejoin trigger"}],
  "capture_gaps": [],
  "pairs": [{"a": "cast", "b": "multicast", "target_frames": 0, "tolerance_frames": 48}],
  "recovery_streak": 2
}
```

Reference search is scheduled frame ± radius. Output search is the *observed*
reference frame plus the inclusive delay bounds. Conservative windows (including
reference jitter) must be disjoint, contained in the WAV, and free of intervention
frames. Supply chronological markers/events; capture gaps are chronological,
nonoverlapping `[first, end)` ranges. Report time is from the capture clock.

## Measurement and rejection

- Arrival = first absolute signed-PCM threshold crossing in exactly one contiguous
  above-threshold run. Require a non-clipped window and an onset/run strictly
  inside it, at most `max_pulse_span` frames wide. Reject a window overlapping a
  declared gap, full-scale clipping, no crossing, a boundary crossing, multiple
  runs, or a wide run. Bad references invalidate every output for that marker;
  an output failure affects only pairs involving it. There is no noise-adaptive
  detection, waveform matching, calibration correction or sub-sample inference;
  threshold crossing depends on SNR and waveform. Qualify the stimulus and capture
  path before using this detector, particularly for acoustic measurements.
- Per output: arrival minus reference. Per pair: signed skew = B − A; signed
  error = skew − target. Phase percentiles use absolute frame magnitudes of
  *measured* pairs, including out-of-tolerance pairs, converted to ms. Percentile
  rank is `ceil(p * N / 100)` (one-based), with no interpolation. Empty phases
  with scheduled markers but no usable pairs report null percentiles. Check
  sample counts, unmeasurable counts and tails before interpreting the estimates.
- Drift is ordinary least squares of signed pair skew against measured reference
  frame, expressed as relative ppm (positive when B falls behind A). Fits use
  runs of at least two consecutive measurable markers; phase changes, capture
  gaps, events or unmeasurable markers cut runs. Declare known interventions;
  otherwise a latency step can look like drift. This is not an absolute sink
  oscillator measurement or a drift correction algorithm.
- Recovery is the first subsequent streak of `recovery_streak` consecutive
  measurable, within-tolerance markers before the next event. Invalid/missed or
  out-of-tolerance markers and capture gaps reset the streak. Return time from
  the event trigger to the later output arrival at the first marker of that
  streak, plus confirmation time at its last marker. Mark `not_observed` if a
  streak never completes. Resolution is limited by probe cadence and event
  alignment; this is the first observed recovery, not exact transition time.
  An event during a gap yields an interval with missing evidence, not proof of
  what happened before the first measurable marker.

The analyzer seeks only relevant windows, processes PCM in bounded 4096-frame
blocks, and keeps just per-window detection state plus per-marker and per-pair
observations for exact percentiles, trends and diagnostics. Sample work is linear
in selected channel samples scanned; decoding reads each window's interleaved
channels. Memory for raw PCM is independent of duration; report and summary
memory scale with the declared markers and pairs, and exact percentiles use
sorting. No runtime or network overhead is added to cassist. Regression tests
construct WAVs in memory, covering known signed offsets, misses, false candidates,
clipping, discontinuities, drift and recovery. They provide no hardware evidence.

## Two real speakers and one microphone

`microphone.py` measures how far apart two real speakers play, for example a Cast speaker and one
of ours. **It was never used with a real microphone, speaker or room.** Its tests use made-up
recordings with noise, echoes and a recorder that runs fast.

You need Python 3.11 or later, `arecord` (from `alsa-utils`), and one microphone. **No sound is
stored:** `listen` keeps only times, and `read` deletes the recording once the result is safe,
unless you say `--keep-sound`.

1. **Make the track:** `python3 -B tools/sync-lab/microphone.py track chirps.wav`. It is 75 minutes
   long. Put it where both speakers can play it.
2. **Give the second speaker a correction of exactly +100 ms.** For our speaker program that is
   `--later 100`. Its chirps then lie apart from those of the first one. The result takes the 100 ms
   out again. Give no other correction, or name it in the report. A speaker that cannot take a
   correction, as a Cast speaker may be, must be the first one. **Check it by ear:** with both playing,
   you must hear two separate chirps each second. If you hear one, the correction is missing.
3. **Place the microphone.** Point both speakers at it, with nothing in between, and keep it away
   from tables and walls. Measure the distance to each one to 3 cm: 34 cm are 1 ms. Set the volume of
   both. Then move and change nothing any more.
4. **Find the name of the microphone:** `arecord -L` lists them. Take one that begins with
   `plughw:`.
5. **Play the track on the first speaker alone.** Try first, with music, that you can add the second
   speaker while the first one plays, and take it away again. For our speaker program, that is
   starting and ending it. For others, their app must be able to do it. Once you hear the chirps,
   start this in a quiet room:

```sh
python3 -B tools/sync-lab/microphone.py listen --device plughw:CARD=mic \
  --result new-result.json --distance-cm 150 148
```

6. **When it says so, let the second speaker join** the music that plays already. That is after
   about 20 seconds, in which it learns the echo of the room. The second one must be heard within
   five minutes. Then it measures for 62 minutes.
7. **When it says so, stop the second speaker, and let the first one play on.** You have about five
   minutes for that. **Really stop it: do not only turn it down,** and change no volume. Only this
   proves that the measured chirps came from the second speaker: its chirps must vanish, nothing that
   came before them may vanish too, and the first one must stay as it was. Otherwise the measured
   chirps can be an echo, and nothing is `kept`.

The first distance is that of the first speaker. The program says at the beginning which distance it
takes for which speaker: check that. `--celsius` is the temperature, 20 if left out. If it ends with
`no result`, it says why, and there is no result file: begin again with step 5. After `read`, the
recording is then still there. It is sound from your room, so delete it once you do not need it.

**On a slow computer,** `listen` may not keep up, and says so. It was never tried on a small one.
Then record first, and look at the clock for steps 6 and 7: 25 seconds alone, then
both for at least 64 minutes, then the first one alone for three minutes. End the recording with Ctrl+C.

```sh
arecord -D plughw:CARD=mic -f S16_LE -r 48000 -c 1 recording.wav
python3 -B tools/sync-lab/microphone.py read recording.wav \
  --result new-result.json --distance-cm 150 148
```

**A phone is a poor choice:** it often removes noise and changes the loudness. If you use one, turn
that off, change the file with `ffmpeg -i recording.m4a -ac 1 -ar 48000 recording.wav`, and delete
the other copies yourself.

**The limits are in `limits.py`. They were fixed on 24 December 2026, before any run, and are never
loosened after one:**

| | Limit |
| --- | --- |
| Floor, needed to publish | At most 5 ms apart for 95 % of the chirps, and never above 15 ms, for one hour after joining |
| No slow drift | The middle of each ten minutes is at most 1 ms from that of the first ten |
| Goal | At most 1 ms apart for 95 % |

- **`kept`** means kept, also with the uncertainty. **`broken`** means broken, also with it.
  **`undecided`** is everything else, all before a whole hour, and all if the stop of the second speaker
  proved nothing (`second_speaker_proved_by_its_stop`). Only if `may_be_published`
  is `true`, the numbers may be published.
- **Check yourself that the speakers are not swapped.** If the one with the correction plays first,
  and the other is truly 200 ms late, that sounds exactly like a perfect run.
- **What is checked during the whole hour:** nothing new may be heard before the second speaker, back to
  600 ms before the first one. In each minute, and roughly in each chirp, the first one must sound as it
  does alone. A chirp of the second one that is twice as loud or half as loud as just before its stop
  counts as not heard.
- **Wrong cases that can stay hidden:** something more than 600 ms before the first speaker; a missing
  correction, if the second speaker is also less than about a third as loud as the first one, and has an
  echo after just 100 ms; and a few single chirps at which the second one loses its correction, if its
  echo after 100 ms is about as loud as itself. Listening as in step 2 shows a missing correction. Set
  both to about the same volume.
- **A good run can fail too,** and then it must be repeated: walk about as little as possible, switch off
  fans, and after the stop let the first speaker play on until the result appears.
- **A chirp that was not heard from both counts as failed,** and then `never` cannot be `kept`: nobody
  knows how late it was. `p50` to `largest` are only from those that were heard from both.
- **The uncertainty** is 0.5 ms for the chirp, which is an estimate, plus the error of both distances:
  0.67 ms at 3 cm each. So the goal of 1 ms is `kept` only for differences up to 0.33 ms.
- **A chirp counts as not heard if it is not sure which sound was the first,** for example if an echo is
  more than six times louder than the direct sound. In a room with strong echoes that can be many, or
  there is no result at all. Move the microphone closer to both speakers then.
- `left_out_while_joining` says how many chirps came between the first one of the second speaker and
  the beginning of the measurement.
- It looks for each speaker 45 ms around its place. A speaker that is further off is not measured. If
  one of its echoes lies there, the stop shows it, because the speaker itself vanishes too.
- It says nothing about how it sounds, about other places in the room, or about the sound between
  two chirps.

## Two speaker programs on one computer

`run_speakers.py` plays numbered clicks through the real player and two real speaker
programs into the two cables of a loopback card, and records both. `compare.py` then
says how far apart the speakers played each click. The [results so
far](#results-so-far) are below. The tests of these tools use made-up recordings.

### How to run

The engine must contain three changes: the player sends to speakers (`player serve
--speakers`), the speaker program (`cassist-engine speaker`), and its correction for
cards that run fast or slow. Without the last one, `off-speed.json` tests nothing useful.

It needs Linux with Python 3.13, `ffmpeg`, `alsa-utils` and `iproute2`, and a user who
may use sound devices (`id -nG` shows the group `audio`).

Loading four kernel modules needs root, and so does [unloading them](#how-to-undo-it).
Nothing else does, so do not start the scripts as root. First save which modules are
loaded already. You need that list to undo this safely:

```sh
lsmod > lsmod-before.txt
sudo modprobe snd-aloop   # the loopback card
sudo modprobe veth        # the virtual cables
sudo modprobe bridge      # the virtual switch between them
sudo modprobe sch_netem   # delay and loss
```

Then run this as the ordinary user:

```sh
cat /proc/asound/Loopback/timer_source   # must show one empty line
python3 -B tools/sync-lab/run_speakers.py --engine /path/to/cassist-engine \
  --plan tools/sync-lab/plans/start.json --out /path/to/new-folder
python3 -B tools/sync-lab/compare.py /path/to/new-folder
```

| Plan | Content | Length | Disk |
| --- | --- | --- | --- |
| `start.json` | Cold start | 30 s | 25 MB |
| `short.json` | Cold start, two quiet minutes, restart of one speaker | 5 min | 0.2 GB |
| `full.json` | Cold start, one hour, two busy processes, restart of one speaker, lost packets, network away and back | 77 min | 2.7 GB |
| `network.json` | [A harder network](#a-harder-network): unequal delay, jitter, loss, bursts, reordering, slow Wi-Fi | 10 min | 0.4 GB |
| `off-speed.json` | One card runs 0.01 % slow | 21 min | 0.8 GB |

Nothing else may use the loopback card. The player and each speaker run in a private
network of their own. A virtual switch joins the three. They end with the run, and other
computers hear nothing. The new folder keeps the recording, the plan and
what each program printed: read these logs too.

Ctrl+C ends everything. Further signals are ignored until that is done, which can take
some seconds. If the runner is killed, the kernel ends its programs, and a recorder stops
by itself 5 minutes after the end of the plan at the latest.

#### How to undo it

The runner sets the speed of both cards back itself. Only if it was killed, do this as
the ordinary user:

```sh
for card in 0 1; do
  amixer -c Loopback cset \
    "iface=PCM,name='PCM Rate Shift 100000',device=1,subdevice=$card" 100000
done
```

**Never unload `veth` or `bridge`.** That deletes every virtual cable or switch of the
whole computer, so containers and virtual machines would lose their network. They can stay
loaded until the next restart.

The other two can stay loaded too. Unload one only if it is **not** in
`lsmod-before.txt`, and nothing else uses it now. This shows both:

```sh
grep -E '^(snd_aloop|sch_netem) ' lsmod-before.txt   # what it shows must stay loaded
lsmod | grep -E '^(snd_aloop|sch_netem) '            # the third column must be 0
```

Then run only the line for that module:

```sh
sudo rmmod snd_aloop
sudo rmmod sch_netem
```


**The tolerance is fixed before the run.** It is `tolerance_ms` in the plan and is copied
into the recording. `compare.py` has no option to change it. To use another one, change the
plan and record again. `start`, `short`, `full` and `off-speed` say 15 ms, fixed before the
first run. In `network.json` [each phase has its own](#a-harder-network). 15 ms is a choice
and not a measurement: a speaker may be 5 ms off before it jumps to the right sample, so two
may be 10 ms apart, and this method can be wrong by 4.1 ms.

`compare.py` refuses a run that did not reach its end, or whose clean-up failed.

### Why the two recordings can be compared

Two recorders start at different times, and nothing in the sound tells when. A mark in
both recordings is impossible, because each cable takes sound from one program only.
A time read beside the position would add an error of its own. But the driver has
something better:

- `snd-aloop` has no clock. It counts the ticks of the kernel (jiffies). There is one
  counter for the whole computer, so both cables use the same one.
- While a recording runs, it moves on by the same number of frames at each tick, whether
  a speaker plays or not: 192 frames, or 4 ms, at 250 ticks a second.
- `/proc/asound/Loopback/cable#0` names the position of each recording and the tick to
  which it belongs. Tick times 192, less the position, is where the recording began.

So both recordings are placed on one counter exactly, however far apart they started.
This is read about ten times a second. Each reading must give the same beginning. If one
differs, frames were lost, and there is no result. This follows from the source of the
driver in Linux 6.12. It does not work if the card has a `timer_source`, which is refused.

A card at another speed can also lose some frames when a program opens it again. Then a
good run may be refused. We found no case in a simulation where a bad run was accepted.
So a plan with such a card must not restart a speaker.

### How exact it is

| Cause | Error of a difference between the speakers |
| --- | --- |
| Beginning of the recordings | 0 |
| The driver hands over 4 ms of sound at once. Where a click lies within them says nothing about time | up to 4 ms |
| A speaker reads the music between its samples, so the edge of a click can move | up to 2 frames, 0.04 ms |
| A card at another speed: its position is known only at the readings, and rounded | one frame for each tick between two readings, and 2 more |

The limit holds in the clock of the driver, which is the kernel's count of ticks. If the
virtual machine stands still for a moment, both cards stand still too, and the count
catches up later. So 194 frames of that clock are 4.1 ms only while the machine runs evenly.

The sum is `uncertainty_ms`: 4.1 ms if both cards run at normal speed, and more otherwise.
It is a limit and not an average. A tolerance below it is refused.

### What the result says

**Read `warnings` first.** They come first in the result and are also printed on standard
error. They name each phase with clicks that were not measured, outside the tolerance or
15 ms, or undecided. Good differences mean little if one speaker was silent most of the time.

For each phase:

- `clicks`: how many were due. `speakers` counts for each speaker those that were `ok`,
  `missing`, `ambiguous` (heard twice) or at an unknown time (`time_unknown`). `damaged`
  counts sounds that are not a whole click. Such a click is also `missing`. A quieter click
  counts if it is whole: a speaker lets the sound fade beside a gap. Only when a gap ends less
  than 6 frames before a click, its beginning cannot be seen, and it counts as damaged.
  If the time of such a sound is unknown, it is in `damaged_at_unknown_time` instead.
- `difference_ms`: p50, p95, p99 and the largest distance between the speakers, **only
  from the clicks that both played**. p95 needs 20 of them and p99 needs 100, otherwise
  they are left out. `signed_ms`: the smallest and the largest value. Positive means
  that the second speaker is later. Each value can be wrong by `uncertainty_ms`.
- `median_ms`: the middle one, with its sign. `jumps`: how often it changes by more than
  2 ms from one click to the next. A speaker corrects itself by at most 0.5 ms in that time.
  Over lost clicks, 0.5 ms more is allowed for each.
- `surely_within_tolerance`, `surely_outside_tolerance`, and `undecided` where the
  uncertainty does not allow an answer. `not_measured`: clicks that were not heard once
  on both speakers. These four always add up to `clicks`.

`drift` is a straight line through the longest stretch of a phase without a missing
click, and how wrong its slope can be. In a short phase that is too much to say anything.
`recovery` is the time from the start of a phase until the first of `recovery_clicks`
clicks in a row that are surely within the tolerance. There is one click every half
second, so it is no finer than that. A later click can be off again. So
`last_click_not_surely_in_sync` names the last click of the phase that was outside the
tolerance, undecided or not measured.

Each click carries its number. So a speaker that is late by one or more whole intervals
is reported as that late, and not as in sync.

### A harder network

`network.json` disturbs each way of each speaker differently. "To" is from the player to
the speaker: music and answers about the time. "From" is the other way: only questions.

There are two sets of predictions, each under the name of the rules that an engine follows:

| Name | Engine | Rules |
| --- | --- | --- |
| `silent-above-10-ms` | 695270de | Silent above 10 ms of possible error. Lost packets stay lost |
| `silent-above-25-ms-asks-again` | ee0258e2 | Silent above 25 ms, begins below 20 ms. Asks for lost packets again |

**Both were made before any run with a disturbed network.** Two runs on the undisturbed one
came first: `start.json` and `short.json`, at most 0.3 ms apart. `predict.py` made each set
with 1,000 made-up runs, and added margins:

- 1 ms to the median. A speaker looks at its card every 21 ms, and the loopback card moves
  every 4 ms. So its best look can be up to 1 ms late, for the whole run.
- 1.5 ms to single clicks, which can also meet a busy processor.
- 2 clicks and 1 jump, because a phase begins at a slightly unknown moment.

The first version had only 0.5 ms, taken from those two runs. A review found that too
tight for the reason above. It was widened before any run with a disturbed network.

These are the networks. All phases that are not named here are clean:

| Phase | Speaker 0: from / to | Speaker 1: from / to |
| --- | --- | --- |
| `unequal_delay` | 8 / 1 ms | 1 / 8 ms |
| `jitter` | 2 ± 1 / 3 ± 2 ms | 3 ± 2 / 8 ± 6 ms |
| `loss` | 0.2 / 1 % lost | 1 / 5 % lost |
| `loss_in_bursts` | 0.2 / about 2 %, 4 in a row | 1 / about 9 %, 10 in a row |
| `reordering` | 1 / 5 ms, 5 % overtake | 2 / 10 ms, 25 % overtake |
| `slow_wifi` | 2 / 2 ms | 4 / 20 ms |

And this is foretold, for the old rules and for the new ones. "Lost" has speaker 0 first:

| Phase | Median, ms: old | new | Single clicks, ms: old | new | Lost clicks: old | new | Tolerance, ms: old | new |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `cold_start` | -1 to 1 | -1 to 1 | -1.5 to 1.5 | -1.5 to 1.5 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 6 | 6 |
| `unequal_delay` | 6 to 8.1 | 6 to 8.1 | -1.5 to 9.2 | -1.6 to 9.2 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 14 | 14 |
| `after_unequal_delay` | -0.9 to 1.5 | -0.9 to 1.5 | -2.1 to 8.6 | -2.1 to 8.6 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 13 | 13 |
| `clean_1` | -1.2 to 0.9 | -1.2 to 0.9 | -2.1 to 1.5 | -2.1 to 1.5 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 7 | 7 |
| `jitter` | -0.7 to 1.9 | -0.6 to 1.9 | -2 to 4.2 | -2 to 3.9 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 9 | 8 |
| `after_jitter` | -1.2 to 1.1 | -1.2 to 1.1 | -1.8 to 3.1 | -1.8 to 3.1 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 8 | 8 |
| `clean_2` | -1.1 to 1 | -1.1 to 1 | -1.7 to 1.5 | -1.7 to 1.5 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 6 | 6 |
| `loss` | -1.1 to 1 | -1.1 to 1 | -1.6 to 1.5 | -1.6 to 1.5 | 0 to 11; 3 to 30 | 0 to 2; 0 to 3 | 6 | 6 |
| `loss_in_bursts` | -1.1 to 1 | -1.1 to 1 | -1.6 to 1.5 | -1.6 to 1.6 | 0 to 13; 2 to 27 | 0 to 3; 0 to 8 | 6 | 6 |
| `reordering` | -2.9 to 0.4 | -3.6 to 0.4 | -4.8 to 2.2 | -4.8 to 2.7 | 0 to 3; 0 to 3 | 0 to 2; 0 to 3 | 9 | 9 |
| `after_reordering` | -1.1 to 1.3 | -1.1 to 1.3 | -4.7 to 1.9 | -4.7 to 1.9 | 0 to 2; 0 to 2 | 0 to 2; 0 to 2 | 9 | 9 |
| `slow_wifi` | 0.4 to 2.7 | 6.3 to 8.5 | -1.5 to 7.2 | -1.6 to 9.9 | 0 to 2; 86 to 92 | 0 to 2; 0 to 2 | 12 | 14 |
| `clean_end` | -1 to 1.1 | -1.1 to 1.1 | -1.5 to 1.9 | -3.6 to 9.6 | 0 to 2; 0 to 3 | 0 to 2; 0 to 2 | 6 | 14 |

At most one jump of more than 2 ms from click to click is foretold in each phase, and two
in `clean_end` with the new rules. `compare.py` says for each value whether it came true
(`as_expected`, and `warnings`). **Predictions finer than 4.1 ms can be neither confirmed
nor refuted,** because each measured difference can be wrong by that much. Two different
values, such as 7 and 0 ms, can be told apart.

The new set also says **from when on** the difference stays where the phase ends (`settles`).
Otherwise two speakers could be 9 ms apart for half of `clean_end` without a warning, because
its range must allow for the first seconds. 3 s are added to what the model says. Phases
that are too short or never settle are left out:

| Phase | Settled after | Then, ms |
| --- | --- | --- |
| `cold_start` | 3 s | -1.5 to 1.5 |
| `unequal_delay` | 18 s | 5.5 to 9.2 |
| `clean_1` | 3 s | -2 to 1.5 |
| `after_jitter` | 5 s | -1.7 to 1.6 |
| `clean_2` | 3 s | -1.7 to 1.5 |
| `loss` | 3 s | -1.6 to 1.5 |
| `loss_in_bursts` | 3 s | -1.6 to 1.6 |
| `slow_wifi` | 40 s | 6.4 to 9.9 |
| `clean_end` | 5 s | -1.6 to 1.8 |

The words that must be said and the settling were added after a review, also before any run
with a disturbed network. The values that were there before did not change.

**A known weakness of the old set:** the model was refined for the new engine, before any run
with a disturbed network. A question can now be on its way while the network changes. With that,
28 of 300 made-up runs with the old rules left the range for single clicks in `clean_end`, and
38 of 300 in a review with other random numbers. The
old set was not changed. A small miss there says little about the engine.

The reasons:

- A speaker cannot see how a delay divides between both ways, and takes the middle. So it
  is wrong by half the difference of the two ways: 3.5 ms for 8 and 1 ms. The other
  speaker is wrong by as much the opposite way, which makes 7 ms.
- What was learned on a good network stays in use, but loosens by 0.5 ms a second. So
  errors appear and vanish over seconds. Small ones are corrected by 1 ms a second at most.
  Above 5 ms a speaker jumps.
- Lost music is silence. A click fails if any of its 2 or 3 packets is lost. With the new
  rules a speaker asks up to three times for a lost packet, over the same bad network. In
  the model almost all come back in `loss`. In `loss_in_bursts` a few do not, because a
  long burst also takes what is sent again, or there are too many to ask for.
- Above a limit of possible error a speaker is silent. That is half the time there and
  back, and some loosening. In `slow_wifi` that is 12 ms. With the old rules, speaker 1
  falls silent after 30.4 to 30.6 s in the model. With the new ones it plays on, but 8 ms
  late, because its delay is 4 ms one way and 20 ms the other.

The tolerance of each phase is the largest difference foretold, plus the 4.1 ms that this
method cannot tell, rounded up, and at least 5 ms. **So "within tolerance" here means "as
the design works", and not "good".** Therefore `against_common_limit` holds every phase
against 15 ms as well.

**What the design must fail, known before the run:**

- `slow_wifi`, old rules: the second speaker falls silent for more than half of the phase.
  New rules: it plays, but the two are about 7 to 8 ms apart.
- `unequal_delay`: about 7 ms apart with both, for as long as the delay lasts. No speaker
  can notice which way is slower.
- `loss` and `loss_in_bursts`, old rules: gaps in the music. New rules: few or none.
- Not in the plan: a delay in one way only, opposite for both speakers. With the old rules
  they play up to 19 ms apart. With the new ones, the model gives 39 ms if it is so from the
  start, and 49 ms if the network was good before. The limit of 25 ms accepts that: two speakers
  are then at most 50 ms apart. They should say `playing_within_30_ms`.

Where the values come from:

- 5 % loss: [RFC 9119, section 3.1.1](https://www.rfc-editor.org/rfc/rfc9119.html#section-3.1.1)
  calls 5 % or more "not uncommon" for multicast over Wi-Fi.
- 24 ms there and back in `slow_wifi`: a study of
  [Wi-Fi on a campus](https://1989chenguo.github.io/Publications/WiLy-INFOCOM16.pdf) found
  over 20 ms for the Wi-Fi part alone in more than half of the packets, but only at its
  access points in offices, which had poor conditions. In its dormitories, a tenth of the
  packets needed over 30 ms. Neither is a home.
- **Everything else is an assumption:** how delay divides between both ways, the jitter, the
  length of bursts, the share of packets that overtake, and 1 % loss for good Wi-Fi. They
  are chosen to be hard but possible, not measured in a home.

**Did the network do it?** `network.jsonl` holds what the kernel counted. For each phase
and way, `compare.py` checks the settings of netem and how many packets passed, were lost
and overtook others. It warns if that cannot be chance, and shows the counts as `network`.
This tells 5 % loss of music from 10 %. A loss of 0.2 or 1 % of the few questions is too
rare to be counted safely, so there only the settings are checked. A delay is not counted by
the kernel either. If the plan disturbs the network and `network.jsonl` is missing, there is
no result. Recordings from before there were counters get a warning, if they lost packets.

**Did the speakers tell the truth?** `words.jsonl` holds what each speaker said, and between
which two ticks. The new engine names a limit: how far it can be from the right moment.
Two speakers can be as far apart as both limits together. `claims` counts the clicks at which
the measured difference was larger than that and the 4.1 ms of this method. **There must be
none.** `words_speaker_0` and `words_speaker_1` list what was said in each phase. This is
foretold for the new rules (5, 10 and 30 stand for the words with that limit):

| Phase | Speaker 0 may say | must say | Speaker 1 may say | must say |
| --- | --- | --- | --- | --- |
| `cold_start` | 5, waiting | 5 | 5, waiting | 5 |
| `unequal_delay` | 5, 10 | 5, 10 | 5, 10 | 5, 10 |
| `after_unequal_delay` | 5, 10 | - | 5, 10 | - |
| `clean_1` | 5, 10 | 5 | 5, 10 | 5 |
| `jitter` | 5 | 5 | 5, 10 | 5 |
| `after_jitter` | 5 | 5 | 5, 10 | - |
| `clean_2` | 5 | 5 | 5, 10 | 5 |
| `loss` | 5 | 5 | 5 | 5 |
| `loss_in_bursts` | 5 | 5 | 5, waiting | 5 |
| `reordering` | 5 | 5 | 5, waiting | 5 |
| `after_reordering` | 5 | 5 | 5 | 5 |
| `slow_wifi` | 5 | 5 | 5, 10, 30 | 5, 10, 30 |
| `clean_end` | 5 | 5 | 5, 10, 30 | 5, 30 |

A word must be said if every made-up run has it for half a second or longer. This catches
a speaker that names the same limit all the time. There is a warning if a word is missing,
if nothing was recorded, and if measured clicks had no claim to check
(`clicks_with_a_claim` counts those that had one).

**The claim check sees only the sum of both limits.** So one speaker can claim too little
unnoticed while the other one claims more than it needs. It cannot show which of the two is
wrong, nor that both are wrong by the same amount. And the limit of the engine leaves out by
how much it can misjudge the position of its card, here up to 1 ms for each speaker. When a word changes, the wider limit counts for up to 0.25 s, because sound is
written that long before it is heard. The older engine says only `playing`, which claims nothing.

**For another engine** give its rules a name in `RULES` in `predict.py`. Add what this
prints to `predictions` in the plan, before any run. Keep the old predictions:

```sh
python3 -B tools/sync-lab/predict.py tools/sync-lab/plans/network.json \
  --rules silent-above-25-ms-asks-again --times 1000
```

`run_speakers.py` refuses this plan unless `--rules` names the rules of the engine. For
695270de that is `silent-above-10-ms`, and for ee0258e2 `silent-above-25-ms-asks-again`. The name is kept in the recording. It is not checked
against the engine, so take care to give the right one.

### What it cannot show

- **Anything about real sound.** There is no real card, amplifier, loudspeaker or room.
- **Differences below about 4 ms.** This test cannot tell 0 from 4 ms.
- **Two computers.** The player and both speakers use one clock and one kernel, also when
  each has a network of its own. So `network.json` tests delay and loss, but not clocks
  that run at different speeds or stand still.
- **A real network.** Delays and losses are made up. They hit music and answers about the
  time alike, but Wi-Fi treats multicast and other packets differently.
- **Cards that drift like real ones.** A shifted card is off by a fixed amount.
- **Sound lost between two clicks.** Only the clicks are compared, about 8 ms in every
  half second. A gap elsewhere is not seen.
- **Whether both are late together.** Only the difference between them is measured.
- **A wrong position report.** The speakers and this test rely on the same driver.
- **The last 50 ms of a stream,** which the driver can lose. The track ends with silence.

### Results so far

All on 23 December 2026, on one virtual machine with Debian 13 (x86-64, kernel 6.12.122, 4
processors) and two virtual sound cards. Real `ffmpeg`, real `aplay`, one real player and two
real speaker programs. Every limit and prediction was fixed before its run.

**Quiet network.** Engine 695270de, limit 15 ms. Read with the current `compare.py`; the first
one had printed 0.3 instead of 0.4 ms for the 5 minutes.

| Run | Clicks measured | Largest difference | Uncertainty |
| --- | --- | --- | --- |
| Start, 30 s | 55 of 55 | 0.2 ms | 4.1 ms |
| 5 minutes, one speaker restarted | 594 of 595 | 0.4 ms | 4.1 ms |
| 21 minutes, one card 0.01 % off | 2512 of 2512 | 0.5 ms | 4.7 ms |

**Unfriendly network,** `network.json`, before and after two changes to the engine: lost music
is asked for again, and a speaker goes silent only above 25 ms of possible error instead of 10.

| Phase | Lost clicks, 695270de | Lost clicks, ee0258e2 | Median difference, both |
| --- | --- | --- | --- |
| 1 % and 5 % of packets lost | 13 of 120 | 0 of 120 | 0.0 ms |
| The same lost in bursts | 19 of 120 | 2 of 120 | 0.0 ms |
| Slow in one direction, as on poor Wi-Fi | 89 of 150, one speaker silent | 0 of 150 | 1.4 and 7.2 ms |
| Delay opposite for both speakers, 7 ms | 0 of 120 | 0 of 120 | 7.0 ms |

Every value was within its prediction, for both engines, in all 13 phases. The
speakers of ee0258e2 also say how exact they are, and never claimed more than was measured
(the check sees only both limits together). Those of 695270de do not say it.

**76 minutes,** `full.json`, engine ee0258e2, limit 15 ms, uncertainty 4.1 ms:

| Phase | Clicks measured | Largest difference |
| --- | --- | --- |
| Start, 1 minute | 115 of 115 | 0.1 ms |
| Quiet, 1 hour | 7189 of 7189 | 0.6 ms |
| 2 busy processes on 4 processors, 5 minutes | 599 of 599 | 0.3 ms |
| After that, 1 minute | 120 of 120 | 0.2 ms |
| One speaker restarted, 2 minutes | 239 of 240 | 0.4 ms |
| 5 % of packets to one speaker lost, 5 minutes | 599 of 599 | 0.3 ms |
| No packets to that speaker, 15 seconds | 1 of 30 | not usable |
| Network back, 2 minutes | 239 of 240 | 0.3 ms |

In the hour, the speakers did not drift apart: 0.0 ppm, uncertainty 3.4. The one cut off fell
silent, and was in sync again 0.8 s after its network came back. Both cards share one clock, so
this says nothing about the drift of real ones.

**What this shows:** on a quiet network, the two were no further apart than about 5 ms. The
smaller numbers are below what the method can tell. Lost packets no longer make many gaps.
**With an unequal delay, the speakers play about 7 ms apart and cannot know it.**

**What it does not show:** all runs were made before the speakers got their new sound filter
(`engine/src/speaker/filter.rs`). An engine with it has not been measured. One computer, one
clock and virtual cards. The bad network was made
by the kernel, and its values are mostly assumptions. No real sound card, loudspeaker, second
computer or Wi-Fi was used, and nobody listened.
