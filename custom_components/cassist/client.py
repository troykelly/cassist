"""Direct one-shot v1 pairing and capability verification for Home Assistant.

The caller must authenticate the handoff independently and provide protected
credential storage. This module does not provision grants or persist to disk.
"""

from __future__ import annotations

import asyncio
import base64
import ipaddress
import json
import re
import secrets
from dataclasses import dataclass
from typing import Protocol

import h11
import idna
from wsproto import ConnectionType, WSConnection, events

from ._local_transport import IdentityMismatch, Origin, open_pinned


class ClientError(Exception):
    """Safe to classify without disclosing a request, origin or receipt."""


class InvalidHandoff(ClientError):
    """Malformed independently provisioned envelope; nothing sent."""


class Unavailable(ClientError):
    """No usable stored record, connection or live response is available.

    This includes a temporary engine refusal. The caller decides when to retry.
    ``retry_after`` holds the seconds that a refused upgrade asked to wait.
    """

    def __init__(self, retry_after: int | None = None) -> None:
        super().__init__()
        self.retry_after = retry_after


class NoAccessNow(Unavailable):
    """The engine knows this device, but gives it no access for now. The credential stays good.

    ``reason`` is an open word, for example ``limit_unknown``; empty if it cannot be read.
    """

    def __init__(self, retry_after: int | None = None, reason: str = "") -> None:
        super().__init__(retry_after)
        self.reason = reason


class ProtocolFailure(ClientError):
    """The authenticated peer did not follow the negotiated protocol."""


class PairingRejected(ClientError):
    """The engine definitively rejected this grant."""


class PairingUncertain(ClientError):
    """The grant may have committed; use trusted administration to revoke."""


class ReauthenticationRequired(ClientError):
    """The credential is missing, or the engine rejected it."""


class OperationUnavailable(ClientError):
    """The authenticated engine declined the capability operation."""


class _NonObjectJSON(TypeError):
    """A valid JSON scalar or array is not a protocol object."""


class CredentialStore(Protocol):
    """Provided by the caller; never put credential data into a HA entry."""

    async def save(self, credentials: Credentials) -> str:
        """Persist via protected storage and return its opaque handle."""

    async def load(self, handle: str) -> Credentials | None:
        """Return the complete bound record or None."""


@dataclass(frozen=True, repr=False)
class Credentials:
    _origin: Origin
    _pin: bytes
    _token: str
    _instance: str
    _expires: int


@dataclass(frozen=True)
class CapabilityCheck:
    """Verified snapshot, not a persistent connection or a control grant."""

    permission: str
    features: tuple[tuple[str, str], ...]
    target_set_count: int
    graph_count: int
    max_sessions: int
    max_queue_entries: int


_REQUIRED_FEATURES = {"sessionControl", "queueEditing", "seek", "presentationEvidence", "graphEditing"}
_KNOWN_FEATURES = _REQUIRED_FEATURES | {"providerLibrary", "libraryFacets", "libraryLiveBrowse"}
_STATES = {"unsupported", "unavailable", "available"}
_ID = re.compile(r"[A-Za-z0-9_-]{1,64}")
_PROTOCOL = "cassist.app.v1"
_PLAYER_HEADER = b"cassist-local-player"
_VOLUME_HEADER = b"cassist-player-volume"
_TAGS_HEADER = b"cassist-player-tags"
_PREPARING_HEADER = b"cassist-player-preparing"
_MODES_HEADER = b"cassist-player-modes"
# Offered together. Each echo stands on its own, but none means anything without the first.
# release/flow/record.py reads the first one, and `echo == ...` below, from this text.
_PLAYER_OFFERS = (
    (_PLAYER_HEADER, b"1"), (_VOLUME_HEADER, b"1"), (_TAGS_HEADER, b"1"), (_PREPARING_HEADER, b"1"),
    (_MODES_HEADER, b"1"),
)
_IO_TIMEOUT = 5
_UPGRADE_LIMIT = 8192
_REFUSAL_LIMIT = 1024
# The only upgrade refusals with a meaning beyond a protocol failure.
_REFUSALS = {
    401: ("/problems/unauthenticated", "Unauthenticated", ReauthenticationRequired),
    429: ("/problems/rate_limited", "Rate limited", Unavailable),
    503: ("/problems/unavailable", "Unavailable", Unavailable),
}


def _fields(value: object, required: set[str]) -> bool:
    return isinstance(value, dict) and value.keys() == required


