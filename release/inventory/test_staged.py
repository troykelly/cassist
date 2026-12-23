# SPDX-License-Identifier: Apache-2.0
"""Verify synthetic release bytes; never call a provider or publish anything."""

import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate, staged
from release.inventory.test_preflight import COMMIT, encoded, digest, fixture


class StageTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.stage = self.root / "stage"
        self.stage.mkdir()
        self.make_stage()

    def make_stage(self, channel="stable", phase="completion", *, wrong_binding=False):
        inv, manifest, evidence = fixture(channel)
        self.inventory = encoded(inv)
        reports = (b"shared synthetic report", b"second synthetic report")
        self.payloads = []
        self.names = gate.MANIFEST_FIELDS[:-1]
        for target, row in manifest["targets"].items():
            for field in self.names:
                for key in row[field]:
                    path = self.stage / f"{field}.{target}.{key}"
                    blob = path.name.encode() * 40
                    self.payloads.append(path)
                    row[field][key] = digest(blob)
                    path.write_bytes(blob)
        man = encoded(manifest)
        self.manifest_pin = digest(man)
        (self.stage / "manifest.json").write_bytes(man)
        evidence["manifest_sha256"] = self.manifest_pin
        for target, steps in evidence["targets"].items():
            if phase == "preflight":
                del steps["delivery"], steps["verification"]
            for index, (step, entry) in enumerate(steps.items()):
                report = reports[index % 2]
                report_sha = digest(report)
                blob = encoded({"schema": 1, "target": target, "step": step, "result": "pass",
                                "manifest_sha256": ("a" * 64 if wrong_binding else self.manifest_pin),
                                "report_sha256": report_sha})
                entry["sha256"] = digest(blob)
                (self.stage / f"record.{entry['sha256']}").write_bytes(blob)
                (self.stage / f"report.{report_sha}").write_bytes(report)
        self.report = self.stage / f"report.{digest(reports[0])}"
        self.write_evidence(evidence)

    def write_evidence(self, evidence):
        blob = encoded(evidence)
        (self.stage / "evidence.json").write_bytes(blob)
        self.evidence_pin = digest(blob)

    def verify(self, phase="completion", *, path=None, commit=COMMIT):
        staged.verify(path or self.stage, self.inventory, lambda p: p.startswith("synthetic/"),
                      commit, phase, self.manifest_pin, self.evidence_pin, released=frozenset())

    def test_valid_retries_read_only_and_chunked(self):
        before = {p.name: p.stat().st_mtime_ns for p in self.stage.iterdir()}
        with patch.object(staged, "CHUNK_BYTES", 13):
            self.verify()
            self.verify()
        self.assertEqual(before, {p.name: p.stat().st_mtime_ns for p in self.stage.iterdir()})

    def test_valid_preview_preflight_and_incomplete_completion(self):
        self.stage = self.root / "preview"
        self.stage.mkdir()
        self.make_stage("preview", "preflight")
        self.verify("preflight")
        with self.assertRaisesRegex(gate.Invalid, "delivery"):
            self.verify("completion")

    def test_missing_and_leftover_partial_bytes_then_retry(self):
        path = self.payloads[0]
        partial = path.with_suffix(".partial")
        path.rename(partial)
        with self.assertRaises(FileNotFoundError):
            self.verify()
        path.write_bytes(partial.read_bytes())
        with self.assertRaisesRegex(gate.Invalid, "unexpected stage entry"):
            self.verify()
        partial.unlink()
        self.verify()

    def test_wrong_commit_and_pin(self):
        with self.assertRaisesRegex(gate.Invalid, "commit mismatch"):
            self.verify(commit="c" * 64)
        (self.stage / "manifest.json").write_bytes(b"wrong bytes")
        with self.assertRaisesRegex(gate.Invalid, "manifest SHA-256"):
            self.verify()
        (self.stage / "evidence.json").write_bytes(b"wrong bytes")
        with self.assertRaisesRegex(gate.Invalid, "evidence index SHA-256"):
            self.verify()

    def test_corrupt_swapped_payloads_and_wrong_report(self):
        for field in self.names:
            first = next(path for path in self.payloads if path.name.startswith(field))
            second = next(path for path in self.payloads if path != first)
            original = first.read_bytes()
            first.write_bytes(second.read_bytes())
            with self.assertRaisesRegex(gate.Invalid, "stage digest mismatch"):
                self.verify()
            first.write_bytes(original)
        self.report.write_bytes(b"modified report")
        with self.assertRaisesRegex(gate.Invalid, "stage digest mismatch: report"):
            self.verify()
        self.report.unlink()
        with self.assertRaises(FileNotFoundError):
            self.verify()

    def test_corrupt_record_and_wrong_binding(self):
        record = next(self.stage.glob("record.*"))
        record.write_bytes(b"corrupt")
        with self.assertRaisesRegex(gate.Invalid, "evidence record digest"):
            self.verify()
        self.stage = self.root / "rebound"
        self.stage.mkdir()
        self.make_stage(wrong_binding=True)
        with self.assertRaisesRegex(gate.Invalid, "record binding mismatch"):
            self.verify()

    def test_unsafe_path_and_file_types(self):
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        for path in (alias, alias / "stage", self.stage / ".." / "stage"):
            with self.subTest(path=path), self.assertRaises((OSError, gate.Invalid)):
                self.verify(path=path)
        leaf = self.payloads[0]
        outside = self.root / "outside"
        leaf.rename(outside)
        for make in (lambda: leaf.symlink_to(outside), lambda: os.link(outside, leaf),
                     lambda: os.mkfifo(leaf)):
            make()
            with self.assertRaisesRegex(gate.Invalid, "unsafe stage file"):
                self.verify()
            leaf.unlink()
        leaf.mkdir()
        with self.assertRaisesRegex(gate.Invalid, "unsafe stage file"):
            self.verify()

    def test_limits_on_counts_and_bytes(self):
        for setting in ("MAX_FILES", "MAX_STAGE_BYTES", "MAX_PAYLOAD_BYTES", "MAX_REPORT_BYTES"):
            with self.subTest(setting=setting), patch.object(staged, setting, 1):
                with self.assertRaisesRegex(gate.Invalid, "limit"):
                    self.verify()

    def test_changed_after_hash_fails(self):
        payload = staged.Stage.payload
        victim = self.payloads[0]

        def mutate(stage, name, expected, limit, buffer):
            payload(stage, name, expected, limit, buffer)
            if name == victim.name:
                # Even a same-length write with the original bytes changes ctime.
                victim.write_bytes(victim.read_bytes())

        with patch.object(staged.Stage, "payload", mutate):
            with self.assertRaisesRegex(gate.Invalid, "stage file changed after read"):
                self.verify()

    def test_cli_refuses_modified_bound_manifest(self):
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        path = self.stage / "manifest.json"
        manifest = json.loads(path.read_bytes())
        manifest["commit"] = commit
        path.write_bytes(encoded(manifest) + b" ")
        result = subprocess.run([sys.executable, "-B", "-m", "release.inventory.staged", "preflight",
                                 "--stage", str(self.stage), "--commit", commit, "--manifest-sha256",
                                 self.manifest_pin, "--evidence-sha256", self.evidence_pin, "--released"],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("manifest SHA-256 mismatch", result.stderr)
