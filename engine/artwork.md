# Engine-local artwork preparation

This increment implements the engine side of the [v1 LAN artwork envelope](../api/v1/library.md#engine-only-artwork), not an enabled HTTP route. The provider adapter and LAN service must bind item projection and fresh authority before exposing an ID. The code neither configures a provider nor grants rights. Provider use is disabled unless trusted provisioning has positively established a local-display right for the exact account; every registration, fetch and send also checks current authority. No cloud handoff, shared cache, fallback, or media relay is implemented. A separate remote delivery protocol must not reuse LAN grants.

`artwork::Service` owns an in-memory table of opaque 128-bit display IDs (maximum 1,024 grants and 64 per controller). Each ID resolves only for the original controller to the original immutable account object and typed item ID. Registration is trusted metadata work, never a request action. Configuration replacement, item removal and ACL revocation require live checks against this exact tuple and invalidation of affected IDs; the service exposes explicit invalidation. There are no provider credentials or URIs in IDs, errors, debug output or response metadata. Use one service for the engine. Per-account rights false or a missing, revoked, foreign, invisible or permanently unsupported image is concealed as `404`; invalid authentication is `401`, busy `429`, temporary unavailability `503`. LAN integration must emit a fixed PNG content type and no-store response with owned bounded bytes, never upstream headers.

`prepare` rechecks after network and after worker completion (including permanent rejection, not just success). `Prepared::commit` rechecks the exact original record and deadline, and invokes the LAN owner's synchronous authority-and-admission callback. The LAN owner must acquire its own authority lock inside this callback, authenticate, recheck the original account and item and commit under that authority lock. Do not call artwork methods while holding LAN authority, and do not re-enter artwork from the callback. No await runs under either lock. Already-admitted bytes may transfer after authority is released, as with existing LAN responses; bound LAN send time and associations separately.

The only provisioned upstream shape in this increment is the Audiobookshelf item cover on the account base path. The engine constructs the fixed path from a typed ID and directly connects to a pinned address with explicit TLS roots and matching server identity. One GET, no DNS, redirects, retries, error-body reads or upstream address fallback. Only `200` with one explicit `image/png` or `image/jpeg` type and unencoded, explicit HTTP framing enters the worker. The type must match the bytes. Neither input type implies permission to admit a response.

The worker permits only noninterlaced RGB/RGBA eight-bit PNG with IHDR, bounded IDAT chunks and IEND. No ancillary metadata, palette, animation, trailing bytes, or original bytes survive. A strict, scratch-buffered zlib validation pass caps inflated scanlines at dimensions plus one sentinel byte; it requires exact expansion, checksum and end-of-stream, because the `png` decoder intentionally tolerates some surplus and incomplete streams. The `png` decoder performs bitmap decoding and chunk integrity validation; the encoder emits a new static image, preserving aspect ratio with nearest-neighbor scaling and no enlargement. The codec implementations are upstream crates; local framing checks only impose the application input policy.

Limits per engine artwork service: one active request, no application queue, 2 s network/preparation/response-admission window, 1 MiB HTTP body, 1,024 pixels per axis and 4 MiB caller-owned decoded raster, 120 pixels per output axis, and a hard 65,536-byte output writer. Accounting envelope: ≤1 MiB retained input, ≤4 MiB raster, 8 MiB decoder allocation budget, <128 KiB application thumbnail/encoded bytes, and small zlib/HTTP scratch; <16 MiB modeled image memory, not a measured total process RSS guarantee. Decode/re-encode runs off the render path. Cancellation closes the in-flight connection or aborts a not-yet-started worker. Running CPU work cannot be preempted; it retains the global slot until it returns. Timeout is not hard CPU preemption. The PNG worker, callbacks and network run outside render and audio clocks.

Synthetic ARM64 release normalization probe: 30 passes, 1024×1024 RGBA (flat synthetic pixels), 6,358 B received and 662 B produced, median 0.96 ms and observed max 1.56 ms on the development host. Reproduce with `cargo test --locked --offline --release -p cassist-engine --lib maximum_resolution_cost_probe -- --ignored --nocapture`. This excludes TLS, queueing, and audio deadlines; it neither proves a hard 100 ms limit nor zero missed deadlines. Constrained ARM64/Pi load, worst-case CPU, retained-memory measurements, and simultaneous audio drift/loopback remain unverified.

Pinned `png` and `flate2` use the pure-Rust defaults; nine new active upstream archives were inspected and have exact checksum, MIT text selection and complete packaged notice paths under [engine dependency rights](../release/rights/README.md). The four supported Cargo target closure checks have the same image dependency set. The `zlib-rs` lock entry is inactive. This is source-dependency evidence, not binary or redistribution clearance. The LAN source evidence has been integrated; native TLS/link and release blockers remain.

### Baseline JPEG increment

JPEG uses exact scalar `zune-jpeg 0.5.17` and `zune-core 0.5.5`, with optional
default features, SIMD and arithmetic disabled. A bounded framing check
requires one baseline frame, one complete interleaved scan, 8-bit grayscale
or three color components with standard sampling, and terminal EOI. It
rejects progressive, lossless, CMYK/YCCK, additional scans, MPF and trailing
bytes. It strips APP/COM metadata before decoding except the fixed-size
Adobe color interpretation marker, which is never emitted. It ignores ICC
color profiles (no color-managed rendition), XMP, embedded thumbnails and
comments. It reads only bounded EXIF IFD0 orientation with both byte orders;
duplicate or malformed orientation fails closed. All eight transforms apply
when indexing thumbnail pixels without allocating a rotated image. Decoder
strict mode, dimensions, and full reported output are checked before encoding.

JPEG bounds: ≤1 MiB received, ≤1 MiB sanitized copy during framing, then the
received copy drops before decode; ≤3 MiB RGB result and MCU-row scratch only
for the allowed scan. Decoder feature/pin updates require revisiting the
allocation model. The existing 8 MiB CPU-worker decoder allowance, 120 px
rendition, 64 KiB encoded cap and overall <16 MiB model remain. This is not
an allocator-enforced cap on third-party decoder internals or a process RSS
measurement. The worker polls deadline/abort at envelope, header and decoder
MCU-row boundaries; it retains the permit until exit. Bounded PNG encoding
is not interruptible. No hard real-time CPU preemption is claimed.

This is source-only and does not qualify broad provider-format support,
enable an HTTP route, authorize redistribution, or demonstrate simultaneous
audio deadlines. See the [JPEG redistribution blocker](../release/rights/README.md#jpeg-source-evidence-only).

ARM64 development-host release probe: 30 synthetic 1024×1024 baseline
decodes plus PNG normalization, 46,563 B input and 806 B output, median
2.00 ms and maximum 2.84 ms. Reproduce with
`cargo test --locked --offline --release -p cassist-engine --lib jpeg_full_axis_cost_probe -- --ignored --nocapture`.
Flat synthetic content and loopback-free timing are not a worst-case bound.
