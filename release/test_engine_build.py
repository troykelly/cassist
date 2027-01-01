# SPDX-License-Identifier: Apache-2.0
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from release import engine_build
from release.engine_build import ARM64, STD_TEXTS, build_command, check_names, linked, newest_glibc, released, start_file, std_notices, third_party
from release.ha_integration import Refused
from release.rights.engine import FIAT_AUTHORS_SHA256, copyright_lines

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM = ROOT / "release/rights/upstream"
RUST = "/rust/lib/rustlib/x/lib/lib{}-0123456789abcdef.rlib(a.o)"
CRATE = "/build/out/lib{}-0123456789abcdef.rlib(a.o)"


def section(path, address="0x0000000000001000", size="0x10"):
    return f" .text._name\n                {address}       {size} {path}\n"


def link_map(*extra, before=""):
    used = [CRATE.format(name) for name in ("cassist_engine", "ring", "rustls")]
    used += [RUST.format(name) for name in ("core", "std")] + ["/build/cassist_engine.1.rcgu.o", "/usr/lib/Scrt1.o"]
    return (f"Archive member included\n\nDiscarded input sections\n\n{before}\nLinker script and memory map\n\n"
            "LOAD /build/out/libzune_jpeg-0123456789abcdef.rlib\n" + "".join(map(section, used)) + "".join(extra)
            + " *fill*         0x0000000000001000        0x4 \n" + section("linker stubs") + "\nLOAD linker stubs\n")


def lld_map(*crates):
    head = "             VMA              LMA     Size Align Out     In      Symbol\n"
    def row(depth, text, size="10"):
        return f"            1000             1000 {size:>8}     4 {' ' * depth}{text}\n"
    paths = [CRATE.format(name) for name in ("cassist_engine", "ring", "rustls")]
    paths += [RUST.format(name) for name in ("core", "std")] + ["<internal>", "/usr/lib/Scrt1.o"]
    return (head + row(0, ".text", "100") + "".join(row(8, path + ":(.text)") + row(16, "symbol") for path in paths)
            + "".join(row(8, CRATE.format(name) + ":(.text)", size) for name, size in crates)
            + row(8, "<internal>:(.strtab)"))


