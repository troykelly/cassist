# SPDX-License-Identifier: Apache-2.0
"""Pack one built Linux engine as a Debian package, and read it back. Publishes nothing and installs nothing."""

import argparse
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

if __name__ == "__main__":  # Started with -I -S. Only `release` comes from the repository, by its exact file.
    _spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().with_name("__init__.py"),
                                                   submodule_search_locations=[str(Path(__file__).resolve().parent)])
    sys.modules["release"] = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(sys.modules["release"])

from release.engine_archive import PLATFORMS
from release.ha_integration import Refused, require, write_new
from release.versions import Version

SOURCE = Path(__file__).resolve().parents[1] / "packaging/debian"
SCRIPTS = ("postinst", "prerm", "postrm")
# Where the files of the build go.
BUILT = {"cassist-engine": ("usr/lib/cassist/cassist-engine", 0o755),
         "LICENSE": ("usr/share/doc/cassist/copyright", 0o644),
         "THIRD-PARTY-NOTICES.txt": ("usr/share/doc/cassist/THIRD-PARTY-NOTICES.txt", 0o644),
         "rust-sbom.json": ("usr/share/doc/cassist/rust-sbom.json", 0o644)}
PROGRAMS = {"usr/bin/cassist", "usr/lib/cassist/check-state", "usr/lib/cassist/start"}  # Below packaging/debian/root.
MAX_FILE = 64 * 1024**2


def debian_version(version):
    """With "~", a preview sorts before its stable version. With "-" it would sort after it."""
    return str(version).replace("-preview.", "~preview.")


def contents(built, target):
    """{path in the package: (bytes, mode)}"""
    require(built.keys() == set(BUILT), "not exactly the expected files")
    require(all(0 < len(data) <= MAX_FILE for data in built.values()), "a file is empty or too large")
    engine = built["cassist-engine"]
    require(engine[:7] == b"\x7fELF\x02\x01\x01" and int.from_bytes(engine[18:20], "little") == PLATFORMS[target][1],
            "the engine is not a program for this target")
    files = {BUILT[name][0]: (data, BUILT[name][1]) for name, data in built.items()}
    root = SOURCE / "root"
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), "a link among the files of the package")
        if path.is_file():
            name = str(path.relative_to(root))
            require(name not in files, "two files with one name")
            files[name] = (path.read_bytes(), 0o755 if name in PROGRAMS else 0o644)
    require(PROGRAMS <= files.keys(), "a program is missing")
    return files


def control(version, target, files):
    size = sum(-(-len(data) // 1024) for data, _ in files.values())
    return (SOURCE / "control").read_text().format(
        version=debian_version(version), architecture=PLATFORMS[target][0], size=size).encode()


def pack(built, version, target, when):
    """The same input gives the same bytes with the same version of dpkg. `when` is the time of the commit."""
    files = contents(built, target)
    about = {name: ((SOURCE / name).read_bytes(), 0o755) for name in SCRIPTS}
    about["control"] = (control(version, target, files), 0o644)
    with tempfile.TemporaryDirectory() as scratch:
        root, output = Path(scratch, "root"), Path(scratch, "out.deb")
        for name, (data, mode) in [*files.items(), *((f"DEBIAN/{name}", file) for name, file in about.items())]:
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            path.chmod(mode)
        for folder in [root, *(path for path in root.rglob("*") if path.is_dir())]:
            folder.chmod(0o755)  # Whatever umask this runs with.
        subprocess.run(["dpkg-deb", "--root-owner-group", "--uniform-compression", "-Zxz", "--build", root, output],
                       check=True, capture_output=True, env={**os.environ, "SOURCE_DATE_EPOCH": str(when)})
        data = output.read_bytes()
    check(data, files, about)
    return data


def check(data, files, about):
    """Reads the package back: exactly these files, of root, and no others."""
    for part, wanted in (("--fsys-tarfile", files), ("--ctrl-tarfile", about)):
        with tempfile.NamedTemporaryFile() as package:
            package.write(data)
            package.flush()
            unpacked = subprocess.run(["dpkg-deb", part, package.name], check=True, capture_output=True).stdout
        found = {}
        with tarfile.open(fileobj=io.BytesIO(unpacked)) as archive:
            for member in archive:
                require((member.uid, member.gid) == (0, 0), "a file does not belong to root")
                if member.isdir():
                    require(member.mode == 0o755, "a folder with other rights")
                    continue
                require(member.isreg(), "neither a file nor a folder")
                found[member.name.removeprefix("./")] = (archive.extractfile(member).read(), member.mode)
        require(found == wanted, "the package reads back differently")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="CalVer of the release")
    parser.add_argument("--target", required=True, choices=PLATFORMS)
    parser.add_argument("--when", required=True, type=int, help="time of the commit, in seconds since 1970")
    parser.add_argument("--input", type=Path, required=True, help=f"folder with {', '.join(BUILT)}")
    parser.add_argument("--output", type=Path, required=True, help="existing folder for the package")
    args = parser.parse_args()
    try:
        # Its port is open on all addresses. So no package without the code that asks who is at home.
        require((SOURCE.parents[1] / "engine/src/lan_service/home.rs").is_file(), "this engine lets in strangers")
        version = Version.parse(args.version)
        data = pack({name: (args.input / name).read_bytes() for name in BUILT}, version, args.target, args.when)
        path = args.output / f"cassist-{version}-{PLATFORMS[args.target][0]}.deb"
        write_new(path, data)
    except (OSError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Debian package refused: {error if isinstance(error, Refused) else type(error).__name__}\n")
    print(json.dumps({"asset": path.name, "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}))


if __name__ == "__main__":
    main()
