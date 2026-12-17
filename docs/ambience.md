# Ambience inventory and rights decision

**Decision (2026-12-17 UTC):** No Google Voice Delight recording is eligible
for cassist. Public HTTP access does not establish permission. This records only
the ambience portion of [issue #25](https://github.com/troykelly/cassist/issues/25),
not sleep-timer implementation or verification.

## Inventory and availability

[Google Home and Nest Help](https://support.google.com/googlehome/answer/7364558?hl=en)
lists the 16 choices below under “Choose your ambient sound.” This is the full
list on that public page, not a Voice Delight file manifest. It gives no asset
URLs or mappings. The Help labels, inferred filenames and HTTP observations are
separate evidence. Community [filename leads](https://www.reddit.com/r/homeassistant/comments/9n0llr/google_ambient_sound_urls/)
are not publisher documentation or rights evidence.

Paths in the table are relative to
`https://www.gstatic.com/voice_delight/sounds/long/`. Filename matches are
candidates, not verified recording identities. `404` applies to the specified
path, not to the availability of the named sound on a Google device. No row is
cleared for product use, even where the server returned audio.

| Google Help choice | Candidate or mapping gap | Public result |
| --- | --- | --- |
| Babbling brook sounds | `brook.mp3` | `200` HEAD, `206` range |
| Ocean sounds | `ocean.mp3` | `200` HEAD, `206` range |
| Rain sounds | `rain.mp3` | `200` HEAD, `206` range |
| River sounds | `river.mp3` | `200` HEAD, `206` range |
| Running water sounds | No mapping; `running_water.mp3` tested | `404` HEAD |
| Thunderstorm sounds | [`thunder.mp3`](https://www.gstatic.com/voice_delight/sounds/long/thunder.mp3), named in the [requirements](README.md) | `200` HEAD, `206` range |
| Water sounds | No mapping; `water.mp3` tested | `404` HEAD |
| Country night sounds | `country_night.mp3` | `200` HEAD, `206` range |
| Forest sounds | `forest.mp3` | `200` HEAD, `206` range |
| Nature sounds | No mapping; `nature.mp3` tested | `404` HEAD |
| Outdoor sounds | No mapping; `outdoor.mp3`, `outdoors.mp3` tested | `404` HEAD |
| Fireplace sounds | `fireplace.mp3` | `200` HEAD, `206` range |
| Oscillating fan sounds | `oscillating_fan.mp3` | `200` HEAD, `206` range |
| White noise | No mapping; `white_noise.mp3`, `whitenoise.mp3`, `white-noise.mp3` tested | `404` HEAD |
| Baby shusher | No mapping; `baby_shusher.mp3`, `shusher.mp3` tested | `404` HEAD |
| Lullaby | No mapping; `lullaby.mp3` tested | `404` HEAD |

One further endpoint, `pink_noise.mp3`, returned `200` HEAD and `206` for the
range request. No Google source found equates it with the White noise choice.
The Help text labels “Play relaxing sounds” and “Play ambient noise” as commands
for an unspecified sound; they do not establish another fixed recording. The `/voice_delight/`, `/voice_delight/sounds/`
and `/voice_delight/sounds/long/` paths and `long/index.html` returned `404` on
HEAD. No primary public file index was found. This leaves nine plausible Help
mappings, seven unverified Help mappings and one responsive, unmapped endpoint.
Neither aliases, alternate encodings nor additional recordings can be ruled out.

### Probe scope

Unauthenticated HTTPS from one host on 2026-12-17 UTC: HEAD first, then GET with
`Range: bytes=0-0` on the ten candidate MP3 paths with `200` HEAD. All ten range
responses reported `audio/mpeg`, `Content-Range: bytes 0-0/57602197`, and one
byte received. Body output went to `/dev/null`; the request capped transfer size
at one byte. No audio or response captures were retained. The result proves
public endpoint response at the time of the check, not identity, successful
full decode, Google Home playback, ongoing availability, or any service guarantee.
Do not run live probes as part of builds, product startup, or CI.

## Rights and distribution

- The consumer Help page describes playback on Google speakers or displays. It
  does not grant cassist rights to fetch and play, mix or re-encode, cast or
  multicast, copy, bundle, or redistribute the recordings. No asset-specific
  grant or terms authorising those uses were found. The CDN host, MIME type and
  public cache headers are not a licence or a supported third-party API.
- [Google's general terms](https://policies.google.com/terms?hl=en-US) distinguish
  Google content (Google retains intellectual property rights; use is subject to
  applicable terms) from others' content (permission or another lawful basis is
  required). They do not establish ownership of these recordings or grant the
  rights cassist needs. This decision does not assume a copyright exception.
- The separate [Conversational Actions Sound Library](https://developers.google.com/assistant/tools/sound-library?hl=en)
  limits use to Actions the developer creates and prohibits standalone distribution.
  Its [Ambiences page](https://developers.google.com/assistant/tools/sound-library/ambiences?hl=en)
  points to `actions.google.com/sounds/v1/ambiences/` OGG samples, not these CDN
  MP3s. The documentation footer's CC BY 4.0 and code samples' Apache 2.0 notices
  do not license Voice Delight audio. The Actions restrictions neither establish
  Voice Delight terms nor supply a workaround.
- The [licence map](../LICENSE) leaves third-party terms intact. No Google media
  belongs in source, fixtures, artifacts, containers, app packages, release
  assets or caches. No mirroring, hotlinking in the receiver, or runtime fetch of
  these records by cassist. Do not expose them as selectable defaults or fall back
  to them through a generic URL source. The research URLs are not runtime config.

## Fallback and evidence needed to revisit

Until cleared, leave Google choices unavailable and keep fade-to-silence with
owning-session teardown as the no-source path. Do not silently substitute a
recording or make another session part of the transition. Use deterministic,
locally generated PCM (for example, a tone or seeded noise) to exercise eligible
crossfade and unavailable-source paths without a network dependency or media
fixture. This is a test strategy, not a claim that a replacement ambience pack
or timer ships.

Before enabling any asset, record authoritative provenance and mapping, the
rights holder or authorised licensor, the applicable grant and conditions, and
availability for an approved engine fetch. Clearance must cover the proposed
use (including playback, mixing/re-encoding and LAN delivery), relevant
territories and any attribution or use limits. Any proposed copying, caching or
distribution requires explicit scope for that use and [release verification](releases.md).
The [architecture](architecture.md#trust-boundary) still requires the engine as
the only source-fetch path: never route or store media through cassist cloud,
and never point a receiver directly at a provider. This note adds no runtime
CPU, allocation, storage or network cost.
