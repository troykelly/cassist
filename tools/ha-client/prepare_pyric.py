"""Stage the single reviewed official HA wheel; never import or extract it."""

import hashlib
from pathlib import Path
import subprocess
import sys
from zipfile import ZipFile


FILENAME = "PyRIC-0.1.6.3-py2.py3-none-any.whl"
DIST_INFO = "PyRIC-0.1.6.3.dist-info"
SHA256 = "0ab6ee3288a1c6d05ca2bf44c221ef0893d874c470a50464b7b82eb61f4eab2e"
METADATA_SHA256 = "f2b35d70ae5591228f9e829280bd7acc2beefe6279e2779d843e9429d45a1d78"
LICENSE_SHA256 = "da50fc922ed6c16a1506f55adf248aa72ca5095af5498f153dfaa065578c44a4"
SIZE = 407894


def digest(content):
    return hashlib.sha256(content).hexdigest()


def verify(path):
    if path.stat().st_size != SIZE or digest(path.read_bytes()) != SHA256:
        raise SystemExit("unexpected PyRIC wheel bytes")
    with ZipFile(path) as wheel:
        if digest(wheel.read(f"{DIST_INFO}/METADATA")) != METADATA_SHA256:
            raise SystemExit("unexpected PyRIC wheel metadata")
        notice = wheel.read(f"{DIST_INFO}/LICENSE")
        if len(notice) != 2447 or digest(notice) != LICENSE_SHA256:
            raise SystemExit("missing reviewed PyRIC notices")


def main():
    scratch = Path(sys.argv[1]).resolve(strict=True)
    if not scratch.is_dir() or not scratch.name.startswith("cassist-ha-client."):
        raise SystemExit("expected private HA scratch")
    wheel = scratch / FILENAME
    # No redirects, index, generic artifact selection, build, or install.
    if wheel.exists():
        raise SystemExit("expected fresh HA scratch")
    # Tried again after a short outage. With --output, curl then begins the file anew.
    subprocess.run([
        "/usr/bin/curl", "-q", "--fail", "--silent", "--show-error", "--proto", "=https",
        "--max-time", "30", "--max-filesize", str(SIZE),
        "--retry", "5", "--retry-all-errors", "--retry-max-time", "90", "--output", str(wheel),
        f"https://wheels.home-assistant.io/musllinux-index/{FILENAME}",
    ], check=True)
    verify(wheel)
    print(wheel.as_uri())


if __name__ == "__main__":
    main()
