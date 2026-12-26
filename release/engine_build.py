# SPDX-License-Identifier: Apache-2.0
"""Build the engine for this computer's processor, check it, and collect what its archive needs.

This is evidence for a licence review, not its result.
"""

import argparse
import hashlib
import html
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import time

if __name__ == "__main__":  # Started with -I -S. Only `release` comes from the repository, by its exact file.
    _spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().with_name("__init__.py"),
                                                   submodule_search_locations=[str(Path(__file__).resolve().parent)])
    sys.modules["release"] = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(sys.modules["release"])

from release.ha_integration import require, write_new
from release.rights.engine import TARGETS, canonical, collect, committed_input, notice_text, require_clean

GLIBC = (2, 36)  # Debian 12
INSTALLER = "tools/private-install/private_install.py"  # `install` in the archive
# Code in zune-jpeg comes from stb, on terms that are not settled. The engine does not call it.
NOT_LINKED = ("zune-core@", "zune-jpeg@")
# Reviewed for Rust 1.100.0. Its own notices leave out four packages. The texts of `adler2` and
# `miniz_oxide` are among those of the engine's packages, in the same versions.
STD_NOTICES = "626556344c12679d7cab2c1aa2ce80de01937b62c2c88c62f0650a469be18799"
STD_CRATES = {"addr2line", "adler2", "alloc", "cfg_if", "compiler_builtins", "core", "gimli", "hashbrown", "libc",
              "memchr", "miniz_oxide", "object", "panic_abort", "panic_unwind", "rustc_demangle", "std", "std_detect",
              "unwind"}
STD_ALSO = ("adler2@2.0.1", "miniz_oxide@0.9.1")
STD_TEXTS = ("addr2line-0.27.1", "compiler-builtins", "copyright-lines", "libm", "object-0.39.1")
STD_LICENCES = ("Apache-2.0", "LLVM-exception", "MIT", "Unicode-3.0")
# Start-up code of the C library and of GCC. Their terms allow this use freely. For `_start` on arm64,
# glibc does so only since 2.37, so that one file comes from Debian's package of a newer version.
SYSTEM = {"Scrt1.o", "crti.o", "crtn.o", "crtbeginS.o", "crtendS.o", "libgcc.a"}
LIBC_DEV = "2.36-9+deb12u14"
ARM64 = "aarch64-unknown-linux-gnu"
START_PACKAGE = "ff13ef61799ef4a9526a9e9568a8b91311f25f4211ea2ab1dd63028c000b0451"  # libc6-dev 2.41-12+deb13u5
START_FILE = "65ee8d2ac5b7e85ffa1a5a2f0cb8baa38084889ec30e5079ff57ab8b0922b051"
# Rust links with its own LLD on x86-64, and with GNU ld on arm64. Address, size, and file.
GNU_SECTION = re.compile(r"^ (?!\*fill\*)(?:\S+)?\s+0x([0-9a-f]+)\s+0x([0-9a-f]+) (\S.*)$", re.M)
LLD_HEAD = re.compile(r" +VMA +LMA +Size Align Out +In +Symbol\n")
LLD_SECTION = re.compile(r"^ *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ {9}(\S.*)$", re.M)
# The last line. Without it, the map may be cut off.
GNU_END = "\nLOAD linker stubs\n"
LLD_END = " <internal>:(.strtab)\n"
LINKERS_OWN = {"linker stubs", "<internal>"}


def start_file(package, folder):
    """Puts Scrt1.o from Debian's package into the folder, and nothing else."""
    require(hashlib.sha256(package.read_bytes()).hexdigest() == START_PACKAGE, "another package for the start file")
    unpacked = subprocess.run(["dpkg-deb", "--fsys-tarfile", package], check=True, capture_output=True).stdout
    with tarfile.open(fileobj=io.BytesIO(unpacked)) as files:
        data = files.extractfile("./usr/lib/aarch64-linux-gnu/Scrt1.o").read()
    require(hashlib.sha256(data).hexdigest() == START_FILE, "another start file")
    folder.mkdir()
    write_new(folder / "Scrt1.o", data)


def build_command(target, target_dir, map_file, start_folder, built):
    """`built` is the time of the commit, never that of the build, so it does not make two builds differ."""
    return ["env", f"CASSIST_BUILT={built}", "cargo", "rustc", "--locked", "--offline", "--release", "--package", "cassist-engine",
            "--bin", "cassist-engine", "--target", target, "--target-dir", str(target_dir),
            "--", *(["-C", f"link-arg=-B{start_folder}"] if target == ARM64 else []),
            "-C", f"link-arg=-Wl,-Map={map_file}"]


