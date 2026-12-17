# SPDX-License-Identifier: Apache-2.0
"""Synthetic contract tests; no credentials, provider calls or publication."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from release.inventory import preflight as gate


ROOT = Path(__file__).resolve().parent
CHECKOUT = ROOT.parents[1]
HEX = "a" * 64
COMMIT = "b" * 64


def encoded(obj):
    return json.dumps(obj, sort_keys=True).encode()


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def fixture(channel="stable"):
    inventory = json.loads((ROOT / "targets.json").read_bytes())
    for row in inventory["targets"].values():
        row["status"] = "ready"
        for step in gate.STEPS:
            row[step] = [f"synthetic/{step}.py"]
    manifest = {
        "schema": 1, "version": "2026.12.17.1" + ("-preview.1" if channel == "preview" else ""),
        "channel": channel, "environment": gate.ENVIRONMENTS[channel],
        "commit": COMMIT, "inventory_sha256": digest(encoded(inventory)),
        "targets": {},
    }
    for name, row in inventory["targets"].items():
        manifest["targets"][name] = {
            field: {item: ("synthetic-value" if field == "platform_mappings" else HEX)
                    for item in row[field]}
            for field in gate.MANIFEST_FIELDS
        }
    evidence = {
        "schema": 1, "manifest_sha256": digest(encoded(manifest)),
        "targets": {
            name: {step: {"result": "pass", "sha256": HEX} for step in gate.EVIDENCE_STEPS}
            for name in inventory["targets"]
        },
    }
    return inventory, manifest, evidence


class GateTests(unittest.TestCase):
    def setUp(self):
        self.inventory, self.manifest, self.evidence = fixture()

    def validate(self, *, phase="completion", exists=lambda path: True, has_record=lambda *args: True):
        inv = encoded(self.inventory)
        self.manifest["inventory_sha256"] = digest(inv)
        man = encoded(self.manifest)
        self.evidence["manifest_sha256"] = digest(man)
        return gate.validate(inv, man, encoded(self.evidence), digest(man), COMMIT, phase, exists, has_record)

    def fails(self, message, **kwargs):
        with self.assertRaisesRegex(gate.Invalid, message):
            self.validate(**kwargs)

    def test_valid_synthetic_all_targets_and_both_channels(self):
        for channel in ("stable", "preview"):
            self.inventory, self.manifest, self.evidence = fixture(channel)
            self.validate(phase="preflight")
            self.validate()

    def test_real_inventory_is_blocked(self):
        self.inventory = json.loads((ROOT / "targets.json").read_bytes())
        self.fails("planned", phase="preflight")

    def test_missing_inventory_target(self):
        del self.inventory["targets"]["cast-receiver"]
        del self.manifest["targets"]["cast-receiver"]
        del self.evidence["targets"]["cast-receiver"]
        self.fails("cast-receiver")

    def test_missing_manifest_target(self):
        del self.manifest["targets"]["cast-receiver"]
        self.fails("cast-receiver")

    def test_duplicate_json_keys(self):
        with self.assertRaisesRegex(gate.Invalid, "duplicate"):
            gate.decode(b'{"targets":{"x":{},"x":{}}}', "inventory")

    def test_malformed_json_and_wrong_types(self):
        with self.assertRaises(gate.Invalid):
            gate.decode(b'{"targets":', "inventory")
        self.inventory["targets"]["cast-receiver"]["delivery"] = "a.py"
        self.fails("delivery")

    def test_missing_or_unsafe_implementation(self):
        for step in gate.STEPS:
            for value in ([], ["../out.py"], ["/absolute.py"], ["synthetic//x.py"]):
                with self.subTest(step=step, value=value):
                    self.inventory, self.manifest, self.evidence = fixture()
                    self.inventory["targets"]["cast-receiver"][step] = value
                    self.fails(step)
        self.inventory, self.manifest, self.evidence = fixture()
        self.fails("verification", exists=lambda path: not path.endswith("verification.py"))

    def test_missing_prerequisites_rights_and_recovery_evidence(self):
        for step in ("prerequisites", "rights", "recovery"):
            with self.subTest(step=step):
                self.inventory, self.manifest, self.evidence = fixture()
                del self.evidence["targets"]["cast-receiver"][step]
                self.fails(step, phase="preflight")

    def test_missing_completion_target_or_step(self):
        for step in ("delivery", "verification"):
            with self.subTest(step=step):
                self.inventory, self.manifest, self.evidence = fixture()
                del self.evidence["targets"]["cast-receiver"][step]
                self.validate(phase="preflight")
                self.fails(step)
        self.inventory, self.manifest, self.evidence = fixture()
        del self.evidence["targets"]["cast-receiver"]
        self.fails("cast-receiver")

    def test_evidence_not_passed_or_bad_digest(self):
        self.evidence["targets"]["cast-receiver"]["verification"]["result"] = "pending"
        self.fails("verification")
        self.evidence["targets"]["cast-receiver"]["verification"] = {"result": "pass", "sha256": "bad"}
        self.fails("verification")

    def test_blocked_unsupported_and_unknown_status(self):
        for status in ("blocked", "unsupported"):
            self.inventory["targets"]["cast-receiver"]["status"] = status
            self.fails(status)
        self.inventory["targets"]["cast-receiver"]["status"] = "disabled"
        self.fails("unknown status")

    def test_manifest_missing_or_bad_required_digests(self):
        for field in gate.MANIFEST_FIELDS:
            name = next(name for name, row in self.inventory["targets"].items() if row[field])
            key = self.inventory["targets"][name][field][0]
            value = self.manifest["targets"][name][field].pop(key)
            self.fails(field)
            self.manifest["targets"][name][field][key] = value
        self.manifest["targets"]["cast-receiver"]["artifacts"]["receiver-code"] = "bad"
        self.fails("artifacts")

    def test_manifest_and_evidence_binding(self):
        inv = encoded(self.inventory)
        man = encoded(self.manifest)
        ev = encoded(self.evidence)
        for args, message in [
            ((inv, man+b" ", ev, digest(man), COMMIT), "manifest SHA-256"),
            ((inv+b" ", man, ev, digest(man), COMMIT), "inventory SHA-256"),
            ((inv, man, ev, digest(man), "c"*64), "commit"),
            ((inv, man, encoded(dict(self.evidence, manifest_sha256=HEX)), digest(man), COMMIT), "evidence manifest"),
        ]:
            with self.subTest(message=message):
                with self.assertRaisesRegex(gate.Invalid, message):
                    gate.validate(*args, "completion", lambda path: True, lambda *args: True)

    def test_channel_version_mismatch(self):
        self.manifest["channel"] = "preview"
        self.fails("environment")
        self.manifest["environment"] = "preview"
        self.fails("version")

    def test_malformed_versions(self):
        for version in (None, 20261217, "not-a-version", "2026.02.29.1", "2026.12.17.0"):
            self.manifest["version"] = version
            self.fails("version")

    def test_version_counters_require_uint64_bounds(self):
        for channel in ("stable", "preview"):
            self.inventory, self.manifest, self.evidence = fixture(channel)
            for n, p in ((2**64, 1), (1, 2**64)) if channel == "preview" else ((2**64, None),):
                self.manifest["version"] = f"2026.12.17.{n}" + (f"-preview.{p}" if p else "")
                self.fails("version")
            self.manifest["version"] = f"2026.12.17.{2**64-1}" + (f"-preview.{2**64-1}" if channel == "preview" else "")
            self.validate()

    def test_missing_policy_item_cannot_be_removed_from_both_inputs(self):
        self.inventory["targets"]["release-assets"]["artifacts"].remove("checksums")
        del self.manifest["targets"]["release-assets"]["artifacts"]["checksums"]
        self.fails("missing policy obligation")

    def test_evidence_records_are_checksummed_and_bound(self):
        with TemporaryDirectory() as tmp:
            directory = Path(tmp)
            record = encoded({"schema": 1, "manifest_sha256": HEX, "target": "cast-receiver",
                              "step": "verification", "result": "pass", "report_sha256": HEX})
            path = directory / digest(record)
            lookup = gate.evidence_records(directory)
            args = (path.name, HEX, "cast-receiver", "verification")
            self.assertFalse(lookup(*args))
            path.write_bytes(record)
            self.assertTrue(lookup(*args))
            self.assertFalse(lookup(path.name, HEX, "cast-receiver", "delivery"))
            self.assertFalse(lookup(path.name, HEX, "cloud-backend", "verification"))
            self.assertFalse(lookup(path.name, "c" * 64, "cast-receiver", "verification"))
            path.write_bytes(record + b" ")
            self.assertFalse(lookup(*args))

    def test_evidence_fifo_is_refused_without_waiting_for_writer(self):
        with TemporaryDirectory() as tmp:
            os.mkfifo(Path(tmp) / HEX)
            result = subprocess.run([sys.executable, "-c", """