def _b64(value: object, size: int) -> bytes:
    if not isinstance(value, str) or len(value) != (size * 8 + 5) // 6 or not _ID.fullmatch(value):
        raise ValueError
    raw = base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))
    if len(raw) != size or base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii") != value:
        raise ValueError
    return raw


def _origin(text: object) -> Origin:
    if not isinstance(text, str) or not text.startswith("https://") or len(text) > 267:
        raise ValueError
    authority = text[8:]
    if authority.startswith("["):
        match = re.fullmatch(r"\[([0-9a-f:]+)\](?::([1-9][0-9]{0,4}))?", authority)
    else:
        match = re.fullmatch(r"([a-z0-9.-]+)(?::([1-9][0-9]{0,4}))?", authority)
    if not match:
        raise ValueError
    host, suffix = match.groups()
    port = int(suffix) if suffix else 443
    if port > 65535 or suffix == "443":
        raise ValueError
    if authority.startswith("["):
        addr = ipaddress.IPv6Address(host)
        if str(addr) != host or addr.ipv4_mapped is not None:
            raise ValueError
        return Origin(authority, host, port, addr)
    try:
        addr4 = ipaddress.IPv4Address(host)
    except ValueError:
        last = host.rsplit(".", 1)[-1]
        if (
            len(host) > 253 or not last
            or re.fullmatch(r"(?:[0-9]+|0x[0-9a-f]*)", last)
            or idna.encode(host).decode("ascii") != host
        ):
            raise ValueError from None
        return Origin(authority, host, port, None)
    return Origin(authority, host, port, addr4)


def _json(raw: bytes, *, any_number: bool = False) -> dict:
    """Read one object. ``any_number`` is for an answer that may hold fields from the future."""
    def pairs(values):
        result = {}
        for key, value in values:
            if key in result:
                raise ValueError
            result[key] = value
        return result

    def unexpected(_):
        raise ValueError

    def integer(text):
        if len(text) > 16 or text.startswith("-"):
            raise ValueError
        return int(text)

    value = json.loads(
        raw.decode("utf-8"), object_pairs_hook=pairs, parse_int=int if any_number else integer,
        parse_constant=unexpected, parse_float=float if any_number else unexpected,
    )
    if not isinstance(value, dict):
        raise _NonObjectJSON
    stack = [(value, 1)]
    nodes = 0
    while stack:
        node, depth = stack.pop()
        nodes += 1
        if depth > 32 or nodes > 4096:
            raise ValueError
        if isinstance(node, dict):
            for key, child in node.items():
                key.encode("utf-8")
                stack.append((child, depth + 1))
        elif isinstance(node, list):
            stack.extend((child, depth + 1) for child in node)
        elif isinstance(node, str):
            node.encode("utf-8")
    return value


def _encode(body: dict) -> bytes:
    return json.dumps(body, separators=(",", ":"), ensure_ascii=True).encode("ascii")


def _headers(items, allowed: set[bytes]) -> dict[bytes, bytes]:
    result = {}
    for name, value in items:
        name = name.lower()
        if name not in allowed or name in result:
            raise ProtocolFailure
        result[name] = value
    return result


async def _pair_reply(reader, wire):
    limit = 4096
    received = 0
    body = bytearray()
    response = None
    while True:
        event = wire.next_event()
        if event is h11.NEED_DATA:
            data = await reader.read(2048)
            if not data:
                raise ConnectionError
            received += len(data)
            if received > limit:
                raise ProtocolFailure
            wire.receive_data(data)
        elif isinstance(event, h11.Response) and response is None:
            # h11 rejects conflicting lengths and may canonicalize identical
            # lengths. This isolated response is never forwarded or reused.
            headers = _headers(event.headers, {
                b"connection", b"cache-control", b"content-type", b"content-length", b"retry-after",
            })
            size = headers.get(b"content-length", b"")
            media = b"application/json" if event.status_code == 201 else b"application/problem+json"
            if (
                event.http_version != b"1.1" or not re.fullmatch(rb"[0-9]{1,4}", size)
                or int(size) > 1024 or headers.get(b"content-type") != media
                or headers.get(b"connection", b"").lower() != b"close"
            ):
                raise ProtocolFailure
            response = event.status_code
        elif isinstance(event, h11.Data) and response is not None:
            body.extend(event.data)
        elif isinstance(event, h11.EndOfMessage) and response is not None:
            if wire.trailing_data[0]:
                raise ProtocolFailure
            return response, bytes(body)
        else:
            raise ProtocolFailure


