# SPDX-License-Identifier: Apache-2.0
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

from release.rights.engine import (Invalid, archive_contents, canonical, manifest_binding,
                                   parse_tree, selected_notices, sha, write_outputs)


class TreeTests(unittest.TestCase):
    def test_target_and_build_feature_context_and_proc_macro(self):
        packages = {name + "@1.0.0": {"targets": [{"kind": ["lib"]}]}
                    for name in ("root", "a", "b", "derive", "helper")}
        packages["derive@1.0.0"]["targets"][0]["kind"] = ["proc-macro"]
        units, edges = parse_tree("""root v1.0.0 (/tmp/root)|
|-- a v1.0.0|target
|   [build-dependencies]
|   `-- b v1.0.0|build
|       `-- a v1.0.0|host
`-- derive v1.0.0 (proc-macro)|
    `-- helper v1.0.0|
""", packages, "root@1.0.0")
        self.assertEqual(set(units), {("root@1.0.0", "target", ()), ("a@1.0.0", "target", ("target",)),
                                      ("a@1.0.0", "host-build", ("host",)), ("b@1.0.0", "host-build", ("build",)),
                                      ("derive@1.0.0", "host-build", ()), ("helper@1.0.0", "host-build", ())})
        self.assertEqual([edge[1][0] for edge in edges if edge[2] == "build"], ["b@1.0.0"])

    def test_unrecognised_output_fails_closed(self):
        for text in ("", "root v1.0.0|\n[dev-dependencies]", "root v1.0.0|\n    `-- root v1.0.0|",
                     "root v1.0.0| (*)", "root v1.0.0|\n`-- other v1.0.0|"):
            with self.subTest(text=text), self.assertRaises(Invalid):
                parse_tree(text, {"root@1.0.0": {"targets": []}}, "root@1.0.0")


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.stem = "synthetic-1.0.0"
        self.extracted = self.root / self.stem
        self.extracted.mkdir()
        self.archive = self.root / (self.stem + ".crate")
        self.entries = {"Cargo.toml": b'[package]\nname="synthetic"\nversion="1.0.0"\nlicense="MIT"\n',
                        "LICENSE": b"fixture, not upstream terms\r\n", "src/lib.rs": b"// fixture\n"}
        for name, data in self.entries.items():
            path = self.extracted / name
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(data)

    def pack(self, extra=None):
        with tarfile.open(self.archive, "w:gz") as tar:
            for name, data in self.entries.items():
                entry = tarfile.TarInfo(f"{self.stem}/{name}")
                entry.size = len(data)
                tar.addfile(entry, io.BytesIO(data))
            if extra:
                tar.addfile(extra)
        return sha(self.archive.read_bytes())

    def unpack(self, digest):
        return archive_contents(self.archive, self.stem, digest, self.extracted, ["LICENSE"])

    def test_exact_extracted_bytes_and_membership(self):
        digest = self.pack()
        manifest, notices, files = self.unpack(digest)
        self.assertEqual(manifest["license"], "MIT")
        self.assertEqual(notices, {"LICENSE": self.entries["LICENSE"]})
        self.assertEqual(files, set(self.entries))
        (self.extracted / "rogue.rs").touch()
        with self.assertRaisesRegex(Invalid, "membership mismatch"):
            self.unpack(digest)

    def test_tampered_source_and_archive(self):
        digest = self.pack()
        with self.assertRaisesRegex(Invalid, "checksum mismatch"):
            self.unpack("0" * 64)
        (self.extracted / "src/lib.rs").write_bytes(b"other")
        with self.assertRaisesRegex(Invalid, "extracted source mismatch"):
            self.unpack(digest)

    def test_reject_archive_traversal_duplicates_and_symlinks(self):
        symlink = tarfile.TarInfo(f"{self.stem}/link")
        symlink.type = tarfile.SYMTYPE
        symlink.linkname = "/nonexistent"
        for member in (tarfile.TarInfo(f"{self.stem}/../other"),
                       tarfile.TarInfo(f"{self.stem}/LICENSE"), symlink):
            with self.subTest(member=member.name), self.assertRaises(Invalid):
                self.unpack(self.pack(member))

    def test_no_unreviewed_or_mismatched_terms(self):
        digest = self.pack()
        manifest, notices, files = self.unpack(digest)
        key = "synthetic@1.0.0"
        row = {"sha256": digest, "declared": "MIT", "selected": "MIT", "selected_text": "LICENSE", "notices": ["LICENSE"]}
        pkg = {"license": "MIT"}
        self.assertIs(selected_notices(key, pkg, digest, manifest, notices, files, {key: row}), row)
        for policy in ({}, {key: dict(row, selected="Apache-2.0")}, {key: dict(row, notices=[])},
                       {key: dict(row, sha256="0" * 64)}, {key: dict(row, selected_text="MISSING")}):
            with self.subTest(policy=policy), self.assertRaises(Invalid):
                selected_notices(key, pkg, digest, manifest, notices, files, policy)
        legacy = dict(row, declared="MIT/Apache-2.0", exception="fixture legacy rationale")
        for expression in ("MIT/Apache-2.0", "MIT AND Apache-2.0", "MIT WITH LLVM-exception"):
            package = {"license": expression}
            if expression == "MIT/Apache-2.0":
                selected_notices(key, package, digest, package, notices, files, {key: legacy})
            with self.assertRaises(Invalid):
                selected_notices(key, package, digest, package, notices, files,
                                 {key: dict(row, declared=expression)})
        with self.assertRaisesRegex(Invalid, "separate review"):
            selected_notices(key, pkg, digest, dict(manifest, links="native"), notices, files, {key: row})


class OutputsTests(unittest.TestCase):
    def test_manifest_pins_exact_artifacts_and_never_grants_release_rights(self):
        target = "engine-linux-arm64"
        sbom = canonical({"commit": "a" * 40, "target": "aarch64-unknown-linux-gnu", "release_target": target,
                          "scope": "rust-library-source-closure"})
        outputs = {"rust-sbom.json": sbom, "third-party-notices.txt": b"synthetic"}
        manifest = {"schema": 1, "version": "2026.12.17.1", "channel": "stable", "environment": "production",
                    "inventory_sha256": "0" * 64, "commit": "a" * 40, "targets": {target: {"artifacts": {
            "rust-sbom": sha(sbom), "third-party-notices": sha(b"synthetic")}}}}
        blob = canonical(manifest)
        self.assertEqual(json.loads(manifest_binding(blob, sha(blob), outputs))["release_rights"], "blocked")
        with self.assertRaisesRegex(Invalid, "manifest SHA-256"):
            manifest_binding(blob, "0" * 64, outputs)
        with self.assertRaisesRegex(Invalid, "artifact mismatch"):
            manifest_binding(blob, sha(blob), dict(outputs, **{"third-party-notices.txt": b"changed"}))
        other = canonical(dict(manifest, commit="b" * 40))
        with self.assertRaisesRegex(Invalid, "commit mismatch"):
            manifest_binding(other, sha(other), outputs)

    def test_atomic_directory_and_retry_without_replacement(self):
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / "report"
            outputs = {"a.txt": b"test"}
            write_outputs(target, outputs)
            write_outputs(target, outputs)
            with self.assertRaisesRegex(Invalid, "refusing replacement"):
                write_outputs(target, {"a.txt": b"changed"})
            self.assertEqual((target / "a.txt").read_bytes(), b"test")
