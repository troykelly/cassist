# Working on cassist

**Every task, branch and pull request names the item of the [binding
scope](docs/README.md#binding-scope) that it serves,** or the part of the product
that several items need (control, sources, timing, build, safety). If it brings
none of them closer, do not start it. The [hosted services](docs/README.md#hosted-scope)
are required too, but do not come before the MVP. The scope decides WHAT is built
and wins there over every other text. It does not decide whether the rules on
safety, licences, privacy and publishing apply: they always do.

Build the simplest thing that is robust. Security in proportion to a tool for the
home.

> **EFFICIENCY** every CPU cycle, byte, etc is worth saving if we can be more
> efficient. No gain is really too small - it all adds up.

The owner's words. First correct, never faltering and in sync; then efficient. Each
pull request has the [cost table](docs/architecture.md#reliability-and-cost-gate),
and each review a section on efficiency.

Read the [requirements](docs/README.md), [architecture](docs/architecture.md)
and the nearest component instructions before editing. More specific instructions
add local checks; they cannot relax safety, licensing or broadcast invariants.
This scaffold contains no product: do not add demo implementations to fill gaps.

- Own architecture, interaction and visual design, implementation, tests, docs,
  independent review, PR, CI repairs, merge and verification within the request.
  A merge is not a deployment. Only authorised GitHub release publication
  triggers deployment. Never publish without explicit authority. One exception: the
  owner approved the portal's staging site and its deployment on 26 December 2026. The
  lead agent set its limits: no GitHub Release needed, only the staging Worker, on only
  `staging.cassist.app`, by its workflow from the head of `main` after Scaffold passed
  there, with test data and Stripe test mode only, and with rollback. See the release policy.
- Follow the [release policy](docs/releases.md) for every deployable or
  publishable asset. Ship one unified CalVer through fully automated, atomic,
  idempotent releases. Add each target's automation, verification and recovery
  with the target. No manual releases or independent component versions.
- Never assign setup, configuration, release or recovery tasks to the operator.
  Automate them. For unavoidable UI-only work, obtain explicit authorisation
  and do it yourself. Ask the operator only for decisions, authorisation or
  shared-browser access and authentication. Take control back after sign-in.
- Keep one reviewable change per branch. Use isolated worktrees for concurrent
  writers. Preserve unrelated edits. Record major trade-offs as decisions in docs.
- Prefer applicable RFCs, platform APIs and measured evidence. Review every change
  for reliability and cost. Explain non-applicability. Never trade
  correctness or sync for a benchmark.
- Apply the [Audio MVP review gate](docs/video-readiness.md#audio-mvp-review-gate)
  to media changes. Record evidence or exclusions in the PR. Preserve future
  video support without adding a video runtime to audio-only paths.
- All media runs through the engine. Never route playback through cassist cloud.
  The only [asset exceptions](docs/remote-browse.md) are protected proxy/cache
  of engine-derived artwork for paid remote browse and, when video launches,
  bounded video-source previews via Cloudflare MoQ for paid Android only.
  Future local Cast video uses direct LAN MoQ from engine to receiver, never
  Cloudflare. No generic relay or failure fallback.
  Local operation needs no account.
  Registration and telemetry are separate opt-ins, both off by default.
- This is public. Use synthetic fixtures. Fetch private test settings only from
  the root DSH environment at point of use. Never read workspace dotenv files
  for tests. Never expose values, endpoints, library data or captured responses
  in logs, commands, fixtures, commits, PRs, screenshots, issues or CI.
- Respect the [licence map](LICENSE). No proprietary imports into open components.
  Check upstream terms before adding codecs, SDKs, media or generated files.
- Run `bin/check` and the relevant [platform checks](docs/development.md).
  Add regression tests with behavior. For UI, pass the two [design
  gates](docs/README.md#audio-mvp): review the design before coding, then inspect
  actual renders, accessibility, errors and constrained layouts.
- Obtain independent review of the exact candidate (prefer a different vendor).
  Resolve findings, repeat affected checks and review changed code. Include real
  evidence and untested limits in the PR. Never bypass hooks, checks or rules,
  self-approve, force-push or invent results. Confirm CI and the merged SHA on
  origin/main. Record remaining gaps; do not claim unsupported capabilities.