def _receipt(raw: bytes, origin: Origin, pin: bytes) -> Credentials:
    body = _json(raw)
    if (
        body.get("tokenType") != "Bearer" or body.get("permission") not in ("read", "control")
        or not isinstance(body.get("controllerId"), str) or not _ID.fullmatch(body["controllerId"])
        or type(body.get("expiresAtUnixSeconds")) is not int
        # Only kept, never compared with a clock: a pairing stays valid while it is used.
        or not 0 < body["expiresAtUnixSeconds"] <= 9007199254740991
    ):
        raise ValueError
    _b64(body.get("engineInstance"), 16)
    _b64(body.get("accessToken"), 32)
    return Credentials(origin, pin, body["accessToken"], body["engineInstance"], body["expiresAtUnixSeconds"])


def _valid_credentials(credentials: object) -> bool:
    if type(credentials) is not Credentials or type(credentials._origin) is not Origin:
        return False
    try:
        original = _origin(f"https://{credentials._origin.authority}")
        return (
            original == credentials._origin
            and type(credentials._pin) is bytes and len(credentials._pin) == 32
            and type(credentials._expires) is int and 0 < credentials._expires <= 9007199254740991
            and len(_b64(credentials._token, 32)) == 32
            and len(_b64(credentials._instance, 16)) == 16
        )
    except ValueError:
        return False


async def pair(handoff: bytes, store: CredentialStore) -> str:
    """Send at most one redemption for an authenticated envelope per call.

    Return only after saving the binding. This client never retries, even on
    Retry-After. Cancellation propagates; callers must treat it as potentially
    post-send. Uncertainty does not authorize another call or a fresh grant.
    """
    try:
        if type(handoff) is not bytes or len(handoff) > 1024:
            raise ValueError
        env = _json(handoff)
        if not _fields(env, {"version", "origin", "spkiSha256", "grant"}) or type(env["version"]) is not int or env["version"] != 1:
            raise ValueError
        origin = _origin(env["origin"])
        pin = _b64(env["spkiSha256"], 32)
        _b64(env["grant"], 32)
        payload = _encode({"grant": env["grant"], "retryNonce": secrets.token_urlsafe(32)})
    except (ValueError, _NonObjectJSON, RecursionError):
        raise InvalidHandoff() from None

    writer = None
    possibly_sent = False
    try:
        async with asyncio.timeout(_IO_TIMEOUT):
            reader, writer = await open_pinned(origin, pin)
            wire = h11.Connection(h11.CLIENT, max_incomplete_event_size=4096)
            packet = wire.send(h11.Request(method=b"POST", target=b"/v1/pairing", headers=[
                (b"Host", origin.authority.encode("ascii")), (b"Connection", b"close"),
                (b"Content-Type", b"application/json"), (b"Content-Length", str(len(payload)).encode("ascii")),
            ])) + wire.send(h11.Data(data=payload)) + wire.send(h11.EndOfMessage())
            possibly_sent = True  # Even a failed write can leave bytes queued.
            writer.write(packet)
            await writer.drain()
            status, raw = await _pair_reply(reader, wire)
            if status == 201:
                credentials = _receipt(raw, origin, pin)
            elif status == 403:
                problem = _json(raw)
                if (
                    _fields(problem, {"type", "title", "status"})
                    and problem["type"] == "/problems/invalid_pairing_grant"
                    and problem["title"] == "Invalid pairing grant"
                    and type(problem["status"]) is int and problem["status"] == 403
                ):
                    raise PairingRejected
                raise PairingUncertain
            else:
                raise PairingUncertain
    except (OSError, TimeoutError):
        if possibly_sent:
            raise PairingUncertain() from None
        raise Unavailable() from None
    except (h11.RemoteProtocolError, ValueError, _NonObjectJSON, RecursionError, ProtocolFailure):
        raise PairingUncertain() from None
    finally:
        if writer is not None:
            writer.transport.abort()
    try:
        async with asyncio.timeout(_IO_TIMEOUT):
            handle = await store.save(credentials)
        if not isinstance(handle, str) or not 1 <= len(handle) <= 256:
            raise ValueError
        return handle
    # Store implementations are caller-supplied and may expose sensitive details
    # on failure after grant redemption. Do not intercept cancellation.
    except Exception:  # noqa: BLE001
        raise PairingUncertain() from None


def _hello(raw: bytes, credentials: Credentials) -> None:
    _read_hello(raw, credentials._instance)


