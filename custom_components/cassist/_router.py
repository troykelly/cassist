"""Inputs, buses, outputs and routes, and what they mean for one room.

No I/O, no messages and no Home Assistant. The media player of an output reads
``Router.room()``. What its buttons do comes back as a list of ``Change``, which
the engine carries out as a whole or not at all.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field, replace
from typing import Literal

from ._player_types import Modes, Preparing, Queue, Skipped, Tags, Track


@dataclass(frozen=True, slots=True)
class Player:
    """What an input has if it plays files."""

    track: Track | None = None
    queue: Queue | None = None
    skipped: Skipped | None = None
    modes: Modes | None = None
    tags: Tags | None = None
    preparing: Preparing | None = None
    received: float = field(default=0.0, compare=False)  # loop.time() when the message arrived, for the position


@dataclass(frozen=True, slots=True)
class Input:
    id: str = field(repr=False)
    name: str = field(repr=False)
    kind: str
    state: str
    reason: str | None = None
    temporary: bool = False
    can: frozenset[str] = frozenset()
    health: str = "unknown"  # never shown as good
    player: Player | None = None


    @property
    def finding(self) -> bool:
        """It looks for a far place in a long file. Until then it is silent, whatever its state."""
        return self.player is not None and self.player.preparing is not None and self.player.preparing.state == "finding"

    @property
    def sounds(self) -> bool:
        return self.state == "playing" and not self.finding


@dataclass(frozen=True, slots=True)
class Bus:
    """A created bus. It has no sound of its own."""

    id: str = field(repr=False)
    name: str = field(repr=False)
    state: str
    reason: str | None = None

    @property
    def sounds(self) -> bool:
        return self.state == "playing"


@dataclass(frozen=True, slots=True)
class Output:
    id: str = field(repr=False)
    name: str = field(repr=False)
    kind: str
    available: bool
    connection: str
    reason: str | None = None
    volume: int | None = None
    can: frozenset[str] = frozenset()
    sync: str | None = None
    sync_in_seconds: int | None = None
    health: str = "unknown"


@dataclass(frozen=True, slots=True)
class Group:
    """A lasting name for several outputs. It has no sound and no route of its own."""

    id: str = field(repr=False)
    name: str = field(repr=False)
    outputs: tuple[str, ...] = field(repr=False)
    together: bool  # all of them play the same now
    volume: int | None = None


@dataclass(frozen=True, slots=True)
class Route:
    id: str = field(repr=False)
    source: str = field(repr=False)
    target: str = field(repr=False)
    gain: int = 0  # tenths of a decibel
    mute: bool = False
    state: str = "playing"
    reason: str | None = None  # why nothing is heard, such as other_app


@dataclass(frozen=True, slots=True)
class Lists:
    """Everything, or one part of a watch. The keys are IDs, so none of it is printed."""

    inputs: Mapping[str, Input] = field(default_factory=dict, repr=False)
    buses: Mapping[str, Bus] = field(default_factory=dict, repr=False)
    outputs: Mapping[str, Output] = field(default_factory=dict, repr=False)
    groups: Mapping[str, Group] = field(default_factory=dict, repr=False)
    routes: Mapping[str, Route] = field(default_factory=dict, repr=False)


JUMP_MS = 1000  # what the engine calls a jump, too
_NAMES = ("inputs", "buses", "outputs", "groups", "routes")


@dataclass(frozen=True, slots=True)
class Change:
    """One change for the engine. The fields have the names of the contract."""

    kind: str
    fields: Mapping[str, object] = field(repr=False)

    def body(self) -> dict[str, object]:
        return {"kind": self.kind, **self.fields}

    @property
    def silences(self) -> bool:
        """Whether somebody wants it quiet: a stop, a pause, or no source at all."""
        if self.kind == "transport":
            return self.fields["action"] in ("stop", "pause")
        return self.kind == "setRoutes" and not self.fields["from"]

    @property
    def sounds(self) -> bool:
        """Whether somebody wants to hear something now. Nothing else takes back a wish for silence."""
        if self.kind == "transport":
            return self.fields["action"] in ("play", "resume")
        # Without a source, the engine only makes a player ready.
        return (self.kind == "playHere" and "source" in self.fields) or (self.kind == "setRoutes" and bool(self.fields["from"]))


@dataclass(frozen=True, slots=True)
class Room:
    """What one output plays, or all outputs of a group. An announcement does not count."""

    place: Output | Group
    sources: tuple[Input | Bus, ...]
    playing: bool  # one of the sources sounds here
    player: Input | None  # the one that the title and the buttons belong to
    together: tuple[str, ...] = field(repr=False)  # outputs with the same sources, or only this one
    held: Route | None = None  # its source plays, but is not heard here

    @property
    def joining(self) -> bool:
        """It is silent until it can play together with the others, which can take minutes.

        A room that is ``adjusting`` sounds already, and only shifts a little.
        """
        return bool(self.sources) and isinstance(self.place, Output) and self.place.sync == "joining"

    @property
    def source(self) -> Input | Bus | None:
        """The only source, or None if there is none or more than one."""
        return self.sources[0] if len(self.sources) == 1 else None

    @property
    def waiting(self) -> str | None:
        """Why the only source is silent although nobody stopped it."""
        source = self.source
        if source is None or source.state != "waiting":
            return None
        return source.reason or "unknown"


class Router:
    """The lists of the engine, from the parts of one watch after another.

    A home can have hundreds of rooms, and a message mostly changes one thing. So
    only what a message names is worked through, and ``taken()`` says which rooms
    and groups may look different.
    """

    def __init__(self) -> None:
        self._shown = Lists()
        self._coming: dict[str, dict] | None = None
        self.version = 0  # rises with each change
        self._touched: set[str] = set()
        self._sorted: tuple[Input | Bus, ...] | None = None
        self._index()

    @property
    def lists(self) -> Lists:
        return self._shown

    def begin(self) -> None:
        """A new watch starts from nothing. Until it is complete, the old lists are shown."""
        self._coming = {name: {} for name in _NAMES}

    def take(self, changed: Lists, removed: Mapping[str, Iterable[str]], *, more: bool) -> bool:
        """Take one part; return whether there is something new to show."""
        if self._coming is not None:
            for name in _NAMES:
                self._coming[name].update(getattr(changed, name))
                for id in removed.get(name, ()):
                    self._coming[name].pop(id, None)
            if more:
                return False
            coming, self._coming = self._coming, None
            return self._show(coming)
        new = {}
        for name in _NAMES:
            shown, now, gone = getattr(self._shown, name), getattr(changed, name), removed.get(name, ())
            if now or gone:
                new[name] = {id: one for id, one in {**shown, **now}.items() if id not in gone}
        return self._show(new)

    def taken(self) -> set[str]:
        """The rooms and groups that something touched since the last call."""
        touched, self._touched = self._touched, set()
        return touched

    def _show(self, new: dict[str, dict]) -> bool:
        """Replace these lists, and note what is different."""
        before, different = self._shown, {}
        for name, now in new.items():
            old = getattr(before, name)
            for id in old.keys() & now.keys():
                if now[id] is not old[id] and _same(old[id], now[id]):
                    now[id] = old[id]
            different[name] = {id for id in old.keys() | now.keys() if old.get(id) is not now.get(id)}
        if not any(different.values()):
            return False
        self._shown = replace(before, **{name: new[name] for name, ids in different.items() if ids})
        self.version += 1
        self._touch(before, different)
        return True

    def _touch(self, before: Lists, different: dict[str, set[str]]) -> None:
        now = self._shown
        sources = different.get("inputs", set()) | different.get("buses", set())
        # Names and comings and goings of sources change the list to choose from, in every room.
        everywhere = any(_choice(before, id) != _choice(now, id) for id in sources)
        touched = different.get("outputs", set()) | different.get("groups", set())
        for id in different.get("routes", ()):
            touched |= {route.target for lists in (before, now) if (route := lists.routes.get(id)) is not None}
        # Rooms that were joined with these, or are now, name them among their members.
        touched |= {other for id in touched for other in self._joined.get(self._sets.get(id), ())}
        if everywhere:
            self._sorted = None
        if everywhere or different.get("routes") or before.outputs.keys() != now.outputs.keys():
            self._index()
            touched |= {other for id in touched for other in self._joined.get(self._sets.get(id), ())}
        for id in sources:
            touched |= self._heard_in.get(id, set())
        if everywhere:
            touched |= now.outputs.keys() | now.groups.keys()
        else:
            touched |= {group.id for group in now.groups.values() if not touched.isdisjoint(group.outputs)}
        self._touched |= touched

    def _index(self) -> None:
        """Work out once what goes where."""
        self._to: dict[str, list[Route]] = {}
        self._heard_in: dict[str, set[str]] = {}
        for route in self._shown.routes.values():
            source = self._source(route.source)
            if source is not None and not (isinstance(source, Input) and source.temporary):
                self._to.setdefault(route.target, []).append(route)
                self._heard_in.setdefault(route.source, set()).add(route.target)
        self._sets = {id: frozenset(route.source for route in self._to.get(id, ())) for id in self._shown.outputs}
        self._joined: dict[frozenset[str] | None, list[str]] = {}
        for id, sources in self._sets.items():
            if sources:
                self._joined.setdefault(sources, []).append(id)

    # One room

    def room(self, output: str) -> Room | None:
        """What this output or group plays; None if there is no such thing."""
        found = self._shown.outputs.get(output)
        if found is None:
            return self._group(output)
        routes = self._to.get(output, ())
        sources = tuple(self._source(route.source) for route in routes)
        players = [source for source in sources if isinstance(source, Input) and source.player is not None]
        # A source can play in other rooms and not here, for example if another app has this speaker.
        held = [
            route for route, source in zip(routes, sources, strict=True) if source.sounds and route.state != "playing"]
        return Room(
            found, sources,
            found.sync != "joining"
            and any(
                route.state == "playing" and not route.mute and source.sounds
                for route, source in zip(routes, sources, strict=True)),
            players[0] if len(players) == 1 else None, self._together(output),
            held[0] if held else None,
        )

    def _group(self, id: str) -> Room | None:
        """What all outputs of a group have in common."""
        group = self._shown.groups.get(id)
        if group is None:
            return None
        rooms = [room for output in group.outputs if output in self._shown.outputs and (room := self.room(output))]
        shared = [
            source for source in (rooms[0].sources if rooms else ())
            if all(any(source.id == other.id for other in room.sources) for room in rooms)
        ]
        players = [source for source in shared if isinstance(source, Input) and source.player is not None]
        return Room(
            group, tuple(shared), bool(shared) and any(room.playing for room in rooms),
            players[0] if len(players) == 1 else None, (id,),
        )

    def sources(self) -> tuple[Input | Bus, ...]:
        """What a person can choose for an output, in the order of the names."""
        if self._sorted is None:
            lasting = [one for one in self._shown.inputs.values() if not one.temporary]
            self._sorted = tuple(sorted(
                [*lasting, *self._shown.buses.values()], key=lambda one: (one.name.casefold(), one.id)))
        return self._sorted

    def _source(self, id: str) -> Input | Bus | None:
        return self._shown.inputs.get(id) or self._shown.buses.get(id)

    def _together(self, output: str) -> tuple[str, ...]:
        return tuple(self._joined.get(self._sets.get(output), ())) or (output,)

    # What a person or an automation does in a room

    def places(self, changes: Iterable[Change]) -> frozenset[str] | None:
        """The outputs that these changes can be heard in; None if that is not known."""
        found: set[str] = set()
        for change in changes:
            for name in ("output", "to"):
                if isinstance(id := change.fields.get(name), str):
                    group = self._shown.groups.get(id)
                    found.update((id,) if group is None else group.outputs)
            sources = change.fields.get("from", ())
            for id in [change.fields.get("input"), *((sources,) if isinstance(sources, str) else sources)]:
                found |= self._heard_in.get(id, set())
        found |= {other for output in found for other in self._together(output)}
        # A stop or a pause in one room concerns a player in all its rooms, also through mixes.
        for id in self._reach(found, lambda id: [route.source for route in self._to.get(id, ())]):
            source = self._shown.inputs.get(id)
            if source is not None and source.player is not None:
                found |= self._reach({id}, lambda id: self._heard_in.get(id, ()))
        return frozenset(found & self._shown.outputs.keys()) or None

    def silent(self, changes: Iterable[Change]) -> frozenset[str] | None:
        """The rooms that somebody wants quiet; for a player, all in which it can be heard."""
        named = [change.fields.get("output") or change.fields.get("to") for change in changes]
        return self.places(changes) if None in named else frozenset().union(*map(self.members, named))

    def sounding(self, changes: Iterable[Change]) -> frozenset[str] | None:
        """The rooms in which somebody wants to hear something now; None if that is not known."""
        found: frozenset[str] = frozenset()
        for change in changes:
            if change.sounds:
                # A source for one room says nothing about the others that it plays in.
                here = self.members(change.fields["to"]) if change.kind == "setRoutes" else self.places([change])
                if here is None:
                    return None
                found |= here
        return found

    def members(self, id: str) -> frozenset[str]:
        """The outputs whose volume this room or group sets."""
        group = self._shown.groups.get(id)
        return frozenset((id,) if group is None else group.outputs)

    @staticmethod
    def _reach(begin: Iterable[str], step: Callable[[str], Iterable[str]]) -> set[str]:
        """Everything that is reached from here, step by step. A mix can feed another one."""
        found, todo = set(begin), list(begin)
        while todo:
            todo.extend(new := set(step(todo.pop())) - found)
            found |= new
        return found

    def play(self, output: str, what: Mapping[str, str]) -> list[Change]:
        """Play an entry of the library or a URL. The engine finds or makes the player."""
        return [Change("playHere", {"output": output, "source": dict(what), "ifBusy": "replace"})]

    def press(self, output: str, action: Literal["resume", "pause", "next", "previous"]) -> list[Change]:
        """A button that belongs to the player of this room, and so to all its rooms."""
        room = self.room(output)
        if room is None or room.player is None:
            return []
        return [Change("transport", {"input": room.player.id, "action": action})]

    def stop(self, output: str) -> list[Change]:
        """Silence in this room: the engine stops a player everywhere, and anything else only here."""
        return [Change("transport", {"output": output, "action": "stop"})]

    def pause(self, output: str) -> list[Change]:
        """Pause every player of this room, also one that our lists do not show yet."""
        return [Change("transport", {"output": output, "action": "pause"})]

    def choose(self, output: str, source: str | None) -> list[Change]:
        """Exactly this source, or none. The engine keeps an announcement that sounds now."""
        return [Change("setRoutes", {"to": output, "from": [] if source is None else [source]})]

    def join(self, output: str, others: Iterable[str]) -> list[Change]:
        """Let the others play what this output plays."""
        room = self.room(output)
        others = [other for other in dict.fromkeys(others) if other != output]
        if room is None or not others:
            return []
        first: list[Change] = []
        sources = [source.id for source in room.sources]
        if not sources:
            # Silent rooms are joined first, and then somebody plays something. Without
            # "source", the engine only finds or makes the player of this room and routes it.
            first.append(Change("playHere", {"output": output, "ifBusy": "refuse", "ref": "player"}))
            sources = ["ref:player"]
        return [*first, *(Change("setRoutes", {"to": other, "from": sources}) for other in others)]

    def leave(self, output: str) -> list[Change]:
        """Leave the others; this output is then silent, and they go on."""
        room = self.room(output)
        return self.choose(output, None) if room is not None and len(room.together) > 1 else []


def _choice(lists: Lists, id: str) -> tuple[str, bool] | None:
    """What the list to choose from needs to know about a source."""
    source = lists.inputs.get(id) or lists.buses.get(id)
    return None if source is None else (source.name, isinstance(source, Input) and source.temporary)


def _same(old: object, new: object) -> bool:
    """Whether nobody can see a difference. That music has gone on meanwhile is none; a jump is."""
    if not isinstance(old, Input) or old.player is None or new.player is None:
        return old == new
    before, after = old.player.track, new.player.track
    if before is None or after is None:
        return old == new
    still = replace(after, position_ms=before.position_ms, sample_age_ms=before.sample_age_ms)
    if replace(new, player=replace(new.player, track=still)) != old:
        return False
    if new.state != "playing":
        return before.position_ms == after.position_ms
    gone = 1000 * (new.player.received - old.player.received)
    return abs(after.position_ms + after.sample_age_ms - before.position_ms - before.sample_age_ms - gone) < JUMP_MS
