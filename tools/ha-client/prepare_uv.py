"""Prepare the repository's reviewed standalone resolver in CI scratch only."""

import hashlib
from pathlib import Path
import subprocess
import sys
import tarfile


VERSION = "0.13.17"
TAG_COMMIT = "d5cdcc6f2ac75ce6eeb897bfa179389fd42a7dbe"
ROOT = "uv-x86_64-unknown-linux-gnu"
ARCHIVE_SHA = "aed32e5d7f83da8d91dc5cd266791282eb2c4d0393ae825d26786d1cf72ac55c"
MEMBERS = {
    f"{ROOT}/uv": (39760544, "0a0d172cc9167018d012b0e13f05046a25b7993c5aaf6bb95de3c8a3bcec60e3"),
    f"{ROOT}/uvx": (331368, "3ce67ddac25f86b5c05b4f94510b7d500c974214ae70557baa054e0cad4e7d80"),
}


def require(condition):
    if not condition:
        raise SystemExit("unexpected reviewed uv artifact or pin")


def fetch(url, path, size, digest, redirect=False):
    # The GitHub release asset redirects to its HTTPS download CDN. Digests
    # were independently matched to the identical existing repository pin.
    command = ["/usr/bin/curl", "-q", "--fail", "--silent", "--show-error", "--proto", "=https",
               "--proto-redir", "=https", "--max-filesize", str(size), "--max-time", "40",
               # A short outage of the server is not our fault. The digest is checked afterwards.
               "--retry", "5", "--retry-all-errors", "--retry-max-time", "90"]
    if redirect:
        command.extend(("--location", "--max-redirs", "3"))
    subprocess.run([*command, "--output", str(path), url], check=True)
    require(path.stat().st_size == size and hashlib.sha256(path.read_bytes()).hexdigest() == digest)


def main():
    require(len(sys.argv) == 3)
    pins = Path(sys.argv[1]).read_text(encoding="ascii").splitlines()
    require([line for line in pins if line.startswith("UV_VERSION=")] == [f"UV_VERSION={VERSION}"])
    require([line for line in pins if line.startswith("UV_SHA256_X64=")] == [f"UV_SHA256_X64={ARCHIVE_SHA}"])
    scratch = Path(sys.argv[2]).resolve(strict=True)
    require(scratch.is_dir() and scratch.name.startswith("cassist-ha-client."))
    custody = scratch / "uv-custody"
    custody.mkdir(mode=0o700)
    archive = custody / "uv.tar.gz"
    fetch(f"https://github.com/astral-sh/uv/releases/download/{VERSION}/{ROOT}.tar.gz",
          archive, 17621584, ARCHIVE_SHA, redirect=True)
    # The archive contains only executables; keep upstream primary licenses
    # alongside the private copy for the duration of this disposable job.
    for name, size, digest in (
        ("LICENSE-MIT", 1108, "1cc45f0d9906624c92d834f7890c75f1f6fc6e5216743a8a26cb089dd0ca72b3"),
        ("LICENSE-APACHE", 11357, "c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4"),
    ):
        fetch(f"https://raw.githubusercontent.com/astral-sh/uv/{TAG_COMMIT}/{name}", custody / name, size, digest)
    seen = set()
    executable = scratch / "uv"
    with tarfile.open(archive, mode="r:gz") as stream:
        for member in stream:
            require(member.name not in seen)
            seen.add(member.name)
            if member.name == ROOT:
                require(member.isdir())
                continue
            require(member.name in MEMBERS and member.isfile() and member.mode == 0o755)
            size, digest = MEMBERS[member.name]
            require(member.size == size)
            with stream.extractfile(member) as content:
                data = content.read()
            require(hashlib.sha256(data).hexdigest() == digest)
            if member.name == f"{ROOT}/uv":
                binary = data
    require(seen == {ROOT, *MEMBERS})
    with executable.open("xb") as output:
        output.write(binary)
    executable.chmod(0o700)


if __name__ == "__main__":
    main()