def linked(text, start="/usr/lib/"):
    """The crates that the linker's map shows in the program: (from registry or engine, from Rust itself).

    A map has no trace of code that the compiler copied into another crate's function, and does
    not say where merged strings and constants come from. A crate that nobody expected is only
    listed: which ones are used at all is for Cargo.lock and its review. `start` is the only Scrt1.o
    that may be used, or the folder above it.
    """
    if LLD_HEAD.match(text):
        require(text.endswith(LLD_END), "the linker map is cut off, or its end is unknown")
        sections = [(address, size, re.sub(r":\([^()]*\)$", "", path)) for address, size, path in LLD_SECTION.findall(text)]
    else:
        head, found, memory = text.partition("\nLinker script and memory map\n")
        require(bool(found) and "\nDiscarded input sections\n" in head, "not a complete linker map")
        require(text.endswith(GNU_END), "the linker map is cut off, or its end is unknown")
        sections = GNU_SECTION.findall(memory)
    # Nor a function made from its generic code in another crate. GNU ld also names what it left out.
    require(not [line for line in text.splitlines() if "zune" in line and not line.startswith("LOAD ")],
            "the program contains code of zune-jpeg or zune-core")
    own, std, started = set(), set(), False
    for address, size, path in sections:
        if int(address, 16) == 0 or int(size, 16) == 0 or path in LINKERS_OWN:
            continue
        require(path.startswith("/"), "a part of the program has no full path")
        name = re.sub(r"\(.*\)$", "", path)
        if crate := re.search(r"/lib(\w+)-[0-9a-f]{16}\.rlib$", name):
            (std if "/lib/rustlib/" in name else own).add(crate[1])
        elif not re.search(r"/cassist_engine[^/]*\.o$", name):
            if name.endswith("/Scrt1.o"):
                require(name == start or start.endswith("/") and name.startswith(start), "another start file was used")
                started = True
            else:
                require(name.startswith("/usr/lib/"), "a system file from another folder")
            require(name.rsplit("/", 1)[1] in SYSTEM, f"unexpected part of the program: {name.rsplit('/', 1)[1]}")
    require(started, "no start file in the linker map")
    require({"cassist_engine", "ring", "rustls"} <= own and {"core", "std"} <= std, "the linker map was not understood")
    require(std <= STD_CRATES, f"no notices reviewed for {sorted(std - STD_CRATES)}")
    return sorted(own), sorted(std)


def check_names(engine):
    """What the names in the program show. It is not stripped, so that `_start` must be there."""
    # Without the byte before it: linkers store it as the end of `data_start`.
    require(b"_start\0" in engine, "the program has no names")
    # Code that was copied elsewhere can still bring the name of its source file.
    require(b"zune" not in engine, "the program names zune")
    # A constant in Scrt1.o without the free permission. The linker leaves it out. LLD's map could not show it.
    require(b"_IO_stdin_used" not in engine, "the program has the constant _IO_stdin_used")


def newest_glibc(versions):
    """From `readelf --version-info`: the C library that the program needs."""
    needed = re.findall(r"Name: GLIBC_(\S+)", versions)
    require(bool(needed) and all(re.fullmatch(r"\d+(\.\d+)+", name) for name in needed), "unexpected C library version")
    newest = max(tuple(map(int, name.split("."))) for name in needed)
    require(newest <= GLIBC, f"needs C library {'.'.join(map(str, newest))}")
    return ".".join(map(str, newest))


def std_notices(sysroot, read):
    folder = sysroot / "share/doc/rust"
    page = (folder / "COPYRIGHT-library.html").read_bytes()
    require(hashlib.sha256(page).hexdigest() == STD_NOTICES, "other notices of Rust's standard library than reviewed")
    text = html.unescape(re.sub(r"<[^>]*>", "", page.decode()))
    parts = [("Rust's standard library", re.sub(r"\n\s*\n\s*\n+", "\n\n", text).strip().encode())]
    parts += [(f"Rust's standard library: {name}", (folder / f"licenses/{name}.txt").read_bytes()) for name in STD_LICENCES]
    parts += [(f"Rust's standard library: {name}", read(f"release/rights/upstream/rust-std-1.100.0/{name}"))
              for name in STD_TEXTS]
    return b"".join(f"\n--- {title} ---\n".encode() + data + b"\n" for title, data in parts)


def released(sbom):
    """The SBOM for users. Without the open points of the source check, which this does not settle."""
    components = []
    for component in sbom["components"]:
        component = {name: value for name, value in component.items() if name != "redistribution"}
        if "native" in component:
            component["native"] = {name: component["native"][name] for name in ("links", "candidate_source_sha256")}
        if component["id"].startswith(NOT_LINKED):
            component["in_program"] = False
        components.append(component)
    kept = {name: value for name, value in sbom.items() if name not in ("release_rights", "limits")}
    return {**kept, "components": components, "about":
            "The packages from which cassist-engine was built. Some only helped to build it. Where 'in_program' is "
            "false, the build made sure that the linker's map shows nothing of the package. The others have no such "
            "mark. The terms are in LICENSE and THIRD-PARTY-NOTICES.txt."}


