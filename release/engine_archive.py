# SPDX-License-Identifier: Apache-2.0
"""Pack one built Linux engine for download, and read such an archive back. Publishes nothing."""

import argparse
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile

if __name__ == "__main__":  # Started with -I -S. Only `release` comes from the repository, by its exact file.
    _spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().with_name("__init__.py"),
                                                   submodule_search_locations=[str(Path(__file__).resolve().parent)])
    sys.modules["release"] = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(sys.modules["release"])

from release.ha_integration import Refused, require, write_new
from release.versions import Version

PLATFORMS = {"aarch64-unknown-linux-gnu": ("arm64", 183), "x86_64-unknown-linux-gnu": ("amd64", 62)}
PLAYGROUND = "cassist-playground.html"
# In this order.
MODES = {"cassist-engine": 0o755, "install": 0o755, "release.json": 0o644, "LICENSE": 0o644,
         "THIRD-PARTY-NOTICES.txt": 0o644, "rust-sbom.json": 0o644, PLAYGROUND: 0o644}
INPUTS = [name for name in MODES if name != "release.json"]
BUILD_INPUTS = [name for name in INPUTS if name != PLAYGROUND]
CAPABLE = {"schema": 2, "lanListener": True, "helperLimits": {"decoder": True, "output": True}}
COMMIT = re.compile(r"[0-9a-f]{64}")
MAX_FILE = 64 * 1024**2
BLOCK = 512


def network_control(engine):
    """What this engine says on this computer, which must have its processor. Anything unexpected counts as no."""
    try:
        done = subprocess.run([engine, "player", "capabilities"], capture_output=True, text=True, timeout=30)
        # As text, because Python takes 1 for True.
        same = json.dumps(json.loads(done.stdout), sort_keys=True) == json.dumps(CAPABLE, sort_keys=True)
        return done.returncode == 0 and same
    except (OSError, ValueError, subprocess.SubprocessError):
        return False


def folder_name(version, target):
    require(target in PLATFORMS, "unknown target")
    return f"cassist-engine-{version}-linux-{PLATFORMS[target][0]}"


def check_files(files, commit, target):
    require(files.keys() == set(INPUTS), "not exactly the expected files")
    require(all(0 < len(data) <= MAX_FILE for data in files.values()), "a file is empty or too large")
    engine = files["cassist-engine"]
    require(engine[:7] == b"\x7fELF\x02\x01\x01" and int.from_bytes(engine[18:20], "little") == PLATFORMS[target][1],
            "the engine is not a program for this target")
    sbom = json.loads(files["rust-sbom.json"])
    require((sbom.get("commit"), sbom.get("target")) == (commit, target), "the SBOM is of another build")


def release_json(files, version, commit, target, control):
    require(COMMIT.fullmatch(commit) is not None, "the full commit is needed")
    return (json.dumps({
        "schema": 1, "version": str(version), "commit": commit, "target": target,
        "sha256": hashlib.sha256(files["cassist-engine"]).hexdigest(), "network_control": control,
        "installer_sha256": hashlib.sha256(files["install"]).hexdigest()}, indent=2) + "\n").encode()


def pack(files, version, commit, target, control):
    """The same input gives the same bytes."""
    folder = folder_name(version, target)
    check_files(files, commit, target)
    files = {**files, "release.json": release_json(files, version, commit, target, control)}
    output = io.BytesIO()

    def header(name, kind, mode, size=0):
        member = tarfile.TarInfo(name)  # Owner, group and time are 0, and their names empty.
        member.type, member.mode, member.size = kind, mode, size
        output.write(member.tobuf(tarfile.USTAR_FORMAT, "ascii", "strict"))

    header(folder, tarfile.DIRTYPE, 0o755)
    for name, mode in MODES.items():
        header(f"{folder}/{name}", tarfile.REGTYPE, mode, len(files[name]))
        output.write(files[name] + bytes(-len(files[name]) % BLOCK))
    output.write(bytes(2 * BLOCK))
    return output.getvalue()


def unpack(data, version, commit, target):
    """Checks every byte without the code that wrote it, and returns the files."""
    folder, position, files = folder_name(version, target), 0, {}

    def take(size):
        nonlocal position
        part = data[position:position + size]
        require(len(part) == size, "the archive is cut off")
        position += size
        return part

    def header(name, kind, mode):
        block = take(BLOCK)
        size = block[124:136]
        require(re.fullmatch(rb"[0-7]{11}\0", size) is not None, "unexpected size field")
        checksum = sum(block[:148]) + 8 * 32 + sum(block[156:])
        expected = (name.encode().ljust(100, b"\0") + b"%07o\0" % mode + b"0000000\0" * 2 + size + b"0" * 11 + b"\0"
                    + b"%06o\0 " % checksum + kind + bytes(100) + b"ustar\x0000" + bytes(247))
        require(block == expected, f"unexpected entry instead of {name}")
        return int(size[:-1], 8)

    require(header(f"{folder}/", b"5", 0o755) == 0, "the folder has a size")
    for name, mode in MODES.items():
        size = header(f"{folder}/{name}", b"0", mode)
        require(size <= MAX_FILE, "a file is too large")
        files[name] = take(size)
        require(not any(take(-size % BLOCK)), "unexpected padding")
    require(data[position:] == bytes(2 * BLOCK), "unexpected end")
    about = files.pop("release.json")
    control = json.loads(about)["network_control"]
    require(type(control) is bool and about == release_json(files, version, commit, target, control),
            "release.json does not match")
    check_files(files, commit, target)
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("pack", "check"))
    parser.add_argument("--version", required=True, help="CalVer of the release")
    parser.add_argument("--commit", required=True)
    parser.add_argument("--target", required=True, choices=PLATFORMS)
    parser.add_argument("--input", type=Path, help=f"pack: folder with {', '.join(BUILD_INPUTS)}")
    parser.add_argument("--output", type=Path, required=True, help="existing folder for the archive, or that holds it")
    args = parser.parse_args()
    try:
        version = Version.parse(args.version)
        path = args.output / f"{folder_name(version, args.target)}.tar"
        renderer = Path(__file__).resolve().parents[1] / "api/v1/playground.py"
        playground = subprocess.check_output([sys.executable, "-I", "-S", "-B", renderer], timeout=30)
        if args.action == "pack":
            require(args.input is not None, "--input is needed")
            require({entry.name for entry in args.input.iterdir()} == set(BUILD_INPUTS)
                    and all((args.input / name).is_file() and not (args.input / name).is_symlink() for name in BUILD_INPUTS),
                    "not exactly the expected files")
            files = {name: (args.input / name).read_bytes() for name in BUILD_INPUTS}
            files[PLAYGROUND] = playground
            with tempfile.TemporaryDirectory() as scratch:
                engine = Path(scratch, "cassist-engine")
                engine.write_bytes(files["cassist-engine"])
                engine.chmod(0o755)
                control = network_control(engine)
            data = pack(files, version, args.commit, args.target, control)
            require(unpack(data, version, args.commit, args.target) == files, "the archive reads back differently")
            write_new(path, data)
        data = path.read_bytes()
        require(unpack(data, version, args.commit, args.target)[PLAYGROUND] == playground,
                "the playground does not match the checkout")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Engine archive refused: {error if isinstance(error, Refused) else type(error).__name__}\n")
    print(json.dumps({"asset": path.name, "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}))


if __name__ == "__main__":
    main()