def _read_hello(raw: bytes, instance: str | None = None) -> tuple[str, int]:
    """Return the instance and maxInFlight; None accepts any valid instance.

    Only the local-player rules allow None: there the pin and the accepted
    bearer prove the engine, and a restarted engine has a new instance.
    """
    body = _json(raw)
    if not _fields(body, {"type", "version", "engineInstance", "connectionId", "binding", "maxInFlight"}):
        raise ProtocolFailure
    _b64(body["connectionId"], 16)
    if instance is None:
        _b64(body["engineInstance"], 16)
    elif body["engineInstance"] != instance:
        raise IdentityMismatch
    if (
        body["type"] != "hello" or type(body["version"]) is not int
        or body["version"] != 1 or body["binding"] != "direct_tls"
        or type(body["maxInFlight"]) is not int or not 1 <= body["maxInFlight"] <= 4
    ):
        raise ProtocolFailure
    return body["engineInstance"], body["maxInFlight"]


def _unique_ids(ids, maximum: int) -> int:
    if not isinstance(ids, list) or len(ids) > maximum or not all(isinstance(i, str) and _ID.fullmatch(i) for i in ids):
        raise ProtocolFailure
    if len(set(ids)) != len(ids):
        raise ProtocolFailure
    return len(ids)


def _capabilities(raw: bytes, credentials: Credentials, request_id: int) -> CapabilityCheck:
    # This is a current read-only diagnostic, not an authority handle. Engine
    # administration may have changed permission since the pairing receipt.
    reply = _json(raw)
    if type(reply.get("id")) is not int or reply["id"] != request_id:
        raise ProtocolFailure
    if reply.get("type") == "error":
        code = reply.get("code")
        fields = {"type", "id", "code"}
        if code in ("rate_limited", "unavailable"):
            fields.add("retryAfterMs")
            delay = reply.get("retryAfterMs")
            if type(delay) is not int or not 1 <= delay <= 86_400_000:
                raise ProtocolFailure
        elif code not in ("invalid_request", "unsupported_operation", "capability_unsupported", "forbidden", "not_found", "cursor_expired", "deadline_exceeded", "cancelled"):
            raise ProtocolFailure
        if not _fields(reply, fields):
            raise ProtocolFailure
        raise OperationUnavailable
    if not _fields(reply, {"type", "id", "body"}) or reply["type"] != "result" or not isinstance(reply["body"], dict):
        raise ProtocolFailure
    body = reply["body"]
    if body.get("engineInstance") != credentials._instance:
        raise IdentityMismatch
    features = body.get("features")
    permission = body.get("permission")
    sessions, queue = body.get("maxSessions"), body.get("maxQueueEntries")
    if (
        permission not in ("read", "control") or not isinstance(features, dict)
        or len(features) > 32 or not _REQUIRED_FEATURES <= features.keys()
        or any(not isinstance(v, str) or not re.fullmatch(r"[a-z][a-z0-9_]{0,63}", v) for v in features.values())
        or type(sessions) is not int or not 1 <= sessions <= 32
        or type(queue) is not int or not 1 <= queue <= 128
    ):
        raise ProtocolFailure
    return CapabilityCheck(
        permission,
        tuple(sorted((k, v if v in _STATES else "unsupported") for k, v in features.items() if k in _KNOWN_FEATURES)),
        _unique_ids(body.get("targetSetIds"), 32), _unique_ids(body.get("graphIds"), 16), sessions, queue,
    )


async def _ws_event(reader, wire, pending, budget):
    while True:
        try:
            return next(pending[0])
        except StopIteration:
            chunk = await reader.read(2048)
            if not chunk:
                raise ConnectionError
            budget[0] -= len(chunk)
            if budget[0] < 0:
                raise ProtocolFailure
            wire.receive_data(chunk)
            pending[0] = wire.events()


async def _ws_text(reader, writer, wire, pending, limit: int) -> bytes:
    text = bytearray()
    controls = 0
    budget = [limit + 8192]
    # Cap pre-completion parser work as well as decoded text bytes. A long
    # remote frame is delivered incrementally by the Sans-I/O parser.
    for _ in range(256):
        event = await _ws_event(reader, wire, pending, budget)
        if isinstance(event, events.TextMessage):
            data = event.data.encode("utf-8")
            if len(text) + len(data) > limit:
                raise ProtocolFailure
            text.extend(data)
            if event.message_finished:
                return bytes(text)
        elif isinstance(event, events.Ping) and controls < 8:
            controls += 1
            writer.write(wire.send(event.response()))
            await writer.drain()
        else:
            raise ProtocolFailure
    raise ProtocolFailure