from pathlib import Path
import sys
from release.inventory import preflight as gate
assert not gate.evidence_records(Path(sys.argv[1]))('a'*64, 'a'*64, 'cast-receiver', 'verification')
""", tmp], cwd=CHECKOUT, capture_output=True, timeout=3)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_evidence_rejects_links_oversized_files_and_unsafe_names(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = root / "records"
            directory.mkdir()
            record = encoded({"schema": 1, "manifest_sha256": HEX, "target": "cast-receiver",
                              "step": "verification", "result": "pass", "report_sha256": HEX})
            source = root / digest(record)
            source.write_bytes(record)
            path = directory / source.name
            path.symlink_to(source)
            lookup = gate.evidence_records(directory)
            args = (HEX, "cast-receiver", "verification")
            for name in (source.name, "../" + source.name, str(source)):
                self.assertFalse(lookup(name, *args))
            (root / "alias").symlink_to(root, target_is_directory=True)
            self.assertFalse(gate.evidence_records(root / "alias")(source.name, *args))
            huge = directory / HEX
            huge.write_bytes(b"x" * (gate.MAX_RECORD_BYTES + 1))
            with self.assertRaisesRegex(gate.Invalid, "size limit"):
                gate.read_regular(huge, gate.MAX_RECORD_BYTES)
            self.assertFalse(lookup(HEX, *args))

    def check_candidate(self, object_format):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                return subprocess.check_output(["git", "-C", tmp, *args], stderr=subprocess.PIPE)

            git("init", f"--object-format={object_format}")
            inventory = root / "release/inventory/targets.json"
            inventory.parent.mkdir(parents=True)
            inventory.write_text("committed")
            (root / "run.py").write_text("# synthetic fixture")
            (root / "empty.py").touch()
            (root / "link.py").symlink_to("run.py")
            git("add", ".")
            git("-c", "user.email=fixture@example.invalid", "-c", "user.name=Fixture", "commit", "-m", "Synthetic")
            commit = git("rev-parse", "HEAD").decode().strip()
            inventory.write_text("dirty")
            (root / "untracked.py").write_text("# synthetic fixture")
            blob, exists = gate.candidate(commit, root)
            self.assertEqual(blob, b"committed")
            self.assertTrue(exists("run.py"))
            for path in ("empty.py", "link.py", "untracked.py", "release"):
                self.assertFalse(exists(path), path)
            if object_format == "sha256":
                with self.assertRaisesRegex(gate.Invalid, "full object ID"):
                    gate.candidate(commit[:40], root)

    def test_candidate_only_accepts_nonempty_committed_regular_files(self):
        for object_format in ("sha1", "sha256"):
            with self.subTest(object_format=object_format):
                self.check_candidate(object_format)


if __name__ == "__main__":
    unittest.main()
