# Release records

One file for each release: `<version>.json`. The [release workflow](../flow/README.md)
writes it. The owner approves it in a pull request that changes nothing else, and that
approval is his yes to publish exactly these files.

A record on `main` means "approved", not "published". Its version is never used again.
