# SPDX-License-Identifier: Apache-2.0
"""Build the engine for this computer's processor, check it, and collect what its archive needs.

This is evidence for a licence review, not its result.
"""

import argparse
import hashlib
import html
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

from release.ha_integration import require, write_new
from release.rights.engine import TARGETS, canonical, collect, committed_input, notice_text, require_clean

GLIBC = (2, 36)  # Debian 12
# Code in zune-jpeg comes from stb, on terms that are not settled. The engine does not call it.
NOT_LINKED = ("zune-core@", "zune-jpeg@")
# Reviewed for Rust 1.100.0. Its own notices leave out four packages. The texts of `adler2` and
# `miniz_oxide` are among those of the engine's packages, in the same versions.
STD_NOTICES = "626556344c12679d7cab2c1aa2ce80de01937b62c2c88c62f0650a469be18799"
STD_CRATES = {"addr2line", "adler2", "alloc", "cfg_if", "compiler_builtins", "core", "gimli", "hashbrown", "libc",
              "memchr", "miniz_oxide", "object", "panic_abort", "panic_unwind", "rustc_demangle", "std", "std_detect",
              "unwind"}
STD_ALSO = ("adler2@2.0.1", "miniz_oxide@0.9.1")
STD_TEXTS = ("addr2line-0.27.1", "compiler-builtins", "libm", "object-0.39.1")
STD_LICENCES = ("Apache-2.0", "LLVM-exception", "MIT", "Unicode-3.0")
# Start-up code of the C library and of GCC, whose exceptions allow this.
SYSTEM = {"Scrt1.o", "crti.o", "crtn.o", "crtbeginS.o", "crtendS.o", "libc_nonshared.a", "libgcc.a"}
# Rust links with its own LLD on x86-64, and with GNU ld on arm64. Address, size, and file.
GNU_SECTION = re.compile(r"^ (?:\S+)?\s+0x([0-9a-f]+)\s+0x([0-9a-f]+) (/.+)$", re.M)
LLD_HEAD = re.compile(r" +VMA +LMA +Size Align Out +In +Symbol\n")
LLD_SECTION = re.compile(r"^ *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ {9}([/<].*):\(.*\)$", re.M)


def build_command(target, target_dir, map_file):
    return ["cargo", "rustc", "--locked", "--offline", "--release", "--package", "cassist-engine",
            "--bin", "cassist-engine", "--target", target, "--target-dir", str(target_dir),
            "--", "-C", f"link-arg=-Wl,-Map={map_file}"]


def linked(text):
    """The crates that the linker's map shows in the program: (from registry or engine, from Rust itself).

    A map has no trace of code that the compiler copied into another crate's function, and does
    not say where merged strings and constants come from.
    """
    if LLD_HEAD.match(text):
        sections = LLD_SECTION.findall(text)
    else:
        head, found, memory = text.partition("\nLinker script and memory map\n")
        require(bool(found) and "\nDiscarded input sections\n" in head, "not a complete linker map")
        sections = GNU_SECTION.findall(memory)
    # Nor a function made from its generic code in another crate. GNU ld also names what it left out.
    require(not [line for line in text.splitlines() if "zune" in line and not line.startswith("LOAD ")],
            "the program contains code of zune-jpeg or zune-core")
    own, std = set(), set()
    for address, size, path in sections:
        if int(address, 16) == 0 or int(size, 16) == 0 or path == "<internal>":
            continue
        name = re.sub(r"\(.*\)$", "", path)
        if crate := re.search(r"/lib(\w+)-[0-9a-f]{16}\.rlib$", name):
            (std if "/lib/rustlib/" in name else own).add(crate[1])
        elif not re.search(r"/cassist_engine[^/]*\.o$", name):
            require(name.rsplit("/", 1)[1] in SYSTEM, f"unexpected part of the program: {name.rsplit('/', 1)[1]}")
    require({"cassist_engine", "ring", "rustls"} <= own and {"core", "std"} <= std, "the linker map was not understood")
    require(std <= STD_CRATES, f"no notices reviewed for {sorted(std - STD_CRATES)}")
    return sorted(own), sorted(std)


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


def third_party(sbom, texts, std):
    keys = [component["id"] for component in sbom["components"]]
    require(set(STD_ALSO) <= set(keys) and all(any(key.startswith(name) for key in keys) for name in NOT_LINKED),
            "the engine's packages have changed: review the notices")
    parts = ["Notices for the software in cassist-engine\n\n"
             "cassist-engine itself is under the Apache License 2.0: see LICENSE.\n\n"
             "Below are the notices of every other package that the build uses, even if little or nothing of it is\n"
             "in the program, and those of Rust's standard library. Where a package offers a choice of licences,\n"
             "'selected' names the one used here.\n\n"
             "Left out are zune-core and zune-jpeg. The build uses them, but the linker's map for this program\n"
             "shows nothing of them in it.\n\n"
             "The program also holds small start-up files of the GNU C library and of GCC, under the exceptions\n"
             "that these make for such use. It uses the C library and libgcc of your system, which are not included.\n"
             .encode()]
    parts += [notice_text(component, texts[component["id"]]) for component in sbom["components"]
              if not component["id"].startswith(NOT_LINKED)]
    return b"".join(parts) + std


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--output", type=Path, required=True, help="new folder, for release.engine_archive")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    try:
        cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
        sbom, licence, texts = collect(root, args.commit, args.target, cargo_home)
        sbom["build"] = build_command(args.target, "<folder>", "<file>")
        with tempfile.TemporaryDirectory() as scratch:
            target_dir, map_file = Path(scratch, "target"), Path(scratch, "map")
            subprocess.run(build_command(args.target, target_dir, map_file), cwd=root, check=True)
            own, std = linked(map_file.read_text())
            engine = (target_dir / args.target / "release/cassist-engine").read_bytes()
        # Code that was copied elsewhere can still bring the name of its source file.
        require(b"zune" not in engine, "the program names zune")
        require_clean(root, args.commit)
        sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], cwd=root, text=True).strip())
        notices = third_party(sbom, texts, std_notices(sysroot, lambda name: committed_input(root, args.commit, name)))
        args.output.mkdir()
        for name, data in {"cassist-engine": engine, "LICENSE": licence, "THIRD-PARTY-NOTICES.txt": notices,
                           "rust-sbom.json": canonical(sbom)}.items():
            write_new(args.output / name, data)
        # Last, as it reads the file. Without its line below, nothing here counts.
        glibc = newest_glibc(subprocess.run(["readelf", "--version-info", "--wide", args.output / "cassist-engine"], check=True,
                                            capture_output=True, text=True, env={**os.environ, "LC_ALL": "C"}).stdout)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Engine build refused: {type(error).__name__ if isinstance(error, subprocess.SubprocessError) else error}\n")
    print(json.dumps({"needs_glibc": glibc, "crates_in_program": own, "crates_of_rust_in_program": std}, indent=1))


if __name__ == "__main__":
    main()
