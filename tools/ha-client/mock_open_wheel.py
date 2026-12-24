"""Build the one source-only HA test dependency in disposable CI scratch.

No generic source build path: every input and package member is pinned, and
only the resulting validated wheel is admitted by ha-client-check.
"""

import base64
import csv
from email.parser import BytesParser
import hashlib
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import time
from urllib.request import HTTPRedirectHandler, build_opener
from zipfile import ZipFile


PAUSES = (2, 5, 10, 20, 30)  # seconds; so a short outage of the server fails no run
SDIST = "mock-open-1.4.0"
MODULES = {
    "mock_open/__init__.py": "8a024030d9e5c9f83ce32fb17ca5b34baaf12b46a7c1648cbeccba82e36c8fb9",
    "mock_open/mocks.py": "49cb07ba77ff106b3adc3e09647ac9002ef8e753b1a05fc5d017e7d83ff1df93",
    "mock_open/test/__init__.py": "f80ed88012c317f23d31e86d9da7c2989eae4a1a63b6918d02799c28d034e2f8",
    "mock_open/test/test_mocks.py": "5f361c8240e09beedb272a12fe14cab9218e59f928701289a14206ec59d4f1cd",
    "mock_open/test/cpython/__init__.py": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    "mock_open/test/cpython/testmock.py": "4857c9e31f93384c8d57ef73fa178bbcea439d86087e310f9e5ba866cae7a6ed",
    "mock_open/test/cpython/testwith.py": "03faf05627209c1c1cec9f13da54e08b5bee5b551bfcba0fe6c4d56a6e435329",
}
MIT = "85c849cdacf44460fc53b8f65f93b4d613a3d1ff99b738fb2f67be62f4c80480"
MEMBERS = {
    "LICENSE": MIT,
    "PKG-INFO": "4fe6ac48a8b8fe8cef604d2e0e979ea72cdb25b996fc25fc6ee634200479456f",
    "MANIFEST.in": "f59bb861a62e6994053d801b51a26f1fa6341d881e5d78930bcdaf7b8191acd0",
    "README.md": "d6670f6a046d3cb9435b3754aac6c284fd86409e271793cbd7ccee259eb19a42",
    "setup.py": "e1b1ca274c5cf51d0b594e5979a560ec25ce188816c9e224ccbe395922920bdb",
    ".version": "78b591400c56b7b67b8cb3b2b8a8e65e9093897f02ce0878e6b5405c68620fa7",
    "setup.cfg": "1c473cbaee8da5fc46e7f0158794af5cea4414c34a3cf3f180c2001f5e38bd3e",
    "src/mock_open.egg-info/PKG-INFO": "4fe6ac48a8b8fe8cef604d2e0e979ea72cdb25b996fc25fc6ee634200479456f",
    "src/mock_open.egg-info/SOURCES.txt": "9601478275ab610f1f93b104536ee9f2b50ffaa2fb6c0400abfdc32664cd284d",
    "src/mock_open.egg-info/top_level.txt": "0ac516923dee4fba818d993407d887578e2869a6d8426e6a8054a3f679895f64",
    "src/mock_open.egg-info/dependency_links.txt": "01ba4719c80b6fe911b091a7c05124b64eeece964e09c058ef8f9805daca546b",
    **{f"src/{name}": digest for name, digest in MODULES.items()},
}


def require(condition):
    if not condition:
        raise SystemExit("mock-open wheel provenance or build isolation check failed")


def digest(data):
    return hashlib.sha256(data).hexdigest()


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def fetch(url, size, expected):
    # Each caller supplies one independently reviewed HTTPS origin and exact
    # byte count and digest. No redirects, credentials or arbitrary URL input.
    for pause in (*PAUSES, None):
        try:
            with build_opener(NoRedirect()).open(url, timeout=20) as response:
                data = response.read(size + 1)
            if len(data) < size:  # the server hung up half way; Python does not say so
                raise ConnectionError
            break
        except OSError as error:  # also a refusal by HTTP and a timeout
            # What the server says for good does not get better by asking again.
            if pause is None or getattr(error, "code", 503) not in (408, 425, 429, 500, 502, 503, 504):
                raise
            print(f"Download failed ({type(error).__name__}), next try in {pause} s: {url}", file=sys.stderr, flush=True)
            time.sleep(pause)
    require(len(data) == size and digest(data) == expected)
    return data


def verify_source(data):
    found = {}
    dirs = {SDIST}
    for name in MEMBERS:
        dirs.update(f"{SDIST}/{parent}" for parent in Path(name).parents if parent != Path("."))
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as stream:
        for member in stream:
            if member.isdir():
                require(member.name in dirs)
                continue
            require(member.isfile() and member.name.startswith(f"{SDIST}/"))
            name = member.name.removeprefix(f"{SDIST}/")
            require(name in MEMBERS and name not in found and 0 <= member.size <= 58200)
            with stream.extractfile(member) as content:
                found[name] = content.read()
            require(digest(found[name]) == MEMBERS[name])
    require(set(found) == set(MEMBERS) and sum(map(len, found.values())) == 58200)
    return found["LICENSE"]


