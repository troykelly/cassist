"""A fake engine that is a router, over the TLS and WebSocket of ``FakeEngine``.

It proves a client against ``api/router``, NOT against the real engine. It checks
every request against ``operations.json`` and notes a wrong one in ``faults``.
It does not carry anything out: a test says what the lists show, and what is
answered.

- ``show(inputs=[...], routes=[...])`` and ``hide(routes=[ids])`` change the lists.
  ``part``: how many entries fit into one message.
- ``answer(...)``: for the next actions: ``HOLD`` until ``release()``, ``LOSE``
  (it is done, but the reply is lost), or a code as text for a refusal.
- ``requests``: (operation, body) of every action that arrived. ``done``: the
  bodies of those that were carried out, each once, however often it was sent.
- ``pages``: the answers to browse, by folder and cursor.

A requestId is remembered for its client over a new connection, but not over
``restart()``: then an action from before gets ``outcome_unknown``.
"""

from __future__ import annotations

import asyncio
import copy
import json
import re
from pathlib import Path

from .fake_engine import HOLD, FakeEngine, _Connection

ROUTER = Path(__file__).resolve().parents[3] / "api/router"
DOC = json.loads((ROUTER / "operations.json").read_text(encoding="utf-8"))
EXAMPLES = json.loads((ROUTER / "examples.json").read_text(encoding="utf-8"))
LISTS = ("inputs", "buses", "outputs", "groups", "routes")
LOSE = object()
_TYPES = {"object": dict, "array": list, "string": str, "integer": int, "boolean": bool, "null": type(None)}


def fits(schema, value) -> bool:
    """The part of JSON Schema that ``operations.json`` uses for requests."""
    if isinstance(schema, bool):
        return schema
    if "$ref" in schema and not fits(DOC["defs"][schema["$ref"].removeprefix("#/defs/")], value):
        return False
    if (kind := schema.get("type")) is not None and type(value) is not _TYPES[kind]:
        return False
    if "const" in schema and (type(value) is not type(schema["const"]) or value != schema["const"]):
        return False
    if "enum" in schema and value not in schema["enum"]:
        return False
    if any(not fits(one, value) for one in schema.get("allOf", ())):
        return False
    if "anyOf" in schema and not any(fits(one, value) for one in schema["anyOf"]):
        return False
    if "oneOf" in schema and sum(fits(one, value) for one in schema["oneOf"]) != 1:
        return False
    if "not" in schema and fits(schema["not"], value):
        return False
    if "if" in schema and not fits(schema.get("then" if fits(schema["if"], value) else "else", True), value):
        return False
    if isinstance(value, str):
        return (
            schema.get("minLength", 0) <= len(value) <= schema.get("maxLength", len(value))
            and ("pattern" not in schema or re.search(schema["pattern"], value) is not None))
    if type(value) is int:
        return schema.get("minimum", value) <= value <= schema.get("maximum", value)
    if isinstance(value, list):
        return (
            schema.get("minItems", 0) <= len(value) <= schema.get("maxItems", len(value))
            and all(fits(schema.get("items", True), one) for one in value)
            and not (schema.get("uniqueItems") and len({json.dumps(one) for one in value}) != len(value)))
    if isinstance(value, dict):
        known = schema.get("properties", {})
        return (
            all(name in value for name in schema.get("required", ())) and len(value) >= schema.get("minProperties", 0)
            and all(fits(known[name], one) if name in known else fits(schema.get("additionalProperties", True), one)
                    for name, one in value.items())
            and all(fits(schema.get("propertyNames", True), name) for name in value)
            and all(other in value for name, others in schema.get("dependentRequired", {}).items() if name in value
                    for other in others))
    return True


def example(note: str) -> dict:
    """The body of one valid answer to ``state``, by its note."""
    return copy.deepcopy(next(c["body"] for c in EXAMPLES["state"]["answer"]["valid"] if c["note"] == note))


