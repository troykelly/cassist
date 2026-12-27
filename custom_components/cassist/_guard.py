"""The quiet minute after a command with an unknown outcome.

Pure rules with an injected clock: no timer, no Home Assistant import. See
"Unknown outcomes" in api/app-wire/local-player.md. This is stricter in one
point: while blocked, every call that is not clearly from a person is refused.
"""

from __future__ import annotations

from collections.abc import Callable

from .const import QUIET_SECONDS


class Guard:
    """Decides whether a command may be sent; never keeps one for later."""

    def __init__(self, clock: Callable[[], float], *, blocked: bool) -> None:
        self._clock = clock
        self.blocked = blocked
        # Counts the blocks. A command or watch that began in an earlier one
        # proves nothing about this one.
        self.epoch = 0
        self._fresh = False
        self._accepted = False
        self._quiet_from: float | None = None

    @property
    def needs_snapshot(self) -> bool:
        """A watch registered from now on is needed."""
        return self.blocked and not self._fresh

    @property
    def due(self) -> float | None:
        """When the block ends if nothing else happens."""
        return None if self._quiet_from is None else self._quiet_from + QUIET_SECONDS

    def refusal(self, kind: str, *, person: bool) -> str | None:
        """The key of the text for a refused call, or None if it may be sent."""
        if not self.blocked:
            return None
        if not person:
            return "automation_refused"
        if kind == "stop" or self._fresh:
            return None
        return "still_checking"

    def sent(self) -> int:
        """Note a command that is being sent; pass the result to accepted()."""
        if self._quiet_from is not None:
            self._quiet_from = self._clock()
        return self.epoch

    def accepted(self, epoch: int) -> None:
        """Only a command sent during this block proves the order."""
        if self.blocked and epoch == self.epoch:
            self._accepted = True
            self._end_if_proven()

    def unknown(self) -> None:
        """Start a new block, also during an old one."""
        self.blocked = True
        self.epoch += 1
        self._fresh = self._accepted = False
        self._quiet_from = None

    def snapshot(self, epoch: int) -> None:
        """Note the first snapshot of a watch that was requested in `epoch`."""
        if self.blocked and epoch == self.epoch:
            self._fresh = True
            self._quiet_from = self._clock()
            self._end_if_proven()

    def lost(self) -> None:
        """The watch ended: its snapshot no longer counts."""
        self._fresh = False
        self._quiet_from = None

    def tick(self) -> None:
        """End the block if the quiet minute is over."""
        if self.due is not None and self._clock() >= self.due:
            self._end()

    def _end_if_proven(self) -> None:
        if self._fresh and self._accepted:
            self._end()

    def _end(self) -> None:
        self.blocked = self._fresh = self._accepted = False
        self._quiet_from = None
