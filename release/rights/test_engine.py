# SPDX-License-Identifier: Apache-2.0
import io
import json
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

from release.rights.engine import (Invalid, RING, RING_LINKS, RING_NOTICES, RING_SHA256, active_platform,
                                   archive_contents, canonical, corroborate_edges,
                                   parse_tree, require_exact_selections, selected_notices,
                                   sha, write_outputs)
from release.rights import engine


class TectonicTests(unittest.TestCase):
    def test_only_exact_supplement_and_archive(self):
        row = {"selected_texts": {"MIT": "LICENSE"}}
        vcs = {"git": {"sha1": engine.CFG_VCS}, "path_in_vcs": ""}
        read = lambda path: (Path(__file__).resolve().parents[2] / path).read_bytes()
        result = engine.tectonic_notices(engine.CFG_ARCHIVE, row, vcs, read)
        self.assertIn(b"Copyright 2019 the Tectonic Project", result["upstream/tectonic-cfg-support/COPYRIGHT"])
        self.assertIn(b"Permission is hereby granted", result["upstream/tectonic-cfg-support/LICENSE"])
        for name in engine.TECTONIC_TEXTS:
            with self.assertRaises(Invalid):
                engine.tectonic_notices(engine.CFG_ARCHIVE, row, vcs,
                                        lambda path: b"" if path.endswith(name) else read(path))
        for checksum, policy, evidence in [("0" * 64, row, vcs), (engine.CFG_ARCHIVE, row, {}),
                                           (engine.CFG_ARCHIVE, {"selected_texts": {"MIT": "NOTICES.md"}}, vcs)]:
            with self.assertRaises(Invalid):
                engine.tectonic_notices(checksum, policy, evidence, read)


class ProductionTargetsTests(unittest.TestCase):
    def test_only_exact_first_party_lib_and_foreground_binary(self):
        root = Path("/trusted/checkout")
        lib = {"kind": ["lib"], "crate_types": ["lib"], "name": "cassist_engine",
               "src_path": str(root / "engine/src/lib.rs")}
        foreground = {"kind": ["bin"], "crate_types": ["bin"], "name": "cassist-engine",
                      "src_path": str(root / "engine/src/main.rs")}
        test = {"kind": ["test"], "crate_types": ["bin"]}
        bench = {"kind": ["bench"], "crate_types": ["bin"]}
        validate = lambda *targets: engine.production_targets(root, {"targets": targets})
        self.assertEqual(validate(foreground, test, lib, bench), [
            {"kind": "lib", "name": "cassist_engine", "path": "engine/src/lib.rs"},
            {"kind": "bin", "name": "cassist-engine", "path": "engine/src/main.rs"},
        ])
        example = dict(foreground, kind=["example"], name="osc", src_path=str(root / "engine/examples/osc.rs"))
        self.assertEqual(validate(foreground, example, lib), validate(foreground, lib))
        for targets in ([], [lib], [foreground], [lib, example], [lib, foreground, foreground], [lib, foreground, lib],
                        [lib, foreground, dict(foreground, name="helper")],
                        [lib, foreground, dict(foreground, kind=["custom-build"])],
                        [lib, foreground, dict(lib, kind=["proc-macro"])],
                        [lib, dict(foreground, name="unreviewed")],
                        [lib, dict(foreground, kind=["bin", "lib"])],
                        [lib, dict(foreground, crate_types=["cdylib"])],
                        [lib, dict(foreground, **{"required-features": ["experimental"]})],
                        [lib, dict(foreground, src_path=str(root / "engine/src/alternate.rs"))],
                        [lib, dict(foreground, src_path="/other/engine/src/main.rs")],
                        [dict(lib, name="other"), foreground],
                        [dict(lib, crate_types=["lib", "staticlib"]), foreground],
                        [dict(lib, src_path=str(root / "engine/src/main.rs")), foreground]):
            with self.subTest(targets=targets), self.assertRaises(Invalid):
                validate(*targets)

    def test_only_the_named_packages_of_our_own_are_accepted(self):
        root = Path("/repository")

        def package(name, folder, **changes):
            lib = {"kind": ["lib"], "crate_types": ["lib"], "src_path": f"{root}/{folder}/src/lib.rs"}
            return dict({"name": name, "version": "0.0.0", "id": name, "source": None, "license": "Apache-2.0",
                         "manifest_path": f"{root}/{folder}/Cargo.toml", "targets": [lib]}, **changes)

        def own(*packages):
            return engine.own_packages(root, {p["name"] + "@0.0.0": p for p in packages}, [p["id"] for p in packages])

        main = package("cassist-engine", "engine")
        name, folder = "cassist-raw-ethernet", "engine/raw-ethernet"
        raw = package(name, folder)
        lib = raw["targets"][0]
        test = {"kind": ["test"], "crate_types": ["bin"], "src_path": f"{root}/{folder}/tests/real.rs"}
        self.assertEqual(own(main), ("cassist-engine@0.0.0", {}))
        self.assertEqual(own(main, raw), ("cassist-engine@0.0.0", {f"{name}@0.0.0": folder}))
        self.assertEqual(own(main, dict(raw, targets=[lib, test])), own(main, raw))
        for packages in ((), (raw,), (main, package("another", "engine/another")), (main, raw, package("third", "third")),
                         (dict(main, license="MIT"),), (dict(main, manifest_path="/other/engine/Cargo.toml"),),
                         (main, dict(raw, license="MIT")), (main, dict(raw, source=engine.SOURCE)),
                         (main, package(name, "engine/elsewhere")), (main, dict(raw, targets=[])),
                         (main, dict(raw, targets=[lib, dict(lib, kind=["custom-build"], crate_types=["bin"])])),
                         (main, dict(raw, targets=[dict(lib, kind=["proc-macro"], crate_types=["proc-macro"])])),
                         (main, dict(raw, targets=[dict(lib, src_path=f"{root}/{folder}/src/other.rs")]))):
            with self.subTest(packages=packages), self.assertRaises(Invalid):
                own(*packages)
        with self.assertRaises(Invalid):  # a member that the metadata does not describe
            engine.own_packages(root, {"cassist-engine@0.0.0": main}, ["cassist-engine", name])