class FakeRouter(FakeEngine):
    def __init__(self) -> None:
        super().__init__()
        self.is_router = True
        self.lists: dict[str, dict[str, dict]] = {name: {} for name in LISTS}
        self.part = 100
        self.pages: dict[tuple[str | None, str | None], dict] = {}
        self.requests: list[tuple[str, dict]] = []
        self.done: list[dict] = []
        self.at = 1  # rises with each change
        self._when: dict[tuple[str, str], int] = {}  # and says when each thing changed last
        self._marked: dict[tuple[str, str], None] = {}
        self._first: dict[tuple[str, str], tuple[dict, dict]] = {}  # answers by client and requestId
        self._holding: list[tuple[_Connection, int, dict]] = []

    # What a test uses

    def set(self, **lists: list[dict]) -> None:
        """Set entries without news, before a client looks."""
        for name, entries in lists.items():
            self.lists[name].update((entry["id"], copy.deepcopy(entry)) for entry in entries)
            self.at += 1
            self._when.update(((name, entry["id"]), self.at) for entry in entries)

    async def show(self, **lists: list[dict]) -> None:
        self.set(**lists)
        await self._news([(name, entry["id"]) for name, entries in lists.items() for entry in entries])

    async def hide(self, **lists: list[str]) -> None:
        for name, ids in lists.items():
            for id in ids:
                del self.lists[name][id]
                self.at += 1
                self._when[name, id] = self.at
        await self._news([(name, id) for name, ids in lists.items() for id in ids])

    async def release(self) -> None:
        """Answer the oldest action that is held."""
        connection, number, body = self._holding.pop(0)
        if connection in self._open:
            await self._respond(connection, number, body)

    async def restart(self, *, keep_pairings: bool = True) -> None:
        await super().restart(keep_pairings=keep_pairings)
        self._first.clear()
        self._holding.clear()

    # The watch

    async def _news(self, changed) -> None:
        for connection in self._open:
            if connection.watch:
                self._marked.update(dict.fromkeys(changed))
                await self._send_part(connection)

    def _next_part(self) -> dict:
        """Every entry comes whole, which a slow client gets too. ``tools/fake-engine`` sends real changes."""
        now, changed, removed = list(self._marked)[:self.part], {}, {}
        for name, id in now:
            del self._marked[name, id]
            if (entry := self.lists[name].get(id)) is None:
                removed.setdefault(name, []).append(id)
            else:
                changed.setdefault(name, []).append(entry | {"whole": True})
        found = {"at": self._place(), "changed": changed, "removed": removed, "more": bool(self._marked)}
        return {name: value for name, value in found.items() if value}

    def _place(self) -> str:
        return f"{self.instance[:4]}-{self.at}"

    async def _send_part(self, connection: _Connection) -> None:
        while self._marked and connection.sequence - connection.confirmed < 8:
            connection.sequence += 1
            part = {"sequence": connection.sequence, "from": connection.place, **self._next_part()}
            connection.place = part["at"]
            await connection.send({"type": "watchEvent", **part})

    async def _watch(self, connection: _Connection, number: int, body: dict) -> None:
        if self.right == "none":
            await self._respond(connection, number, self._error("forbidden"))
            return
        connection.watch, connection.sequence, connection.confirmed = "watch", 0, -1
        everything = {(name, id): None for name in LISTS for id in self.lists[name]}
        start, _, count = body.get("at", "").rpartition("-")
        resumed = {}
        if body.get("engineInstance") == self.instance and start == self.instance[:4]:
            resumed = {"resumed": True, "from": body["at"]}
            everything = {key: None for key, when in self._when.items() if when > int(count)}
        self._marked = everything
        part = self._next_part()
        connection.place = part["at"]
        await self._respond(connection, number, {
            "engineInstance": self.instance, "sequence": 0, "right": "view" if self.right == "read" else self.right, **resumed, **part})
        await self._send_part(connection)

    def _confirmed(self, connection: _Connection, sequence: int) -> None:
        self._need(connection.confirmed <= sequence <= connection.sequence, "confirmed what it did not get")
        connection.confirmed = sequence

    # Messages

    async def _message(self, connection: _Connection, value: dict) -> None:
        if value.get("type") == "watchAck":
            self._need(value.keys() == {"type", "sequence"}, "wrong acknowledgement")
            if connection.watch:
                self._confirmed(connection, value["sequence"])
                await self._send_part(connection)
            return
        if value.get("type") == "watchClose":
            self._need(value.keys() == {"type"}, "wrong close")
            connection.watch = None
            return
        self._need(fits(DOC["messages"]["request"], value), "not a request")
        if "seen" in value and connection.watch:
            self._confirmed(connection, value["seen"])
            await self._send_part(connection)
        number, body = value["id"], value["body"]
        self._need(number > connection.last_id, "request ID does not rise")
        connection.last_id = number
        operation = value["op"].removeprefix("router.")
        self._need(value["op"] == f"router.{operation}" and operation in DOC["operations"], "unknown operation")
        self._need(fits(DOC["operations"][operation]["request"], body), f"wrong request: {operation}")
        if operation == "watch":
            await self._watch(connection, number, body)
        elif operation == "browse":
            now = asyncio.get_running_loop().time()
            if now - connection.browse_window >= 1:
                connection.browse_window, connection.browses = now, 0
            connection.browses += 1
            if connection.browses > self.browse_limit:
                await self._respond(connection, number, self._error("rate_limited"))
                return
            page = self.pages.get((body.get("id"), body.get("cursor")))
            await self._respond(connection, number, page or self._error("not_found"))
        else:
            await self._act(connection, number, operation, body)

    async def _act(self, connection: _Connection, number: int, operation: str, body: dict) -> None:
        self.requests.append((operation, body))
        held = sum(one[0] is connection for one in self._holding)
        stops = operation == "transport" and body["action"] == "stop"
        self._need(held < (4 if stops else 3), "no place for this request")
        content = {name: value for name, value in body.items() if name != "ask"}
        key = (connection.token, body["requestId"])
        if body["engineInstance"] != self.instance:
            await self._respond(connection, number, self._error("outcome_unknown"))
            return
        if key in self._first:
            before, reply = self._first[key]
            same = before == content
            reply = (reply | {"repeated": True} if "error" not in reply else reply) if same else self._error("request_id_reused")
            await self._respond(connection, number, reply)
            return
        if "ask" in body:
            await self._respond(connection, number, self._error("not_received"))
            return
        order = self._answers.pop(0) if self._answers else None
        if self.right != "control":
            order = "forbidden"
        if isinstance(order, str):
            reply = self._error(order)
        else:
            self.done.append(content)
            reply = {"results": [{} for _ in body["changes"]]} if operation == "apply" else {}
        self._first[key] = content, reply
        if order is HOLD:
            self._holding.append((connection, number, reply))
        elif order is not LOSE:
            await self._respond(connection, number, reply)

    def _error(self, code: str) -> dict:
        texts = DOC["errors"][code]
        wait = {"retryAfterMs": 1000} if code in ("rate_limited", "unavailable") else {}
        return {"error": {"code": code, "message": texts["message"], "next": texts["next"], **wait}}

    async def _respond(self, connection: _Connection, number: int, reply: dict) -> None:
        kind = {"type": "error", **reply} if "error" in reply else {"type": "result", "body": reply}
        await connection.send({"id": number, **kind})

    async def settled(self) -> None:
        """Everything was sent, and the client has said that it read it."""
        await self.until(lambda: self.watching and not self._marked and all(
            c.confirmed == c.sequence for c in self._open if c.watch))

    async def end_watch(self, code: str) -> None:
        for connection in self._open:
            if connection.watch:
                connection.watch = None
                await connection.send({"type": "watchEnd", "code": code})