def third_party(sbom, texts, std):
    keys = [component["id"] for component in sbom["components"]]
    require(set(STD_ALSO) <= set(keys) and all(any(key.startswith(name) for key in keys) for name in NOT_LINKED),
            "the engine's packages have changed: review the notices")
    parts = ["Notices for the software in cassist-engine\n\n"
             "cassist-engine and install are under the Apache License 2.0: see LICENSE.\n\n"
             "Below are the notices of every other package that the build uses, even if little or nothing of it is\n"
             "in the program, and those of Rust's standard library. Where a package offers a choice of licences,\n"
             "'selected' names the one used here.\n\n"
             "Left out are zune-core and zune-jpeg. The build uses them, but the linker's map for this program\n"
             "shows nothing of them in it.\n\n"
             "The program also holds small start-up files. Those of GCC (crtbeginS.o, crtendS.o) are under the GNU\n"
             "General Public License, version 3 or later, with the GCC Runtime Library Exception 3.1. Those of the\n"
             "GNU C Library are under the GNU Lesser General Public License, version 2.1 or later, with the\n"
             "permission to link them with other programs and to distribute those without restriction. Copyright (C)\n"
             "Free Software Foundation, Inc. Of these, crti.o and crtn.o are from version 2.36, and Scrt1.o is from\n"
             f"version {'2.41' if sbom['target'] == ARM64 else '2.36'}.\n\n"
             "The program uses the C library and libgcc of your system, which are not included.\n\n"
             "In this order:\n\n".encode(),
             textwrap.fill(", ".join(key for key in keys if not key.startswith(NOT_LINKED)), 100, break_on_hyphens=False).encode(),
             b"; Rust's standard library\n"]
    parts += [notice_text(component, texts[component["id"]]) for component in sbom["components"]
              if not component["id"].startswith(NOT_LINKED)]
    return b"".join(parts) + std


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--output", type=Path, required=True, help="new folder, for release.engine_archive")
    parser.add_argument("--start-package", type=Path, help="only for arm64: Debian's libc6-dev with the start file")
    args = parser.parse_args()
    if (args.target == ARM64) != (args.start_package is not None):
        parser.error("--start-package is needed for arm64, and only there")
    root = Path(__file__).resolve().parents[1]
    try:
        libc = subprocess.check_output(["dpkg-query", "-W", "-f=${Version}", "libc6-dev"], text=True)
        require(libc == LIBC_DEV, "another version of libc6-dev than the notices name")
        cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
        sbom, licence, texts = collect(root, args.commit, args.target, cargo_home)
        built = int(subprocess.check_output(["git", "--no-replace-objects", "show", "-s", "--format=%ct", args.commit],
                                            cwd=root, text=True))
        # The engine takes no time before this one as right.
        require(built <= time.time(), "the commit is from the future")
        sbom["build"] = build_command(args.target, "<folder>", "<file>", "<folder with Scrt1.o of glibc 2.41>", built)
        with tempfile.TemporaryDirectory() as scratch:
            target_dir, map_file, start_folder = (Path(scratch, name) for name in ("target", "map", "start"))
            if args.target == ARM64:
                start_file(args.start_package, start_folder)
            subprocess.run(build_command(args.target, target_dir, map_file, start_folder, built), cwd=root, check=True)
            own, std = linked(map_file.read_text(), *([f"{start_folder}/Scrt1.o"] if args.target == ARM64 else []))
            program = target_dir / args.target / "release/cassist-engine"
            glibc = newest_glibc(subprocess.run(["readelf", "--version-info", "--wide", program], check=True,
                                                capture_output=True, text=True, env={**os.environ, "LC_ALL": "C"}).stdout)
            engine = program.read_bytes()
        check_names(engine)
        require_clean(root, args.commit)
        sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], cwd=root, text=True).strip())

        def read(name):
            return committed_input(root, args.commit, name)

        notices = third_party(sbom, texts, std_notices(sysroot, read))
        args.output.mkdir()
        for name, data in {"cassist-engine": engine, "install": read(INSTALLER), "LICENSE": licence, "THIRD-PARTY-NOTICES.txt": notices,
                           "rust-sbom.json": canonical(released(sbom))}.items():
            write_new(args.output / name, data)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Engine build refused: {type(error).__name__ if isinstance(error, subprocess.SubprocessError) else error}\n")
    print(json.dumps({"needs_glibc": glibc, "crates_in_program": own, "crates_of_rust_in_program": std}, indent=1))


if __name__ == "__main__":
    main()
