# Release inventory and evidence gate

The [release policy](../../docs/releases.md) lets a release name its targets.
[The inventory](targets.json) records planned obligations, not capabilities.
`preflight.scope` decides what a release includes, from the statuses and from the
records of earlier releases. It cannot be chosen:

- Every `ready` target is included, even if its files did not change.
- A `planned`, `blocked` or `unsupported` target is left out and must be listed as such.
- A target of an earlier release can never be left out.
- `engine-linux-amd64`, `engine-linux-arm64`, `home-assistant-integration` and
  `release-assets` are in every release, always together.

## Inputs and validation

Run the gate from the root of the trusted checkout on protected `main`, never
using a script from an untrusted tag. The candidate's inventory and path checks use
its Git commit tree, not whatever files happen to exist in the working copy.

```sh
python3 -m release.inventory.preflight preflight \
  --commit "$candidate_sha" --manifest "$manifest" \
  --manifest-sha256 "$reserved_manifest_sha256" \
  --evidence "$evidence" --records "$evidence_store" --reports "$report_store" \
  --released $targets_of_earlier_releases
```

`--released` is mandatory, so that nobody forgets it. For the first release, give it
without names. Take the names from the records of the public releases on `main`.

- **Inventory:** schema `1`, with a `targets` object keyed by target ID. A target
  declares its `status`, the `delivery`, `verification` and `recovery` path
  arrays, and the required keys for `artifacts`, `infrastructure_plans`,
  `migration_checksums` and `platform_mappings`. Path arrays must be nonempty
  for each ready target, with nonempty, regular, committed files. Left-out targets
  keep their required keys. The validator
  has a policy floor: removing a required target or item from both the inventory
  and the manifest cannot satisfy the gate. Add future targets to the inventory
  and update the policy floor when the policy makes them mandatory.
- **Manifest:** schema `1`, `version` (validated by the [canonical CalVer parser](../versions.py)),
  `channel` (`preview` or `stable`),
  `environment` (respectively `preview` or `production`), `commit` (full Git SHA),
  `inventory_sha256` (exact candidate inventory bytes), `targets` (exactly
  the included targets) and `not_included` (all others, sorted). Each target maps the keys of all four inventory item
  arrays to exact content SHA-256 values, except platform mappings, whose values
  are nonempty strings. Use an empty object for an inapplicable category. Pin
  the SHA-256 of the exact UTF-8 manifest bytes in durable release state before
  rollout; a retry must use the same pin, not recompute it from changed input.
- **Evidence index:** schema `1`, `manifest_sha256`, and `targets` (exactly the
  manifest targets). Before rollout, each target needs `prerequisites`, `rights`
  and `recovery` pass records. At `completion`, each target also needs `delivery`
  and `verification` pass records. Actual-provider verification covers the
  intended environment, channel, published digests and end-to-end health; a
  pending store review is not a pass. Recovery evidence backs readiness to
  restore or recover forward, not an assertion that recovery occurred.
- **Evidence records:** Each index entry has `result: "pass"` and `sha256`, the
  content address of a UTF-8 JSON file named by that lowercase digest under
  `--records`. That file has `schema: 1`, `manifest_sha256`, `target`, `step`,
  `result: "pass"` and `report_sha256` (digest of the associated report). The
  gate checks the record and the bytes of `report.<sha256>` in `--reports`
  (defaults to `--records`). Reports are opaque and may be shared by several
  records. Use only trusted writers and storage; do not embed credentials or
  private provider settings in these inputs.

Missing or malformed input exits nonzero. JSON duplicate keys are rejected.
The gate requires regular files and caps the inventory, manifest and evidence
index at 1 MiB each, records at 16 KiB, and reports at 64 MiB. Opens reject
symlink leaves, including directory path components for record and report stores;
reports also reject hard links. Keep both stores trusted and quiescent while
checking and using evidence.
Run `completion` with the same manifest and pin and the completed evidence
index. A zero exit confirms structure, record binding and report digests; it does
not authorize an actor, run the declared paths, verify actual providers or artifacts,
ensure platform mapping order, write durable state, or set a release pointer.
Publication, locks, verified evidence producers, and recovery remain out of
scope. The [release workflow](../flow/README.md) uses only `scope`. For releases that
hold nothing but downloads, the approved release record takes the place of the manifest.