class BuildTests(unittest.TestCase):
    def test_map_of_lld(self):
        self.assertEqual(linked(lld_map(("url", "8"), ("empty", "0"))),
                         (["cassist_engine", "ring", "rustls", "url"], ["core", "std"]))
        for crate in (("zune_jpeg", "8"), ("zune_core", "0")):
            with self.subTest(crate=crate), self.assertRaisesRegex(Refused, "zune"):
                linked(lld_map(crate))
        with self.assertRaises(Refused):
            linked(lld_map().replace("libstd", "libnew"))
        with self.assertRaisesRegex(Refused, "full path"):
            linked(lld_map().replace("/build/out/libring", "out/libring"))

    def test_refuses_a_map_that_is_cut_off(self):
        for text in (link_map(), lld_map(("url", "8"))):
            linked(text)
            lines = text.splitlines(keepends=True)
            for count in range(len(lines)):
                with self.subTest(count=count, of=len(lines)), self.assertRaises(Refused):
                    linked("".join(lines[:count]))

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
                     link_map(section("/tmp/crti.o")), link_map(section("/usr/lib/libz.a(a.o)")), link_map(section("out/libz.a(a.o)"))):
            with self.subTest(text=text[-80:]), self.assertRaises(Refused):
                linked(text)

    def test_only_the_right_start_file(self):
        ours = link_map().replace("/usr/lib/Scrt1.o", "/tmp/start/Scrt1.o")
        linked(ours, "/tmp/start/Scrt1.o")
        for text, more in ((ours, []), (link_map(), ["/tmp/start/Scrt1.o"]),
                           (ours, ["/tmp/other/Scrt1.o"]), (link_map().replace("Scrt1.o", "crti.o"), []),
                           (link_map(section("/tmp/start/Scrt1.o")), [])):
            with self.subTest(text=text[-150:], more=more), self.assertRaisesRegex(Refused, "start file"):
                linked(text, *more)
        with tempfile.TemporaryDirectory() as scratch:
            package = Path(scratch, "p.deb")
            package.write_bytes(b"other")
            with self.assertRaisesRegex(Refused, "another package"):
                start_file(package, Path(scratch, "start"))

    def test_names_in_the_program(self):
        check_names(b"\0data_start\0main\0")
        for engine in (b"", b"\0main\0", b"\0_start\0zune-jpeg", b"\0_start\0_IO_stdin_used\0"):
            with self.subTest(engine=engine), self.assertRaises(Refused):
                check_names(engine)

    def test_c_library_of_debian_12(self):
        self.assertEqual(newest_glibc("Name: GLIBC_2.9  Flags\nName: GLIBC_2.36  Flags"), "2.36")
        for text in ("", "Name: GLIBC_2.37  Flags", "Name: GLIBC_2.4\nName: GLIBC_2.100", "Name: GLIBC_PRIVATE"):
            with self.subTest(text=text), self.assertRaises(Refused):
                newest_glibc(text)

    def test_notices(self):
        keys = ["adler2@2.0.1", "miniz_oxide@0.9.1", "ring@0.17.14", "zune-core@0.5.5", "zune-jpeg@0.5.17"]
        sbom = {"target": ARM64, "components": [{"id": key, "license_selected": "MIT"} for key in keys]}
        texts = {key: {"LICENSE": f"text of {key}".encode()} for key in keys}
        notices = third_party(sbom, texts, b"standard library")
        for key in keys:
            self.assertEqual(f"text of {key}".encode() in notices, not key.startswith("zune"))
        self.assertIn(b"\n\ncassist-engine and install are under the Apache License 2.0: see LICENSE.\n", notices)
        self.assertTrue(notices.endswith(b"standard library"))
        self.assertIn(b"\nadler2@2.0.1, miniz_oxide@0.9.1, ring@0.17.14; Rust's", notices)
        self.assertIn(b"Scrt1.o is from\nversion 2.41.", notices)
        self.assertIn(b"Scrt1.o is from\nversion 2.36.", third_party({**sbom, "target": "x86_64"}, texts, b""))
        self.assertNotIn(b"blocked", notices.lower())
        with self.assertRaises(Refused):
            third_party({**sbom, "components": sbom["components"][1:]}, texts, b"")

    def test_released_sbom_has_no_open_points_and_no_approval(self):
        native = {"links": "l", "status": "unverified", "blockers": ["task"], "candidate_source_sha256": {}}
        source = {"commit": "c", "target": "t", "release_rights": "blocked", "limits": ["x"], "components": [
            {"id": "ring@0.17.14", "native": native}, {"id": "url@2.5.9"},
            {"id": "zune-core@0.5.5"}, {"id": "zune-jpeg@0.5.17", "redistribution": {"status": "blocked"}}]}
        result = released(source)
        self.assertEqual(result.pop("components"), [
            {"id": "ring@0.17.14", "native": {"links": "l", "candidate_source_sha256": {}}}, {"id": "url@2.5.9"},
            {"id": "zune-core@0.5.5", "in_program": False}, {"id": "zune-jpeg@0.5.17", "in_program": False}])
        self.assertEqual(result.keys(), {"commit", "target", "about"})
        self.assertNotRegex(result["about"].lower(), "approv|clear|allow|permi")
        self.assertEqual(source["release_rights"], "blocked")

    def test_copyright_lines_of_source_files(self):
        found = ["Copyright 2022 Rafael Fernández López.", "Copyright 2023 Daniel McCarney.",
                 "Copyright 2019 Fortanix, Inc.", "copyright Alexander Huszagh.", "© 2024 Unicode®, Inc.",
                 "Portions Copyright (c) 2014, Google Inc."]
        other = ["the above copyright notice and this permission notice", "COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE",
                 "Copyright notices", "let c = '©';", "http://rust-lang.org/COPYRIGHT."]
        text = "".join(f"// {line}\n" for line in found + other).encode()
        self.assertEqual(copyright_lines([text, text]).decode().splitlines(), sorted(found))
        self.assertEqual(copyright_lines([b"\0" + text, text + b"\xff"]), b"")

    def test_builds_only_what_is_locked_and_fetched(self):
        self.assertIn("link-arg=-Bs", build_command(ARM64, "d", "m", "s", 5))
        command = build_command("t", "d", "m", "s", 5)
        self.assertEqual(command[:6], ["env", "CASSIST_BUILT=5", "cargo", "rustc", "--locked", "--offline"])
        self.assertEqual(command[-3:], ["--", "-C", "link-arg=-Wl,-Map=m"])

    def test_refuses_other_notices_of_the_standard_library(self):
        with tempfile.TemporaryDirectory() as scratch:
            folder = Path(scratch, "share/doc/rust")
            folder.mkdir(parents=True)
            (folder / "COPYRIGHT-library.html").write_text("other")
            with self.assertRaisesRegex(Refused, "than reviewed"):
                std_notices(Path(scratch), None)

    def test_workflow_runs_when_any_module_of_the_build_changes(self):
        workflow = (ROOT / ".github/workflows/release-build.yml").read_text()
        block = re.search(r"\n    paths:\n((?:      - '.*'\n)+)", workflow)[1]
        filters = [re.escape(path).replace(r"\*\*", ".*").replace(r"\*", "[^/]*") for path in re.findall("'(.*)'", block)]
        code = ("import sys, release.engine_archive, release.engine_build, release.engine_trial, release.ha_integration\n"
                "print(*(m.__file__ for m in list(sys.modules.values()) if getattr(m, '__file__', None)), sep='\\n')")
        loaded = subprocess.run([sys.executable, "-B", "-c", code], cwd=ROOT, check=True, capture_output=True, text=True)
        modules = [path.removeprefix(f"{ROOT}/") for path in loaded.stdout.splitlines() if path.startswith(f"{ROOT}/")]
        self.assertIn("release/rights/engine.py", modules)
        modules.append(engine_build.INSTALLER)
        # release.engine_archive starts this program, which reads the other three. No import shows them.
        modules += ["api/v1/playground.py", "api/v1/playground.html", "api/v1/openapi.json", "api/v1/tests/exchanges.json"]
        self.assertEqual([path for path in modules if not any(re.fullmatch(one, path) for one in filters)
                          and (ROOT / path).stat().st_size], [])

    def test_both_containers_that_handle_the_archive_have_the_playground(self):
        workflow = (ROOT / ".github/workflows/release-build.yml").read_text()
        runs = [run for run in workflow.split("docker run ")[1:] if "release/engine_archive.py" in run]
        self.assertEqual(len(runs), 2)
        for run, mounts in zip(runs, ({"$PWD:/src:ro"}, {"$PWD/release:/src/release:ro", "$PWD/api/v1:/src/api/v1:ro"})):
            options = run.split(" bash -euo pipefail -c ", 1)[0]
            self.assertLessEqual(mounts, set(re.findall(r'-v "([^"]+)"', options)))
            self.assertIn(" -w /src ", options)

    def test_no_file_at_the_top_of_the_repository_changes_the_build(self):
        """Whatever lies there, the build's programs take Python's own modules, and the named compiler."""
        workflow = (ROOT / ".github/workflows/release-build.yml").read_text()
        started = re.findall(r"python3 (.*?)(?: --| pack| check| \"\$)", workflow)
        self.assertEqual(started, [f"-I -S -B {program}" for program in (
            "-", "release/engine_build.py", "release/engine_archive.py", "-", "release/engine_archive.py",
            "/src/release/engine_trial.py", "-", "release/ha_integration.py")])
        self.assertEqual(workflow.count("python3 -"), len(started))
        self.assertIn("\ndefaults:\n  run:\n    shell: bash ", workflow)  # Its pipefail, or a failed `git cat-file` passes.
        self.assertNotRegex(workflow, r"(?m)^ {6,}(- )?shell:")
        # In each job that makes files, the comparison is the first command of all. After the engine's build it comes again.
        compare = 'git cat-file blob "$GITHUB_SHA:release/checkout.py" | python3 -I -S -B - "$PWD" "$GITHUB_SHA"\n'
        self.assertEqual(workflow.count(compare), 3)
        for job in ("engine", "home-assistant"):
            steps = re.search(rf"\n  {job}:\n.*?\n    steps:\n(.*?)(?=\n  [a-z-]+:\n)", workflow, re.S)[1]
            self.assertEqual(steps.split("run: ", 1)[1].split("\n")[0] + "\n", compare)
        self.assertIn(f"again\n        run: {compare}      - name: Note the digest\n", workflow)
        runs = re.findall(r"docker run (?:.*\\\n)*.*", workflow)
        self.assertEqual([" -e RUSTUP_TOOLCHAIN " in run for run in runs if '"$RUST_IMAGE"' in run], [True, True])
        with tempfile.TemporaryDirectory() as scratch:
            top = Path(scratch, "top")
            shutil.copytree(ROOT / "release", top / "release", ignore=shutil.ignore_patterns("__pycache__", "upstream"))
            for name in sys.stdlib_module_names:
                (top / f"{name}.py").write_text("raise SystemExit('PLANTED')\n")
            programs = {*re.findall(r"release/\w+\.py", " ".join(started)), "release/debian_package.py"}
            for program in sorted(programs - {"release/engine_trial.py"}):
                for where in (top, top.parent):
                    with self.subTest(program=program, where=where):
                        done = subprocess.run([sys.executable, "-I", "-S", "-B", top / program, "--help"], cwd=where,
                                              capture_output=True, text=True)
                        self.assertEqual((done.returncode, "PLANTED" in done.stdout + done.stderr), (0, False), done.stderr)
            done = subprocess.run([sys.executable, "-I", "-S", "-B", top / "release/engine_trial.py"], cwd=top,
                                  capture_output=True, text=True)
            self.assertIn("Packed player refused:", done.stderr)  # Its own first check, whatever this computer is.
            # Nor is anything else taken from there, not by `release` itself, not later, not under a name unknown to Python.
            (top / "planted.py").write_text("raise SystemExit('PLANTED')\n")
            for file in (top / "release/versions.py", top / "release/__init__.py"):
                good = file.read_text()
                file.write_text("import planted\n" + good)
                for program in sorted(programs):
                    with self.subTest(program=program, file=file.name):
                        done = subprocess.run([sys.executable, "-I", "-S", "-B", top / program, "--help"], cwd=top,
                                              capture_output=True, text=True)
                        self.assertIn("No module named 'planted'", done.stderr)
                file.write_text(good)
            # The old way of starting them did load such a file, so this test would notice it.
            done = subprocess.run([sys.executable, "-B", "-m", "release.ha_integration", "--help"], cwd=top,
                                  capture_output=True, text=True)
            self.assertIn("PLANTED", done.stderr)

    def test_whole_build_with_a_stand_in_for_the_compiler(self):
        keys = ["adler2@2.0.1", "miniz_oxide@0.9.1", "zune-core@0.5.5", "zune-jpeg@0.5.17"]
        target = "x86_64-unknown-linux-gnu"

        def build(libc="2.36-9+deb12u14", engine=b"\0_start\0", glibc="Name: GLIBC_2.34", text=None, committed="1798000000"):
            sbom = {"target": target, "components": [{"id": key, "license_selected": "MIT"} for key in keys]}

            def run(command, **_):
                if command[0] == "readelf":
                    return subprocess.CompletedProcess(command, 0, stdout=glibc)
                self.assertEqual(command[:2], ["env", "CASSIST_BUILT=1798000000"])  # the time of the commit
                program = Path(command[command.index("--target-dir") + 1], target, "release/cassist-engine")
                program.parent.mkdir(parents=True)
                program.write_bytes(engine)
                Path(command[-1].partition("-Map=")[2]).write_text(text or lld_map())

            with tempfile.TemporaryDirectory() as scratch, \
                    patch.object(engine_build, "collect", return_value=(sbom, b"licence", dict.fromkeys(keys, {}))), \
                    patch.object(engine_build, "require_clean"), \
                    patch.object(engine_build, "committed_input", lambda root, commit, name: f"{name} of {commit}".encode()), \
                    patch.object(engine_build, "std_notices", return_value=b"std"), \
                    patch.object(engine_build.subprocess, "run", run), patch("builtins.print"), \
                    patch.object(engine_build.subprocess, "check_output", lambda command, **_:
                                 libc if "dpkg" in command[0] else committed if command[0] == "git" else "/"), \
                    patch.object(sys, "argv", ["x", "--commit", "c", "--target", target, "--output", f"{scratch}/out"]), \
                    patch.object(sys, "stderr"):
                try:
                    engine_build.main()
                except SystemExit as error:
                    self.assertEqual(error.code, 1)
                return {path.name: path.read_bytes() for path in Path(scratch).glob("out/*")}

        built = build()
        self.assertEqual(built.keys(), {"cassist-engine", "install", "LICENSE", "THIRD-PARTY-NOTICES.txt", "rust-sbom.json"})
        self.assertEqual(built["install"], b"tools/private-install/private_install.py of c")
        for change in ({"libc": "2.36-9+deb12u99"}, {"engine": b"\0_start\0zune"}, {"glibc": "Name: GLIBC_2.37"},
                       {"text": lld_map()[:-9]}, {"committed": "99999999999"}):
            with self.subTest(change=str(change)[:60]):
                self.assertEqual(build(**change), {})

    def test_committed_texts(self):
        self.assertEqual({path.name for path in (UPSTREAM / "rust-std-1.100.0").iterdir()}, set(STD_TEXTS))
        self.assertEqual(hashlib.sha256((UPSTREAM / "ring-0.17.14/AUTHORS").read_bytes()).hexdigest(), FIAT_AUTHORS_SHA256)


if __name__ == "__main__":
    unittest.main()
