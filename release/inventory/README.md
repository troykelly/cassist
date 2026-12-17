# Release inventory and evidence gate

The [release policy](../../docs/releases.md) requires every target on every
release. [The inventory](targets.json) records planned obligations, not
capabilities. This scaffold supplies no delivery, provider verification or
recovery automation. No target can be skipped, disabled, or treated as ready
because its files did not change. Preview and stable reconcile the same target
set in separate environments.

## Inputs and validation

Run the gate from the root of the trusted checkout on protected `main`, never
using a script from an untrusted tag. The candidate's inventory and path checks use
its Git commit tree, not whatever files happen to exist in the working copy.

```sh
python3 -m release.inventory.preflight preflight \
  --commit "$candidate_sha" --manifest "$manifest" \
  --manifest-sha256 "$reserved_manifest_sha256" \
  --evidence "$evidence" --records "$evidence_store"
```

- **Inventory:** schema `1`, with a `targets` object keyed by target ID. A target
  declares its `status`, the `delivery`, `verification` and `recovery` path
  arrays, and the required keys for `artifacts`, `infrastructure_plans`,
  `migration_checksums` and `platform_mappings`. Path arrays must be nonempty
  for each ready target, with nonempty, regular, committed files. The validator
  has a policy floor: removing a required target or item from both the inventory
  and the manifest cannot satisfy the gate. Add future targets to the inventory
  and update the policy floor when the policy makes them mandatory.
- **Manifest:** schema `1`, `version` (validated by the [canonical CalVer parser](../versions.py)),
  `channel` (`preview` or `stable`),
  `environment` (respectively `preview` or `production`), `commit` (full Git SHA),
  `inventory_sha256` (exact candidate inventory bytes) and `targets` (exactly
  the inventory targets). Each target maps the keys of all four inventory item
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
  gate checks the record bytes and binding, not the truth of a claimed result.
  Use only trusted evidence writers and storage. Retain the reports separately;
  do not embed credentials or private provider settings in any of these inputs.

Missing or malformed input exits nonzero. JSON duplicate keys are rejected.
The gate requires regular files, rejects symlink leaves, and caps the inventory,
manifest and evidence index at 1 MiB each and each evidence record at 16 KiB.
Pass paths under trusted local directories, not writable by a candidate.
Run `completion` with the same manifest and pin and the completed evidence
index. A zero exit only confirms structure and record binding; it does not
authorize an actor, run the declared paths, verify actual providers or artifacts,
ensure platform mapping order, write durable state, or set a release pointer.
Publication, locks, verified evidence producers, and recovery remain out of
scope. No workflow invokes the gate in this scaffold.

## Checks and overhead

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest release.inventory.test_preflight -v
```

The gate is a one-shot Python standard-library tool with local Git reads and
no provider, credential, or network calls. It scans the candidate tree once,
checks each referenced blob size at most once, and hashes the input documents
and required records. CPU and memory scale with the tree and input sizes; no
state persists in the process after exit. The tests use small, synthetic
inputs. No media-path, platform runtime, or provider benchmarks apply.
