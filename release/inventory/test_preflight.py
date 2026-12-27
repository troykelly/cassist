# SPDX-License-Identifier: Apache-2.0
"""Synthetic contract tests; no credentials, provider calls or publication."""

import hashlib
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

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
        "targets": {}, "not_included": [],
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

    def leave_out(self, *names, status="planned"):
        for name in names:
            self.inventory["targets"][name].update(status=status, delivery=[], verification=[], recovery=[])
            del self.manifest["targets"][name], self.evidence["targets"][name]
        self.manifest["not_included"] = sorted([*self.manifest["not_included"], *names])

    def validate(self, *, phase="completion", exists=lambda path: True, has_record=lambda *args: True,
                 released=frozenset()):
        inv = encoded(self.inventory)
        self.manifest["inventory_sha256"] = digest(inv)
        man = encoded(self.manifest)
        self.evidence["manifest_sha256"] = digest(man)
        return gate.validate(inv, man, encoded(self.evidence), digest(man), COMMIT, phase, exists, has_record,
                             released=released)

    def fails(self, message, **kwargs):
        with self.assertRaisesRegex(gate.Invalid, message):
            self.validate(**kwargs)

    def test_valid_synthetic_all_targets_and_both_channels(self):
        for channel in ("stable", "preview"):
            self.inventory, self.manifest, self.evidence = fixture(channel)
            self.validate(phase="preflight")
            self.validate()

    def test_real_inventory_offers_exactly_the_downloads(self):
        targets = json.loads((ROOT / "targets.json").read_bytes())["targets"]
        self.assertEqual(gate.scope(targets, frozenset(), lambda path: (CHECKOUT / path).is_file()), gate.ALWAYS)

    def test_every_target_that_is_not_ready_is_named(self):
        for name in gate.ALWAYS:
            self.inventory["targets"][name]["status"] = "planned"
        self.inventory["targets"]["stripe"]["status"] = "blocked"
        with self.assertRaises(gate.Invalid) as error:
            gate.scope(self.inventory["targets"], frozenset({"stripe"}), lambda path: True)
        for name in (*gate.ALWAYS, "stripe: status blocked is not ready, but it was released before"):
            self.assertIn(name, str(error.exception))

    def test_first_release_scope(self):
        # The real inventory with only the download targets made ready.
        actual = json.loads((ROOT / "targets.json").read_bytes())["targets"]
        others = sorted(actual.keys() - gate.ALWAYS)
        self.assertEqual(len(actual), 20)
        self.assertEqual(gate.ALWAYS, {"engine-linux-amd64", "engine-linux-arm64", "home-assistant-integration",
                                       "release-assets"})
        for channel in ("stable", "preview"):
            self.inventory, self.manifest, self.evidence = fixture(channel)
            self.leave_out(*others)
            for name in others:
                self.assertEqual(self.inventory["targets"][name], actual[name])
            for phase in ("preflight", "completion"):
                self.assertEqual(self.validate(phase=phase)["not_included"], others)

    def test_first_targets_are_always_together(self):
        for name in sorted(gate.ALWAYS):
            for status in ("planned", "blocked", "unsupported"):
                with self.subTest(name=name, status=status):
                    self.inventory, self.manifest, self.evidence = fixture()
                    self.leave_out(name, status=status)
                    self.fails(f"{name}.*every release needs it")

    def test_released_target_can_never_be_left_out(self):
        self.leave_out("cast-receiver")
        self.validate(released=gate.ALWAYS)
        self.fails("cast-receiver.*released before", released=frozenset({"cast-receiver"}))
        self.fails("released target is missing", released=frozenset({"renamed-target"}))
        self.fails("expected a set", released=None)
        with self.assertRaises(TypeError):
            gate.validate(b"", b"", b"", HEX, COMMIT, "preflight", lambda path: True, lambda *args: True)

    def test_targets_left_out_must_be_listed(self):
        self.leave_out("cast-receiver", "stripe")
        for wrong in ([], ["cast-receiver"], ["stripe", "cast-receiver"], ["cast-receiver", "stripe", "x"], None):
            with self.subTest(wrong=wrong):
                self.manifest["not_included"] = wrong
                self.fails("list the targets not included")

    def test_ready_target_cannot_be_left_out(self):
        for name in ("cast-receiver", "cloud-backend"):
            self.inventory, self.manifest, self.evidence = fixture()
            del self.manifest["targets"][name], self.evidence["targets"][name]
            self.manifest["not_included"] = [name]
            self.fails(f"manifest targets: missing {name}")

    def test_target_needs_exactly_the_known_fields(self):
        for change in ({"extra": []}, {"status": None}):
            self.inventory, self.manifest, self.evidence = fixture()
            self.inventory["targets"]["cast-receiver"].update(change)
            self.fails("cast-receiver: (unexpected keys|unknown status)")
        del self.inventory["targets"]["cast-receiver"]["status"]
        self.fails("cast-receiver: missing status")

    def test_target_names_must_be_plain(self):
        self.inventory["targets"]["bad name"] = dict(self.inventory["targets"]["cast-receiver"], artifacts=[])
        self.fails("invalid target identifier")

    def test_target_left_out_cannot_be_released_or_lose_obligations(self):
        self.inventory["targets"]["cast-receiver"]["status"] = "planned"
        self.fails("manifest targets: unexpected")
        self.inventory, self.manifest, self.evidence = fixture()
        self.leave_out("cast-receiver")
        self.inventory["targets"]["cast-receiver"]["artifacts"] = []
        self.fails("missing policy obligation")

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
            self.fails("manifest targets: unexpected")
            self.inventory["targets"]["cast-receiver"]["status"] = "ready"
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
                    gate.validate(*args, "completion", lambda path: True, lambda *args: True,
                                  released=frozenset())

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
            directory = Path(tmp).resolve()
            report = b"synthetic opaque report"
            record = encoded({"schema": 1, "manifest_sha256": HEX, "target": "cast-receiver",
                              "step": "verification", "result": "pass", "report_sha256": digest(report)})
            path = directory / digest(record)
            lookup = gate.evidence_records(directory)
            args = (path.name, HEX, "cast-receiver", "verification")
            self.assertFalse(lookup(*args))
            path.write_bytes(record)
            self.assertFalse(lookup(*args))
            report_path = directory / f"report.{digest(report)}"
            report_path.write_bytes(report)
            self.assertTrue(lookup(*args))
            self.assertFalse(lookup(path.name, HEX, "cast-receiver", "delivery"))
            self.assertFalse(lookup(path.name, HEX, "cloud-backend", "verification"))
            self.assertFalse(lookup(path.name, "c" * 64, "cast-receiver", "verification"))
            path.write_bytes(record + b" ")
            self.assertFalse(lookup(*args))

    def test_shared_report_in_separate_store_is_rechecked(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            records, reports = root / "records", root / "reports"
            records.mkdir()
            reports.mkdir()
            report = b"one shared synthetic report"
            report_path = reports / f"report.{digest(report)}"
            report_path.write_bytes(report)
            lookup = gate.evidence_records(records, reports)
            calls = []
            for step in ("delivery", "verification"):
                record = encoded({"schema": 1, "manifest_sha256": HEX, "target": "cast-receiver",
                                  "step": step, "result": "pass", "report_sha256": digest(report)})
                (records / digest(record)).write_bytes(record)
                calls.append((digest(record), HEX, "cast-receiver", step))
            self.assertTrue(all(lookup(*args) for args in calls))
            report_path.write_bytes(b"!" + report[1:])
            self.assertFalse(any(lookup(*args) for args in calls))

    def test_cli_requires_retained_reports_in_both_phases(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            records, reports = root / "records", root / "reports"
            records.mkdir()
            reports.mkdir()
            inv, manifest = encoded(self.inventory), encoded(self.manifest)
            pin = digest(manifest)
            report = b"synthetic full inventory witness"
            report_path = reports / f"report.{digest(report)}"
            for target, steps in self.evidence["targets"].items():
                for step in steps:
                    record = encoded({"schema": 1, "manifest_sha256": pin, "target": target,
                                      "step": step, "result": "pass", "report_sha256": digest(report)})
                    key = digest(record)
                    (records / key).write_bytes(record)
                    steps[step]["sha256"] = key
            (root / "manifest").write_bytes(manifest)
            (root / "evidence").write_bytes(encoded(self.evidence))
            args = ["--commit", COMMIT, "--manifest", str(root / "manifest"), "--manifest-sha256", pin,
                    "--evidence", str(root / "evidence"), "--records", str(records), "--reports", str(reports), "--released"]
            with patch.object(gate, "candidate", return_value=(inv, lambda _: True)), \
                    redirect_stdout(StringIO()), redirect_stderr(StringIO()):
                for phase in ("preflight", "completion"):
                    self.assertEqual(gate.main([phase, *args]), 1)
                report_path.write_bytes(report)
                for phase in ("preflight", "completion"):
                    self.assertEqual(gate.main([phase, *args]), 0)

    def test_report_refuses_linked_special_oversize_and_unsafe_store_paths(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            store = root / "store"
            reports = store / "reports"
            reports.mkdir(parents=True)
            report = b"synthetic report"
            record = encoded({"schema": 1, "manifest_sha256": HEX, "target": "cast-receiver",
                              "step": "verification", "result": "pass", "report_sha256": digest(report)})
            (store / digest(record)).write_bytes(record)
            args = (digest(record), HEX, "cast-receiver", "verification")
            lookup = gate.evidence_records(store, reports)
            path = reports / f"report.{digest(report)}"
            source = root / "source"
            source.write_bytes(report)
            for link in (lambda: path.symlink_to(source), lambda: os.link(source, path), lambda: os.mkfifo(path)):
                link()
                self.assertFalse(lookup(*args))
                path.unlink()
            with path.open("wb") as stream:
                stream.truncate(gate.MAX_REPORT_BYTES + 1)
            self.assertFalse(lookup(*args))
            path.write_bytes(report)
            self.assertTrue(lookup(*args))
            alias = root / "alias"
            alias.symlink_to(store, target_is_directory=True)
            self.assertFalse(gate.evidence_records(store, alias / "reports")(*args))
            self.assertFalse(gate.evidence_records(alias, reports)(*args))
            self.assertFalse(gate.evidence_records(store, reports / ".." / "reports")(*args))

    def test_evidence_fifo_is_refused_without_waiting_for_writer(self):
        with TemporaryDirectory() as tmp:
            os.mkfifo(Path(tmp) / HEX)
            result = subprocess.run([sys.executable, "-B", "-c", """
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
