# Frozen Gate 1 evidence

Android Design supplied seven original static PNGs and their SHA-256 manifest.
All seven verified against that manifest before and after copying, unchanged.
Verify in this directory with `sha256sum -c SHA256SUMS`. The imported draft
notes and review supplement were updated only to reflect approval and link to
this provenance instead of a renderer that is not shipped here.

The original `render.py` SHA-256 was
`2201a41b3555f1e26ce77ecb8ef31fa1b0d17dac235f050a0751a773d7107eff`.
It was an Apache-2.0 static design tool using predecessor board helpers at
`f26c60547d96ec1a60a0fbec408e1c33ef8d92d3b969cd5be8f765e38f919524` and
host librsvg, Cairo and DejaVu system fonts. It depended on the reviewing
worktree layout. It was not imported, ported or rerun. The digest identifies
the original renderer; it is not a claim of portable reproduction.

The artwork is original Cassist design, Apache-2.0 under the repository licence
map. These images are not Android captures, Play assets or proof of Gate 2.
