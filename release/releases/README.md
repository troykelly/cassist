# Release records

One file for each release: `<version>.json`. The [release workflow](../flow/README.md)
writes it. The owner approves it in a pull request that changes nothing else, and that
approval is his yes to publish exactly these files.

A record on `main` means "approved", not "published". Never edit or delete one: later
releases stop then. `<version>.withdrawn.json` takes back a version that was
[never published](../flow/README.md#withdraw-a-version).