async def _upgrade_refusal(reader, check, head, data, *, player=False):
    kind, title, error = _REFUSALS[head.status_code]
    expected = {
        b"connection": b"close", b"cache-control": b"no-store",
        b"content-type": b"application/problem+json",
    }
    varying = {b"content-length"}
    if head.status_code == 401:
        expected[b"www-authenticate"] = b'Bearer realm="cassist-local"'
    else:
        varying.add(b"retry-after")
    # Inspect the original fields too: h11 may collapse identical lengths
    # (including a comma list) and unfold obsolete continuation lines.
    block, separator, _ = data.partition(b"\r\n\r\n")
    lines = block.split(b"\r\n")
    if not separator or any(b"\n" in line or b"\r" in line for line in lines):
        raise ProtocolFailure
    raw_headers = []
    for line in lines[1:]:
        name, colon, value = line.partition(b":")
        if not colon:
            raise ProtocolFailure
        raw_headers.append((name, value.strip(b" \t")))
    headers = _headers(raw_headers, expected.keys() | varying)
    retry_after = None
    length = headers.pop(b"content-length", b"")
    if b"retry-after" in varying:
        # Check the v1 form and range only. This client never waits or retries.
        delay = headers.pop(b"retry-after", b"")
        if not re.fullmatch(rb"[1-9][0-9]{0,4}", delay) or int(delay) > 86400:
            raise ProtocolFailure
        retry_after = int(delay)
    if (
        head.http_version != b"1.1" or headers != expected
        or not re.fullmatch(rb"[1-9][0-9]{0,3}", length) or int(length) > _REFUSAL_LIMIT
    ):
        raise ProtocolFailure

    size = int(length)
    remaining = _UPGRADE_LIMIT - len(data)
    body = bytearray()
    while True:
        event = check.next_event()
        if event is h11.NEED_DATA:
            if not remaining:
                raise ProtocolFailure
            chunk = await reader.read(min(2048, remaining))
            if not chunk:
                # A long-lived player connection can meet an engine that is
                # restarting: a reply that was cut off is a lost connection.
                raise ConnectionError if player else ProtocolFailure
            remaining -= len(chunk)
            check.receive_data(chunk)
        elif isinstance(event, h11.Data):
            body.extend(event.data)
            if len(body) > size:
                raise ProtocolFailure
        elif isinstance(event, h11.EndOfMessage) and len(body) == size and not check.trailing_data[0]:
            problem = _json(body, any_number=head.status_code == 503)
            if (
                head.status_code == 503 and isinstance(problem, dict)
                and problem.get("type") == "/problems/no_access_now"
                and type(problem.get("status")) is int and problem["status"] == 503
            ):
                # The type decides. A newer engine may add a word or a field, and
                # that must not look like versions that do not match.
                reason = problem.get("noAccess")
                known = isinstance(reason, str) and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", reason)
                raise NoAccessNow(retry_after, reason if known else "")
            if (
                _fields(problem, {"type", "title", "status"})
                and problem["type"] == kind and problem["title"] == title
                and type(problem["status"]) is int and problem["status"] == head.status_code
            ):
                raise error if retry_after is None else error(retry_after)
            raise ProtocolFailure
        else:
            raise ProtocolFailure


async def _upgrade(reader, writer, credentials: Credentials):
    wire, pending, _, _ = await _negotiate(reader, writer, credentials)
    return wire, pending