def verify_wheel(path):
    prefix = "mock_open-1.4.0.dist-info/"
    generated = {prefix + name for name in ("METADATA", "WHEEL", "top_level.txt", "RECORD")}
    license_paths = {prefix + "LICENSE", prefix + "licenses/LICENSE"}
    require(path.stat().st_size <= 128 * 1024)
    with ZipFile(path) as wheel:
        records = wheel.infolist()
        names = {entry.filename for entry in records}
        require(len(records) == len(names) and len(names) == len(MODULES) + len(generated) + 1)
        require(sum(entry.file_size for entry in records) <= 128 * 1024)
        license_file = names & license_paths
        require(len(license_file) == 1 and names == set(MODULES) | generated | license_file)
        require(all(not entry.is_dir() and not entry.flag_bits & 1
                    and stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG)
                    for entry in records))
        for name, expected in MODULES.items():
            require(digest(wheel.read(name)) == expected)
        require(digest(wheel.read(next(iter(license_file)))) == MIT)
        metadata = BytesParser().parsebytes(wheel.read(prefix + "METADATA"))
        require(metadata.get_all("Name") in (["mock-open"], ["mock_open"])
                and metadata.get_all("Version") == ["1.4.0"])
        require(not metadata.get_all("Requires-Dist") and not metadata.get_all("Provides-Extra"))
        require(metadata.get_all("License") == ["MIT"] and not metadata.defects)
        require(metadata.get_all("License-File") in (None, ["LICENSE"]))
        require(metadata.get_all("Metadata-Version") in (["2.1"], ["2.2"], ["2.3"], ["2.4"]))
        tags = BytesParser().parsebytes(wheel.read(prefix + "WHEEL"))
        require(not tags.defects and len(tags.get_all("Generator", [])) == 1)
        require(set(tags.keys()) == {"Wheel-Version", "Generator", "Root-Is-Purelib", "Tag"})
        require(tags.get_all("Wheel-Version") == ["1.0"] and tags.get_all("Tag") == ["py3-none-any"]
                and tags.get_all("Root-Is-Purelib") == ["true"])
        require(wheel.read(prefix + "top_level.txt") == b"mock_open\n")
        record_name = prefix + "RECORD"
        seen = set()
        for name, encoded, size in csv.reader(io.StringIO(wheel.read(record_name).decode("utf-8"))):
            require(name in names and name not in seen)
            seen.add(name)
            if name == record_name:
                require(not encoded and not size)
            else:
                content = wheel.read(name)
                sha = base64.urlsafe_b64encode(hashlib.sha256(content).digest()).rstrip(b"=").decode("ascii")
                require(encoded == "sha256=" + sha and size == str(len(content)))
        require(seen == names)


def main():
    require(len(sys.argv) == 2 and os.getuid() != 0 and os.getgid() != 0)
    scratch = Path(sys.argv[1]).resolve(strict=True)
    require(scratch.is_dir() and scratch.name.startswith("cassist-ha-client."))
    work = scratch / "mock-builder"
    work.mkdir(mode=0o700)
    notices = work / "notices"
    notices.mkdir(mode=0o700)
    source = fetch(
        "https://files.pythonhosted.org/packages/9a/02/cef85a80ff6d3092a458448c46816656d1c532afd45aeeeb8f50a84aed35/mock-open-1.4.0.tar.gz",
        12127, "c3ecb6b8c32a5899a4f5bf4495083b598b520c698bba00e1ce2ace6e9c239100",
    )
    (notices / "LICENSE-MIT").write_bytes(verify_source(source))
    (notices / "LICENSE-PSF").write_bytes(fetch(
        "https://raw.githubusercontent.com/python/cpython/v3.8.2/LICENSE",
        12775, "de4d1f2d2ad5ad0cfd1657a106476b31cb5db5ef9d1ff842b237c0c81f0c8a23",
    ))
    archive = work / (SDIST + ".tar.gz")
    archive.write_bytes(source)
    builder = work / "setuptools-82.0.1-py3-none-any.whl"
    builder.write_bytes(fetch(
        "https://files.pythonhosted.org/packages/9d/76/f789f7a86709c6b087c5a2f52f911838cad707cc613162401badc665acfe/setuptools-82.0.1-py3-none-any.whl",
        1006223, "a59e362652f08dcd477c78bb6e7bd9d80a7995bc73ce773050228a348ce2e5bb",
    ))
    # Stock OS isolation only. Administrative privilege creates an empty
    # network namespace; the actual builder and its subprocesses run as the
    # original runner UID/GID with no groups, capabilities or new privileges.
    # If unavailable, this profile fails rather than building with network.
    offline = [
        "/usr/bin/sudo", "-n", "/usr/bin/unshare", "--net", "--",
        "/usr/bin/setpriv", f"--reuid={os.getuid()}", f"--regid={os.getgid()}",
        "--clear-groups", "--inh-caps=-all", "--ambient-caps=-all", "--bounding-set=-all",
        "--no-new-privs", "/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "LANG=C.UTF-8",
        f"HOME={scratch}/home", f"TMPDIR={scratch}/tmp", "PIP_CONFIG_FILE=/dev/null",
    ]
    venv = work / "venv"
    subprocess.run([*offline, sys.executable, "-I", "-B", "-m", "venv", str(venv)], cwd=work, check=True)
    pip = [*offline, str(venv / "bin/python"), "-I", "-B", "-m", "pip", "--isolated",
           "--disable-pip-version-check", "--no-input", "--no-cache-dir"]
    subprocess.run([*pip, "install", "--no-index", "--no-deps", str(builder)], cwd=work, check=True)
    subprocess.run([*pip, "wheel", "--no-index", "--no-deps", "--no-build-isolation",
                    "--wheel-dir", str(work), str(archive)], cwd=work, check=True)
    target = work / "mock_open-1.4.0-py3-none-any.whl"
    require(set(work.glob("*.whl")) == {target, builder})
    verify_wheel(target)
    target.rename(scratch / target.name)
    print("Verified one isolated mock-open test wheel and private MIT/PSF notices")


if __name__ == "__main__":
    main()