For local lifecycle admission and completion, use
`preflight.evidence_records(record_store, report_store)` as the trusted
`has_record` callback. Existing manifest, evidence and durable state formats
are unchanged. Keep or restore the same report bytes to resume verification
of existing evidence; a missing report is not permission to regenerate or
rebind an admitted release. Historical completed decisions are not reopened.

## Verify staged bytes

The separate offline byte gate runs all structural checks and verifies an exact
phase-specific staging directory. Use the trusted checkout and full candidate
commit as above. Supply the independently persisted manifest pin and the exact
evidence-index pin from trusted automation; never calculate either expected pin
from the directory under verification. Completion reuses the manifest pin and
has its own evidence-index pin.

```sh
python3 -B -m release.inventory.staged preflight \
  --commit "$candidate_sha" --stage "$sealed_stage" \
  --manifest-sha256 "$reserved_manifest_sha256" \
  --evidence-sha256 "$phase_evidence_sha256" --released $targets_of_earlier_releases
```

There are no path declarations or subdirectories in the stage. Put each opaque
blob at its exact, case-sensitive logical name:

| File name | Verified against |
| --- | --- |
| `manifest.json` | Manifest pin, committed inventory, candidate and channel |
| `evidence.json` | Phase evidence pin and manifest binding |
| `artifacts.<target>.<key>` | Corresponding manifest digest |
| `infrastructure_plans.<target>.<key>` | Corresponding manifest digest |
| `migration_checksums.<target>.<key>` | Corresponding manifest digest |
| `record.<sha256>` | Referenced evidence record and target/step/manifest binding |
| `report.<sha256>` | Exact retained report bytes referenced by verified records |

Platform mappings are strings, not files. Shared report digests use one file.
An archive is a blob here; this tool does not interpret its contents. Missing,
extra, switched or corrupt files fail the gate. It rejects symbolic links in
the supplied path, symbolic and hard links in the stage, and special files.

Use a private, trusted local POSIX directory. Finish all producer writes before
verification; for crash-safe publication of a stage, producers should flush their
files and directories and atomically rename a private work directory on the same
filesystem. Leave interrupted work outside the sealed directory. The gate does
not clean, repair, promote, or persist results. A partial file fails its digest;
leftover temporary entries fail even when all required files are present. Retry
the same pinned bytes. Keep the directory quiescent from verification through
use, under external coordination. Descriptor-relative opens and identity/metadata
checks detect file changes without following links, but do not lock producers,
defend against a privileged filesystem writer or attest later reads.

The [local quarantine adapter](../recovery/README.md#receiver-quarantine)
rehashes its two manifest-pinned receiver inputs using the descriptor actually
consumed. Its copy sink is unpublished until digest and identity checks finish;
a callback can receive bytes before verification succeeds. This narrow
consumption step does not replace the whole-tree gate or the admission decision.

The gate bounds the stage to 2,048 files and 64 GiB total, with 8 GiB per payload,
64 MiB per report and the document/record limits above. It streams payload and
report bytes with one reusable 1 MiB buffer; JSON documents are separately size
limited. Disk reads and SHA-256 work are linear in accepted bytes. It writes
nothing, retains no process state, and makes no network calls. A pass does not
verify report claims, signature semantics, licensing, provider results or release
authority. It does not change the checked-in inventory's readiness.

## Checks and overhead

```sh
python3 -B -m unittest -v release.inventory.test_preflight release.inventory.test_staged
```

The gate is a one-shot Python standard-library tool with local Git reads and
no provider, credential, or network calls. It scans the candidate tree once,
checks each referenced blob size at most once, and hashes the input documents
and required records. The standalone evidence reader streams each referenced
report in chunks of at most 1 MiB, rechecking shared reports for each record.
The standalone reader has no aggregate report-byte cap; the exact staged gate
retains its separate stage-wide cap. No state persists after exit. The tests use
small, synthetic inputs. No media-path, platform runtime, or provider benchmarks
apply.