async def _negotiate(reader, writer, credentials: Credentials, *, player=False):
    """Upgrade once; also return which player offers the engine echoed, and
    the bytes after its reply, which the WebSocket parser already has.
    """
    wire = WSConnection(ConnectionType.CLIENT)
    offer = _PLAYER_OFFERS if player else ()
    offers = {name for name, _ in offer}
    packet = wire.send(events.Request(
        host=credentials._origin.authority, target="/v1/app", subprotocols=[_PROTOCOL],
        extra_headers=[(b"authorization", b"Bearer " + credentials._token.encode("ascii")), *offer],
    ))
    # h11 validates singleton headers before wsproto consumes/normalizes the
    # negotiation. Its synthetic request only primes local parser state; the
    # actual wsproto-generated upgrade (and its original key) goes out once.
    check = h11.Connection(h11.CLIENT, max_incomplete_event_size=_UPGRADE_LIMIT)
    check.send(h11.Request(method=b"GET", target=b"/v1/app", headers=[
        (b"Host", credentials._origin.authority.encode("ascii")),
        (b"Connection", b"Upgrade"), (b"Upgrade", b"websocket"),
    ]))
    check.send(h11.EndOfMessage())
    writer.write(packet)
    await writer.drain()
    data = bytearray()
    while len(data) < _UPGRADE_LIMIT:
        chunk = await reader.read(min(2048, _UPGRADE_LIMIT - len(data)))
        if not chunk:
            raise ConnectionError
        data.extend(chunk)
        check.receive_data(chunk)
        head = check.next_event()
        if head is h11.NEED_DATA:
            continue
        if isinstance(head, h11.Response) and head.status_code in _REFUSALS:
            await _upgrade_refusal(reader, check, head, bytes(data), player=player)
        if not isinstance(head, h11.InformationalResponse) or head.status_code != 101 or head.http_version != b"1.1":
            raise ProtocolFailure
        # Only an offered echo may appear. If it is missing, doubled or has
        # another value, the upgrade is still valid, but without that offer.
        echoes = {name: [value for key, value in head.headers if key.lower() == name] for name in offers}
        echoed = {name for name, echo in echoes.items() if echo == [b"1"]}
        fields = [field for field in head.headers if field[0].lower() not in offers]
        headers = _headers(fields, {b"connection", b"upgrade", b"sec-websocket-accept", b"sec-websocket-protocol"})
        if (
            headers.keys() != {b"connection", b"upgrade", b"sec-websocket-accept", b"sec-websocket-protocol"}
            or headers[b"connection"].lower() != b"upgrade"
            or headers[b"upgrade"].lower() != b"websocket"
            or headers[b"sec-websocket-protocol"] != _PROTOCOL.encode("ascii")
        ):
            raise ProtocolFailure
        wire.receive_data(bytes(data))
        queued = wire.events()
        reply = next(queued, None)
        if not isinstance(reply, events.AcceptConnection) or reply.subprotocol != _PROTOCOL or reply.extensions:
            raise ProtocolFailure
        _headers([
            field for field in reply.extra_headers
            if field[0].lower() not in offers
        ], set())
        return wire, [queued], echoed, check.trailing_data[0]
    raise ProtocolFailure


async def verify_capabilities(handle: str, store: CredentialStore) -> CapabilityCheck:
    """Open one local WSS connection, read exactly one operation and close.

    No retained socket, polling, fallback or automatic read retry. Cancelling
    the caller's task aborts the exchange and discards its result.
    """
    from wsproto.utilities import LocalProtocolError, RemoteProtocolError

    writer = None
    try:
        async with asyncio.timeout(_IO_TIMEOUT):
            try:
                credentials = await store.load(handle)
            # Opaque credential store failures cannot disclose store details;
            # cancellation is not a credential fault.
            except Exception:  # noqa: BLE001
                raise Unavailable() from None
            if credentials is None:
                raise ReauthenticationRequired
            if not _valid_credentials(credentials):
                # A local custody fault: no peer was contacted, and an unusable
                # record is not evidence that the engine rejected its bearer.
                raise Unavailable
            reader, writer = await open_pinned(credentials._origin, credentials._pin)
            wire, pending = await _upgrade(reader, writer, credentials)
            _hello(await _ws_text(reader, writer, wire, pending, 1024), credentials)
            # No app reply may precede dispatch. Reject an already parsed
            # post-hello event rather than treating it as a correlated reply.
            if next(pending[0], None) is not None:
                raise ProtocolFailure
            # A per-request unpredictable ID also rejects stale prewritten
            # replies not yet decoded (e.g. a partial frame after hello).
            request_id = secrets.randbelow(2**32 - 1) + 1
            writer.write(wire.send(events.TextMessage(data=_encode({
                "type": "request", "id": request_id, "op": "engine.capabilities", "timeoutMs": 5000, "body": {},
            }).decode("ascii"))))
            await writer.drain()
            # The capability projection is small. Cap the entire envelope at
            # 64 KiB, conservatively covering the v1 raw result-body limit.
            result = _capabilities(await _ws_text(reader, writer, wire, pending, 64 * 1024), credentials, request_id)
            writer.write(wire.send(events.CloseConnection(code=1000)))
            await writer.drain()
            return result
    except (OSError, TimeoutError):
        raise Unavailable() from None
    except (ValueError, _NonObjectJSON, RecursionError, LocalProtocolError, RemoteProtocolError, h11.ProtocolError):
        raise ProtocolFailure() from None
    finally:
        if writer is not None:
            writer.transport.abort()