class TreeTests(unittest.TestCase):
    def test_lists_every_package_of_a_plain_tree_and_refuses_what_it_does_not_know(self):
        packages = {"cassist-engine@0.0.0": {}, "derive@1.0.0": {}, "tool@2.0.0": {}}
        text = "cassist-engine v0.0.0 (/repository/engine)\nderive v1.0.0 (proc-macro)\n\ntool v2.0.0\ntool v2.0.0 (*)\n"
        self.assertEqual(engine.listed_packages(text, packages), packages.keys())
        for wrong in ("", "\n", "other v1.0.0\n", "tool v3.0.0\n", "tool 2.0.0\n", "[dev-dependencies]\n", "tool v2.0.0 extra\n"):
            with self.subTest(text=wrong), self.assertRaises(Invalid):
                engine.listed_packages(wrong, packages)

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

    def test_platform_predicates_distinguish_host_target_and_proc_macro_entry(self):
        linux, mac = "aarch64-unknown-linux-gnu", "x86_64-apple-darwin"
        cfgs = {linux: {'unix', 'target_os="linux"'}, mac: {'unix', 'target_os="macos"'}}
        packages = {name: {"id": name} for name in ("root", "macro", "helper")}
        root, macro, helper = ("root", "target", ()), ("macro", "host-build", ()), ("helper", "host-build", ())

        def dep(name, kind, cfg):
            return {"pkg": name, "dep_kinds": [{"kind": kind, "target": cfg}]}

        mac_cfg = 'cfg(all(unix, any(target_os="macos", target_os="ios"), not(windows),))'
        nodes = {"root": {"deps": [dep("macro", None, mac_cfg), dep("helper", "build", linux)]},
                 "macro": {"deps": [dep("helper", None, 'cfg(target_os = "linux")')]}}
        edges = [(root, macro, "normal"), (root, helper, "build"), (macro, helper, "normal")]
        corroborate_edges(edges, packages, nodes, mac, linux, cfgs)
        with self.assertRaisesRegex(Invalid, "no active Cargo metadata edge"):
            corroborate_edges(edges, packages, nodes, linux, mac, cfgs)
        nodes["root"]["deps"][1] = dep("helper", "build", mac)
        with self.assertRaisesRegex(Invalid, "no active Cargo metadata edge"):
            corroborate_edges(edges, packages, nodes, mac, linux, cfgs)
        for malformed in ('cfg(any(unix,invalid()))', 'cfg(not(unix,windows))', 'cfg(unix) extra', 'cfg(target_os=macos)'):
            with self.subTest(malformed=malformed), self.assertRaises(Invalid):
                active_platform(malformed, mac, cfgs[mac])

    def test_selections_must_equal_supported_target_union(self):
        union = {"both@1.0.0", "other-target@1.0.0"}
        require_exact_selections(dict.fromkeys(union), union)
        with self.assertRaisesRegex(Invalid, "stale: not-in-tree@9.9.9"):
            require_exact_selections(dict.fromkeys(union | {"not-in-tree@9.9.9"}), union)
        with self.assertRaisesRegex(Invalid, "missing: other-target@1.0.0"):
            require_exact_selections({"both@1.0.0": None}, union)

    def test_the_certificate_encoder_brings_no_second_crypto_provider(self):
        root = Path(engine.__file__).parents[2]
        manifest = tomllib.loads((root / "engine/Cargo.toml").read_text())
        # The engine's own provider, and nothing else. The tests must use the same
        # features, or building them would build the released engine again.
        encoder = {"version": "=0.14.12", "default-features": False, "features": ["ring"]}
        self.assertIn("ring", manifest["dependencies"])
        self.assertEqual(manifest["dependencies"]["rcgen"], encoder)  # WebRTC needs it on every system.
        self.assertFalse([name for name, table in manifest["target"].items() if "rcgen" in table.get("dependencies", {})])
        self.assertEqual(manifest["dev-dependencies"]["rcgen"], encoder)
        locked = {package["name"] for package in tomllib.loads((root / "Cargo.lock").read_text())["package"]}
        self.assertFalse(locked & {"aws-lc-rs", "aws-lc-sys", "openssl", "openssl-sys"})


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
        self.assertEqual(files, {name: sha(data) for name, data in self.entries.items()})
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
        row = {"sha256": digest, "declared": "MIT", "selected_texts": {"MIT": "LICENSE"}, "notices": ["LICENSE"]}
        pkg = {"license": "MIT"}
        self.assertIs(selected_notices(key, pkg, digest, manifest, notices, files, {key: row}), row)
        for policy in ({}, {key: dict(row, selected_texts={"Apache-2.0": "LICENSE"})}, {key: dict(row, notices=[])},
                       {key: dict(row, sha256="0" * 64)}, {key: dict(row, selected_texts={"MIT": "MISSING"})}):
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
        with self.assertRaisesRegex(Invalid, "unsupported native link"):
            selected_notices(key, dict(pkg, links="native"), digest, dict(manifest, links="native"), notices, files, {key: row})

    def test_compound_selection_does_not_drop_required_unicode(self):
        key = "unicode-ident@1.0.27"
        declaration = "(MIT OR Apache-2.0) AND Unicode-3.0"
        notices = {"LICENSE-MIT": b"fixture MIT", "LICENSE-UNICODE": b"fixture Unicode"}
        row = {"sha256": "0" * 64, "declared": declaration, "notices": sorted(notices),
               "selected_texts": {"MIT": "LICENSE-MIT", "Unicode-3.0": "LICENSE-UNICODE"}}
        manifest = {"license": declaration}
        selected_notices(key, manifest, row["sha256"], manifest, notices, notices, {key: row})
        for texts in ({"MIT": "LICENSE-MIT"}, {"MIT": "LICENSE-MIT", "Unicode-3.0": "LICENSE-MIT"},
                      {"MIT": "LICENSE-UNICODE", "Unicode-3.0": "LICENSE-MIT"}):
            with self.subTest(texts=texts), self.assertRaises(Invalid):
                selected_notices(key, manifest, row["sha256"], manifest, notices, notices,
                                 {key: dict(row, selected_texts=texts)})

    def test_image_or_alternatives_do_not_expand_selectable_licenses(self):
        from release.rights.engine import JPEG_MIT_PINS, PNG_MIT_PINS, WEBRTC_MIT_PINS

        for key, (digest, declaration, text) in (PNG_MIT_PINS | JPEG_MIT_PINS | WEBRTC_MIT_PINS).items():
            other = {"adler2": "0BSD", "zerocopy": "BSD-2-Clause"}.get(key.split("@")[0], "Zlib")
            notices = {text: b"fixture MIT", "LICENSE-OTHER": b"fixture alternative"}
            package = {"license": declaration}
            row = {"sha256": digest, "declared": declaration, "notices": sorted(notices),
                   "selected_texts": {"MIT": text}}
            selected_notices(key, package, digest, package, notices, notices, {key: row})
            for candidate, changed in (
                    ("unknown@1.0.0", row),
                    (key, dict(row, selected_texts={other: "LICENSE-OTHER"})),
                    (key, dict(row, selected_texts={"MIT": "LICENSE-OTHER"})),
                    (key, dict(row, notices=[text]))):
                with self.assertRaises(Invalid):
                    selected_notices(candidate, package, digest, package, notices, notices, {candidate: changed})
            with self.assertRaises(Invalid):
                wrong = "0" * 64
                selected_notices(key, package, wrong, package, notices, notices, {key: dict(row, sha256=wrong)})

    def test_zlib_is_selectable_only_for_the_exact_package_that_has_no_other_text(self):
        key, digest, declaration, text = engine.WIDE_ZLIB
        notices = {text: b"synthetic Zlib"}
        row = {"sha256": digest, "declared": declaration, "notices": [text], "selected_texts": {"Zlib": text}}

        def select(name, row):
            package = {"license": row["declared"]}
            return selected_notices(name, package, row["sha256"], package, notices, notices, {name: row})

        self.assertIs(select(key, row), row)
        for name, wrong in (("another@0.7.33", row), (key, dict(row, sha256="0" * 64)),
                            (key, dict(row, selected_texts={"MIT": text})), (key, dict(row, declared="Zlib"))):
            with self.subTest(name=name, row=wrong), self.assertRaises(Invalid):
                select(name, wrong)
        self.assertNotIn("Zlib", engine.SELECTABLE)

    def test_added_texts_are_there_exact_and_only_for_the_reviewed_package(self):
        root = Path(__file__).resolve().parents[2]
        read = lambda path: (root / path).read_bytes()
        policy = json.loads(read("release/rights/selections.json"))["crates"]
        said = {"is@0.12.1": b"Martin Algesten", "str0m-proto@0.8.0": b"Martin Algesten", "sctp-proto@0.10.9": b"(c) 2018",
                "ropus@0.14.0": (b"2017 Google Inc.", b"2013, Koen Vos", b"2024 Arm Limited"),
                "str0m@0.26.0": (b"The WebRTC project authors", b"2021 WebRTC.rs", b"Additional IP Rights Grant"),
                "crypto-bigint@0.7.12": b"University of California", "der@0.8.3": b"The humantime Developers", "rsa@0.10.0": b"The Go Authors",
                "jiff@1.1.1": (b"Rich Felker", b"2024 Adam Shaw"),
                "jiff-core@1.1.1": (b"2022 Cassio Neri", b"2022 Lorenz Schneider", b"Permission is hereby granted"),
                "crypto-primes@0.7.2": (b"uutils developers", b"Rich Felker", b"Sun Microsystems")}
        self.assertEqual(set(engine.ADDED_TEXTS), set(said))
        for key, entry in engine.ADDED_TEXTS.items():
            with self.subTest(key=key):
                texts, sources = engine.added_texts(key, entry["archive"], {}, entry["vcs"], read)
                whole = b"".join(texts.values())
                for words in said[key] if isinstance(said[key], tuple) else (said[key],):
                    self.assertIn(words, whole)
                self.assertEqual(policy[key]["sha256"], entry["archive"])
                self.assertEqual({name for name in policy[key]["notices"] if name.startswith("upstream/")}, set(texts))
                self.assertEqual(set(sources["texts"]), set(entry["texts"]))
                name = next(iter(texts))
                for checksum, notices, vcs, reader in (
                        ("0" * 64, {}, entry["vcs"], read), (entry["archive"], {}, {}, read),
                        (entry["archive"], {name: b"its own"}, entry["vcs"], read),
                        (entry["archive"], {}, entry["vcs"], lambda path: read(path) + b" ")):
                    with self.assertRaises(Invalid):
                        engine.added_texts(key, checksum, notices, vcs, reader)

    def test_unlicense_alternative_is_scoped_to_exact_pins_and_mit_text(self):
        expression = "Unlicense OR MIT"
        for key, digest in engine.UNLICENSE_MIT.items():
            notices = {name: b"synthetic notice" for name in ("COPYING", "LICENSE-MIT", "UNLICENSE")}
            row = {"sha256": digest, "declared": expression, "notices": sorted(notices),
                   "selected_texts": {"MIT": "LICENSE-MIT"}}

            def select(k, d, r, n):
                package = {"license": r["declared"]}
                return selected_notices(k, package, d, package, n, n, {k: r})

            self.assertIs(select(key, digest, row, notices), row)
            for k, d, r, n in (("another@1.0.0", digest, row, notices),
                               (key, "0" * 64, dict(row, sha256="0" * 64), notices),
                               (key, digest, dict(row, declared="MIT OR Unlicense"), notices),
                               (key, digest, dict(row, selected_texts={"Unlicense": "UNLICENSE"}), notices),
                               (key, digest, dict(row, selected_texts={"MIT": "UNLICENSE"}), notices),
                               (key, digest, dict(row, notices=["LICENSE-MIT"]), {"LICENSE-MIT": b"fixture"})):
                with self.subTest(key=k, row=r), self.assertRaises(Invalid):
                    select(k, d, r, n)

    def test_asn_upstream_requires_exact_source_vcs_and_both_texts(self):
        manifest = {"repository": engine.ASN_IMPL_REPO, "license": "MIT/Apache-2.0"}
        files = dict(engine.ASN_IMPL_SOURCE, **{"Cargo.toml": "fixture", ".cargo_vcs_info.json": "fixture"})
        vcs = {"git": {"sha1": engine.ASN_IMPL_VCS}, "path_in_vcs": "impl"}
        texts = {"LICENSE-MIT": b"synthetic MIT", "LICENSE-APACHE": b"synthetic Apache"}
        pins = {name: sha(data) for name, data in texts.items()}
        digest = engine.ASN_IMPL_SHA256
        read = lambda path: texts[Path(path).name]
        with patch.object(engine, "ASN_IMPL_TEXTS", pins):
            notices = engine.asn_upstream_notices(digest, manifest, {}, files, vcs, read)
            self.assertEqual(notices, {f"upstream/{name}": data for name, data in texts.items()})
            row = {"sha256": digest, "declared": manifest["license"], "notices": sorted(notices),
                   "selected_texts": {"MIT": "upstream/LICENSE-MIT"}, "exception": "legacy synthetic"}
            select = lambda r, n: selected_notices(engine.ASN_IMPL, manifest, digest, manifest, n, files,
                                                   {engine.ASN_IMPL: r})
            self.assertIs(select(row, notices), row)
            for alternative, n in (({"Apache-2.0": "upstream/LICENSE-APACHE"}, notices),
                                   (row["selected_texts"], {"upstream/LICENSE-MIT": texts["LICENSE-MIT"]})):
                with self.subTest(alternative=alternative), self.assertRaisesRegex(Invalid, "exact verified upstream"):
                    select(dict(row, selected_texts=alternative), n)
            for d, f, v, reader in (("0" * 64, files, vcs, read),
                                     (digest, dict(files, **{"src/lib.rs": "changed"}), vcs, read),
                                     (digest, files, dict(vcs, git={"sha1": "f" * 40}), read),
                                     (digest, files, vcs, lambda _: b"tampered")):
                with self.subTest(digest=d, vcs=v), self.assertRaises(Invalid):
                    engine.asn_upstream_notices(d, manifest, {}, f, v, reader)

    def test_exact_native_pin_is_source_only_and_must_preserve_nested_notices(self):
        manifest = {"license": "Apache-2.0 AND ISC", "links": RING_LINKS}
        notices = dict.fromkeys(RING_NOTICES, b"fixture license")
        row = {"sha256": RING_SHA256, "declared": manifest["license"], "notices": sorted(notices),
               "selected_texts": {"Apache-2.0": "LICENSE-BoringSSL", "ISC": "LICENSE-other-bits"}}
        selected_notices(RING, manifest, RING_SHA256, manifest, notices, notices, {RING: row})
        for key, digest, links, paths in (("ring@0.17.15", RING_SHA256, RING_LINKS, notices),
                                          (RING, "0" * 64, RING_LINKS, notices),
                                          (RING, RING_SHA256, "wrong", notices),
                                          (RING, RING_SHA256, RING_LINKS, {"LICENSE": b"fixture"})):
            with self.subTest(key=key, digest=digest, links=links, paths=paths), self.assertRaisesRegex(Invalid, "unsupported native"):
                pkg = dict(manifest, links=links)
                selected_notices(key, pkg, digest, pkg, paths, paths, {key: dict(row, sha256=digest, notices=sorted(paths))})

    def test_ring_fiat_reference_checks_entire_exact_subtree_and_dirty_pin(self):
        from release.rights import engine

        vcs = {"git": {"sha1": engine.RING_VCS, "dirty": True}, "path_in_vcs": ""}
        files = {engine.FIAT_PATH + path: digest for path, digest in engine.FIAT_SOURCE_SHA256.items()}
        self.assertEqual(len(files), 10)
        evidence = engine.ring_fiat_provenance(RING_SHA256, dict(files, **{"crypto/unrelated.c": "not matched"}), vcs)
        self.assertEqual(evidence["status"], "source-reference-and-authors")
        self.assertTrue(evidence["archive_vcs_dirty"])
        self.assertEqual(evidence["authors"], {
            "path": "third_party/fiat/AUTHORS", "git_blob": "b67f8f97c1585893b44d009ee717b341f79d4ead",
            "sha256": "ad74c036a6afaedc418fed65f171c877c2f74a4c70938a03930aa11c98a20508", "bundled": True,
        })
        for path in files:
            with self.subTest(path=path):
                with self.assertRaisesRegex(Invalid, "subtree membership"):
                    engine.ring_fiat_provenance(RING_SHA256, {k: v for k, v in files.items() if k != path}, vcs)
                with self.assertRaisesRegex(Invalid, "digest mismatch"):
                    engine.ring_fiat_provenance(RING_SHA256, dict(files, **{path: "0" * 64}), vcs)
        for path in ("AUTHORS", "asm/unreviewed.S", "nested/fiat.h"):
            with self.subTest(extra=path), self.assertRaisesRegex(Invalid, "subtree membership"):
                engine.ring_fiat_provenance(RING_SHA256, dict(files, **{engine.FIAT_PATH + path: "0" * 64}), vcs)
        for pin, meta in (("0" * 64, vcs), (RING_SHA256, dict(vcs, path_in_vcs="other")),
                          *((RING_SHA256, dict(vcs, git=dict(vcs["git"], **change))) for change in (
                              {"sha1": "f" * 40}, {"dirty": False}, {"dirty": 1}))):
            with self.subTest(pin=pin, meta=meta), self.assertRaisesRegex(Invalid, "archive or VCS pin"):
                engine.ring_fiat_provenance(pin, files, meta)


class OutputsTests(unittest.TestCase):
    def test_atomic_directory_and_retry_without_replacement(self):
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / "report"
            outputs = {"a.txt": b"test"}
            write_outputs(target, outputs)
            write_outputs(target, outputs)
            with self.assertRaisesRegex(Invalid, "refusing replacement"):
                write_outputs(target, {"a.txt": b"changed"})
            self.assertEqual((target / "a.txt").read_bytes(), b"test")
