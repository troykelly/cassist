"""Admit only the exact syntax and original roots of this uv selection."""

import json
from pathlib import Path
import re
import sys


def normalize(text, local, local_hash):
    local_uri = Path(local).as_uri() if local else None
    rows = {}
    selected = {}
    for line in text.replace("\\\n", " ").splitlines():
        parts = line.split()
        if not parts:
            continue
        match = re.fullmatch(r"([a-z0-9]+(?:-[a-z0-9]+)*)==([a-zA-Z0-9.!+]+)", parts[0])
        if match:
            name, version = match.groups()
            requirement, hashes = parts[0], parts[1:]
            if name == "mock-open":
                raise ValueError("mock-open must use the reviewed local wheel")
        elif local and parts[:3] in (["mock-open", "@", local_uri], ["mock-open", "@", local]):
            name, version = "mock-open", "1.4.0"
            requirement, hashes = f"mock-open @ {local_uri}", parts[3:]
            if hashes and hashes != [f"--hash=sha256:{local_hash}"]:
                raise ValueError("unexpected compiled local wheel hash")
            # Local source custody independently supplied this exact digest.
            hashes = [f"--hash=sha256:{local_hash}"]
        else:
            raise ValueError("unsupported compiled requirement")
        if (name in rows or not hashes or
            not all(re.fullmatch(r"--hash=sha256:[a-f0-9]{64}", h) for h in hashes)):
            raise ValueError("unsupported compiled hashes")
        rows[name] = " ".join([requirement, *hashes])
        selected[name] = [version, [h.removeprefix("--hash=sha256:") for h in hashes]]
    if not 1 <= len(rows) <= 512:
        raise ValueError("compiled closure count out of bounds")
    expected_roots = {
        "asn1crypto": "1.5.1", "h11": "0.16.0", "idna": "3.22", "wsproto": "1.3.2",
        "cryptography": "50.0.1" if local else "50.0.2",
        "homeassistant": "2026.10.4" if local else "2026.12.2",
    }
    expected_roots.update({"pytest-homeassistant-custom-component": "0.13.375", "mock-open": "1.4.0"}
                          if local else {"ruff": "0.17.5"})
    if any(selected.get(name, [None])[0] != version for name, version in expected_roots.items()):
        raise ValueError("compiled closure omitted or changed a required root")
    return "\n".join(rows.values()) + "\n", selected


def main():
    source, output, selection, local, local_hash = sys.argv[1:]
    with Path(source).open("rb") as stream:
        content = stream.read(4 * 1024 * 1024 + 1)
    if len(content) > 4 * 1024 * 1024:
        raise SystemExit("compiled closure exceeds bound")
    try:
        requirements, selected = normalize(content.decode("ascii"), local, local_hash)
    except ValueError as error:
        raise SystemExit(str(error)) from None
    Path(output).write_text(requirements, encoding="ascii")
    Path(selection).write_text(json.dumps(selected), encoding="ascii")


if __name__ == "__main__":
    main()
