"""Read the typed address and the pasted code; no Home Assistant import.

Both are checked in full before anything is sent. No error carries its input,
because the code is a secret for as long as it works.
"""

from __future__ import annotations

import base64
import hashlib
import re
from dataclasses import dataclass

from . import client
from ._local_transport import Origin

_ENVELOPE_LIMIT = 1024
_CODE_LIMIT = (_ENVELOPE_LIMIT * 8 + 5) // 6
# Room for line breaks from a terminal, but not for an unbounded paste.
_PASTE_LIMIT = 4 * _CODE_LIMIT
_CODE = re.compile(r"[A-Za-z0-9_-]+")
_FIELDS = {"version", "origin", "spkiSha256", "grant"}


class InvalidAddress(Exception):
    """The typed address is not the origin of a player."""


@dataclass(frozen=True, repr=False)
class Handoff:
    """A code that is complete and well formed, but not yet proven or used."""

    envelope: bytes  # for client.pair
    origin: Origin
    pin: str  # the lasting identity of the player
    mark: str  # tells whether this code was sent before, without revealing it


def read_address(text: str) -> Origin:
    """Accept what the player prints, also without the scheme.

    Phones like to start with a capital letter; case has no meaning here.
    """
    text = text.strip().removesuffix("/").lower()
    if "://" not in text:
        text = f"https://{text}"
    try:
        return client._origin(text)
    except ValueError:
        raise InvalidAddress from None


def read_code(text: str) -> Handoff:
    """Decode canonical unpadded base64url and check every field."""
    try:
        if len(text) > _PASTE_LIMIT:
            raise ValueError
        text = "".join(text.split())
        if len(text) > _CODE_LIMIT or not _CODE.fullmatch(text):
            raise ValueError
        envelope = base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))
        if base64.urlsafe_b64encode(envelope).rstrip(b"=").decode("ascii") != text:
            raise ValueError
        body = client._json(envelope)
        if body.keys() != _FIELDS or type(body["version"]) is not int or body["version"] != 1:
            raise ValueError
        client._b64(body["spkiSha256"], 32)
        return Handoff(
            envelope=envelope,
            origin=client._origin(body["origin"]),
            pin=body["spkiSha256"],
            # The grant holds 256 random bits, so its digest reveals nothing.
            mark=hashlib.sha256(client._b64(body["grant"], 32)).hexdigest(),
        )
    except (ValueError, TypeError, RecursionError):
        raise client.InvalidHandoff from None
