# SPDX-License-Identifier: Apache-2.0
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release import debian_package
from release.debian_package import BUILT, Refused, SOURCE, check, contents, debian_version, pack
from release.versions import Version

VERSION = Version.parse("2026.01.09.2-preview.10")
ARM, INTEL = debian_package.PLATFORMS
WHEN = 1_767_900_000


def built(target=ARM):
    engine = b"\x7fELF\x02\x01\x01" + bytes(11) + bytes([debian_package.PLATFORMS[target][1], 0]) + b"synthetic"
    return {"cassist-engine": engine, "LICENSE": b"licence\n", "THIRD-PARTY-NOTICES.txt": b"n" * 512,
            "rust-sbom.json": b"{}\n"}


def unit(name):
    """{key: [values]} of a unit. Every line must be one that systemd reads."""
    found = {}
    for line in (SOURCE / "root/usr/lib/systemd/system" / name).read_text().splitlines():
        if line and line[0] not in "#[":
            key, value = line.split("=", 1)
            found.setdefault(key, []).append(value)
    return found


class PackageTests(unittest.TestCase):
    def test_a_preview_sorts_before_its_release(self):
        order = ["2026.10.09.2-preview.2", "2026.10.09.2-preview.10", "2026.10.09.2", "2026.10.09.10-preview.1",
                 "2026.10.09.10", "2026.10.10.1-preview.1", "2027.01.01.1"]
        mapped = [debian_version(Version.parse(text)) for text in order]
        self.assertEqual(mapped[1], "2026.10.09.2~preview.10")
        for low, high in zip(mapped, mapped[1:]):
            subprocess.run(["dpkg", "--compare-versions", low, "lt", high], check=True)

    def test_the_same_input_gives_the_same_package(self):
        for target, name in debian_package.PLATFORMS.items():
            data = pack(built(target), VERSION, target, WHEN)
            self.assertEqual(data, pack(dict(reversed(built(target).items())), VERSION, target, WHEN))
            with tempfile.NamedTemporaryFile(suffix=".deb") as package:
                package.write(data)
                package.flush()
                shown, listed = (subprocess.check_output(["dpkg-deb", option, package.name], text=True)
                                 for option in ("--field", "--contents"))
            self.assertIn(f"Architecture: {name[0]}\n", shown)
            self.assertIn("Version: 2026.01.09.2~preview.10\n", shown)
            self.assertTrue(all(line.split()[1] == "root/root" for line in listed.splitlines()))

    def test_what_does_not_belong_is_refused(self):
        for change in ({"extra": b"x"}, {"LICENSE": b""}, {"cassist-engine": built(INTEL)["cassist-engine"]}):
            with self.subTest(change=list(change)), self.assertRaises(Refused):
                pack({**built(), **change}, VERSION, ARM, WHEN)
        data, files = pack(built(), VERSION, ARM, WHEN), contents(built(), ARM)
        about = {name: ((SOURCE / name).read_bytes(), 0o755) for name in debian_package.SCRIPTS}
        about["control"] = (debian_package.control(VERSION, ARM, files), 0o644)
        check(data, files, about)
        for wrong in ({**files, "usr/bin/cassist": (b"other", 0o755)}, {**files, "usr/bin/more": (b"", 0o755)}):
            with self.assertRaises(Refused):
                check(data, wrong, about)

    def test_no_link_can_come_in(self):
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch)
            (source / "root/usr/bin").mkdir(parents=True)
            (source / "root/usr/bin/cassist").symlink_to("/etc/passwd")
            with patch.object(debian_package, "SOURCE", source), self.assertRaises(Refused):
                contents(built(), ARM)


class FileTests(unittest.TestCase):
    def test_the_scripts_are_well_formed(self):
        for path in [*(SOURCE / name for name in debian_package.SCRIPTS), SOURCE / "root/usr/bin/cassist"]:
            with self.subTest(path=path.name):
                self.assertTrue(path.read_text().startswith("#!/bin/sh\n# SPDX-License-Identifier: Apache-2.0\n"))
                subprocess.run(["sh", "-n", path], check=True)

    def test_every_path_is_the_same_everywhere(self):
        service = unit("cassist.service")
        self.assertEqual(len(service["ExecStart"]), 1)
        words = service["ExecStart"][0].split()
        self.assertEqual("/" + BUILT["cassist-engine"][0], words[0])
        state = words[words.index("--state") + 1]
        self.assertEqual([f"/var/lib/{folder}" for folder in service["StateDirectory"]], [state])
        self.assertIn(f"state={state}\n", (SOURCE / "postinst").read_text())
        run = service["Environment"][0].removeprefix("XDG_RUNTIME_DIR=")
        self.assertEqual(service["ReadWritePaths"], [run])
        made = (SOURCE / "root/usr/lib/tmpfiles.d/cassist.conf").read_text()
        self.assertEqual(made, f"d {run} 0755 _cassist _cassist -\n")
        wrapper = (SOURCE / "root/usr/bin/cassist").read_text()
        self.assertIn(f"engine={words[0]}\n", wrapper)
        self.assertIn(f"XDG_RUNTIME_DIR={run} ", wrapper)
        self.assertEqual(unit("cassist-lan.socket")["FileDescriptorName"], ["cassist-lan"])

    def test_the_service_has_no_right_that_nobody_decided(self):
        service = unit("cassist.service")
        self.assertEqual(service["User"], ["_cassist"])
        for name in ("CapabilityBoundingSet", "AmbientCapabilities"):
            self.assertEqual(service[name], [""], name)
        # systemd would then block openat2(), with which the engine opens every music file.
        self.assertNotIn("RestrictSUIDSGID", service)
        # Its list of network cards comes over this one.
        self.assertIn("AF_NETLINK", service["RestrictAddressFamilies"][0].split())
        self.assertNotIn("RuntimeDirectory", service)

    def test_the_wrapper_pairs_only_as_root(self):
        text = (SOURCE / "root/usr/bin/cassist").read_text()
        words = {user: set(re.split(r"\s*\|\s*", found)) for found, user in
                 re.findall(r"^(\S.*?)\) user=(\w+) ;;$", text, re.M)}
        self.assertEqual(words["root"], {"pair", "paired", "unpair", "backup", "restore"})
        self.assertEqual(words.keys(), {"root", "_cassist"})
        self.assertFalse(words["root"] & words["_cassist"])
        # Else a program of the service's account would stand where root stands, perhaps beside the key.
        self.assertLess(text.index("\n    cd /\n"), text.index("setpriv --reuid=_cassist"))
        done = subprocess.run(["sh", SOURCE / "root/usr/bin/cassist", "serve"], capture_output=True, text=True)
        self.assertEqual((done.returncode, done.stdout), (2, ""))


if __name__ == "__main__":
    unittest.main()
