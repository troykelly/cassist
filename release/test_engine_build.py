# SPDX-License-Identifier: Apache-2.0
import hashlib
from pathlib import Path
import unittest

from release.engine_build import STD_TEXTS, linked, newest_glibc, third_party
from release.ha_integration import Refused
from release.rights.engine import FIAT_AUTHORS_SHA256

UPSTREAM = Path(__file__).resolve().parent / "rights/upstream"
RUST = "/rust/lib/rustlib/x/lib/lib{}-0123456789abcdef.rlib(a.o)"
CRATE = "/build/out/lib{}-0123456789abcdef.rlib(a.o)"


def section(path, address="0x0000000000001000", size="0x10"):
    return f" .text._name\n                {address}       {size} {path}\n"


def link_map(*extra, before=""):
    used = [CRATE.format(name) for name in ("cassist_engine", "ring", "rustls")]
    used += [RUST.format(name) for name in ("core", "std")] + ["/build/cassist_engine.1.rcgu.o", "/usr/lib/crti.o"]
    return (f"Archive member included\n\nDiscarded input sections\n\n{before}\nLinker script and memory map\n\n"
            "LOAD /build/out/libzune_jpeg-0123456789abcdef.rlib\n" + "".join(map(section, used)) + "".join(extra))


def lld_map(*crates):
    head = "             VMA              LMA     Size Align Out     In      Symbol\n"
    def row(depth, text, size="10"):
        return f"            1000             1000 {size:>8}     4 {' ' * depth}{text}\n"
    paths = [CRATE.format(name) for name in ("cassist_engine", "ring", "rustls")]
    paths += [RUST.format(name) for name in ("core", "std")] + ["<internal>", "/usr/lib/Scrt1.o"]
    return (head + row(0, ".text", "100") + "".join(row(8, path + ":(.text)") + row(16, "symbol") for path in paths)
            + "".join(row(8, CRATE.format(name) + ":(.text)", size) for name, size in crates))


class BuildTests(unittest.TestCase):
    def test_map_of_lld(self):
        self.assertEqual(linked(lld_map(("url", "8"), ("empty", "0"))),
                         (["cassist_engine", "ring", "rustls", "url"], ["core", "std"]))
        for crate in (("zune_jpeg", "8"), ("zune_core", "0")):
            with self.subTest(crate=crate), self.assertRaisesRegex(Refused, "zune"):
                linked(lld_map(crate))
        with self.assertRaises(Refused):
            linked(lld_map().replace("libstd", "libnew"))

    def test_names_the_crates_in_the_program(self):
        unused = section(CRATE.format("unused"), address="0x0000000000000000") + section(CRATE.format("empty"), size="0x0")
        self.assertEqual(linked(link_map(unused)), (["cassist_engine", "ring", "rustls"], ["core", "std"]))

    def test_refuses_any_trace_of_zune(self):
        for name in ("zune_jpeg", "zune_core"):
            part = section(CRATE.format(name))
            generic = " .text._RNv9zune_jpeg6decode\n                0x1000 0x10 /build/cassist_engine.1.rcgu.o\n"
            for text in (link_map(part), link_map(before=part), link_map(generic)):
                with self.subTest(name=name), self.assertRaisesRegex(Refused, "zune"):
                    linked(text)

    def test_refuses_what_it_does_not_know(self):
        good = link_map()
        for text in ("", good.replace("Linker script", "Other"), good.replace("Discarded", "Other"),
                     good.replace("libring", "libother"), link_map(section(RUST.format("new"))),
                     link_map(section("/usr/lib/libz.a(a.o)"))):
            with self.subTest(text=text[-80:]), self.assertRaises(Refused):
                linked(text)

    def test_c_library_of_debian_12(self):
        self.assertEqual(newest_glibc("Name: GLIBC_2.9  Flags\nName: GLIBC_2.36  Flags"), "2.36")
        for text in ("", "Name: GLIBC_2.37  Flags", "Name: GLIBC_2.4\nName: GLIBC_2.100", "Name: GLIBC_PRIVATE"):
            with self.subTest(text=text), self.assertRaises(Refused):
                newest_glibc(text)

    def test_notices(self):
        keys = ["adler2@2.0.1", "miniz_oxide@0.9.1", "ring@0.17.14", "zune-core@0.5.5", "zune-jpeg@0.5.17"]
        sbom = {"components": [{"id": key, "license_selected": "MIT"} for key in keys]}
        texts = {key: {"LICENSE": f"text of {key}".encode()} for key in keys}
        notices = third_party(sbom, texts, b"standard library")
        for key in keys:
            self.assertEqual(f"text of {key}".encode() in notices, not key.startswith("zune"))
        self.assertTrue(notices.endswith(b"standard library"))
        self.assertNotIn(b"blocked", notices.lower())
        with self.assertRaises(Refused):
            third_party({"components": sbom["components"][1:]}, texts, b"")

    def test_committed_texts(self):
        self.assertEqual({path.name for path in (UPSTREAM / "rust-std-1.100.0").iterdir()}, set(STD_TEXTS))
        self.assertEqual(hashlib.sha256((UPSTREAM / "ring-0.17.14/AUTHORS").read_bytes()).hexdigest(), FIAT_AUTHORS_SHA256)


if __name__ == "__main__":
    unittest.main()
