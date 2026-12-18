# SPDX-License-Identifier: Apache-2.0
"""Run the existing CI release link once and inspect its private output."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import tempfile

from release.rights.engine import RING, SOURCE, TARGETS

CORE = "ring_core_0_17_14_"
MAX_BINARY = 64 * 1024 * 1024
MAX_ARCHIVE = 64 * 1024 * 1024
MAX_RECEIPT = 16 * 1024 * 1024
MAX_MEMBERS = 512
MEMBER = re.compile(rb"[A-Za-z0-9_][A-Za-z0-9_.+-]*\.o")


class Refused(ValueError):
    pass


def require(ok):
    if not ok:
        raise Refused()


def safe_path(path, base, parts):
    path = Path(path)
    require(path == base.joinpath(*parts) and path.resolve(strict=True) == path)
    return path


def read_bytes(path, maximum):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= maximum)
    with path.open("rb") as stream:
        data = stream.read(maximum + 1)
    require(len(data) == info.st_size)
    return data


def outputs(receipt, root, base, target):
    require(0 < len(receipt) <= MAX_RECEIPT)
    engine_id = f"{(root / 'engine').as_uri().replace('file:', 'path+file:', 1)}#cassist-engine@0.0.0"
    target_dir = base / target / "release"
    bins, rings, finished = [], [], []
    for line in receipt.splitlines():
        event = json.loads(line)
        reason = event.get("reason")
        if reason == "build-finished":
            finished.append(event.get("success"))
        if (reason == "compiler-artifact" and event.get("package_id") == engine_id and
                (event.get("executable") is not None or event.get("target", {}).get("kind") == ["bin"])):
            bins.append(event)
        if reason == "build-script-executed" and event.get("package_id") == f"{SOURCE}#{RING}":
            rings.append(event)
    require(finished == [True] and len(bins) == len(rings) == 1)
    binary, ring = bins[0], rings[0]
    spec = binary["target"]
    require(spec["name"] == "cassist-engine" and spec["kind"] == spec["crate_types"] == ["bin"] and
            spec["src_path"] == str(root / "engine/src/main.rs") and binary["fresh"] is False and
            binary["profile"]["test"] is False and binary["profile"]["opt_level"] == "3")
    executable = safe_path(binary["executable"], target_dir, ("cassist-engine",))
    require(binary["filenames"] == [str(executable)])
    out = Path(ring["out_dir"])
    require(re.fullmatch(r"[0-9a-f]+", out.parent.name) is not None)
    safe_path(out, target_dir, ("build", "ring", out.parent.name, "out"))
    require(ring["linked_paths"] == [f"native={out}"] and
            ring["linked_libs"] == [f"static={CORE}", f"static={CORE}_test"])
    return executable, safe_path(out / f"lib{CORE}.a", out, (f"lib{CORE}.a",))


def gnu_build_id(data, notes):
    found = {}
    for offset, size in notes:
        end = offset + size
        require(size <= 65536)
        while offset < end:
            require(offset + 12 <= end)
            name_size, desc_size, kind = struct.unpack_from("<III", data, offset)
            name = offset + 12
            desc = name + ((name_size + 3) & ~3)
            following = desc + ((desc_size + 3) & ~3)
            require(following <= end)
            if kind == 3 and data[name:name + name_size] == b"GNU\0":
                require(0 < desc_size <= 128)
                found[offset] = data[desc:desc + desc_size]
            offset = following
    require(len(found) <= 1)
    return hashlib.sha256(next(iter(found.values()))).hexdigest() if found else None


def native(data, target, *, object_file=False):
    """Check actual native header; count declared dynamic-library entries only."""
    arm = target.startswith("aarch64-")
    if target.endswith("linux-gnu"):
        require(len(data) >= 64 and data[:7] == b"\x7fELF\x02\x01\x01")
        kind, machine, version = struct.unpack_from("<HHI", data, 16)
        require(version == 1 and machine == (183 if arm else 62))
        if object_file:
            require(kind == 1)
            return None
        require(kind in (2, 3))
        start = struct.unpack_from("<Q", data, 32)[0]
        width, count = struct.unpack_from("<HH", data, 54)
        require(start >= 64 and width == 56 and 0 < count <= 128 and start + width * count <= len(data))
        interp = 0
        dynamic, notes = [], []
        for i in range(count):
            cmd, _, offset, _, _, size, _, _ = struct.unpack_from("<II6Q", data, start + i * width)
            require(offset + size <= len(data))
            if cmd == 3:
                require(size > 1 and data[offset + size - 1] == 0)
                interp += 1
            elif cmd == 2:
                dynamic.append((offset, size))
            elif cmd == 4:
                notes.append((offset, size))
        require(interp == 1 and len(dynamic) == 1)
        offset, size = dynamic[0]
        require(size > 0 and size % 16 == 0 and size <= 65536)
        needed = 0
        for tag, _ in struct.iter_unpack("<qQ", data[offset:offset + size]):
            if tag == 0:
                require(needed > 0)
                return needed, gnu_build_id(data, notes)
            needed += tag == 1
        raise Refused()
    require(len(data) >= 32 and data[:4] == b"\xcf\xfa\xed\xfe")
    cpu, _, kind, count, size = struct.unpack_from("<5I", data, 4)
    require(cpu == (0x0100000C if arm else 0x01000007))
    if object_file:
        require(kind == 1)
        return None
    require(kind == 2 and 0 < count <= 512 and 32 + size <= len(data))
    offset, end, needed, platforms, uuid = 32, 32 + size, 0, [], None
    for _ in range(count):
        require(offset + 8 <= end)
        cmd, width = struct.unpack_from("<II", data, offset)
        require(width >= 8 and width % 8 == 0 and offset + width <= end)
        if cmd in (0xC, 0x80000018, 0x8000001F, 0x20, 0x80000023):
            require(width >= 24)
            name = struct.unpack_from("<I", data, offset + 8)[0]
            require(24 <= name < width and data[offset + name] != 0 and
                    data.find(b"\0", offset + name, offset + width) != -1)
            needed += 1
        elif cmd == 0x32:  # LC_BUILD_VERSION
            require(width >= 24)
            platform, _, _, tools = struct.unpack_from("<4I", data, offset + 8)
            require(width == 24 + tools * 8)
            platforms.append(platform)
        elif cmd in (0x24, 0x25, 0x2F, 0x30):  # legacy LC_VERSION_MIN_* commands
            require(width == 16)
            platforms.append(1 if cmd == 0x24 else -1)
        elif cmd == 0x1B:  # LC_UUID
            require(width == 24 and uuid is None)
            uuid = hashlib.sha256(data[offset + 8:offset + 24]).hexdigest()
        offset += width
    require(offset == end and needed > 0 and platforms == [1])
    return needed, uuid


def archive(data, target):
    """Parse regular GNU/BSD ar; hash objects separately, never extract names."""
    require(data.startswith(b"!<arch>\n"))
    pos, symbol_table, long_names = 8, False, None
    seen, hashes = set(), []
    while pos < len(data):
        require(len(seen) < MAX_MEMBERS and pos + 60 <= len(data))
        hdr = data[pos:pos + 60]
        name, width = hdr[:16].rstrip(b" "), hdr[48:58].rstrip(b" ")
        require(hdr[58:] == b"`\n" and re.fullmatch(rb"[0-9]+", width) is not None)
        size = int(width)
        start, end = pos + 60, pos + 60 + size
        require(end + size % 2 <= len(data) and (size % 2 == 0 or data[end:end + 1] == b"\n"))
        pos = end + size % 2
        if name.startswith(b"#1/"):
            require(re.fullmatch(rb"[0-9]+", name[3:]) is not None)
            name_size = int(name[3:])
            require(0 < name_size <= 256 and name_size < size)
            name = data[start:start + name_size].rstrip(b"\0")
            start += name_size
        if name in (b"/", b"/SYM64/", b"__.SYMDEF", b"__.SYMDEF SORTED", b"__.SYMDEF_64", b"__.SYMDEF_64 SORTED"):
            require(not symbol_table and not seen and start < end)
            symbol_table = True
            continue
        if name == b"//":
            require(long_names is None and not seen and start < end)
            long_names = {}
            cursor = start
            while cursor < end:
                stop = data.find(b"/\n", cursor, end)
                if stop == -1:
                    require(data[cursor:end] == b"\n")
                    break
                value = data[cursor:stop]
                require(len(long_names) < MAX_MEMBERS and MEMBER.fullmatch(value) is not None)
                long_names[cursor - start] = value
                cursor = stop + 2
            continue
        if name.startswith(b"/"):
            require(re.fullmatch(rb"[0-9]+", name[1:]) is not None and long_names is not None)
            name = long_names.get(int(name[1:]), b"")
        else:
            name = name.removesuffix(b"/")
        require(MEMBER.fullmatch(name) is not None and name not in seen)
        seen.add(name)
        content = data[start:end]
        native(content, target, object_file=True)
        hashes.append(hashlib.sha256(content).digest())
    require(symbol_table and hashes)
    return len(hashes), hashlib.sha256(b"".join(hashes)).hexdigest()


def ring_symbols(path, target):
    if target.endswith("linux-gnu"):
        cmd = ["nm", "--defined-only", "--format=posix", path]
    else:
        cmd = ["xcrun", "nm", "-U", "-P", path]
    result = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            check=True, timeout=30, env={**os.environ, "LC_ALL": "C"})
    require(0 < len(result.stdout) <= 16 * 1024 * 1024)
    prefix = (CORE if target.endswith("linux-gnu") else "_" + CORE).encode()
    count = sum(line.startswith(prefix) for line in result.stdout.splitlines())
    require(count > 0)
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=TARGETS)
    target = parser.parse_args().target
    stage = "private build directory"
    try:
        root = Path.cwd().resolve()
        stage = "clean checkout identity"
        git = lambda *args: subprocess.check_output(["git", *args], stderr=subprocess.DEVNULL,
                                                    timeout=15).strip()
        commit = git("rev-parse", "HEAD")
        require(re.fullmatch(rb"[0-9a-f]{40}|[0-9a-f]{64}", commit) is not None and
                not git("status", "--porcelain"))
        stage = "private build directory"
        with tempfile.TemporaryDirectory(prefix="cassist-link-", dir=os.environ["RUNNER_TEMP"]) as temp:
            base = Path(temp).resolve()
            stage = "locked Cargo release build"
            receipt = base / "cargo.jsonl"
            with receipt.open("xb") as stream:
                subprocess.run(["cargo", "build", "--locked", "--offline", "--workspace", "--release",
                                "--target", target, "--message-format=json"], stdout=stream,
                               stderr=subprocess.DEVNULL, check=True,
                               env={**os.environ, "CARGO_TARGET_DIR": str(base)})
            stage = "Cargo output selection"
            exe, ar = outputs(read_bytes(receipt, MAX_RECEIPT), root, base, target)
            stage = "native executable header and dependencies"
            binary = read_bytes(exe, MAX_BINARY)
            needed, identifier = native(binary, target)
            stage = "ring archive and object headers"
            archived = read_bytes(ar, MAX_ARCHIVE)
            members, digest = archive(archived, target)
            stage = "defined ring symbol observations"
            symbols = ring_symbols(exe, target)
            stage = "unchanged checkout identity"
            require(git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
            evidence = {"commit": commit.decode("ascii"), "target": target,
                        "scope": "post-link-observation", "release_rights": "blocked",
                        "format": "ELF64" if target.endswith("linux-gnu") else "Mach-O64",
                        "machine": target.split("-")[0], "binary_sha256": hashlib.sha256(binary).hexdigest(),
                        "build_id_or_uuid_sha256": identifier,
                        "ring_archive_sha256": hashlib.sha256(archived).hexdigest(), "ring_object_count": members,
                        "ring_ordered_object_hashes_sha256": digest, "ring_defined_symbol_count": symbols,
                        "declared_dynamic_library_count": needed}
            stage = "private build cleanup"
        print(json.dumps(evidence, sort_keys=True))
    except (AttributeError, KeyError, TypeError, ValueError, OSError, struct.error, subprocess.SubprocessError):
        parser.exit(1, f"Post-link evidence refused for {target}: {stage}\n")


if __name__ == "__main__":
    main()
