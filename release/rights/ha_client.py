# SPDX-License-Identifier: Apache-2.0
"""Prepare the exact private client-only wheel closure for native CI."""

from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import platform
import subprocess
import sys
import sysconfig
import time


# The four direct universal wheels and pycparser are the independently
# reviewed byte-identical artifacts. Native wheels were reviewed for GNU x64
# CPython 3.13.5, including their RECORD, ELF and bundled license notices.
# No wheel is selected dynamically and the HA/plugin environment is separate.
WHEELS = (
    ("asn1crypto-1.5.1-py2.py3-none-any.whl", "c9/7f/09065fd9e27da0eda08b4d6897f1c13535066174cc023af248fc2a8d5e5a", 105045, "db4e40728b728508912cbb3d44f19ce188f218e9eba635821bb4b68564f8fd67"),
    ("cryptography-50.0.2-cp311-abi3-manylinux2014_x86_64.manylinux_2_17_x86_64.whl", "21/69/64cef1f702bf6657e0cc186ed1a2891d50d29fb41586b254e1c07adea261", 4719841, "630ebfea3bf689d075f82316324ff7433dc447fe6bc1bfc76524b74b4a9567d2"),
    ("h11-0.16.0-py3-none-any.whl", "04/4b/29cac41a4d98d144bf5f6d33995617b185d14b22401f75ca86f384e87ff1", 37515, "63cf8bbe7522de3bf65932fda1d9c2772064ffb3dae62d55932da54b31cb6c86"),
    ("idna-3.22-py3-none-any.whl", "30/a7/caf58945e4b58d65a2e1600a58874c054186ed409c4ea39de423a0862dcb", 70668, "31a31af1332d71003834bba75d6ace36b5c68932a27e803d745d3fb0e78988e4"),
    ("wsproto-1.3.2-py3-none-any.whl", "a4/f5/10b68b7b1544245097b2a1b8238f66f2fc6dcaeb24ba5d917f52bd2eed4f", 24405, "61eea322cdf56e8cc904bd3ad7573359a242ba65688716b0710a5eb12beab584"),
    ("cffi-2.0.0-cp313-cp313-manylinux2014_x86_64.manylinux_2_17_x86_64.whl", "98/df/0a1755e750013a2081e863e7cd37e0cdd02664372c754e5560099eb7aa44", 219499, "c8d3b5532fc71b7a77c09192b4a5a200ea992702734a2e9279a37f2478236f26"),
    ("pycparser-3.12-py3-none-any.whl", "b6/ae/315bbeee126a769cbde43cf4908acb4b40408d8bf8bbf334dd7368d8dadf", 62600, "a076f3f489b39b43ed13563a1dafe42447445bec2e294154ec5c57fcdda4c85e"),
)
PREP_TIMEOUT = 90
CURL_FILESIZE_EXCEEDED = 63
TOTAL_TIMEOUT = "total time limit reached"


class ClientPreparationRefused(ValueError):
    """Only fixed labels and integers: this text enters the public job log."""


@contextmanager
def command_label(label, timeout="timed out"):
    # The original errors carry argv, private paths and tool output; drop them.
    try:
        yield
    except subprocess.TimeoutExpired:
        raise ClientPreparationRefused(f"{label}: {timeout}") from None
    except subprocess.CalledProcessError as exc:
        if exc.returncode == CURL_FILESIZE_EXCEEDED and label.startswith("download "):
            raise ClientPreparationRefused(f"{label}: size mismatch") from None
        kind = "signal" if exc.returncode < 0 else "exit status"
        raise ClientPreparationRefused(f"{label}: {kind} {abs(exc.returncode)}") from None
    except OSError:
        raise ClientPreparationRefused(f"{label}: could not start") from None


def package_name(filename):
    return filename.split("-", 1)[0]


def check_wheel(label, path, size, sha):
    try:
        if path.stat().st_size != size:
            raise ClientPreparationRefused(f"{label}: size mismatch")
        if hashlib.sha256(path.read_bytes()).hexdigest() != sha:
            raise ClientPreparationRefused(f"{label}: checksum mismatch")
    except OSError:
        raise ClientPreparationRefused(f"{label}: file unreadable") from None


def prepare(private):
    if not (sys.version_info[:3] == (3, 13, 5) and sys.implementation.name == "cpython"
            and sys.platform == "linux" and platform.machine() == "x86_64"
            and not sysconfig.get_config_var("Py_GIL_DISABLED")):
        raise ClientPreparationRefused("unsupported interpreter")
    start = time.monotonic()
    deadline = start + PREP_TIMEOUT
    home, tmp, wheelhouse = (private / name for name in ("home", "tmp", "wheels"))
    for path in (home, tmp, wheelhouse):
        path.mkdir(mode=0o700)
    env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "TMPDIR": str(tmp), "LANG": "C",
           "PIP_CONFIG_FILE": os.devnull}

    def run(label, command, limit):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ClientPreparationRefused(f"{label}: {TOTAL_TIMEOUT}")
        with command_label(label, TOTAL_TIMEOUT if remaining < limit else "timed out"):
            subprocess.run(command, cwd=private, env=env, timeout=min(limit, remaining), check=True,
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    lock_lines = []
    for filename, location, size, sha in WHEELS:
        path = wheelhouse / filename
        label = f"download {package_name(filename)}"
        run(label, ["/usr/bin/curl", "-q", "--fail", "--silent", "--show-error", "--proto", "=https",
                    "--max-time", "20", "--max-filesize", str(size), "--output", str(path),
                    f"https://files.pythonhosted.org/packages/{location}/{filename}"], 21)
        check_wheel(label, path, size, sha)
        # Explicit file URLs include an exact name/version in the reviewed wheel
        # filename; all requirement inputs are generated by this fixed table.
        lock_lines.append(f"{path.as_uri()} --hash=sha256:{sha}\n")
    lock = private / "requirements.txt"
    lock.write_text("".join(lock_lines), encoding="ascii")
    venv = private / "venv"
    run("create environment", [sys.executable, "-I", "-B", "-m", "venv", str(venv)], 20)
    python = venv / "bin/python"
    pip = [str(python), "-I", "-B", "-m", "pip", "--isolated", "--disable-pip-version-check",
           "--no-cache-dir", "--no-input"]
    # No --no-deps: pip independently validates the seven exact wheel roots
    # as a complete closure, and a missing dependency cannot use an index.
    run("install wheels", [*pip, "install", "--no-index", "--only-binary=:all:", "--require-hashes", "-r", str(lock)], 30)
    run("check wheels", [*pip, "check"], 10)
    return python, int((time.monotonic() - start) * 1000)
