# SPDX-License-Identifier: Apache-2.0
"""Harness contract tests; use synthetic tool receipts, never a second build."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[3]
CHECK = REPO / "android/check-library-engine"
MODES = [
    ("library", "EngineLibraryTest", "java_library_fixture::java_library_fixture"),
    ("commands", "EngineCommandsTest", "java_commands_fixture::java_commands_fixture"),
    ("detail", "EngineDetailTest", "java_library_fixture::java_library_fixture"),
    ("foreground", "EngineForegroundTest", "foreground::java_foreground_fixture"),
    ("foreground-browse", "EngineForegroundBrowseTest", "foreground::browse::java_foreground_browse_fixture"),
]

# A single synthetic executable is installed under three tool names. It emits
# controlled Cargo JSON and records argv boundaries, but never runs the fixture.
FAKE = '''#!/usr/bin/env python3
import json, os, pathlib, sys
name = pathlib.Path(sys.argv[0]).name
with open(os.environ['TEST_LOG'], 'a', encoding='utf-8') as stream:
    stream.write(json.dumps([name, *sys.argv[1:]]) + '\\n')
if name == 'cargo':
    if sys.argv[1] == 'metadata':
        print(json.dumps({'target_directory': os.environ['TEST_METADATA_TARGET']}))
    else:
        print(pathlib.Path(os.environ['TEST_RECEIPT']).read_text(), end='')
elif name == 'timeout':
    if os.environ.get('TEST_FAIL') == sys.argv[6]:
        sys.exit(124)
    if os.environ.get('TEST_MUTATE') == sys.argv[6]:
        pathlib.Path(sys.argv[7]).write_bytes(b'changed')
'''


@unittest.skipUnless(sys.platform == "linux", "the JVM/engine harness requires Linux scratch and GNU timeout semantics")
class FixtureReuse(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.engine = self.root / "alternate engine"
        self.engine.mkdir()
        (self.engine / "Cargo.toml").write_text("synthetic manifest")
        source = self.engine / "tests/lan_service"
        source.mkdir(parents=True)
        (source / "java_library_fixture.rs").touch()
        self.target = self.root / "owned target"
        self.target.mkdir()
        self.binary = self.target / "fixture"
        self.binary.write_bytes(b"synthetic executable")
        self.binary.chmod(0o700)
        self.receipt, self.log = self.root / "receipt", self.root / "calls"
        self.record = {"reason": "compiler-artifact", "package_id": f"path+{self.engine.as_uri()}#cassist-engine@0.0.0",
                       "manifest_path": str(self.engine / "Cargo.toml"), "target": {"name": "lan_service", "kind": ["test"],
                           "crate_types": ["bin"], "src_path": str(self.engine / "tests/lan_service.rs")},
                       "profile": {"test": True}, "fresh": True, "executable": str(self.binary), "filenames": [str(self.binary)]}
        self.tools = self.root / "tools"
        self.tools.mkdir()
        for tool in ("javac", "cargo", "timeout"):
            path = self.tools / tool
            path.write_text(FAKE)
            path.chmod(0o700)
        self.env = {**os.environ, "PATH": f"{self.tools}:{os.environ['PATH']}", "CARGO_TARGET_DIR": str(self.target),
                    "TEST_LOG": str(self.log), "TEST_RECEIPT": str(self.receipt)}

    def run_check(self, *modes, records=None, **extra):
        self.receipt.write_text("".join(json.dumps(e) + "\n" for e in
                                        ([self.record, {"reason": "build-finished", "success": True}] if records is None else records)))
        self.log.write_text("")
        result = subprocess.run([str(CHECK), str(self.engine), *modes], cwd=REPO, env={**self.env, **extra},
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        if calls:
            classes = Path(calls[0][calls[0].index("-d") + 1])
            self.assertFalse(classes.exists(), "private Java/receipt directory leaked")
        return result, calls

    def assert_calls(self, calls, modes):
        self.assertEqual([c[0] for c in calls], ["javac", "cargo"] + ["timeout"] * len(modes))
        self.assertEqual(calls[1][1:], ["test", "--manifest-path", str(self.engine / "Cargo.toml"), "--locked", "--offline",
                                       "--no-run", "--test", "lan_service", "--message-format=json"])
        build = calls[0][calls[0].index("-d") + 1]
        for call, (_, java, rust) in zip(calls[2:], modes):
            self.assertEqual(call[1:], ["--kill-after=5s", "120s", "java", "-cp", build,
                                        "app.cassist.android." + java, str(self.binary), "--ignored", "--exact", rust, "--nocapture"])

    def test_all_and_standalone(self):
        result, calls = self.run_check("all")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_calls(calls, MODES)
        for mode in MODES:
            with self.subTest(mode=mode[0]):
                result, calls = self.run_check(mode[0])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_calls(calls, [mode])
        result, calls = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_calls(calls, MODES[:1])

    def test_timeout_preserves_status_and_aborts(self):
        result, calls = self.run_check("all", TEST_FAIL="app.cassist.android.EngineCommandsTest")
        self.assertEqual(result.returncode, 124)
        self.assert_calls(calls, MODES[:2])

    def test_config_only_target_uses_cargo_metadata_only_in_standalone(self):
        env = {"CARGO_TARGET_DIR": "", "CARGO_BUILD_TARGET_DIR": "", "TEST_METADATA_TARGET": str(self.target)}
        result, calls = self.run_check("foreground", **env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[2], ["cargo", "metadata", "--manifest-path", str(self.engine / "Cargo.toml"),
                                    "--format-version", "1", "--no-deps", "--locked", "--offline"])
        self.assert_calls(calls[:2] + calls[3:], MODES[3:4])
        result, calls = self.run_check("all", **env)
        self.assertNotEqual(result.returncode, 0)
        self.assert_calls(calls, [])

    def test_mutation_detected_between_cases_and_after_final_case(self):
        for mode, expected in (("EngineCommandsTest", MODES[:2]), ("EngineForegroundBrowseTest", MODES)):
            self.binary.write_bytes(b"original")
            result, calls = self.run_check("all", TEST_MUTATE="app.cassist.android." + mode)
            self.assertNotEqual(result.returncode, 0)
            self.assert_calls(calls, expected)

    def test_reject_receipt_mismatch_or_duplicate(self):
        finish = {"reason": "build-finished", "success": True}
        outside = self.root / "wrong"
        outside.write_bytes(b"executable outside target directory")
        outside.chmod(0o700)
        for records in ([self.record, self.record, finish], [self.record], [finish, self.record],
                        [self.record, dict(finish, success=False)],
                        [dict(self.record, manifest_path="/other/Cargo.toml"), finish],
                        [dict(self.record, package_id="wrong"), finish],
                        [dict(self.record, target=dict(self.record["target"], kind=["bin"])), finish],
                        [dict(self.record, executable=str(outside), filenames=[str(outside)]), finish]):
            with self.subTest(records=records):
                result, calls = self.run_check("all", records=records)
                self.assertNotEqual(result.returncode, 0)
                self.assert_calls(calls, [])

    def test_symlink_artifact_rejected(self):
        other = self.target / "other"
        self.binary.rename(other)
        self.binary.symlink_to(other)
        result, calls = self.run_check("all")
        self.assertNotEqual(result.returncode, 0)
        self.assert_calls(calls, [])
