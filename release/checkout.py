# SPDX-License-Identifier: Apache-2.0
"""Compare the checkout with its commit: every file, its kind and mode, and nothing beside them.

Git can write other bytes than the commit has, by attributes, filters or line endings that stand in the commit or
in Git's own settings, and `git status` then says that nothing has changed. The build runs from the checkout. So the
checksums are calculated here, without Git. It has only the standard library, and is taken from the commit itself:

    git cat-file blob "$COMMIT:release/checkout.py" | python3 -I -S -B - FOLDER COMMIT
"""

import hashlib
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

LINK, SUBMODULE = "120000", "160000"


class Refused(Exception):
    pass


def expected(root, commit):
    """{path: (mode, checksum)} of the commit. Paths are bytes, as Git has them."""
    if re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", commit) is None:
        raise Refused("the full commit is needed")
    listed = subprocess.run(["git", "--no-replace-objects", "-C", root, "ls-tree", "-r", "-z", "--full-tree", commit],
                            check=True, capture_output=True, timeout=120).stdout
    files = {}
    for entry in listed.split(b"\0")[:-1]:
        info, path = entry.split(b"\t", 1)
        mode, _, oid = info.decode().split()
        files[path] = mode, oid
    return files


def checksum(data, like):
    """Git's name for these bytes, in the kind of checksum that the commit uses."""
    return hashlib.new("sha256" if len(like) == 64 else "sha1", b"blob %d\0" % len(data) + data).hexdigest()


def differences(root, files):
    """What is not as in the commit, as [(path, reason)]."""
    found, wrong = set(), []
    folders = {b"/".join(path.split(b"/")[:depth]) for path in files for depth in range(1, path.count(b"/") + 1)}
    waiting = [b""]
    while waiting:
        folder = waiting.pop()
        for entry in os.scandir(os.path.join(os.fsencode(root), folder)):
            path = os.path.join(folder, entry.name)
            if path == b".git":
                continue
            kind = entry.stat(follow_symlinks=False).st_mode
            if stat.S_ISDIR(kind):
                if path in folders:
                    waiting.append(path)
                else:
                    wrong.append((path, "a folder that the commit does not have"))
                continue
            if path not in files:
                wrong.append((path, "not in the commit"))
                continue
            found.add(path)
            mode, oid = files[path]
            if mode == SUBMODULE:
                wrong.append((path, "another repository"))
            elif stat.S_ISLNK(kind) != (mode == LINK) or not (stat.S_ISLNK(kind) or stat.S_ISREG(kind)):
                wrong.append((path, "another kind of file"))
            elif stat.S_ISREG(kind) and bool(kind & 0o100) != (mode == "100755"):
                wrong.append((path, "another mode"))
            else:
                data = os.readlink(entry.path) if mode == LINK else Path(os.fsdecode(entry.path)).read_bytes()
                if checksum(data, oid) != oid:
                    wrong.append((path, "other bytes"))
    for path in files.keys() - found:
        wrong.append((path, "another repository" if files[path][0] == SUBMODULE else "missing"))
    return sorted(set(wrong))


def main():
    try:
        if len(sys.argv) != 3:
            raise Refused("which folder, and which commit?")
        files = expected(sys.argv[1], sys.argv[2])
        wrong = differences(sys.argv[1], files)
        if wrong:
            shown = "\n".join(f"  {os.fsdecode(path)!r}: {reason}" for path, reason in wrong[:20])
            more = f"\n  and {len(wrong) - 20} more" if len(wrong) > 20 else ""
            raise Refused(f"it is not what the commit has:\n{shown}{more}\n"
                          "Nothing is built from it. Git's settings, an attribute or another program changed it.")
    except (Refused, OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Checkout refused: {error if isinstance(error, Refused) else type(error).__name__}")
    print(f"The checkout is exactly the commit: {len(files)} files")


if __name__ == "__main__":
    main()
